use serde_json::{json, Value};

use super::client::McpTool;
use super::common::RawTool;

pub fn exposed_tool_name(server: &str, tool: &str) -> String {
    let server = sanitize_component(server);
    let tool = sanitize_component(tool);
    let mut name = format!("mcp__{server}__{tool}");
    if name.len() > 64 {
        name.truncate(64);
    }
    name
}

fn sanitize_component(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "server".to_owned()
    } else {
        out
    }
}

pub fn tool_schema(tool: &McpTool) -> Value {
    let mut schema = if tool.schema.is_object() {
        tool.schema.clone()
    } else {
        json!({ "type": "object", "properties": {} })
    };
    if schema.get("type").is_none() {
        schema["type"] = json!("object");
    }
    let description = if tool.description.trim().is_empty() {
        format!(
            "MCP tool `{}` from server `{}`.",
            tool.original_name, tool.server
        )
    } else {
        format!(
            "MCP tool `{}` from server `{}`: {}",
            tool.original_name,
            tool.server,
            tool.description.trim()
        )
    };
    json!({
        "type": "function",
        "function": {
            "name": tool.exposed_name,
            "description": description,
            "parameters": schema
        }
    })
}

pub(super) fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

pub(super) fn text_tool_result(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

pub(super) fn cursor_params(arguments: &Value) -> Value {
    match arguments
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cursor| !cursor.is_empty())
    {
        Some(cursor) => json!({ "cursor": cursor }),
        None => json!({}),
    }
}

pub(super) fn format_resource_read(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(contents) = result.get("contents").and_then(Value::as_array) {
        for item in contents {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            } else if let Some(blob) = item.get("blob").and_then(Value::as_str) {
                let mime = item
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream");
                parts.push(format!("[blob {mime}, {} bytes]", blob.len()));
            } else {
                parts.push(pretty_json(item));
            }
        }
    }
    if parts.is_empty() {
        pretty_json(result)
    } else {
        parts.join("\n")
    }
}

fn content_text(content: &serde_json::Map<String, Value>) -> Option<String> {
    if content
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "text")
    {
        content
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else {
        None
    }
}

pub(super) fn format_prompt_result(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(messages) = result.get("messages").and_then(Value::as_array) {
        for message in messages {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let text = match message.get("content") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Object(object)) => content_text(object).unwrap_or_default(),
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|item| item.as_object().and_then(content_text))
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if text.trim().is_empty() {
                parts.push(format!("{role}: {}", pretty_json(message)));
            } else {
                parts.push(format!("{role}: {text}"));
            }
        }
    }
    if parts.is_empty() {
        pretty_json(result)
    } else {
        parts.join("\n")
    }
}

pub(super) fn format_prompt_output(result: &Value) -> String {
    let text = format_prompt_result(result);
    let has_messages = result
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| !messages.is_empty());
    let description = result
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty());
    match (description, has_messages) {
        (Some(description), true) => format!("{description}\n{text}"),
        _ => text,
    }
}

/// Formats a `tools/call` result (or a raw resource/prompt result) into plain text.
pub fn format_tool_result(value: &Value) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for item in content {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("text");
            match kind {
                "text" => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    }
                }
                "resource" => {
                    if let Some(text) = item.pointer("/resource/text").and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    } else {
                        parts.push("[resource]".to_owned());
                    }
                }
                other => parts.push(format!("[{other}]")),
            }
        }
    }
    if parts.is_empty() {
        if let Some(structured) = value.get("structuredContent") {
            parts.push(
                serde_json::to_string_pretty(structured).unwrap_or_else(|_| structured.to_string()),
            );
        }
    }
    if parts.is_empty() {
        if value.get("contents").is_some() {
            parts.push(format_resource_read(value));
        } else if value.get("messages").is_some() {
            parts.push(format_prompt_result(value));
        } else if value.get("resources").is_some() || value.get("prompts").is_some() {
            parts.push(pretty_json(value));
        }
    }
    let text = parts.join("\n");
    if value
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        Err(if text.trim().is_empty() {
            "MCP tool returned an error".to_owned()
        } else {
            text
        })
    } else {
        Ok(if text.trim().is_empty() {
            "(empty result)".to_owned()
        } else {
            text
        })
    }
}

pub(super) fn capability_present(capabilities: &Value, key: &str) -> bool {
    match capabilities.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(_) => true,
    }
}

pub(super) fn synthetic_tools(capabilities: &Value) -> Vec<RawTool> {
    let mut tools = Vec::new();
    if capability_present(capabilities, "resources") {
        tools.push((
            "@list_resources".to_owned(),
            "List resources available on this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "cursor": { "type": "string", "description": "Opaque pagination cursor from a previous call." }
                }
            }),
        ));
        tools.push((
            "@read_resource".to_owned(),
            "Read a resource by URI from this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "uri": { "type": "string", "description": "Resource URI to read." }
                },
                "required": ["uri"]
            }),
        ));
    }
    if capability_present(capabilities, "prompts") {
        tools.push((
            "@list_prompts".to_owned(),
            "List prompt templates available on this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "cursor": { "type": "string", "description": "Opaque pagination cursor from a previous call." }
                }
            }),
        ));
        tools.push((
            "@get_prompt".to_owned(),
            "Render a prompt template from this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Prompt name." },
                    "arguments": {
                        "type": "object",
                        "description": "Optional prompt arguments.",
                        "additionalProperties": { "type": "string" }
                    }
                },
                "required": ["name"]
            }),
        ));
    }
    tools
}

pub(super) fn build_mcp_tool(server: &str, (name, description, schema): RawTool) -> McpTool {
    let exposed_suffix = name.strip_prefix('@').unwrap_or(&name);
    McpTool {
        exposed_name: exposed_tool_name(server, exposed_suffix),
        server: server.to_owned(),
        original_name: name,
        description,
        schema,
    }
}

/// Formats MCP tool result for the panel when a tool call is shown as approved.
pub fn approval_summary(tool: &McpTool) -> String {
    format!("mcp {}/{}", tool.server, tool.original_name)
}
