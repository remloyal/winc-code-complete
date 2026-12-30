//! Streaming chat completion client (OpenAI-compatible `/chat/completions` and
//! Ollama native `/api/chat`), resolving the `chat` role from config or settings.

use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::chat::session::ChatMessage;
use crate::config::{
    load_role, Provider, ALLOWED_SECRET_KEYS, CODESTRAL_DEFAULT_BASE, OLLAMA_DEFAULT_BASE,
};

pub const DEEPSEEK_CHAT_BASE: &str = "https://api.deepseek.com";
pub const DEEPSEEK_DEFAULT_CHAT_MODEL: &str = "deepseek-flash";
pub const CODESTRAL_DEFAULT_CHAT_MODEL: &str = "codestral-latest";
pub const OLLAMA_DEFAULT_CHAT_MODEL: &str = "qwen2.5-coder:7b";

const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ChatModelConfig {
    pub provider: Provider,
    pub base_url: String,
    pub model: String,
    pub api_key_secret: Option<String>,
    pub fallback_models: Vec<String>,
}

impl ChatModelConfig {
    pub fn resolve(cfg: &crate::config::PluginConfig) -> Self {
        let mut provider = cfg.provider;
        let mut base_url = String::new();
        let mut model = String::new();
        let mut api_key_secret = provider.api_key_secret_key().map(str::to_owned);

        if !cfg.config_file.trim().is_empty() {
            if let Ok(Some(role)) = load_role(&cfg.config_file, "chat") {
                if let Some(p) = &role.provider {
                    provider = Provider::parse(p);
                }
                if let Some(b) = &role.base_url {
                    base_url = b.trim().trim_end_matches('/').to_owned();
                }
                if let Some(m) = &role.model {
                    model = m.clone();
                }
                if let Some(k) = role
                    .api_key
                    .filter(|k| ALLOWED_SECRET_KEYS.contains(&k.as_str()))
                {
                    api_key_secret = Some(k);
                } else {
                    api_key_secret = provider.api_key_secret_key().map(str::to_owned);
                }
            }
        }

        if model.is_empty() && !cfg.chat_model.is_empty() {
            model = cfg.chat_model.clone();
        }
        if model.is_empty() {
            model = default_chat_model(provider, cfg.model_override.as_str()).to_owned();
        }
        if base_url.is_empty() {
            base_url = default_chat_base(provider, cfg.base_url.as_str());
        }

        let mut fallback_models: Vec<String> = Vec::new();
        if provider == Provider::DeepSeek {
            for alt in ["deepseek-flash", "deepseek-chat"] {
                if alt != model && !fallback_models.iter().any(|m| m == alt) {
                    fallback_models.push(alt.to_owned());
                }
            }
        }

        Self {
            provider,
            base_url,
            model,
            api_key_secret,
            fallback_models,
        }
    }
}

fn default_chat_model(provider: Provider, settings_model: &str) -> &str {
    match provider {
        Provider::DeepSeek => DEEPSEEK_DEFAULT_CHAT_MODEL,
        Provider::Codestral => CODESTRAL_DEFAULT_CHAT_MODEL,
        Provider::Ollama => {
            if !settings_model.is_empty() {
                settings_model
            } else {
                OLLAMA_DEFAULT_CHAT_MODEL
            }
        }
        Provider::Custom => {
            if !settings_model.is_empty() {
                settings_model
            } else {
                ""
            }
        }
    }
}

fn default_chat_base(provider: Provider, settings_base: &str) -> String {
    match provider {
        Provider::DeepSeek => DEEPSEEK_CHAT_BASE.to_owned(),
        Provider::Codestral => CODESTRAL_DEFAULT_BASE.to_owned(),
        Provider::Ollama => {
            if settings_base.is_empty() {
                OLLAMA_DEFAULT_BASE.to_owned()
            } else {
                settings_base.to_owned()
            }
        }
        Provider::Custom => settings_base.to_owned(),
    }
}

