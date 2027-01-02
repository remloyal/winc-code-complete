//! Streaming FIM client for DeepSeek beta, Mistral Codestral, Ollama native, and
//! OpenAI-compatible custom endpoints (template-compiled prompts).

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::autocomplete::templates::compile_with_context;
use crate::config::Provider;

const MAX_STREAM_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct FimRequest {
    pub provider: Provider,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub template: String,
    pub prefix: String,
    pub suffix: String,
    /// Cross-file context header (already formatted with `// path` blocks).
    pub context: String,
    /// Display path of the current file (for multi-file template markers).
    pub file_path: String,
    /// Workspace folder name (for `<|repo_name|>`).
    pub repo_name: String,
    pub max_tokens: u32,
    pub single_line: bool,
    pub max_bytes: usize,
    pub max_lines: usize,
    /// Number of inline completion candidates to request (1-4).
    pub candidates: usize,
    /// Reasoning API value selected for the active model (None = legacy low effort).
    pub reasoning_effort: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_hit_tokens: u64,
    pub cache_miss_tokens: u64,
    /// Prompt-cache write/creation tokens (e.g. Anthropic `cache_creation_input_tokens`).
    pub cache_write_tokens: u64,
}

#[derive(Debug, Clone, Default)]
pub struct FimResponse {
    pub text: String,
    /// Additional completion candidates (when `candidates > 1` and supported).
    pub candidates: Vec<String>,
    pub usage: Option<TokenUsage>,
    pub ttft_ms: Option<u64>,
    pub total_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FimError {
    Unauthorized(String),
    RateLimited(String),
    HttpStatus(u16, String),
    Network(String),
}

impl FimError {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "Auth Error",
            Self::RateLimited(_) => "Rate Limit",
            Self::HttpStatus(402, _) => "No Balance",
            Self::HttpStatus(_, _) => "API Error",
            Self::Network(_) => "Network Error",
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Unauthorized(m) | Self::RateLimited(m) | Self::Network(m) => m.clone(),
            Self::HttpStatus(code, m) => format!("HTTP {code}: {m}"),
        }
    }
}

pub fn resolve_fim_endpoint(provider: Provider, base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    match provider {
        Provider::DeepSeek => {
            if trimmed.ends_with("/completions") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/completions")
            }
        }
        Provider::Codestral => {
            if trimmed.ends_with("/fim/completions") || trimmed.ends_with("/completions") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/fim/completions")
            }
        }
        Provider::Ollama => {
            if trimmed.ends_with("/api/generate") || trimmed.ends_with("/completions") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/api/generate")
            }
        }
        Provider::Custom => {
            if trimmed.ends_with("/chat/completions")
                || trimmed.ends_with("/completions")
                || trimmed.ends_with("/api/generate")
            {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/completions")
            }
        }
        Provider::Anthropic => crate::chat::anthropic::resolve_messages_endpoint(trimmed),
    }
}

/// Chat-completions endpoint derived from a custom base URL (e.g. `.../v1` -> `.../v1/chat/completions`).
pub fn chat_endpoint_from_base(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") || trimmed.ends_with("/api/chat") {
        trimmed.to_owned()
    } else if let Some(prefix) = trimmed.strip_suffix("/completions") {
        format!("{prefix}/chat/completions")
    } else {
        format!("{trimmed}/chat/completions")
    }
}

#[derive(Clone)]
pub struct FimClient {
    http: reqwest::Client,
}

