use std::collections::BTreeMap;

use serde_json::Value;

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::chat::llm::ChatTurnResult;
use crate::chat::session::ToolCall;

#[derive(Default)]
struct ToolUseAccum {
    id: Option<String>,
    name: String,
    input_json: String,
}

#[derive(Default)]
pub(super) struct StreamState {
    acc: String,
    reasoning: String,
    pub(super) usage: TokenUsage,
    /// Anthropic input tokens that were neither cached-read nor cache-created.
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    tool_acc: BTreeMap<usize, ToolUseAccum>,
}

impl StreamState {
    pub(super) fn push(
        &mut self,
        line: &str,
        on_delta: &mut impl FnMut(&str),
        on_reasoning: &mut impl FnMut(&str),
    ) -> Result<bool, FimError> {
        let Some(payload) = line.strip_prefix("data:") else {
            return Ok(false);
        };
        let payload = payload.trim();
        if payload.is_empty() {
            return Ok(false);
        }
        if payload == "[DONE]" {
            return Ok(true);
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            return Ok(false);
        };
        match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    self.apply_start_usage(usage);
                }
            }
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let block = value.get("content_block").cloned().unwrap_or(Value::Null);
                match block.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text" => {
                        if let Some(text) = block
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            self.acc.push_str(text);
                            on_delta(text);
                        }
                    }
                    "thinking" => {
                        if let Some(thinking) = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            self.reasoning.push_str(thinking);
                            on_reasoning(thinking);
                        }
                    }
                    "tool_use" => {
                        let entry = self.tool_acc.entry(index).or_default();
                        entry.id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned);
                        if let Some(name) = block.get("name").and_then(Value::as_str) {
                            entry.name = name.to_owned();
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(delta) = value.get("delta") else {
                    return Ok(false);
                };
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(text) = delta
                            .get("text")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            self.acc.push_str(text);
                            on_delta(text);
                        }
                    }
                    "thinking_delta" => {
                        if let Some(thinking) = delta
                            .get("thinking")
                            .and_then(Value::as_str)
                            .filter(|text| !text.is_empty())
                        {
                            self.reasoning.push_str(thinking);
                            on_reasoning(thinking);
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            self.tool_acc
                                .entry(index)
                                .or_default()
                                .input_json
                                .push_str(partial);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {}
            "message_delta" => {
                if let Some(usage) = value.get("usage") {
                    self.apply_delta_usage(usage);
                }
            }
            "message_stop" => return Ok(true),
            "error" => return Err(map_stream_error(&value)),
            _ => {}
        }
        Ok(false)
    }

    /// Recomputes `TokenUsage` from Anthropic's separate input buckets: `input_tokens`
    /// (uncached, non-cache-creation) + `cache_creation_input_tokens` are cache misses,
    /// `cache_read_input_tokens` are cache hits, `cache_creation_input_tokens` are also
    /// tracked as cache writes, and `prompt_tokens` is the total so cache hits are never
    /// double-counted.
    fn sync_usage(&mut self) {
        self.usage.cache_hit_tokens = self.cache_read_tokens;
        self.usage.cache_write_tokens = self.cache_creation_tokens;
        self.usage.cache_miss_tokens = self
            .input_tokens
            .saturating_add(self.cache_creation_tokens);
        self.usage.prompt_tokens = self
            .usage
            .cache_miss_tokens
            .saturating_add(self.usage.cache_hit_tokens);
    }

    pub(super) fn apply_start_usage(&mut self, usage: &Value) {
        let input = usage.get("input_tokens").and_then(Value::as_u64);
        let output = usage.get("output_tokens").and_then(Value::as_u64);
        let cache_read = usage.get("cache_read_input_tokens").and_then(Value::as_u64);
        let cache_creation = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64);
        if input.is_none() && output.is_none() && cache_read.is_none() && cache_creation.is_none() {
            return;
        }
        self.input_tokens = input.unwrap_or(0);
        self.cache_read_tokens = cache_read.unwrap_or(0);
        self.cache_creation_tokens = cache_creation.unwrap_or(0);
        if let Some(output_tokens) = output {
            self.usage.completion_tokens = output_tokens;
        }
        self.sync_usage();
    }

    pub(super) fn apply_delta_usage(&mut self, usage: &Value) {
        if let Some(output) = usage.get("output_tokens").and_then(Value::as_u64) {
            self.usage.completion_tokens = output;
        }
        if let Some(input) = usage.get("input_tokens").and_then(Value::as_u64) {
            self.input_tokens = input;
        }
        if let Some(cache_read) = usage.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.cache_read_tokens = cache_read;
        }
        if let Some(cache_creation) = usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
        {
            self.cache_creation_tokens = cache_creation;
        }
        self.sync_usage();
    }

    pub(super) fn finish(self) -> ChatTurnResult {
        let mut tool_calls = Vec::new();
        for (index, acc) in self.tool_acc {
            if acc.name.is_empty() {
                continue;
            }
            let arguments = if acc.input_json.is_empty() {
                "{}".to_owned()
            } else {
                acc.input_json
            };
            tool_calls.push(ToolCall {
                id: acc.id.unwrap_or_else(|| format!("toolu_{index}")),
                name: acc.name,
                arguments,
            });
        }
        let has_usage = self.usage.prompt_tokens > 0
            || self.usage.completion_tokens > 0
            || self.usage.cache_hit_tokens > 0
            || self.usage.cache_miss_tokens > 0
            || self.usage.cache_write_tokens > 0;
        ChatTurnResult {
            content: self.acc,
            tool_calls,
            usage: if has_usage { Some(self.usage) } else { None },
            reasoning: self.reasoning,
        }
    }
}

pub(super) fn parse_usage(usage: &Value) -> Option<TokenUsage> {
    let input = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let output = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_hit = usage
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_creation = usage
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_miss = input.saturating_add(cache_creation);
    let prompt_tokens = cache_miss.saturating_add(cache_hit);
    if prompt_tokens == 0 && output == 0 {
        return None;
    }
    Some(TokenUsage {
        cache_write_tokens: cache_creation,
        prompt_tokens,
        completion_tokens: output,
        cache_hit_tokens: cache_hit,
        cache_miss_tokens: cache_miss,
    })
}

fn map_stream_error(value: &Value) -> FimError {
    let error_type = value
        .pointer("/error/type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    match error_type {
        "authentication_error" | "permission_error" => FimError::Unauthorized(message),
        "rate_limit_error" | "overloaded_error" => FimError::RateLimited(message),
        _ => FimError::HttpStatus(500, message),
    }
}
