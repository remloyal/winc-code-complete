//! Native Anthropic Messages API client (`/v1/messages`): request shaping and
//! streaming SSE / non-streaming JSON response parsing.
#![allow(dead_code)]

use std::collections::BTreeMap;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::chat::llm::ChatTurnResult;
use crate::chat::session::{ChatMessage, ToolCall};

const ANTHROPIC_DEFAULT_MESSAGES_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;
const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Normalizes a base URL to the Anthropic Messages endpoint.
pub fn resolve_messages_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return ANTHROPIC_DEFAULT_MESSAGES_ENDPOINT.to_owned();
    }
    if trimmed.ends_with("/messages") {
        trimmed.to_owned()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    }
}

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

#[derive(Default)]
struct ToolUseAccum {
    id: Option<String>,
    name: String,
    input_json: String,
}

#[derive(Default)]
struct StreamState {
    acc: String,
    usage: TokenUsage,
    /// Anthropic input tokens that were neither cached-read nor cache-created.
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    tool_acc: BTreeMap<usize, ToolUseAccum>,
}

impl StreamState {
    fn push(&mut self, line: &str, on_delta: &mut impl FnMut(&str)) -> Result<bool, FimError> {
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

    fn apply_start_usage(&mut self, usage: &Value) {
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

    fn apply_delta_usage(&mut self, usage: &Value) {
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

    fn finish(self) -> ChatTurnResult {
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
        }
    }
}

fn parse_usage(usage: &Value) -> Option<TokenUsage> {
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

fn extract_messages_json(value: &Value) -> (String, Vec<ToolCall>, Option<TokenUsage>) {
    let mut content = String::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = value.get("content").and_then(Value::as_array) {
        for (index, block) in blocks.iter().enumerate() {
            match block.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        content.push_str(text);
                    }
                }
                "tool_use" => {
                    let Some(name) = block
                        .get("name")
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                    else {
                        continue;
                    };
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("toolu_{index}"));
                    let arguments = match block.get("input") {
                        Some(Value::String(text)) => text.clone(),
                        Some(input) if !input.is_null() => input.to_string(),
                        _ => "{}".to_owned(),
                    };
                    tool_calls.push(ToolCall {
                        id,
                        name: name.to_owned(),
                        arguments,
                    });
                }
                _ => {}
            }
        }
    }
    let usage = value.get("usage").and_then(parse_usage);
    (content, tool_calls, usage)
}

fn extract_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = value.pointer("/error/message").and_then(Value::as_str) {
            return message.to_owned();
        }
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            return message.to_owned();
        }
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return message.to_owned();
        }
    }
    body.chars().take(300).collect()
}