impl FimClient {
    pub fn new() -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(35))
            .user_agent(concat!("winc-complete/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self { http })
    }

    pub async fn complete_streaming<F>(
        &self,
        req: &FimRequest,
        mut on_partial: F,
    ) -> Result<FimResponse, FimError>
    where
        F: FnMut(&str),
    {
        let started = Instant::now();
        let endpoint = resolve_fim_endpoint(req.provider, &req.base_url);
        if req.provider == Provider::Anthropic {
            return self
                .complete_anthropic_streaming(req, started, &mut on_partial)
                .await;
        }
        if req.provider == Provider::Custom && endpoint.ends_with("/chat/completions") {
            return self
                .complete_chat_streaming(req, started, &mut on_partial)
                .await;
        }
        let is_ollama_native = endpoint.ends_with("/api/generate");

        let (prompt, suffix, mut stop) = match (req.provider, is_ollama_native) {
            (Provider::Custom, false) => {
                let (_, compiled) = compile_with_context(
                    &req.template,
                    &req.model,
                    &req.prefix,
                    &req.suffix,
                    &req.context,
                    &req.file_path,
                    &req.repo_name,
                );
                (compiled.prompt, None, compiled.stop_tokens)
            }
            _ => {
                let prompt = if req.context.trim().is_empty() {
                    req.prefix.clone()
                } else {
                    format!("{}\n{}", req.context.trim_end(), req.prefix)
                };
                (prompt, Some(req.suffix.clone()), Vec::new())
            }
        };

        if req.single_line {
            stop.push("\n".to_owned());
        } else {
            stop.push("\n\n\n".to_owned());
        }
        stop.sort();
        stop.dedup();

        let max_tokens = if req.single_line {
            req.max_tokens.min(48)
        } else {
            req.max_tokens
        };

        let body = if is_ollama_native {
            let mut body = json!({
                "model": req.model,
                "prompt": prompt,
                "stream": true,
                "options": {
                    "temperature": 0.0,
                    "num_predict": max_tokens,
                    "stop": stop,
                },
            });
            if let Some(s) = suffix.as_deref().filter(|s| !s.is_empty()) {
                body["suffix"] = json!(s);
            }
            body
        } else {
            let mut body = json!({
                "model": req.model,
                "prompt": prompt,
                "max_tokens": max_tokens,
                "temperature": 0.0,
                "stream": true,
                "stop": stop,
            });
            if let Some(s) = suffix.as_deref().filter(|s| !s.is_empty()) {
                body["suffix"] = json!(s);
            }
            if req.candidates > 1 {
                body["n"] = json!(req.candidates.clamp(1, 4));
            }
            body
        };

        match self
            .post_and_parse(
                req,
                &endpoint,
                is_ollama_native,
                &body,
                started,
                &mut on_partial,
            )
            .await
        {
            Err(FimError::HttpStatus(code, message))
                if req.provider == Provider::Custom
                    && (matches!(code, 404 | 405 | 501)
                        || message.contains("endpoint returned HTML")) =>
            {
                crate::log_debug!(
                    "FIM endpoint {} unavailable (HTTP {}: {}); falling back to chat/completions",
                    endpoint,
                    code,
                    message
                );
                self.complete_chat_streaming(req, started, &mut on_partial)
                    .await
            }
            other => other,
        }
    }

    /// Fallback for chat-only OpenAI-compatible gateways: asks the chat model to continue the
    /// code at the cursor, returning only the text to insert.
    async fn complete_chat_streaming<F>(
        &self,
        req: &FimRequest,
        started: Instant,
        on_partial: &mut F,
    ) -> Result<FimResponse, FimError>
    where
        F: FnMut(&str),
    {
        let endpoint = chat_endpoint_from_base(&req.base_url);
        let stop = vec![if req.single_line {
            "\n".to_owned()
        } else {
            "\n\n\n".to_owned()
        }];
        // Reasoning models (e.g. deepseek-flash behind a gateway) may spend all output
        // tokens on hidden reasoning; keep enough budget and ask for low effort.
        let max_tokens = req.max_tokens.max(512);
        let system = "You are a code completion engine embedded in an editor. Complete the code at the cursor position. Return ONLY the code that should be inserted at the cursor: no markdown fences, no explanations, and do not repeat code that is already present. Match the surrounding indentation style.";
        let mut user = String::new();
        if !req.context.trim().is_empty() {
            user.push_str("Relevant context from other files:\n");
            user.push_str(req.context.trim());
            user.push_str("\n\n");
        }
        let file = if req.file_path.trim().is_empty() {
            "current file"
        } else {
            req.file_path.trim()
        };
        user.push_str(&format!(
            "File: {file}\n\nCode before cursor:\n{}\n\nCode after cursor:\n{}\n\nWrite only the code to insert at the cursor (between prefix and suffix).",
            req.prefix, req.suffix
        ));
        let messages = json!([
            { "role": "system", "content": system },
            { "role": "user", "content": user }
        ]);
        let want_candidates = req.candidates > 1;
        let make_body = |with_reasoning_effort: bool, with_candidates: bool| {
            let mut body = json!({
                "model": req.model,
                "messages": &messages,
                "max_tokens": max_tokens,
                "temperature": 0.0,
                "stream": true,
                "stop": &stop,
            });
            if with_reasoning_effort {
                let effort = req
                    .reasoning_effort
                    .as_deref()
                    .map(str::trim)
                    .filter(|effort| !effort.is_empty())
                    .unwrap_or("low");
                body["reasoning_effort"] = json!(effort);
            }
            if with_candidates {
                body["n"] = json!(req.candidates.clamp(1, 4));
            }
            body
        };
        // Strict gateways may reject `reasoning_effort` or `n`; retry dropping them.
        let mut attempts = vec![(true, want_candidates), (false, want_candidates)];
        if want_candidates {
            attempts.push((false, false));
        } else {
            attempts.dedup();
        }
        let mut last_error = None;
        for (reasoning, with_candidates) in attempts {
            let body = make_body(reasoning, with_candidates);
            match self
                .post_and_parse(req, &endpoint, false, &body, started, on_partial)
                .await
            {
                Ok(response) => return Ok(response),
                Err(error @ FimError::HttpStatus(400, _)) => last_error = Some(error),
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| FimError::Network("chat request failed".to_owned())))
    }

    /// Inline completion through Anthropic Messages: asks the chat model to continue the code
    /// at the cursor and returns the inserted text (streaming partial once a newline arrives).
    async fn complete_anthropic_streaming<F>(
        &self,
        req: &FimRequest,
        started: Instant,
        on_partial: &mut F,
    ) -> Result<FimResponse, FimError>
    where
        F: FnMut(&str),
    {
        let system = "You are a code completion engine embedded in an editor. Complete the code at the cursor position. Return ONLY the code that should be inserted at the cursor: no markdown fences, no explanations, and do not repeat code that is already present. Match the surrounding indentation style.";
        let mut user = String::new();
        if !req.context.trim().is_empty() {
            user.push_str("Relevant context from other files:\n");
            user.push_str(req.context.trim());
            user.push_str("\n\n");
        }
        let file = if req.file_path.trim().is_empty() {
            "current file"
        } else {
            req.file_path.trim()
        };
        user.push_str(&format!(
            "File: {file}\n\nCode before cursor:\n{}\n\nCode after cursor:\n{}\n\nWrite only the code to insert at the cursor (between prefix and suffix).",
            req.prefix, req.suffix
        ));
        let messages = vec![
            crate::chat::session::ChatMessage::new("system", system),
            crate::chat::session::ChatMessage::new("user", user),
        ];
        let mut accumulated = String::new();
        let mut emitted_partial = false;
        let mut ttft_ms: Option<u64> = None;
        let turn = crate::chat::anthropic::stream_messages(
            &self.http,
            &req.base_url,
            &req.model,
            &req.api_key,
            &messages,
            None,
            Some(req.max_tokens),
            req.reasoning_effort.as_deref(),
            &mut |delta: &str| {
                if ttft_ms.is_none() {
                    ttft_ms = Some(started.elapsed().as_millis() as u64);
                }
                accumulated.push_str(delta);
                if !emitted_partial && accumulated.contains('\n') {
                    emitted_partial = true;
                    on_partial(&accumulated);
                }
            },
            &mut |_: &str| {},
        )
        .await?;
        Ok(FimResponse {
            text: accumulated,
            candidates: Vec::new(),
            usage: turn.usage,
            ttft_ms,
            total_ms: started.elapsed().as_millis() as u64,
        })
    }

    async fn post_and_parse<F>(
        &self,
        req: &FimRequest,
        endpoint: &str,
        is_ollama_native: bool,
        body: &Value,
        started: Instant,
        on_partial: &mut F,
    ) -> Result<FimResponse, FimError>
    where
        F: FnMut(&str),
    {
        let mut builder = self.http.post(endpoint);
        if is_ollama_native {
            builder = builder.json(body);
        } else {
            builder = builder.header("Accept", "text/event-stream").json(body);
        }
        if req.provider != Provider::Ollama && !req.api_key.trim().is_empty() {
            builder = builder.bearer_auth(req.api_key.trim());
        }

        let response = builder
            .send()
            .await
            .map_err(|e| FimError::Network(e.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let code = status.as_u16();
            let err_text = response.text().await.unwrap_or_default();
            let message = extract_error_message(&err_text);
            return Err(match code {
                401 | 403 => FimError::Unauthorized(message),
                429 => FimError::RateLimited(message),
                _ => FimError::HttpStatus(code, message),
            });
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if content_type.contains("text/html") {
            return Err(FimError::HttpStatus(
                415,
                "endpoint returned HTML instead of an API response".to_owned(),
            ));
        }
        if content_type.contains("application/json") {
            let text = response
                .text()
                .await
                .map_err(|e| FimError::Network(e.to_string()))?;
            let value: Value =
                serde_json::from_str(&text).map_err(|e| FimError::Network(e.to_string()))?;
            let (parsed, usage) = extract_text_and_usage(&value);
            let total_ms = started.elapsed().as_millis() as u64;
            let texts = extract_variant_texts(&value, req.candidates);
            let primary = parsed
                .or_else(|| texts.first().cloned())
                .unwrap_or_default();
            let candidates = texts.into_iter().skip(1).collect();
            return Ok(FimResponse {
                text: primary,
                candidates,
                usage,
                ttft_ms: Some(total_ms),
                total_ms,
            });
        }

        // Streaming: SSE (`data: {...}` / `data: [DONE]`) or Ollama NDJSON lines.
        let mut stream = response.bytes_stream();
        let mut line_buf = Vec::<u8>::new();
        let mut accumulated = String::new();
        let mut variant_bufs: Vec<String> = vec![String::new(); req.candidates.clamp(1, 4)];
        let mut usage: Option<TokenUsage> = None;
        let mut ttft_ms: Option<u64> = None;
        let mut emitted_partial = false;
        let mut stopped = false;

        let mut push =
            |delta: Option<String>, chunk_usage: Option<TokenUsage>, on_partial: &mut F| -> bool {
                if let Some(u) = chunk_usage {
                    usage = Some(u);
                }
                let Some(delta) = delta else {
                    return stopped;
                };
                if delta.is_empty() || stopped {
                    return stopped;
                }
                if ttft_ms.is_none() {
                    ttft_ms = Some(started.elapsed().as_millis() as u64);
                }
                accumulated.push_str(&delta);
                let hit_single = req.single_line && accumulated.contains('\n');
                let hit_limit = accumulated.len() >= req.max_bytes
                    || accumulated.split('\n').count() > req.max_lines;
                if hit_single || hit_limit {
                    if hit_single {
                        if let Some(nl) = accumulated.find('\n') {
                            accumulated.truncate(nl);
                        }
                    }
                    stopped = true;
                    if !emitted_partial && !accumulated.is_empty() {
                        emitted_partial = true;
                        on_partial(&accumulated);
                    }
                    return true;
                }
                if !emitted_partial && accumulated.contains('\n') {
                    emitted_partial = true;
                    on_partial(&accumulated);
                }
                false
            };

        let mut stopped_by_limit = false;
        'outer: loop {
            let Some(chunk_res) = stream.next().await else {
                break;
            };
            let chunk = chunk_res.map_err(|e| FimError::Network(e.to_string()))?;
            for &byte in chunk.as_ref() {
                if byte == b'\n' {
                    let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
                    line_buf.clear();
                    match parse_stream_line(&line, is_ollama_native) {
                        StreamEvent::Done => break 'outer,
                        StreamEvent::Chunk {
                            delta,
                            variant_deltas,
                            usage: chunk_usage,
                            done,
                        } => {
                            for (index, text) in variant_deltas {
                                if index > 0 && index < variant_bufs.len() {
                                    variant_bufs[index].push_str(&text);
                                }
                            }
                            let now_stopped = push(delta, chunk_usage, on_partial);
                            if now_stopped {
                                stopped_by_limit = true;
                            }
                            if done || now_stopped {
                                break 'outer;
                            }
                        }
                        StreamEvent::Ignore => {}
                    }
                } else {
                    if line_buf.len() >= MAX_STREAM_LINE_BYTES {
                        return Err(FimError::Network(
                            "stream line exceeded safety limit".to_owned(),
                        ));
                    }
                    line_buf.push(byte);
                }
            }
        }

        if !line_buf.is_empty() && !stopped_by_limit {
            let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
            if let StreamEvent::Chunk {
                delta,
                variant_deltas,
                usage: chunk_usage,
                ..
            } = parse_stream_line(&line, is_ollama_native)
            {
                for (index, text) in variant_deltas {
                    if index > 0 && index < variant_bufs.len() {
                        variant_bufs[index].push_str(&text);
                    }
                }
                let _ = push(delta, chunk_usage, on_partial);
            }
        }

        let candidates = variant_bufs
            .into_iter()
            .skip(1)
            .filter(|text| !text.trim().is_empty())
            .collect();
        Ok(FimResponse {
            text: accumulated,
            candidates,
            usage,
            ttft_ms,
            total_ms: started.elapsed().as_millis() as u64,
        })
    }
}

enum StreamEvent {
    Chunk {
        delta: Option<String>,
        variant_deltas: Vec<(usize, String)>,
        usage: Option<TokenUsage>,
        done: bool,
    },
    Done,
    Ignore,
}

fn parse_stream_line(line: &str, is_ollama: bool) -> StreamEvent {
    if line.is_empty() {
        return StreamEvent::Ignore;
    }
    if is_ollama {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            return StreamEvent::Ignore;
        };
        let delta = val
            .get("response")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let done = val.get("done").and_then(Value::as_bool).unwrap_or(false);
        let usage = parse_ollama_usage(&val);
        return StreamEvent::Chunk {
            delta,
            variant_deltas: Vec::new(),
            usage,
            done,
        };
    }

    let Some(payload) = line.strip_prefix("data:") else {
        return StreamEvent::Ignore;
    };
    let payload = payload.trim();
    if payload.is_empty() {
        return StreamEvent::Ignore;
    }
    if payload == "[DONE]" {
        return StreamEvent::Done;
    }
    let Ok(val) = serde_json::from_str::<Value>(payload) else {
        return StreamEvent::Ignore;
    };
    let (delta, usage) = extract_text_and_usage(&val);
    let mut variant_deltas = Vec::new();
    if let Some(choices) = val.get("choices").and_then(Value::as_array) {
        for (pos, choice) in choices.iter().enumerate() {
            let index = choice
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or(pos as u64) as usize;
            let text = choice
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| choice.pointer("/delta/content").and_then(Value::as_str))
                .or_else(|| choice.pointer("/message/content").and_then(Value::as_str));
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                variant_deltas.push((index, text.to_owned()));
            }
        }
    }
    StreamEvent::Chunk {
        delta,
        variant_deltas,
        usage,
        done: false,
    }
}

