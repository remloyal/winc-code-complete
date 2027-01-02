use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::chat::llm::ChatTurnResult;
use crate::chat::session::{ChatMessage, ToolCall};

use super::body::build_messages_body_with_caching;
use super::resolve_messages_endpoint;
use super::stream::{parse_usage, StreamState};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;
const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;

fn extract_messages_json(value: &Value) -> (String, String, Vec<ToolCall>, Option<TokenUsage>) {
    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = value.get("content").and_then(Value::as_array) {
        for (index, block) in blocks.iter().enumerate() {
            match block.get("type").and_then(Value::as_str).unwrap_or("") {
                "text" => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        content.push_str(text);
                    }
                }
                "thinking" => {
                    if let Some(thinking) = block.get("thinking").and_then(Value::as_str) {
                        reasoning.push_str(thinking);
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
    (content, reasoning, tool_calls, usage)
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
    on_reasoning: &mut impl FnMut(&str),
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
        on_reasoning,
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
    on_reasoning: &mut impl FnMut(&str),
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
        let (content, reasoning, tool_calls, usage) = extract_messages_json(&value);
        return Ok(ChatTurnResult {
            content,
            tool_calls,
            usage,
            reasoning,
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
            if state.push(&line, on_delta, on_reasoning)? {
                return Ok(state.finish());
            }
        }
    }
    if !line_buf.is_empty() {
        let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
        let _ = state.push(&line, on_delta, on_reasoning)?;
    }
    Ok(state.finish())
}
