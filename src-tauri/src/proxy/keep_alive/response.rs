//! Native response completion and streaming content decoding.

use crate::proxy::sse::{strip_sse_field, SseBlocks};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::Value;
use std::{
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader};
use tokio_util::io::StreamReader;

const MAX_PROBE_BODY_BYTES: usize = 2 * 1024 * 1024;

pub(super) struct ProbeResponse {
    pub status: u16,
    pub text: String,
    pub metrics: super::measurements::ProbeMetrics,
}

pub(super) struct ProbeError {
    pub code: &'static str,
    pub http_status: Option<u16>,
    pub body: Option<String>,
}
impl ProbeError {
    fn new(code: &'static str, http_status: Option<u16>) -> Self {
        Self {
            code,
            http_status,
            body: None,
        }
    }

    fn with_body(mut self, body: &str) -> Self {
        let mut end = body
            .len()
            .min(crate::proxy::upstream_errors::MAX_ERROR_CAPTURE_BYTES);
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        let mut captured = body[..end].to_string();
        if end < body.len() {
            captured.push_str("\n[response capture truncated]");
        }
        self.body = Some(captured);
        self
    }
}

pub(super) async fn read_complete_response<S>(
    status: u16,
    encoding: Option<String>,
    is_sse: bool,
    stream: S,
    timing: Option<&super::latency::ProbeRequestTiming>,
) -> Result<ProbeResponse, ProbeError>
where
    S: Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
{
    let raw_size = Arc::new(AtomicUsize::new(0));
    let counted_size = raw_size.clone();
    let stream = stream.map(move |chunk| {
        let chunk = chunk?;
        if counted_size.fetch_add(chunk.len(), Ordering::Relaxed) + chunk.len()
            > MAX_PROBE_BODY_BYTES
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "response_too_large",
            ));
        }
        Ok(chunk)
    });
    let buffered = BufReader::new(StreamReader::new(Box::pin(stream)));
    use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder, ZlibDecoder, ZstdDecoder};
    let mut reader: Pin<Box<dyn AsyncRead + Send>> = Box::pin(buffered);
    for coding in encoding
        .as_deref()
        .unwrap_or("")
        .split(',')
        .rev()
        .map(str::trim)
    {
        reader = match coding {
            "" | "identity" => reader,
            "gzip" | "x-gzip" => {
                let mut decoder = GzipDecoder::new(BufReader::new(reader));
                decoder.multiple_members(true);
                Box::pin(decoder)
            }
            "deflate" => Box::pin(ZlibDecoder::new(BufReader::new(reader))),
            "br" => Box::pin(BrotliDecoder::new(BufReader::new(reader))),
            "zstd" | "zst" => Box::pin(ZstdDecoder::new(BufReader::new(reader))),
            _ => return Err(ProbeError::new("invalid_response_encoding", Some(status))),
        };
    }
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut processed = 0;
    let mut observed_sse = is_sse;
    let mut measurements = super::measurements::Collector::default();
    loop {
        let length = reader.read(&mut buffer).await.map_err(|_| {
            ProbeError::new(
                if raw_size.load(Ordering::Relaxed) > MAX_PROBE_BODY_BYTES {
                    "response_too_large"
                } else if encoding.is_some() {
                    "invalid_response_encoding"
                } else {
                    "request_failed"
                },
                Some(status),
            )
        })?;
        if length == 0 {
            break;
        }
        if bytes.len() + length > MAX_PROBE_BODY_BYTES {
            return Err(ProbeError::new("response_too_large", Some(status)));
        }
        bytes.extend_from_slice(&buffer[..length]);
        let text = match std::str::from_utf8(&bytes) {
            Ok(text) => text,
            Err(error) if error.error_len().is_none() => {
                std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or("")
            }
            Err(_) => {
                return Err(ProbeError::new("invalid_response_utf8", Some(status))
                    .with_body(&String::from_utf8_lossy(&bytes)))
            }
        };
        if is_sse
            || text.trim_start().starts_with("data:")
            || text.trim_start().starts_with("event:")
            || text.trim_start().starts_with(':')
        {
            observed_sse = true;
            let mut blocks = SseBlocks::new(&text[processed..]);
            let mut terminal = false;
            let elapsed_ms = timing.and_then(|timing| timing.elapsed_ms());
            for block in blocks.by_ref() {
                measurements.observe_sse(block, elapsed_ms);
                terminal |= terminal_sse_block(block, timing.is_some());
            }
            processed = text.len() - blocks.remainder().len();
            if terminal {
                validate_sse(&text[..processed]).map_err(|code| {
                    ProbeError::new(code, Some(status)).with_body(&text[..processed])
                })?;
                // Match native clients: the protocol completion event ends the
                // request even when the HTTP connection remains open afterward.
                let output = completion_text(&text[..processed], true);
                let metrics = measurements.finish(
                    &output,
                    timing.and_then(|timing| timing.elapsed_ms()).unwrap_or(0.0),
                    true,
                );
                return Ok(ProbeResponse {
                    status,
                    text: output,
                    metrics,
                });
            }
        }
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| {
        ProbeError::new("invalid_response_utf8", Some(status))
            .with_body(&String::from_utf8_lossy(&bytes))
    })?;
    let prefix = text.trim_start_matches('\u{feff}').trim_start();
    if prefix.is_empty() {
        return Err(ProbeError::new("empty_response", Some(status)));
    }
    let prefix = prefix
        .chars()
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase();
    if ["<!doctype html", "<html", "<head", "<body"]
        .iter()
        .any(|tag| prefix.starts_with(*tag))
    {
        // Some gateways return their browser verification page with HTTP 200.
        // It is not a model completion and must never count as a latency sample.
        let challenge = text.contains("aliyun_waf_")
            || text.contains("aliyunCaptcha")
            || text.contains("/cdn-cgi/challenge-platform/");
        return Err(ProbeError::new(
            if challenge {
                "upstream_security_challenge"
            } else {
                "unexpected_html_response"
            },
            Some(status),
        )
        .with_body(text));
    }
    if is_sse
        || text.trim_start().starts_with("data:")
        || text.trim_start().starts_with("event:")
        || text.trim_start().starts_with(':')
    {
        observed_sse = true;
        validate_sse(text).map_err(|code| ProbeError::new(code, Some(status)).with_body(text))?;
        // Observe only the final unterminated event; completed events above have
        // already been timed at their actual read, not at end of response.
        measurements.observe_sse(
            &text[processed..],
            timing.and_then(|timing| timing.elapsed_ms()),
        );
    } else {
        let value: Value = serde_json::from_str(text)
            .map_err(|_| ProbeError::new("invalid_response_json", Some(status)).with_body(text))?;
        if !valid_json_completion(&value) {
            return Err(ProbeError::new("incomplete_response", Some(status)).with_body(text));
        }
        measurements.observe_usage(&value);
    }
    let output = completion_text(text, observed_sse);
    let metrics = measurements.finish(
        &output,
        timing.and_then(|timing| timing.elapsed_ms()).unwrap_or(0.0),
        observed_sse,
    );
    Ok(ProbeResponse {
        status,
        text: output,
        metrics,
    })
}