fn extract_variant_texts(val: &Value, count: usize) -> Vec<String> {
    let mut out = vec![String::new(); count.clamp(1, 4)];
    if let Some(choices) = val.get("choices").and_then(Value::as_array) {
        for (pos, choice) in choices.iter().enumerate() {
            let index = choice
                .get("index")
                .and_then(Value::as_u64)
                .unwrap_or(pos as u64) as usize;
            if index >= out.len() {
                continue;
            }
            let text = choice
                .get("text")
                .and_then(Value::as_str)
                .or_else(|| choice.pointer("/delta/content").and_then(Value::as_str))
                .or_else(|| choice.pointer("/message/content").and_then(Value::as_str))
                .unwrap_or("");
            if !text.is_empty() {
                out[index].push_str(text);
            }
        }
    }
    out
}

fn extract_text_and_usage(val: &Value) -> (Option<String>, Option<TokenUsage>) {
    let delta = val
        .pointer("/choices/0/text")
        .and_then(Value::as_str)
        .or_else(|| {
            val.pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            val.pointer("/choices/0/message/content")
                .and_then(Value::as_str)
        })
        .or_else(|| val.get("response").and_then(Value::as_str))
        .map(str::to_owned)
        .or_else(|| {
            extract_variant_texts(val, 1)
                .into_iter()
                .next()
                .filter(|text| !text.is_empty())
        });
    let usage = parse_openai_usage(val.get("usage")).or_else(|| parse_ollama_usage(val));
    (delta, usage)
}

