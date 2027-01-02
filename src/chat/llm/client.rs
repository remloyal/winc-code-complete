use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::chat::session::{ChatMessage, ToolCall};
use crate::config::Provider;

use super::ollama;
use super::openai;
use super::stream::{
    extract_chat_json, extract_error_message, parse_chat_stream_line, StreamState,
    MAX_STREAM_LINE_BYTES,
};
use super::types::{resolve_chat_endpoint, ChatModelConfig, ChatTurnResult};

#[derive(Clone)]
pub struct ChatClient {
    http: reqwest::Client,
}

impl ChatClient {
    pub fn new() -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .user_agent(concat!("winc-complete/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http })
    }

    /// Sends a minimal non-streaming chat completion to verify the endpoint, API key and model.
    /// Returns a short success detail (`HTTP 200 · model … · N ms`) or a user-facing error.
    pub async fn test_connection(
        &self,
        cfg: &ChatModelConfig,
        api_key: &str,
    ) -> Result<String, String> {
        let base = cfg.base_url.trim();
        if base.is_empty() {
            return Err("base URL is empty".to_owned());
        }
        if cfg.model.trim().is_empty() {
            return Err("model is empty (set chatModel or a chat role)".to_owned());
        }
        if cfg.provider == Provider::Custom && !base.contains("://") {
            return Err("invalid base URL (include http:// or https://)".to_owned());
        }
        let endpoint = resolve_chat_endpoint(cfg.provider, base);
        if cfg.provider == Provider::Anthropic {
            let body = json!({
                "model": cfg.model,
                "max_tokens": 1,
                "messages": [{ "role": "user", "content": "ping" }]
            });
            let started = std::time::Instant::now();
            let response = self
                .http
                .post(&endpoint)
                .timeout(Duration::from_secs(25))
                .header("x-api-key", api_key.trim())
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .send()
                .await
                .map_err(|e| {
                    if e.is_timeout() {
                        "request timed out after 25s".to_owned()
                    } else if e.is_connect() {
                        format!("connection failed: {e}")
                    } else {
                        e.to_string()
                    }
                })?;
            let elapsed = started.elapsed().as_millis();
            let status = response.status();
            if !status.is_success() {
                let code = status.as_u16();
                let text = response.text().await.unwrap_or_default();
                let msg = extract_error_message(&text);
                let msg = if msg.trim().is_empty() {
                    status
                        .canonical_reason()
                        .unwrap_or("request failed")
                        .to_owned()
                } else {
                    msg
                };
                return Err(match code {
                    401 | 403 => format!("HTTP {code}: {msg} (check API key)"),
                    404 => format!("HTTP 404: {msg} (check base URL and model)"),
                    429 => format!("HTTP 429: {msg} (rate limit or quota)"),
                    _ => format!("HTTP {code}: {msg}"),
                });
            }
            let text = response.text().await.map_err(|e| e.to_string())?;
            let value: Value = serde_json::from_str(&text).map_err(|_| {
                let snippet: String = text.chars().take(120).collect();
                format!(
                    "HTTP {} but response is not JSON: {snippet}",
                    status.as_u16()
                )
            })?;
            if value.get("type").and_then(Value::as_str) == Some("error") {
                return Err(format!("provider error: {}", extract_error_message(&text)));
            }
            let model = value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(cfg.model.as_str());
            return Ok(format!(
                "HTTP {} · model {model} · {elapsed} ms",
                status.as_u16()
            ));
        }
        let is_ollama_native = endpoint.ends_with("/api/chat");
        let body = if is_ollama_native {
            ollama::test_body(&cfg.model)
        } else {
            openai::test_body(&cfg.model)
        };
        let mut builder = self
            .http
            .post(&endpoint)
            .timeout(Duration::from_secs(25))
            .json(&body);
        if cfg.provider != Provider::Ollama && !api_key.trim().is_empty() {
            builder = builder.bearer_auth(api_key.trim());
        }
        let started = std::time::Instant::now();
        let response = builder.send().await.map_err(|e| {
            if e.is_timeout() {
                "request timed out after 25s".to_owned()
            } else if e.is_connect() {
                format!("connection failed: {e}")
            } else {
                e.to_string()
            }
        })?;
        let elapsed = started.elapsed().as_millis();
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let text = response.text().await.unwrap_or_default();
            let msg = extract_error_message(&text);
            let msg = if msg.trim().is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("request failed")
                    .to_owned()
            } else {
                msg
            };
            return Err(match code {
                401 | 403 => format!("HTTP {code}: {msg} (check API key)"),
                404 => format!("HTTP 404: {msg} (check base URL and model)"),
                429 => format!("HTTP 429: {msg} (rate limit or quota)"),
                _ => format!("HTTP {code}: {msg}"),
            });
        }
        let text = response.text().await.map_err(|e| e.to_string())?;
        let value: Value = serde_json::from_str(&text).map_err(|_| {
            let snippet: String = text.chars().take(120).collect();
            format!(
                "HTTP {} but response is not JSON: {snippet}",
                status.as_u16()
            )
        })?;
        if value.get("error").is_some()
            && value.get("choices").is_none()
            && value.get("message").is_none()
        {
            return Err(format!("provider error: {}", extract_error_message(&text)));
        }
        let model = value
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(cfg.model.as_str());
        Ok(format!(
            "HTTP {} · model {model} · {elapsed} ms",
            status.as_u16()
        ))
    }

    /// Runs a short non-tool chat completion for a conversation title. The response is not
    /// recorded in conversation usage/history.
    pub async fn generate_title(
        &self,
        cfg: &ChatModelConfig,
        api_key: &str,
        messages: &[ChatMessage],
    ) -> Result<String, FimError> {
        let mut title_cfg = cfg.clone();
        title_cfg.max_output_tokens = 64;
        let mut streamed = String::new();
        let result = self
            .chat_stream(
                &title_cfg,
                api_key,
                messages,
                None,
                None,
                |delta| {
                    if streamed.len() < 4096 {
                        streamed.push_str(delta);
                    }
                },
                |_| {},
            )
            .await?;
        Ok(if !result.content.trim().is_empty() {
            result.content
        } else {
            streamed
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn chat_stream<F, R>(
        &self,
        cfg: &ChatModelConfig,
        api_key: &str,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        reasoning_effort: Option<&str>,
        mut on_delta: F,
        mut on_reasoning: R,
    ) -> Result<ChatTurnResult, FimError>
    where
        F: FnMut(&str),
        R: FnMut(&str),
    {
        if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
            return Err(FimError::Network(
                "chat model/base URL is not configured (set chatModel, or a `chat` role in configFile)".to_owned(),
            ));
        }
        let mut candidates: Vec<String> = Vec::new();
        candidates.push(cfg.model.clone());
        for m in &cfg.fallback_models {
            if !candidates.contains(m) {
                candidates.push(m.clone());
            }
        }

        let mut last_err = None;
        for (idx, model) in candidates.iter().enumerate() {
            let emitted = std::sync::atomic::AtomicBool::new(false);
            let attempt = self
                .attempt(
                    cfg,
                    model,
                    api_key,
                    messages,
                    tools,
                    reasoning_effort,
                    &mut |delta| {
                        emitted.store(true, std::sync::atomic::Ordering::Relaxed);
                        on_delta(delta);
                    },
                    &mut |delta| {
                        emitted.store(true, std::sync::atomic::Ordering::Relaxed);
                        on_reasoning(delta);
                    },
                )
                .await;
            match attempt {
                Ok((mut turn, usage)) => {
                    if let Some(u) = &usage {
                        crate::log_debug!(
                            "chat usage: prompt={} out={} model={} tools={}",
                            u.prompt_tokens,
                            u.completion_tokens,
                            model,
                            turn.tool_calls.len()
                        );
                    }
                    turn.usage = usage;
                    return Ok(turn);
                }
                Err(error) => {
                    let can_retry = !emitted.load(std::sync::atomic::Ordering::Relaxed)
                        && idx + 1 < candidates.len()
                        && matches!(error, FimError::HttpStatus(400 | 404, _));
                    crate::log_warn!(
                        "chat attempt with model {} failed ({}); retryable={}",
                        model,
                        error.short_label(),
                        can_retry
                    );
                    last_err = Some(error);
                    if !can_retry {
                        break;
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| FimError::Network("chat request failed".to_owned())))
    }

    #[allow(clippy::too_many_arguments)]
    async fn attempt<F, R>(
        &self,
        cfg: &ChatModelConfig,
        model: &str,
        api_key: &str,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        reasoning_effort: Option<&str>,
        on_delta: &mut F,
        on_reasoning: &mut R,
    ) -> Result<(ChatTurnResult, Option<TokenUsage>), FimError>
    where
        F: FnMut(&str),
        R: FnMut(&str),
    {
        let endpoint = resolve_chat_endpoint(cfg.provider, &cfg.base_url);
        if cfg.provider == Provider::Custom && !cfg.base_url.contains("://") {
            return Err(FimError::Network("invalid chat base URL".to_owned()));
        }
        if cfg.provider == Provider::Anthropic {
            let max_tokens = if cfg.max_output_tokens > 0 {
                Some(cfg.max_output_tokens.min(u32::MAX as u64) as u32)
            } else {
                None
            };
            let mut turn = crate::chat::anthropic::stream_messages_with_caching(
                &self.http,
                &cfg.base_url,
                model,
                api_key,
                messages,
                tools,
                max_tokens,
                reasoning_effort,
                cfg.prompt_caching,
                on_delta,
                on_reasoning,
            )
            .await?;
            let usage = turn.usage.clone();
            turn.usage = usage.clone();
            return Ok((turn, usage));
        }
        let is_ollama_native = endpoint.ends_with("/api/chat");
        let wire_messages: Vec<Value> = messages.iter().map(ChatMessage::to_wire).collect();
        let mut builder = self.http.post(&endpoint);
        let body = if is_ollama_native {
            ollama::chat_body(
                model,
                wire_messages,
                tools,
                reasoning_effort,
                cfg.max_output_tokens,
            )
        } else {
            let mut body = openai::chat_body(
                model,
                wire_messages,
                tools,
                reasoning_effort,
                cfg.max_output_tokens,
            );
            // Explicit prompt-cache hints are opt-in for OpenAI-compatible providers that
            // document them; Codestral (Mistral) and Ollama requests stay untouched.
            if matches!(cfg.provider, Provider::Custom | Provider::DeepSeek) {
                openai::apply_prompt_cache_fields(
                    &mut body,
                    &cfg.prompt_cache_key,
                    &cfg.prompt_cache_retention,
                );
            }
            body
        };
        if is_ollama_native {
            builder = builder.json(&body);
        } else {
            builder = builder.header("Accept", "text/event-stream").json(&body);
        }
        if cfg.provider != Provider::Ollama && !api_key.trim().is_empty() {
            builder = builder.bearer_auth(api_key.trim());
        }

        let response = builder
            .send()
            .await
            .map_err(|e| FimError::Network(e.to_string()))?;
        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let text = response.text().await.unwrap_or_default();
            let msg = extract_error_message(&text);
            return Err(match code {
                401 | 403 => FimError::Unauthorized(msg),
                429 => FimError::RateLimited(msg),
                _ => FimError::HttpStatus(code, msg),
            });
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if content_type.contains("application/json") {
            let text = response
                .text()
                .await
                .map_err(|e| FimError::Network(e.to_string()))?;
            let value: Value =
                serde_json::from_str(&text).map_err(|e| FimError::Network(e.to_string()))?;
            let (content, reasoning, complete_tools, usage) =
                extract_chat_json(&value, is_ollama_native);
            let tool_calls = complete_tools
                .into_iter()
                .enumerate()
                .map(|(i, c)| ToolCall {
                    id: format!("call_{}", i + 1),
                    name: c.name,
                    arguments: c.arguments,
                })
                .collect();
            return Ok((
                ChatTurnResult {
                    content: content.unwrap_or_default(),
                    tool_calls,
                    usage: usage.clone(),
                    reasoning: reasoning.unwrap_or_default(),
                },
                usage,
            ));
        }

        // Stream lines (SSE or Ollama NDJSON).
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
                        return Err(FimError::Network("chat stream line too large".to_owned()));
                    }
                    line_buf.push(byte);
                    continue;
                }
                let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
                line_buf.clear();
                if state.push(
                    parse_chat_stream_line(&line, is_ollama_native),
                    on_delta,
                    on_reasoning,
                ) {
                    let usage = state.usage.clone();
                    return Ok((state.finish(usage.clone()), usage));
                }
            }
        }
        if !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
            let _ = state.push(
                parse_chat_stream_line(&line, is_ollama_native),
                on_delta,
                on_reasoning,
            );
        }
        let usage = state.usage.clone();
        Ok((state.finish(usage.clone()), usage))
    }
}
