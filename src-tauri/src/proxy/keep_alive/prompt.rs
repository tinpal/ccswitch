use serde_json::{json, Map, Value};

pub(super) const PROMPT: &str = "Reply only OK.";

/// Keep transport/model settings and short native client identity lines. Drop
/// instructions, tools and conversation before caching and after upstream
/// format conversion.
pub(in crate::proxy) fn minimize_prompt(body: &mut Value) {
    replace_prompt(body, PROMPT);
}

/// Replace the standalone template's user prompt without minimizing the native
/// request. Keep system/developer messages, tool definitions, content attributes,
/// client identity and sampling settings, including after protocol conversion.
pub(in crate::proxy) fn test_prompt(body: &mut Value, text: &str) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    if let Some(input) = object.get_mut("input") {
        match input {
            Value::Array(messages) => {
                replace_user_text(messages, "content", Some("input_text"), text);
            }
            _ => *input = json!(text),
        }
    } else if let Some(contents) = object.get_mut("contents").and_then(Value::as_array_mut) {
        replace_user_text(contents, "parts", None, text);
    } else {
        let messages = object.entry("messages").or_insert_with(|| json!([]));
        if let Some(messages) = messages.as_array_mut() {
            replace_user_text(messages, "content", Some("text"), text);
        }
    }
    // The fixed fallback's short OK-response cap is too small for the numeric
    // challenge. Raise existing small limits only; preserve native larger limits
    // and do not introduce unsupported fields on official Responses endpoints.
    for field in ["max_tokens", "max_output_tokens", "max_completion_tokens"] {
        ensure_fingerprint_capacity(object.get_mut(field));
    }
    if let Some(config) = object.get_mut("generationConfig") {
        ensure_fingerprint_capacity(config.get_mut("maxOutputTokens"));
    }
}

fn ensure_fingerprint_capacity(limit: Option<&mut Value>) {
    if let Some(limit) = limit {
        if limit.as_u64().is_some_and(|value| value < 4096) {
            *limit = json!(4096);
        }
    }
}

fn replace_user_text(
    messages: &mut Vec<Value>,
    content_field: &str,
    text_type: Option<&str>,
    text: &str,
) {
    let mut block = json!({"text": text});
    if let Some(text_type) = text_type {
        block["type"] = json!(text_type);
    }
    let Some(message) = messages
        .iter_mut()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(Value::as_object_mut)
    else {
        let mut message = json!({"role": "user"});
        message[content_field] = json!([block]);
        messages.push(message);
        return;
    };
    let content = message.entry(content_field).or_insert_with(|| json!([]));
    match content {
        Value::String(value) => *value = text.into(),
        Value::Array(parts) => {
            let is_text = |part: &Value| {
                part.get("text").is_some_and(Value::is_string)
                    && matches!(
                        part.get("type").and_then(Value::as_str),
                        None | Some("text" | "input_text")
                    )
            };
            let index = parts
                .iter()
                .rposition(|part| {
                    is_text(part)
                        && part["text"]
                            .as_str()
                            .is_some_and(|value| value.trim() == PROMPT)
                })
                .or_else(|| parts.iter().rposition(is_text));
            if let Some(index) = index {
                parts[index]["text"] = json!(text);
            } else {
                parts.push(block);
            }
        }
        _ => *content = json!([block]),
    }
}

fn replace_prompt(body: &mut Value, prompt: &str) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let responses = object.contains_key("input");
    let gemini = object.contains_key("contents");
    let anthropic = object.contains_key("system");
    let identity = [
        client_identity(object, claude_identity_line),
        client_identity(object, codex_identity_line),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");

    for field in [
        "instructions",
        "system",
        "systemInstruction",
        "system_instruction",
        "input",
        "messages",
        "contents",
        "tools",
        "functions",
        "tool_choice",
        "function_call",
        "parallel_tool_calls",
        "toolConfig",
        "tool_config",
        "mcp_servers",
        "previous_response_id",
        "conversation",
        "prompt",
        "context_management",
        "container",
        "cache_control",
        "cachedContent",
        "cached_content",
    ] {
        object.remove(field);
    }

    if responses {
        // Responses keeps the short native identity and required empty tool
        // fields, without the client's remaining built-in instructions.
        object.insert("instructions".into(), json!(identity));
        object.insert("tools".into(), json!([]));
        object.insert("parallel_tool_calls".into(), json!(false));
        object.insert(
            "input".into(),
            json!([{
                "role": "user",
                "content": [{"type": "input_text", "text": prompt}]
            }]),
        );
    } else if gemini {
        if !identity.is_empty() {
            object.insert(
                "systemInstruction".into(),
                json!({"parts": [{"text": identity}]}),
            );
        }
        object.insert(
            "contents".into(),
            json!([{"role": "user", "parts": [{"text": prompt}]}]),
        );
    } else {
        let mut messages = Vec::new();
        if !identity.is_empty() {
            // Retain only the installed client's identity text, without its
            // billing block, cache attributes or other system instructions.
            if anthropic {
                object.insert("system".into(), json!([{"type": "text", "text": identity}]));
            } else {
                messages.push(json!({"role": "system", "content": identity}));
            }
        }
        // A single text user message is valid for both Anthropic Messages and
        // OpenAI Chat Completions, including Claude's converted requests.
        messages.push(json!({"role": "user", "content": prompt}));
        object.insert("messages".into(), Value::Array(messages));
    }
}

fn client_identity(
    object: &Map<String, Value>,
    identify: fn(&str) -> Option<String>,
) -> Option<String> {
    [
        "instructions",
        "system",
        "systemInstruction",
        "system_instruction",
    ]
    .into_iter()
    .filter_map(|field| object.get(field))
    .find_map(|value| identity_in_value(value, identify))
    .or_else(|| {
        ["messages", "input"]
            .into_iter()
            .filter_map(|field| object.get(field).and_then(Value::as_array))
            .flatten()
            .filter(|message| {
                matches!(
                    message.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                )
            })
            .find_map(|message| {
                message
                    .get("content")
                    .and_then(|value| identity_in_value(value, identify))
            })
    })
}

fn identity_in_value(value: &Value, identify: fn(&str) -> Option<String>) -> Option<String> {
    match value {
        Value::String(text) => identify(text),
        Value::Array(values) => values
            .iter()
            .find_map(|value| identity_in_value(value, identify)),
        Value::Object(object) => ["text", "content", "parts"]
            .into_iter()
            .filter_map(|field| object.get(field))
            .find_map(|value| identity_in_value(value, identify)),
        _ => None,
    }
}

fn claude_identity_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| {
            matches!(
                *line,
                "You are a Claude agent, built on Anthropic's Claude Agent SDK."
                    | "You are Claude Code, Anthropic's official CLI for Claude."
            )
        })
        .map(str::to_owned)
}

fn codex_identity_line(text: &str) -> Option<String> {
    text.lines().map(str::trim).find_map(|line| {
        if line != "You are Codex." && !line.starts_with("You are Codex, ") {
            return None;
        }
        // Keep the native model identity sentence, not the workspace/personality
        // paragraph that follows it. A model version's decimal is not a boundary.
        let end = line.find(". ").map_or(line.len(), |index| index + 1);
        let sentence = &line[..end];
        (sentence.ends_with('.') && sentence.chars().count() <= 256).then(|| sentence.to_owned())
    })
}