pub fn resolve_chat_endpoint(provider: Provider, base_url: &str) -> String {
    let t = base_url.trim().trim_end_matches('/');
    match provider {
        Provider::DeepSeek | Provider::Codestral => {
            if t.ends_with("/chat/completions") {
                t.to_owned()
            } else {
                format!("{t}/chat/completions")
            }
        }
        Provider::Ollama => {
            if t.ends_with("/api/chat") || t.ends_with("/chat/completions") {
                t.to_owned()
            } else {
                format!("{t}/api/chat")
            }
        }
        Provider::Custom => {
            if t.ends_with("/chat/completions") || t.ends_with("/api/chat") {
                t.to_owned()
            } else {
                format!("{t}/chat/completions")
            }
        }
    }
}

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

    pub async fn chat_stream<F>(
        &self,
        cfg: &ChatModelConfig,
        api_key: &str,
        messages: &[ChatMessage],
        mut on_delta: F,
    ) -> Result<String, FimError>
    where
        F: FnMut(&str),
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
            let mut emitted = false;
            let attempt = self
                .attempt(cfg, model, api_key, messages, &mut |delta| {
                    emitted = true;
                    on_delta(delta);
                })
                .await;
            match attempt {
                Ok((text, usage)) => {
                    if let Some(u) = usage {
                        crate::log_debug!(
                            "chat usage: prompt={} out={} model={}",
                            u.prompt_tokens,
                            u.completion_tokens,
                            model
                        );
                    }
                    return Ok(text);
                }
                Err(error) => {
                    let can_retry = !emitted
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

    async fn attempt<F>(
        &self,
        cfg: &ChatModelConfig,
        model: &str,
        api_key: &str,
        messages: &[ChatMessage],
        on_delta: &mut F,
    ) -> Result<(String, Option<TokenUsage>), FimError>
    where
        F: FnMut(&str),
    {
        let endpoint = resolve_chat_endpoint(cfg.provider, &cfg.base_url);
        if cfg.provider == Provider::Custom && !cfg.base_url.contains("://") {
            return Err(FimError::Network("invalid chat base URL".to_owned()));
        }
        let is_ollama_native = endpoint.ends_with("/api/chat");
        let mut builder = self.http.post(&endpoint);
        if is_ollama_native {
            builder = builder.json(&json!({
                "model": model,
                "messages": messages,
                "stream": true,
                "options": { "temperature": 0.2, "num_predict": 4096 }
            }));
        } else {
            builder = builder.header("Accept", "text/event-stream").json(&json!({
                "model": model,
                "messages": messages,
                "stream": true
            }));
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
            let (content, usage) = extract_chat_json(&value, is_ollama_native);
            return Ok((content.unwrap_or_default(), usage));
        }

        // Stream lines (SSE or Ollama NDJSON).
        let started = Instant::now();
        let mut stream = response.bytes_stream();
        let mut line_buf = Vec::<u8>::new();
        let mut acc = String::new();
        let mut usage: Option<TokenUsage> = None;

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
                match parse_chat_stream_line(&line, is_ollama_native) {
                    ChatStreamEvent::Done => return Ok((acc, usage)),
                    ChatStreamEvent::Chunk {
                        delta,
                        usage: chunk_usage,
                        done,
                    } => {
                        if let Some(u) = chunk_usage {
                            usage = Some(u);
                        }
                        if let Some(d) = delta {
                            if !d.is_empty() {
                                acc.push_str(&d);
                                on_delta(&d);
                            }
                        }
                        if done {
                            return Ok((acc, usage));
                        }
                    }
                    ChatStreamEvent::Ignore => {}
                }
            }
        }
        let _ = started;
        if !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
            if let ChatStreamEvent::Chunk {
                delta, usage: u, ..
            } = parse_chat_stream_line(&line, is_ollama_native)
            {
                if let Some(u) = u {
                    usage = Some(u);
                }
                if let Some(d) = delta {
                    acc.push_str(&d);
                    on_delta(&d);
                }
            }
        }
        Ok((acc, usage))
    }
}

enum ChatStreamEvent {
    Chunk {
        delta: Option<String>,
        usage: Option<TokenUsage>,
        done: bool,
    },
    Done,
    Ignore,
}

