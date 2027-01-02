use serde_json::{json, Value};

use super::stream::{parse_usage, ChatStreamEvent, ToolCallDelta};

pub(super) fn test_body(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": "ping" }],
        "stream": false,
        "max_tokens": 1
    })
}

pub(super) fn chat_body(
    model: &str,
    wire_messages: Vec<Value>,
    tools: Option<&Value>,
    reasoning_effort: Option<&str>,
    max_output_tokens: u64,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": wire_messages,
        "stream": true
    });
    if let Some(tools) = tools {
        body["tools"] = tools.clone();
    }
    if max_output_tokens > 0 {
        body["max_tokens"] = json!(max_output_tokens);
    }
    if let Some(effort) = reasoning_effort.map(str::trim).filter(|e| !e.is_empty()) {
        body["reasoning_effort"] = json!(effort);
    }
    body
}

/// Adds explicit prompt-cache hints for OpenAI-compatible providers that support them
/// (Custom and DeepSeek). Empty key or unsupported retention leaves the body unchanged.
pub(super) fn apply_prompt_cache_fields(body: &mut Value, key: &str, retention: &str) {
    let key = key.trim();
    if !key.is_empty() {
        body["prompt_cache_key"] = json!(key);
    }
    let retention = retention.trim().to_ascii_lowercase();
    if matches!(retention.as_str(), "in_memory" | "24h") {
        body["prompt_cache_retention"] = json!(retention);
    }
}

pub(super) fn parse_stream_line(line: &str) -> ChatStreamEvent {
    let Some(payload) = line.strip_prefix("data:") else {
        return ChatStreamEvent::Ignore;
    };
    let payload = payload.trim();
    if payload.is_empty() {
        return ChatStreamEvent::Ignore;
    }
    if payload == "[DONE]" {
        return ChatStreamEvent::Done;
    }
    let Ok(val) = serde_json::from_str::<Value>(payload) else {
        return ChatStreamEvent::Ignore;
    };
    let delta = val
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let reasoning = val
        .pointer("/choices/0/delta/reasoning_content")
        .and_then(Value::as_str)
        .or_else(|| {
            val.pointer("/choices/0/delta/reasoning")
                .and_then(Value::as_str)
        })
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut tool_deltas = Vec::new();
    if let Some(arr) = val
        .pointer("/choices/0/delta/tool_calls")
        .and_then(Value::as_array)
    {
        for (pos, item) in arr.iter().enumerate() {
            let index = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(pos);
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let name = item
                .pointer("/function/name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let arguments = item
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .map(str::to_owned);
            tool_deltas.push(ToolCallDelta {
                index,
                id,
                name,
                arguments,
            });
        }
    }
    let usage = parse_usage(val.get("usage"));
    ChatStreamEvent::Chunk {
        delta,
        reasoning,
        usage,
        done: false,
        tool_deltas,
        complete_tools: Vec::new(),
    }
}