fn parse_openai_usage(usage: Option<&Value>) -> Option<TokenUsage> {
    let u = usage?;
    let prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
    let completion_tokens = u
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if prompt_tokens == 0 && completion_tokens == 0 {
        return None;
    }
    let cache_hit_tokens = u
        .get("prompt_cache_hit_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            u.pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);
    let cache_miss_tokens = u
        .get("prompt_cache_miss_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| prompt_tokens.saturating_sub(cache_hit_tokens));
    Some(TokenUsage {
            cache_write_tokens: 0,
        prompt_tokens,
        completion_tokens,
        cache_hit_tokens,
        cache_miss_tokens,
    })
}

fn parse_ollama_usage(val: &Value) -> Option<TokenUsage> {
    let prompt_tokens = val
        .get("prompt_eval_count")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion_tokens = val.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
    if prompt_tokens == 0 && completion_tokens == 0 {
        return None;
    }
    Some(TokenUsage {
            cache_write_tokens: 0,
        prompt_tokens,
        completion_tokens,
        cache_hit_tokens: 0,
        cache_miss_tokens: prompt_tokens,
    })
}

fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(m) = v.pointer("/error/message").and_then(Value::as_str) {
            return m.to_owned();
        }
        if let Some(m) = v.get("error").and_then(Value::as_str) {
            return m.to_owned();
        }
        if let Some(m) = v.get("message").and_then(Value::as_str) {
            return m.to_owned();
        }
    }
    body.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_endpoints_per_provider() {
        assert_eq!(
            resolve_fim_endpoint(Provider::DeepSeek, "https://api.deepseek.com/beta"),
            "https://api.deepseek.com/beta/completions"
        );
        assert_eq!(
            resolve_fim_endpoint(Provider::Codestral, "https://api.mistral.ai/v1"),
            "https://api.mistral.ai/v1/fim/completions"
        );
        assert_eq!(
            resolve_fim_endpoint(Provider::Ollama, "http://localhost:11434"),
            "http://localhost:11434/api/generate"
        );
        assert_eq!(
            resolve_fim_endpoint(Provider::Custom, "http://localhost:8000/v1"),
            "http://localhost:8000/v1/completions"
        );
        assert_eq!(
            resolve_fim_endpoint(Provider::Custom, "http://localhost:8000/v1/completions"),
            "http://localhost:8000/v1/completions"
        );
        assert_eq!(
            resolve_fim_endpoint(Provider::Custom, "http://host:3430/v1/chat/completions"),
            "http://host:3430/v1/chat/completions"
        );
        assert_eq!(
            chat_endpoint_from_base("http://host:3430/v1"),
            "http://host:3430/v1/chat/completions"
        );
        assert_eq!(
            chat_endpoint_from_base("http://host:3430/v1/completions"),
            "http://host:3430/v1/chat/completions"
        );
        assert_eq!(
            chat_endpoint_from_base("http://host:3430/v1/chat/completions"),
            "http://host:3430/v1/chat/completions"
        );
    }

    #[test]
    fn parses_sse_and_ollama_lines() {
        match parse_stream_line(r#"data: {"choices":[{"text":"hello"}]}"#, false) {
            StreamEvent::Chunk { delta, .. } => assert_eq!(delta.as_deref(), Some("hello")),
            _ => panic!("expected chunk"),
        }
        match parse_stream_line(
            r#"data: {"choices":[{"delta":{"content":"world","reasoning_content":"skip"}}]}"#,
            false,
        ) {
            StreamEvent::Chunk { delta, .. } => assert_eq!(delta.as_deref(), Some("world")),
            _ => panic!("expected chat chunk"),
        }
        let (content, _) = extract_text_and_usage(&json!({
            "choices": [{ "message": { "role": "assistant", "content": "answer" } }]
        }));
        assert_eq!(content.as_deref(), Some("answer"));
        assert!(matches!(
            parse_stream_line("data: [DONE]", false),
            StreamEvent::Done
        ));
        match parse_stream_line(r#"{"response":"hi","done":false}"#, true) {
            StreamEvent::Chunk { delta, done, .. } => {
                assert_eq!(delta.as_deref(), Some("hi"));
                assert!(!done);
            }
            _ => panic!("expected ollama chunk"),
        }
        match parse_stream_line(
            r#"{"response":"","done":true,"prompt_eval_count":10,"eval_count":2}"#,
            true,
        ) {
            StreamEvent::Chunk { done, usage, .. } => {
                assert!(done);
                assert_eq!(usage.unwrap().prompt_tokens, 10);
            }
            _ => panic!("expected ollama done"),
        }
    }

    #[test]
    fn parses_openai_usage_cache_fields() {
        let v: Value = serde_json::from_str(
            r#"{"usage":{"prompt_tokens":100,"completion_tokens":8,"prompt_cache_hit_tokens":64,"prompt_cache_miss_tokens":36}}"#,
        )
        .unwrap();
        let usage = parse_openai_usage(v.get("usage")).unwrap();
        assert_eq!(usage.cache_hit_tokens, 64);
        assert_eq!(usage.cache_miss_tokens, 36);
    }
}