fn parse_chat_stream_line(line: &str, is_ollama: bool) -> ChatStreamEvent {
    if line.is_empty() {
        return ChatStreamEvent::Ignore;
    }
    if is_ollama {
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            return ChatStreamEvent::Ignore;
        };
        let (content, usage) = extract_chat_json(&val, true);
        let done = val.get("done").and_then(Value::as_bool).unwrap_or(false);
        return ChatStreamEvent::Chunk {
            delta: content,
            usage,
            done,
        };
    }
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
    let usage = parse_usage(val.get("usage"));
    ChatStreamEvent::Chunk {
        delta,
        usage,
        done: false,
    }
}

fn extract_chat_json(val: &Value, is_ollama: bool) -> (Option<String>, Option<TokenUsage>) {
    let content = val
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            if is_ollama {
                val.pointer("/message/content")
                    .and_then(Value::as_str)
                    .or_else(|| val.get("response").and_then(Value::as_str))
                    .map(str::to_owned)
            } else {
                None
            }
        });
    let usage = parse_usage(val.get("usage")).or_else(|| {
        let prompt = val
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let out = val.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
        (prompt > 0 || out > 0).then_some(TokenUsage {
            prompt_tokens: prompt,
            completion_tokens: out,
            cache_hit_tokens: 0,
            cache_miss_tokens: prompt,
        })
    });
    (content, usage)
}

fn parse_usage(usage: Option<&Value>) -> Option<TokenUsage> {
    let u = usage?;
    let prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
    let completion_tokens = u
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if prompt_tokens == 0 && completion_tokens == 0 {
        return None;
    }
    Some(TokenUsage {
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
    use crate::config::PluginConfig;
    use serde_json::json;

    #[test]
    fn resolves_chat_endpoints() {
        assert_eq!(
            resolve_chat_endpoint(Provider::DeepSeek, DEEPSEEK_CHAT_BASE),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint(Provider::Codestral, CODESTRAL_DEFAULT_BASE),
            "https://api.mistral.ai/v1/chat/completions"
        );
        assert_eq!(
            resolve_chat_endpoint(Provider::Ollama, "http://localhost:11434"),
            "http://localhost:11434/api/chat"
        );
        assert_eq!(
            resolve_chat_endpoint(Provider::Custom, "http://localhost:8000/v1/"),
            "http://localhost:8000/v1/chat/completions"
        );
    }

    #[test]
    fn resolves_chat_model_config_from_settings_and_roles() {
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "deepseek",
            "chatModel": "custom-chat"
        }));
        let chat = ChatModelConfig::resolve(&cfg);
        assert_eq!(chat.provider, Provider::DeepSeek);
        assert_eq!(chat.model, "custom-chat");
        assert_eq!(chat.api_key_secret.as_deref(), Some("deepseekApiKey"));
        assert!(!chat.fallback_models.contains(&"custom-chat".to_owned()));

        let path = std::env::temp_dir().join(format!(
            "winc_complete_chat_role_{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"models":[{"roles":["chat"],"provider":"ollama","model":"qwen3:8b","apiKey":"deepseekApiKey"}]}"#,
        )
        .unwrap();
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "deepseek",
            "configFile": path.to_string_lossy()
        }));
        let chat = ChatModelConfig::resolve(&cfg);
        assert_eq!(chat.provider, Provider::Ollama);
        assert_eq!(chat.model, "qwen3:8b");
        assert_eq!(chat.api_key_secret.as_deref(), Some("deepseekApiKey"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parses_sse_and_ollama_chat_chunks() {
        match parse_chat_stream_line(
            r#"data: {"choices":[{"delta":{"content":"hello"}}]}"#,
            false,
        ) {
            ChatStreamEvent::Chunk { delta, .. } => assert_eq!(delta.as_deref(), Some("hello")),
            _ => panic!("expected chunk"),
        }
        assert!(matches!(
            parse_chat_stream_line("data: [DONE]", false),
            ChatStreamEvent::Done
        ));
        match parse_chat_stream_line(
            r#"{"message":{"content":"hi"},"done":true,"prompt_eval_count":3,"eval_count":1}"#,
            true,
        ) {
            ChatStreamEvent::Chunk { delta, done, .. } => {
                assert_eq!(delta.as_deref(), Some("hi"));
                assert!(done);
            }
            _ => panic!("expected ollama chunk"),
        }
    }
}
