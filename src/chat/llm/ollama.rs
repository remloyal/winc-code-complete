use serde_json::{json, Value};

use super::stream::{extract_chat_json, ChatStreamEvent};

pub(super) fn test_body(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{ "role": "user", "content": "ping" }],
        "stream": false,
        "options": { "num_predict": 1 }
    })
}

pub(super) fn chat_body(
    model: &str,
    wire_messages: Vec<Value>,
    tools: Option<&Value>,
    reasoning_effort: Option<&str>,
    max_output_tokens: u64,
) -> Value {
    let num_predict = if max_output_tokens > 0 {
        max_output_tokens.min(u32::MAX as u64) as u32
    } else {
        4096
    };
    let mut body = json!({
        "model": model,
        "messages": wire_messages,
        "stream": true,
        "options": { "temperature": 0.2, "num_predict": num_predict }
    });
    if let Some(effort) = reasoning_effort.map(str::trim).filter(|e| !e.is_empty()) {
        body["think"] = if effort.eq_ignore_ascii_case("off") {
            json!(false)
        } else {
            json!(effort)
        };
    }
    if let Some(tools) = tools {
        body["tools"] = tools.clone();
    }
    body
}

pub(super) fn parse_stream_line(line: &str) -> ChatStreamEvent {
    let Ok(val) = serde_json::from_str::<Value>(line) else {
        return ChatStreamEvent::Ignore;
    };
    let (content, reasoning, complete_tools, usage) = extract_chat_json(&val, true);
    let done = val.get("done").and_then(Value::as_bool).unwrap_or(false);
    ChatStreamEvent::Chunk {
        delta: content,
        reasoning,
        usage,
        done,
        tool_deltas: Vec::new(),
        complete_tools,
    }
}