pub(super) fn text_content(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(text_content).collect::<Vec<_>>().join(""),
        Value::Object(object) if object.get("thought").and_then(Value::as_bool) != Some(true) => {
            object
                .get("text")
                .or_else(|| object.get("content"))
                .map(text_content)
                .unwrap_or_default()
        }
        _ => String::new(),
    }
}

pub(super) fn json_completion_text(value: &Value) -> String {
    if let Some(output) = value.get("output") {
        let text = text_content(output);
        if !text.is_empty() {
            return text;
        }
    }
    if let Some(content) = value.get("content").or_else(|| value.get("output_text")) {
        return text_content(content);
    }
    if let Some(content) = value.pointer("/choices/0/message/content") {
        return text_content(content);
    }
    value
        .pointer("/candidates/0/content/parts")
        .map(text_content)
        .unwrap_or_default()
}

fn completion_text(text: &str, is_sse: bool) -> String {
    if !is_sse {
        return serde_json::from_str::<Value>(text)
            .map(|value| json_completion_text(&value))
            .unwrap_or_default();
    }
    let mut output = String::new();
    let mut blocks = SseBlocks::new(text);
    let mut consume = |block: &str| {
        let mut event = "";
        let mut data = String::new();
        for line in block.lines() {
            if let Some(name) = strip_sse_field(line, "event") {
                event = name;
            }
            if let Some(part) = strip_sse_field(line, "data") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(part);
            }
        }
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        match value.get("type").and_then(Value::as_str).unwrap_or(event) {
            "response.output_text.delta" => {
                output.push_str(value.get("delta").and_then(Value::as_str).unwrap_or(""))
            }
            "response.completed" => {
                if let Some(response) = value.get("response") {
                    let full = json_completion_text(response);
                    if !full.is_empty() {
                        output = full;
                    }
                }
            }
            "content_block_start" => output.push_str(
                value
                    .pointer("/content_block/text")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            "content_block_delta"
                if value.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta") =>
            {
                output.push_str(
                    value
                        .pointer("/delta/text")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
            }
            _ => {}
        }
        if let Some(content) = value.pointer("/choices/0/delta/content") {
            output.push_str(&text_content(content));
        }
        if let Some(content) = value.pointer("/candidates/0/content/parts") {
            output.push_str(&text_content(content));
        }
    };
    for block in blocks.by_ref() {
        consume(block);
    }
    consume(blocks.remainder());
    output
}

fn terminal_sse_block(block: &str, collect_usage: bool) -> bool {
    let mut event = "";
    let mut data = String::new();
    for line in block.lines() {
        if let Some(value) = strip_sse_field(line, "event") {
            event = value;
        }
        if let Some(value) = strip_sse_field(line, "data") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        }
    }
    if matches!(
        event,
        "message_stop"
            | "response.completed"
            | "response.failed"
            | "response.incomplete"
            | "response.cancelled"
            | "error"
    ) {
        return true;
    }
    if data.trim() == "[DONE]" {
        return true;
    }
    let Ok(value) = serde_json::from_str::<Value>(&data) else {
        return false;
    };
    matches!(
        value.get("type").and_then(Value::as_str),
        Some(
            "message_stop"
                | "response.completed"
                | "response.failed"
                | "response.incomplete"
                | "response.cancelled"
                | "error"
        ) // Chat Completions can report usage after finish_reason. Manual checks wait
          // for [DONE] or EOF to retain that usage instead of inventing a token count.
    ) || (!collect_usage
        && value
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|choices| {
                choices.iter().any(|choice| {
                    choice
                        .get("finish_reason")
                        .is_some_and(|value| !value.is_null())
                })
            }))
        || value
            .get("candidates")
            .and_then(Value::as_array)
            .is_some_and(|candidates| {
                candidates
                    .iter()
                    .any(|candidate| candidate.get("finishReason").is_some())
            })
}