fn map_status_error(code: u16, message: String) -> FimError {
    match code {
        401 | 403 => FimError::Unauthorized(message),
        429 => FimError::RateLimited(message),
        _ => FimError::HttpStatus(code, message),
    }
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

/// Sends one Messages API request, streaming SSE deltas to `on_delta`.
#[allow(clippy::too_many_arguments)]
pub async fn stream_messages(
    http: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: &str,
    messages: &[ChatMessage],
    tools: Option<&Value>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<&str>,
    on_delta: &mut impl FnMut(&str),
) -> Result<ChatTurnResult, FimError> {
    stream_messages_with_caching(
        http,
        base_url,
        model,
        api_key,
        messages,
        tools,
        max_tokens,
        reasoning_effort,
        false,
        on_delta,
    )
    .await
}

/// Sends one Messages API request with optional explicit prompt caching breakpoints.
#[allow(clippy::too_many_arguments)]
pub async fn stream_messages_with_caching(
    http: &reqwest::Client,
    base_url: &str,
    model: &str,
    api_key: &str,
    messages: &[ChatMessage],
    tools: Option<&Value>,
    max_tokens: Option<u32>,
    reasoning_effort: Option<&str>,
    prompt_caching: bool,
    on_delta: &mut impl FnMut(&str),
) -> Result<ChatTurnResult, FimError> {
    let endpoint = resolve_messages_endpoint(base_url);
    let max_tokens = max_tokens.unwrap_or(DEFAULT_MAX_TOKENS).max(1);
    let mut body =
        build_messages_body_with_caching(model, messages, tools, max_tokens, prompt_caching);
    if let Some(effort) = reasoning_effort
        .map(str::trim)
        .filter(|effort| !effort.is_empty() && !effort.eq_ignore_ascii_case("off"))
    {
        body["output_config"] = json!({ "effort": effort });
    }
    let response = http
        .post(&endpoint)
        .header("x-api-key", api_key.trim())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "text/event-stream")
        .json(&body)
        .send()
        .await
        .map_err(|e| FimError::Network(e.to_string()))?;

    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let text = response.text().await.unwrap_or_default();
        return Err(map_status_error(code, extract_error_message(&text)));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("application/json") {
        let text = response
            .text()
            .await
            .map_err(|e| FimError::Network(e.to_string()))?;
        let value: Value =
            serde_json::from_str(&text).map_err(|e| FimError::Network(e.to_string()))?;
        let (content, tool_calls, usage) = extract_messages_json(&value);
        return Ok(ChatTurnResult {
            content,
            tool_calls,
            usage,
        });
    }

    let mut stream = response.bytes_stream();
    let mut line_buf = Vec::<u8>::new();
    let mut state = StreamState::default();
    loop {
        let Some(chunk_res) = stream.next().await else {
            break;
        };
        let chunk = chunk_res.map_err(|e| FimError::Network(e.to_string()))?;
        for &byte in chunk.as_ref() {
            if byte != b'\n' {
                if line_buf.len() >= MAX_STREAM_LINE_BYTES {
                    return Err(FimError::Network(
                        "anthropic stream line too large".to_owned(),
                    ));
                }
                line_buf.push(byte);
                continue;
            }
            let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
            line_buf.clear();
            if state.push(&line, on_delta)? {
                return Ok(state.finish());
            }
        }
    }
    if !line_buf.is_empty() {
        let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
        let _ = state.push(&line, on_delta)?;
    }
    Ok(state.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                let content_length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= pos + 4 + content_length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    }

    async fn spawn_server(
        status: &'static str,
        content_type: &'static str,
        body_chunks: Vec<Vec<u8>>,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            let total: usize = body_chunks.iter().map(Vec::len).sum();
            let headers = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            for chunk in body_chunks {
                socket.write_all(&chunk).await.unwrap();
                tokio::task::yield_now().await;
            }
            let _ = socket.shutdown().await;
            request
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn resolves_messages_endpoint_variants() {
        assert_eq!(
            resolve_messages_endpoint(""),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("   "),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("https://api.anthropic.com"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("https://api.anthropic.com/"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("https://api.anthropic.com/v1/"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("https://api.anthropic.com/v1/messages"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("http://host/v1"),
            "http://host/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("http://host"),
            "http://host/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("http://host/gateway/v1/"),
            "http://host/gateway/v1/messages"
        );
        assert_eq!(
            resolve_messages_endpoint("http://host/messages"),
            "http://host/messages"
        );
    }

    #[test]
    fn builds_messages_body_with_system_tools_and_tool_results() {
        let messages = vec![
            ChatMessage::new("system", "sys one"),
            ChatMessage::new("system", "  "),
            ChatMessage::new("system", "sys two"),
            ChatMessage::new("user", "hi"),
            ChatMessage::assistant_tool_calls(
                "checking",
                vec![
                    ToolCall {
                        id: "toolu_1".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"a.rs"}"#.into(),
                    },
                    ToolCall {
                        id: "toolu_2".into(),
                        name: "bad_args".into(),
                        arguments: "not json".into(),
                    },
                ],
            ),
            ChatMessage::tool_result("toolu_1", "file contents"),
            ChatMessage::tool_result("toolu_2", "error text"),
            ChatMessage::new("user", "continue"),
            ChatMessage::new("user", "more"),
        ];
        let tools = json!([
            {
                "type": "function",
                "function": {
                    "name": "read_file",
                    "description": "Read a file",
                    "parameters": {
                        "type": "object",
                        "properties": { "path": { "type": "string" } }
                    }
                }
            }
        ]);
        let body = build_messages_body("claude-sonnet-4", &messages, Some(&tools), 0);
        assert_eq!(body["model"], "claude-sonnet-4");
        assert_eq!(body["max_tokens"], 1);
        assert_eq!(body["stream"], true);
        assert_eq!(body["system"], "sys one\n\nsys two");
        assert_eq!(body["tools"][0]["name"], "read_file");
        assert_eq!(body["tools"][0]["description"], "Read a file");
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert!(body["tools"][0].get("function").is_none());

        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0], json!({ "role": "user", "content": "hi" }));

        assert_eq!(msgs[1]["role"], "assistant");
        let assistant_blocks = msgs[1]["content"].as_array().unwrap();
        assert_eq!(assistant_blocks.len(), 3);
        assert_eq!(
            assistant_blocks[0],
            json!({ "type": "text", "text": "checking" })
        );
        assert_eq!(
            assistant_blocks[1],
            json!({
                "type": "tool_use",
                "id": "toolu_1",
                "name": "read_file",
                "input": { "path": "a.rs" }
            })
        );
        assert_eq!(
            assistant_blocks[2],
            json!({
                "type": "tool_use",
                "id": "toolu_2",
                "name": "bad_args",
                "input": {}
            })
        );

        assert_eq!(msgs[2]["role"], "user");
        let user_blocks = msgs[2]["content"].as_array().unwrap();
        assert_eq!(user_blocks.len(), 4);
        assert_eq!(
            user_blocks[0],
            json!({
                "type": "tool_result",
                "tool_use_id": "toolu_1",
                "content": "file contents"
            })
        );
        assert_eq!(
            user_blocks[1],
            json!({
                "type": "tool_result",
                "tool_use_id": "toolu_2",
                "content": "error text"
            })
        );
        assert_eq!(
            user_blocks[2],
            json!({ "type": "text", "text": "continue" })
        );
        assert_eq!(user_blocks[3], json!({ "type": "text", "text": "more" }));
    }

    #[test]
    fn merges_consecutive_text_messages_and_ignores_invalid_tools() {
        let messages = vec![
            ChatMessage::new("user", "first"),
            ChatMessage::new("user", "second"),
            ChatMessage::new("assistant", "reply"),
            ChatMessage::new("assistant", "more"),
        ];
        let body = build_messages_body("m", &messages, Some(&json!("not-an-array")), 64);
        assert!(body.get("tools").is_none());
        assert!(body.get("system").is_none());
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(
            msgs[0]["content"],
            json!([
                { "type": "text", "text": "first" },
                { "type": "text", "text": "second" }
            ])
        );
        assert_eq!(
            msgs[1]["content"],
            json!([
                { "type": "text", "text": "reply" },
                { "type": "text", "text": "more" }
            ])
        );
    }

    #[tokio::test]
    async fn streams_text_tool_use_and_cache_usage() {
        let sse = concat!(
            "event: message_start\r\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\",\"usage\":{\"input_tokens\":100,\"output_tokens\":1,\"cache_read_input_tokens\":40,\"cache_creation_input_tokens\":10}}}\r\n\r\n",
            "event: content_block_start\r\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\r\n\r\n",
            "event: content_block_delta\r\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello \"}}\r\n\r\n",
            "event: content_block_delta\r\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"你好\"}}\r\n\r\n",
            "event: content_block_stop\r\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\r\n\r\n",
            "event: content_block_start\r\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{}}}\r\n\r\n",
            "event: content_block_delta\r\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\"}}\r\n\r\n",
            "event: content_block_delta\r\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"a.rs\\\"}\"}}\r\n\r\n",
            "event: content_block_stop\r\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\r\n\r\n",
            "event: message_delta\r\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":25}}\r\n\r\n",
            "event: message_stop\r\n",
            "data: {\"type\":\"message_stop\"}\r\n\r\n"
        );
        let bytes = sse.as_bytes().to_vec();
        // Split inside the multi-byte "你" to exercise byte-level line buffering.
        let split = sse.find('你').unwrap() + 1;
        let chunks = vec![bytes[..split].to_vec(), bytes[split..].to_vec()];
        let (base, handle) = spawn_server("200 OK", "text/event-stream", chunks).await;
        let http = reqwest::Client::new();
        let messages = vec![ChatMessage::new("user", "hi")];
        let mut deltas = String::new();
        let mut on_delta = |delta: &str| deltas.push_str(delta);
        let turn = stream_messages(
            &http,
            &base,
            "claude-sonnet-4",
            "test-key",
            &messages,
            None,
            None,
            None,
            &mut on_delta,
        )
        .await
        .unwrap();
        let request = handle.await.unwrap();
        let request_lower = request.to_ascii_lowercase();
        assert!(request.starts_with("POST /v1/messages "), "{request}");
        assert!(request_lower.contains("x-api-key: test-key"), "{request}");
        assert!(
            request_lower.contains("anthropic-version: 2023-06-01"),
            "{request}"
        );
        assert!(
            request_lower.contains("content-type: application/json"),
            "{request}"
        );
        assert!(
            request_lower.contains("accept: text/event-stream"),
            "{request}"
        );
        assert!(request.contains("\"max_tokens\":4096"), "{request}");

        assert_eq!(turn.content, "Hello 你好");
        assert_eq!(deltas, "Hello 你好");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "toolu_1");
        assert_eq!(turn.tool_calls[0].name, "read_file");
        assert_eq!(turn.tool_calls[0].arguments, r#"{"path":"a.rs"}"#);
        let usage = turn.usage.unwrap();
        // Anthropic reports input_tokens (uncached), cache_creation and cache_read separately.
        assert_eq!(usage.prompt_tokens, 150);
        assert_eq!(usage.completion_tokens, 25);
        assert_eq!(usage.cache_hit_tokens, 40);
        assert_eq!(usage.cache_miss_tokens, 110);
        assert_eq!(usage.cache_write_tokens, 10);
        assert_eq!(
            usage.cache_hit_tokens + usage.cache_miss_tokens,
            usage.prompt_tokens
        );
    }

    #[tokio::test]
    async fn parses_non_streaming_json_response() {
        let body = json!({
            "id": "msg_2",
            "type": "message",
            "role": "assistant",
            "model": "claude-sonnet-4",
            "content": [
                { "type": "text", "text": "Hi there" },
                {
                    "type": "tool_use",
                    "id": "toolu_2",
                    "name": "run_command",
                    "input": { "cmd": "ls" }
                }
            ],
            "stop_reason": "tool_use",
            "usage": {
                "input_tokens": 50,
                "output_tokens": 7,
                "cache_read_input_tokens": 10,
                "cache_creation_input_tokens": 5
            }
        });
        let (base, handle) = spawn_server(
            "200 OK",
            "application/json",
            vec![body.to_string().into_bytes()],
        )
        .await;
        let http = reqwest::Client::new();
        let messages = vec![ChatMessage::new("user", "hi")];
        let mut on_delta = |_: &str| {};
        let turn = stream_messages(
            &http,
            &format!("{base}/v1"),
            "claude-sonnet-4",
            "k",
            &messages,
            None,
            None,
            None,
            &mut on_delta,
        )
        .await
        .unwrap();
        let request = handle.await.unwrap();
        assert!(request.starts_with("POST /v1/messages "), "{request}");
        assert_eq!(turn.content, "Hi there");
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "toolu_2");
        assert_eq!(turn.tool_calls[0].name, "run_command");
        assert_eq!(turn.tool_calls[0].arguments, r#"{"cmd":"ls"}"#);
        let usage = turn.usage.unwrap();
        assert_eq!(usage.prompt_tokens, 65);
        assert_eq!(usage.completion_tokens, 7);
        assert_eq!(usage.cache_hit_tokens, 10);
        assert_eq!(usage.cache_miss_tokens, 55);
        assert_eq!(usage.cache_write_tokens, 5);
    }

    #[tokio::test]
    async fn maps_http_errors_to_fim_error() {
        let body =
            br#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#
                .to_vec();
        let (base, handle) = spawn_server("401 Unauthorized", "application/json", vec![body]).await;
        let http = reqwest::Client::new();
        let messages = vec![ChatMessage::new("user", "hi")];
        let mut on_delta = |_: &str| {};
        let err = stream_messages(
            &http,
            &base,
            "claude",
            "bad-key",
            &messages,
            None,
            None,
            None,
            &mut on_delta,
        )
        .await
        .unwrap_err();
        assert_eq!(err, FimError::Unauthorized("invalid x-api-key".to_owned()));
        let _ = handle.await.unwrap();
    }

    #[test]
    fn prompt_caching_adds_cache_control_breakpoints_only_when_enabled() {
        let messages = vec![
            ChatMessage::new("system", "sys one"),
            ChatMessage::new("user", "hi"),
            ChatMessage::assistant_tool_calls(
                "checking",
                vec![ToolCall {
                    id: "toolu_1".into(),
                    name: "read_file".into(),
                    arguments: r#"{"path":"a.rs"}"#.into(),
                }],
            ),
            ChatMessage::tool_result("toolu_1", "file contents"),
            ChatMessage::new("user", "continue"),
        ];

        // Disabled: unchanged legacy body (string system, string message content, no cache_control).
        let plain = build_messages_body("claude-sonnet-4", &messages, None, 128);
        assert_eq!(plain["system"], "sys one");
        assert!(!plain.to_string().contains("cache_control"));
        assert_eq!(plain["messages"][0]["content"], "hi");

        let cached = build_messages_body_with_caching("claude-sonnet-4", &messages, None, 128, true);
        assert_eq!(
            cached["system"],
            json!([{
                "type": "text",
                "text": "sys one",
                "cache_control": { "type": "ephemeral" }
            }])
        );
        let cached_msgs = cached["messages"].as_array().unwrap();
        // Non-last message keeps its string content without cache_control.
        assert_eq!(cached_msgs[0], json!({ "role": "user", "content": "hi" }));
        // Last message merges tool_result + user text; breakpoint lands on the last text block.
        assert_eq!(cached_msgs[1]["role"], "assistant");
        let last = cached_msgs[2].as_object().unwrap();
        let blocks = last["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].get("cache_control").is_none());
        assert_eq!(
            blocks[1],
            json!({
                "type": "text",
                "text": "continue",
                "cache_control": { "type": "ephemeral" }
            })
        );
        // Exactly two breakpoints: system + last message.
        let count = cached
            .to_string()
            .matches("\"cache_control\"")
            .count();
        assert_eq!(count, 2);

        // Last message with only tool_use blocks: breakpoint lands on tool_use.
        let tool_tail = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user", "run"),
            ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCall {
                    id: "toolu_9".into(),
                    name: "run_command".into(),
                    arguments: r#"{"cmd":"ls"}"#.into(),
                }],
            ),
        ];
        let body = build_messages_body_with_caching("claude", &tool_tail, None, 64, true);
        let last_blocks = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(
            last_blocks.last().unwrap()["cache_control"],
            json!({ "type": "ephemeral" })
        );
        assert_eq!(last_blocks.last().unwrap()["type"], "tool_use");

        // Empty last message text is skipped (no empty text block with cache_control).
        let empty_tail = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user", "hi"),
            ChatMessage::new("assistant", ""),
        ];
        let body = build_messages_body_with_caching("claude", &empty_tail, None, 64, true);
        // Trailing empty assistant message is left as an empty string without cache_control.
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["content"], "");
        assert!(!body.to_string().contains("cache_control\":{\"type\":\"ephemeral\"}},\"text\":\"\""));
        // System breakpoint still added; no breakpoint on the empty trailing message.
        assert_eq!(
            body.to_string().matches("\"cache_control\"").count(),
            1
        );
    }

    #[test]
    fn prompt_caching_skips_image_only_last_block() {
        let dir = std::env::temp_dir().join(format!(
            "winc_anthropic_cache_img_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.png");
        std::fs::write(&path, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
        let image = crate::chat::image::ImageAttachment {
            path: path.to_string_lossy().replace('\\', "/"),
            name: "a.png".into(),
        };
        let mut msg = ChatMessage::new("user", "");
        msg.images.push(image);
        let messages = vec![ChatMessage::new("system", "sys"), msg];
        let body = build_messages_body_with_caching("claude", &messages, None, 64, true);
        let blocks = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0]["type"], "image");
        assert!(blocks[0].get("cache_control").is_none(), "image must not carry cache_control");
        // System breakpoint is still present.
        assert_eq!(
            body["system"][0]["cache_control"],
            json!({ "type": "ephemeral" })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn usage_merges_cache_buckets_across_start_and_delta_without_double_counting() {
        let mut state = StreamState::default();
        state.apply_start_usage(&json!({
            "input_tokens": 20,
            "output_tokens": 1,
            "cache_read_input_tokens": 80,
            "cache_creation_input_tokens": 30
        }));
        assert_eq!(state.usage.prompt_tokens, 130);
        assert_eq!(state.usage.cache_hit_tokens, 80);
        assert_eq!(state.usage.cache_miss_tokens, 50);
        assert_eq!(state.usage.cache_write_tokens, 30);

        // message_delta typically only reports cumulative output_tokens.
        state.apply_delta_usage(&json!({ "output_tokens": 25 }));
        assert_eq!(state.usage.completion_tokens, 25);
        assert_eq!(state.usage.prompt_tokens, 130);
        assert_eq!(state.usage.cache_hit_tokens, 80);
        assert_eq!(state.usage.cache_miss_tokens, 50);
        assert_eq!(state.usage.cache_write_tokens, 30);

        // If message_delta repeats cache_read/input buckets, keep the totals consistent.
        state.apply_delta_usage(&json!({
            "input_tokens": 20,
            "cache_read_input_tokens": 100,
            "output_tokens": 30
        }));
        assert_eq!(state.usage.prompt_tokens, 150);
        assert_eq!(state.usage.cache_hit_tokens, 100);
        assert_eq!(state.usage.cache_miss_tokens, 50);
        assert_eq!(state.usage.cache_write_tokens, 30);
        assert_eq!(state.usage.completion_tokens, 30);

        // parse_usage (non-streaming JSON) maps the same buckets.
        let parsed = parse_usage(&json!({
            "input_tokens": 12,
            "output_tokens": 3,
            "cache_read_input_tokens": 64,
            "cache_creation_input_tokens": 24
        }))
        .unwrap();
        assert_eq!(parsed.prompt_tokens, 100);
        assert_eq!(parsed.cache_hit_tokens, 64);
        assert_eq!(parsed.cache_miss_tokens, 36);
        assert_eq!(parsed.cache_write_tokens, 24);
        assert_eq!(parsed.cache_hit_tokens + parsed.cache_miss_tokens, parsed.prompt_tokens);
        // Cache-only replies still produce usage.
        let cached_only = parse_usage(&json!({
            "input_tokens": 0,
            "output_tokens": 0,
            "cache_read_input_tokens": 50
        }))
        .unwrap();
        assert_eq!(cached_only.prompt_tokens, 50);
        assert_eq!(cached_only.cache_hit_tokens, 50);
        assert_eq!(cached_only.cache_miss_tokens, 0);
        assert_eq!(cached_only.cache_write_tokens, 0);
    }
}
