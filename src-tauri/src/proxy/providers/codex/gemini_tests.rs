use super::*;
use crate::provider::ProviderMeta;
use crate::proxy::providers::{
    streaming_codex_anthropic, streaming_gemini, transform_codex_anthropic, transform_codex_chat,
    transform_gemini,
};
use bytes::Bytes;
use futures::StreamExt;
use serde_json::json;

#[test]
fn codex_gemini_format_auth_and_tool_catalog() {
    let mut p = Provider::with_id(
        "gemini".into(),
        "Gemini".into(),
        json!({"auth":{"OPENAI_API_KEY":"test-key"}}),
        None,
    );
    p.meta = Some(ProviderMeta {
        api_format: Some("gemini_native".into()),
        ..Default::default()
    });
    assert!(should_convert_codex_responses_to_gemini(
        &p,
        "/v1/responses?x=1"
    ));
    assert!(!should_convert_codex_responses_to_gemini(&p, "/v1/models"));
    assert!(!should_convert_codex_responses_to_chat(&p, "/responses"));
    assert!(!should_convert_codex_responses_to_anthropic(
        &p,
        "/responses"
    ));
    assert_eq!(
        resolve_codex_catalog_tool_profile(&p),
        crate::codex_config::CodexCatalogToolProfile::Anthropic
    );
    let adapter = CodexAdapter::new();
    let auth = adapter.extract_auth(&p).unwrap();
    assert_eq!(auth.strategy, AuthStrategy::Google);
    let headers = adapter.get_auth_headers(&auth).unwrap();
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].0.as_str(), "x-goog-api-key");
    assert_eq!(headers[0].1, "test-key");
    p.meta.as_mut().unwrap().provider_type = Some("github_copilot".into());
    assert!(!codex_provider_uses_gemini(&p));
}

#[test]
fn codex_gemini_request_keeps_instructions_and_tool_history() {
    let body = json!({
        "model":"gemini-2.5-flash", "instructions":"Use tools", "stream":true,
        "max_output_tokens":1024,
        "tools":[{"type":"function","name":"read_file","description":"Read","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}],
        "input":[{"role":"user","content":"Read a.txt"},
          {"type":"function_call","call_id":"call_1","name":"read_file","arguments":"{\"path\":\"a.txt\"}"},
          {"type":"function_call_output","call_id":"call_1","output":"hello"}]
    });
    let anthropic = transform_codex_anthropic::responses_request_to_anthropic(body, 4096).unwrap();
    let gemini =
        transform_gemini::anthropic_to_gemini_with_shadow(anthropic, None, None, None).unwrap();
    assert_eq!(gemini["systemInstruction"]["parts"][0]["text"], "Use tools");
    assert_eq!(gemini["generationConfig"]["maxOutputTokens"], 1024);
    assert_eq!(
        gemini["tools"][0]["functionDeclarations"][0]["name"],
        "read_file"
    );
    assert!(gemini["contents"].to_string().contains("functionCall"));
    assert!(gemini["contents"].to_string().contains("functionResponse"));
    assert!(gemini.get("stream").is_none());
}

#[test]
fn codex_gemini_json_response_preserves_calls_and_usage() {
    let gemini = json!({"responseId":"g1","modelVersion":"gemini-2.5-flash",
        "candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"a.txt"}}}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":5,"totalTokenCount":15}});
    let anthropic =
        transform_gemini::gemini_to_anthropic_with_shadow_and_hints(gemini, None, None, None, None)
            .unwrap();
    let response = transform_codex_anthropic::anthropic_response_to_responses_with_context(
        anthropic,
        &transform_codex_chat::CodexToolContext::default(),
    )
    .unwrap();
    assert_eq!(response["output"][0]["type"], "function_call");
    assert_eq!(response["output"][0]["name"], "read_file");
    assert_eq!(response["usage"]["input_tokens"], 10);
    assert_eq!(response["usage"]["output_tokens"], 5);
}

#[tokio::test]
async fn codex_gemini_stream_handles_fragmented_sse() {
    let payload = concat!(
        "data: {\"responseId\":\"g1\",\"modelVersion\":\"gemini-2.5-flash\",\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[]}}],\"usageMetadata\":{\"promptTokenCount\":10,\"candidatesTokenCount\":5,\"totalTokenCount\":15}}\n\n");
    let chunks: Vec<_> = payload
        .as_bytes()
        .chunks(7)
        .map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c)))
        .collect();
    let anthropic = streaming_gemini::create_anthropic_sse_stream_from_gemini(
        futures::stream::iter(chunks),
        None,
        None,
        None,
        None,
    );
    let responses =
        streaming_codex_anthropic::create_responses_sse_stream_from_anthropic_with_context(
            anthropic,
            transform_codex_chat::CodexToolContext::default(),
        );
    futures::pin_mut!(responses);
    let mut output = String::new();
    while let Some(chunk) = responses.next().await {
        output.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
    }
    assert!(output.contains("response.output_text.delta"));
    assert!(output.contains("hello"));
    assert!(output.contains("response.completed"));
    assert!(output.contains("\"input_tokens\":10"));
}