fn has_error(value: &Value) -> bool {
    value.get("error").is_some_and(|value| !value.is_null())
        || matches!(
            value.get("type").and_then(Value::as_str),
            Some("error" | "response.failed" | "response.incomplete" | "response.cancelled")
        )
        || matches!(
            value.get("status").and_then(Value::as_str),
            Some("failed" | "incomplete" | "cancelled")
        )
}

fn has_text(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => items.iter().any(has_text),
        Value::Object(object) => {
            object.get("text").is_some_and(has_text) || object.get("content").is_some_and(has_text)
        }
        _ => false,
    }
}

fn response_has_text(value: &Value) -> bool {
    value
        .get("output")
        .and_then(Value::as_array)
        .is_some_and(|output| {
            output
                .iter()
                .any(|item| item.get("content").is_some_and(has_text))
        })
        || value.get("output_text").is_some_and(has_text)
}

fn valid_json_completion(value: &Value) -> bool {
    if has_error(value) {
        return false;
    }
    if value.get("status").and_then(Value::as_str) == Some("completed") {
        return response_has_text(value);
    }
    if matches!(
        value.get("stop_reason").and_then(Value::as_str),
        Some("end_turn" | "stop_sequence")
    ) {
        return value.get("content").is_some_and(has_text);
    }
    if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
        return candidates.iter().any(|candidate| {
            candidate.get("finishReason").and_then(Value::as_str) == Some("STOP")
                && candidate
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts
                            .iter()
                            .any(|part| part.get("text").is_some_and(has_text))
                    })
        });
    }
    value
        .get("choices")
        .and_then(Value::as_array)
        .is_some_and(|choices| {
            choices.iter().any(|choice| {
                choice.get("finish_reason").and_then(Value::as_str) == Some("stop")
                    && choice.pointer("/message/content").is_some_and(has_text)
            })
        })
}

