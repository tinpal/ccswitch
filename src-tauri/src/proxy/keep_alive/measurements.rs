//! Observed delivery timings and upstream-reported usage for manual model checks.

use crate::proxy::{
    response_processor::sse_data_starts_output, sse::strip_sse_field, usage::parser::TokenUsage,
};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeMetrics {
    pub elapsed_ms: f64,
    pub first_text_ms: Option<f64>,
    pub generation_tokens_per_second: Option<f64>,
    pub end_to_end_tokens_per_second: Option<f64>,
    pub characters_per_second: Option<f64>,
    pub output_tokens: Option<u32>,
    pub output_characters: usize,
    pub cache_read_tokens: Option<u32>,
    pub streaming: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeSample {
    pub attempt: usize,
    pub success: bool,
    pub elapsed_ms: Option<f64>,
    pub http_status: Option<u16>,
    pub error: Option<&'static str>,
    pub metrics: Option<ProbeMetrics>,
}

impl ProbeSample {
    pub(super) fn reply(
        attempt: usize,
        status: u16,
        metrics: ProbeMetrics,
        error: Option<&'static str>,
    ) -> Self {
        Self {
            attempt,
            success: error.is_none(),
            elapsed_ms: Some(metrics.elapsed_ms),
            http_status: Some(status),
            error,
            metrics: Some(metrics),
        }
    }

    pub(super) fn failure(
        attempt: usize,
        status: Option<u16>,
        error: &'static str,
        elapsed_ms: Option<f64>,
    ) -> Self {
        Self {
            attempt,
            success: false,
            elapsed_ms,
            http_status: status,
            error: Some(error),
            metrics: None,
        }
    }
}

#[derive(Default)]
pub(super) struct Collector {
    first_text: Option<f64>,
    last_text: Option<f64>,
    first_text_characters: usize,
    first_generation: Option<f64>,
    last_generation: Option<f64>,
    reasoning_observed: bool,
    reasoning_reported: bool,
    cache_reported: bool,
    usage_events: Vec<Value>,
}

impl Collector {
    pub(super) fn observe_sse(&mut self, block: &str, elapsed_ms: Option<f64>) {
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
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            return;
        };
        let kind = value.get("type").and_then(Value::as_str).unwrap_or(event);
        if let Some(elapsed) = elapsed_ms {
            if sse_data_starts_output(Some(event), &data) {
                self.first_generation.get_or_insert(elapsed);
                self.last_generation = Some(elapsed);
            }
            let text = match kind {
                "response.output_text.delta" => value
                    .get("delta")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                "content_block_start" => value
                    .pointer("/content_block/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                "content_block_delta"
                    if value.pointer("/delta/type").and_then(Value::as_str)
                        == Some("text_delta") =>
                {
                    value
                        .pointer("/delta/text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                }
                // A provider may buffer the whole reply until the final event.
                // It has a visible arrival time, but no measurable generation rate.
                "response.completed" if self.first_text.is_none() => value
                    .get("response")
                    .map(super::response::json_completion_text)
                    .unwrap_or_default(),
                _ => value
                    .pointer("/choices/0/delta/content")
                    .or_else(|| value.pointer("/candidates/0/content/parts"))
                    .map(super::response::text_content)
                    .unwrap_or_default(),
            };
            if text.chars().any(|ch| !ch.is_whitespace()) {
                if self.first_text.is_none() {
                    self.first_text = Some(elapsed);
                    self.first_text_characters = text.chars().count();
                }
                self.last_text = Some(elapsed);
            }
        }
        self.reasoning_observed |= kind.starts_with("response.reasoning")
            || value.pointer("/item/type").and_then(Value::as_str) == Some("reasoning")
            || matches!(
                value.pointer("/content_block/type").and_then(Value::as_str),
                Some("thinking" | "redacted_thinking")
            )
            || [
                "/delta/thinking",
                "/choices/0/delta/reasoning_content",
                "/choices/0/delta/reasoning",
            ]
            .iter()
            .any(|path| {
                value
                    .pointer(path)
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
            })
            || value
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .is_some_and(|parts| {
                    parts
                        .iter()
                        .any(|part| part.get("thought").and_then(Value::as_bool) == Some(true))
                });
        self.observe_usage(&value);
    }

    pub(super) fn observe_usage(&mut self, value: &Value) {
        let mut found = false;
        for path in [
            "/usage",
            "/message/usage",
            "/response/usage",
            "/usageMetadata",
        ] {
            let Some(usage) = value.pointer(path).filter(|usage| usage.is_object()) else {
                continue;
            };
            found = true;
            self.reasoning_reported |= [
                "/output_tokens_details/reasoning_tokens",
                "/completion_tokens_details/reasoning_tokens",
                "/reasoning_tokens",
                "/thinking_tokens",
                "/thoughtsTokenCount",
            ]
            .iter()
            .any(|path| {
                usage
                    .pointer(path)
                    .and_then(number)
                    .is_some_and(|tokens| tokens > 0)
            });
            self.cache_reported |= [
                "/cache_read_input_tokens",
                "/input_tokens_details/cached_tokens",
                "/prompt_tokens_details/cached_tokens",
                "/prompt_cache_hit_tokens",
                "/cachedContentTokenCount",
            ]
            .iter()
            .any(|path| usage.pointer(path).and_then(number).is_some());
        }
        if found {
            // Keep bounded usage evidence, not every token event. Retain the
            // initial Anthropic usage and the most recent cumulative updates.
            if self.usage_events.len() >= 32 {
                self.usage_events.remove(1);
            }
            self.usage_events.push(value.clone());
        }
    }

    pub(super) fn finish(self, text: &str, elapsed_ms: f64, streaming: bool) -> ProbeMetrics {
        let usage = TokenUsage::from_claude_stream_events(&self.usage_events)
            .or_else(|| TokenUsage::from_codex_stream_events_auto(&self.usage_events))
            .or_else(|| TokenUsage::from_gemini_stream_chunks(&self.usage_events))
            .or_else(|| {
                self.usage_events.iter().rev().find_map(|value| {
                    TokenUsage::from_claude_response(value)
                        .or_else(|| TokenUsage::from_codex_response_auto(value))
                        .or_else(|| TokenUsage::from_gemini_response(value))
                })
            });
        let output_tokens = usage
            .as_ref()
            .map(|usage| usage.output_tokens)
            .filter(|tokens| *tokens > 0);
        let generation_ms = self
            .first_generation
            .zip(self.last_generation)
            .map(|(first, last)| last - first)
            .filter(|span| *span >= 100.0)
            .filter(|_| !self.reasoning_reported || self.reasoning_observed);
        let text_ms = self
            .first_text
            .zip(self.last_text)
            .map(|(first, last)| last - first)
            .filter(|span| *span >= 100.0);
        let output_characters = text.chars().count();
        ProbeMetrics {
            elapsed_ms,
            first_text_ms: streaming.then_some(self.first_text).flatten(),
            generation_tokens_per_second: output_tokens
                .zip(generation_ms)
                .map(|(tokens, ms)| f64::from(tokens) * 1000.0 / ms),
            end_to_end_tokens_per_second: output_tokens
                .filter(|_| elapsed_ms > 0.0)
                .map(|tokens| f64::from(tokens) * 1000.0 / elapsed_ms),
            characters_per_second: text_ms.map(|ms| {
                output_characters.saturating_sub(self.first_text_characters) as f64 * 1000.0 / ms
            }),
            output_tokens,
            output_characters,
            cache_read_tokens: usage
                .filter(|_| self.cache_reported)
                .map(|usage| usage.cache_read_tokens),
            streaming,
        }
    }
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}
