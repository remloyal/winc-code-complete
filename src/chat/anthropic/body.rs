use serde_json::{json, Value};

use crate::chat::session::ChatMessage;

enum MessageContent {
    Text(String),
    Blocks(Vec<Value>),
}

fn content_blocks(content: MessageContent) -> Vec<Value> {
    match content {
        MessageContent::Text(text) => vec![json!({ "type": "text", "text": text })],
        MessageContent::Blocks(blocks) => blocks,
    }
}

fn push_wire_message(
    out: &mut Vec<(&'static str, MessageContent)>,
    role: &'static str,
    content: MessageContent,
) {
    match out.last_mut() {
        Some((last_role, last_content)) if *last_role == role => {
            let previous = std::mem::replace(last_content, MessageContent::Blocks(Vec::new()));
            let mut blocks = content_blocks(previous);
            blocks.extend(content_blocks(content));
            *last_content = MessageContent::Blocks(blocks);
        }
        _ => out.push((role, content)),
    }
}

fn convert_tools(tools: Option<&Value>) -> Vec<Value> {
    let Some(items) = tools.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(function) = item.get("function") else {
            continue;
        };
        let Some(name) = function.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let description = function
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let input_schema = function
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
        out.push(json!({
            "name": name,
            "description": description,
            "input_schema": input_schema,
        }));
    }
    out
}

/// Builds an Anthropic Messages API request body from OpenAI-style chat messages/tools.
#[cfg(test)]
pub fn build_messages_body(
    model: &str,
    messages: &[ChatMessage],
    tools: Option<&Value>,
    max_tokens: u32,
) -> Value {
    build_messages_body_with_caching(model, messages, tools, max_tokens, false)
}

/// Builds an Anthropic Messages API request body. When `prompt_caching` is true, adds up to
/// two `cache_control: {"type": "ephemeral"}` breakpoints: the system prompt block and the
/// last content block of the final message (only when it is text, tool_result or tool_use).
pub fn build_messages_body_with_caching(
    model: &str,
    messages: &[ChatMessage],
    tools: Option<&Value>,
    max_tokens: u32,
    prompt_caching: bool,
) -> Value {
    let mut system_parts: Vec<&str> = Vec::new();
    let mut wire: Vec<(&'static str, MessageContent)> = Vec::new();

    for message in messages {
        match message.role.as_str() {
            "system" => {
                if !message.content.trim().is_empty() {
                    system_parts.push(message.content.as_str());
                }
            }
            "assistant" => {
                let content = if message.tool_calls.is_empty() {
                    MessageContent::Text(message.content.clone())
                } else {
                    let mut blocks = Vec::new();
                    if !message.content.is_empty() {
                        blocks.push(json!({ "type": "text", "text": message.content }));
                    }
                    for call in &message.tool_calls {
                        let input = serde_json::from_str::<Value>(&call.arguments)
                            .ok()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({}));
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": input,
                        }));
                    }
                    MessageContent::Blocks(blocks)
                };
                push_wire_message(&mut wire, "assistant", content);
            }
            "tool" => {
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": message.tool_call_id.as_deref().unwrap_or(""),
                    "content": message.content,
                });
                push_wire_message(&mut wire, "user", MessageContent::Blocks(vec![block]));
            }
            "user" => {
                if message.images.is_empty() {
                    push_wire_message(
                        &mut wire,
                        "user",
                        MessageContent::Text(message.content.clone()),
                    );
                } else {
                    let mut blocks = Vec::new();
                    for image in &message.images {
                        if image.is_svg() {
                            blocks.push(json!({
                                "type": "text",
                                "text": format!("[SVG image: {}]", image.name)
                            }));
                            continue;
                        }
                        match image.anthropic_block() {
                            Ok(block) => blocks.push(block),
                            Err(err) => blocks.push(json!({
                                "type": "text",
                                "text": format!("[image unavailable: {} ({err})]", image.name)
                            })),
                        }
                    }
                    if !message.content.is_empty() {
                        blocks.push(json!({ "type": "text", "text": message.content }));
                    }
                    push_wire_message(&mut wire, "user", MessageContent::Blocks(blocks));
                }
            }
            _ => {
                push_wire_message(
                    &mut wire,
                    "user",
                    MessageContent::Text(message.content.clone()),
                );
            }
        }
    }

    let mut wire_messages: Vec<Value> = wire
        .into_iter()
        .map(|(role, content)| {
            let content = match content {
                MessageContent::Text(text) => Value::String(text),
                MessageContent::Blocks(blocks) => Value::Array(blocks),
            };
            json!({ "role": role, "content": content })
        })
        .collect();

    if prompt_caching {
        if let Some(last) = wire_messages.last_mut() {
            match last.get_mut("content") {
                Some(Value::String(text)) if !text.is_empty() => {
                    let text = std::mem::take(text);
                    last["content"] = json!([{
                        "type": "text",
                        "text": text,
                        "cache_control": { "type": "ephemeral" }
                    }]);
                }
                Some(Value::Array(blocks)) => {
                    if let Some(block) = blocks.last_mut() {
                        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
                        if matches!(kind, "text" | "tool_result" | "tool_use") {
                            block["cache_control"] = json!({ "type": "ephemeral" });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let mut body = json!({
        "model": model,
        "max_tokens": max_tokens.max(1),
        "messages": wire_messages,
        "stream": true,
    });
    if !system_parts.is_empty() {
        if prompt_caching {
            body["system"] = json!([{
                "type": "text",
                "text": system_parts.join("\n\n"),
                "cache_control": { "type": "ephemeral" }
            }]);
        } else {
            body["system"] = json!(system_parts.join("\n\n"));
        }
    }
    let tools = convert_tools(tools);
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    body
}