/// Only complete, productive responses count. A truncated stream, error after
/// output, heartbeat-only body, or max-token termination returns to acquisition.
fn validate_sse(text: &str) -> Result<(), &'static str> {
    let mut productive = false;
    let mut completed = false;
    let mut anthropic_stopped = false;
    let mut blocks = SseBlocks::new(text);
    let mut consume = |block: &str| -> Result<(), &'static str> {
        let mut event = "";
        let mut data = String::new();
        for line in block.lines() {
            if let Some(name) = strip_sse_field(line, "event") {
                event = name;
            }
            if let Some(part) = strip_sse_field(line, "data") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(part);
            }
        }
        if matches!(
            event,
            "error" | "response.failed" | "response.incomplete" | "response.cancelled"
        ) {
            return Err("stream_error");
        }
        if data.trim().is_empty() || data.trim() == "[DONE]" {
            return Ok(());
        }
        let value: Value = serde_json::from_str(&data).map_err(|_| "invalid_response_sse")?;
        if has_error(&value) || value.get("response").is_some_and(has_error) {
            return Err("stream_error");
        }
        match value.get("type").and_then(Value::as_str).unwrap_or(event) {
            "response.output_text.delta" => productive |= value.get("delta").is_some_and(has_text),
            "response.completed" => {
                let response = value.get("response").ok_or("invalid_response_completion")?;
                if response.get("status").and_then(Value::as_str) != Some("completed") {
                    return Err("incomplete_response");
                }
                productive |= response_has_text(response);
                completed = true;
            }
            "content_block_start" => {
                productive |= value.pointer("/content_block/text").is_some_and(has_text)
            }
            "content_block_delta" => {
                if value.pointer("/delta/type").and_then(Value::as_str) == Some("text_delta") {
                    productive |= value.pointer("/delta/text").is_some_and(has_text);
                }
            }
            "message_delta" => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    if !matches!(reason, "end_turn" | "stop_sequence") {
                        return Err("incomplete_response");
                    }
                    anthropic_stopped = true;
                }
            }
            "message_stop" => {
                if !anthropic_stopped {
                    return Err("incomplete_response");
                }
                completed = true;
            }
            _ => {}
        }
        if let Some(choices) = value.get("choices").and_then(Value::as_array) {
            for choice in choices {
                productive |= choice.pointer("/delta/content").is_some_and(has_text);
                if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
                    if reason != "stop" {
                        return Err("incomplete_response");
                    }
                    completed = true;
                }
            }
        }
        // Gemini Native is a supported Claude upstream format. It carries one
        // candidate plus finishReason rather than Anthropic message_stop.
        if let Some(candidates) = value.get("candidates").and_then(Value::as_array) {
            for candidate in candidates {
                productive |= candidate
                    .pointer("/content/parts")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts
                            .iter()
                            .any(|part| part.get("text").is_some_and(has_text))
                    });
                if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
                    if reason != "STOP" {
                        return Err("incomplete_response");
                    }
                    completed = true;
                }
            }
        }
        Ok(())
    };
    for block in blocks.by_ref() {
        consume(block)?;
    }
    consume(blocks.remainder())?;
    if productive && completed {
        Ok(())
    } else {
        Err("incomplete_response")
    }
}
