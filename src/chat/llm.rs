//! Streaming chat completion client (OpenAI-compatible `/chat/completions` and
//! Ollama native `/api/chat`), resolving the `chat` role from config or settings.

use std::collections::BTreeMap;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::chat::panel_settings::ReasoningLevel;
use crate::chat::session::{ChatMessage, ToolCall};
use crate::config::{
    load_role, PluginConfig, Provider, ALLOWED_SECRET_KEYS, ANTHROPIC_DEFAULT_BASE,
    ANTHROPIC_DEFAULT_MODEL, CODESTRAL_DEFAULT_BASE, OLLAMA_DEFAULT_BASE,
};

/// Result of one chat completion turn: assistant prose and/or requested tool calls.
#[derive(Debug, Clone, Default)]
pub struct ChatTurnResult {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
}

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
    /// Active model max output tokens (0 = provider default).
    pub max_output_tokens: u64,
    /// Active model advertised parameters (empty = unknown).
    pub supported_parameters: Vec<String>,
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
            max_output_tokens: cfg.max_output_tokens,
            supported_parameters: cfg.supported_parameters.clone(),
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
        Provider::Anthropic => ANTHROPIC_DEFAULT_MODEL,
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
        Provider::Anthropic => {
            if settings_base.is_empty() {
                ANTHROPIC_DEFAULT_BASE.to_owned()
            } else {
                settings_base.to_owned()
            }
        }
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
        Provider::Anthropic => crate::chat::anthropic::resolve_messages_endpoint(t),
    }
}

/// Resolves the model-listing endpoint from the chat endpoint/base URL.
fn resolve_models_endpoint(provider: Provider, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    match provider {
        Provider::Ollama => {
            let root = base
                .strip_suffix("/api/chat")
                .or_else(|| base.strip_suffix("/chat/completions"))
                .unwrap_or(base);
            if root.ends_with("/api/tags") {
                root.to_owned()
            } else {
                format!("{root}/api/tags")
            }
        }
        Provider::Anthropic => {
            if base.ends_with("/models") {
                base.to_owned()
            } else {
                let messages = resolve_chat_endpoint(Provider::Anthropic, base);
                let root = messages
                    .strip_suffix("/messages")
                    .unwrap_or(messages.as_str());
                format!("{root}/models")
            }
        }
        _ => {
            let chat = resolve_chat_endpoint(provider, base);
            let root = chat
                .strip_suffix("/chat/completions")
                .unwrap_or(chat.as_str());
            if root.ends_with("/models") {
                root.to_owned()
            } else {
                format!("{root}/models")
            }
        }
    }
}

/// One model returned by a provider's `/models` API, including the metadata that can be
/// backfilled into the service model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub input_text: bool,
    pub input_image: bool,
    pub reasoning: bool,
    pub reasoning_levels: Vec<ReasoningLevel>,
    pub supported_parameters: Vec<String>,
}

impl Default for ModelInfo {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: String::new(),
            context_window: 0,
            max_output_tokens: 0,
            input_text: true,
            input_image: false,
            reasoning: false,
            reasoning_levels: Vec::new(),
            supported_parameters: Vec::new(),
        }
    }
}

impl ModelInfo {
    pub fn from_id(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            display_name: id.clone(),
            id,
            ..Self::default()
        }
    }
}

fn first_text(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    })
}

fn positive_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| {
                let number = number.as_f64()?;
                (number.is_finite() && number > 0.0).then_some(number as u64)
            })
            .filter(|number| *number > 0),
        Value::String(text) => text.trim().parse::<u64>().ok().filter(|n| *n > 0),
        _ => None,
    }
}

fn first_token_limit(value: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|key| positive_u64(value.get(*key)))
        .unwrap_or(0)
}

fn modality_strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(Value::as_str)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

fn model_modality_strings(item: &Value) -> Option<Vec<String>> {
    for pointer in ["/modalities/input", "/architecture/input_modalities"] {
        if let Some(values) = item.pointer(pointer).and_then(Value::as_array) {
            let list = modality_strings(values);
            if !list.is_empty() {
                return Some(list);
            }
        }
    }
    for key in ["input_modalities", "modalities"] {
        if let Some(values) = item.get(key).and_then(Value::as_array) {
            let list = modality_strings(values);
            if !list.is_empty() {
                return Some(list);
            }
        }
    }
    let modality = item
        .pointer("/architecture/modality")
        .and_then(Value::as_str)
        .or_else(|| item.get("modality").and_then(Value::as_str))?;
    let input = modality.split("->").next().unwrap_or(modality);
    let list: Vec<String> = input
        .split(['+', ',', '/', ' '])
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

fn model_modalities(item: &Value) -> (bool, bool) {
    if let Some(list) = model_modality_strings(item) {
        let has_text = list
            .iter()
            .any(|value| matches!(value.as_str(), "text" | "text/plain" | "input_text"));
        let has_image = list
            .iter()
            .any(|value| matches!(value.as_str(), "image" | "vision" | "image_url"));
        return (has_text, has_image);
    }
    let vision = item.get("vision").and_then(Value::as_bool).unwrap_or(false);
    (true, vision)
}

fn tag_strings(values: &[Value], nested: Option<&str>) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for value in values {
        let text = value.as_str().or_else(|| {
            nested
                .and_then(|key| value.get(key))
                .and_then(Value::as_str)
        });
        let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
            continue;
        };
        let tag = text.to_ascii_lowercase();
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

fn parse_model_list(value: &Value, provider: Provider) -> Result<Vec<ModelInfo>, String> {
    let items = if provider == Provider::Ollama {
        value.get("models").and_then(Value::as_array)
    } else {
        value.get("data").and_then(Value::as_array)
    };
    let items = items.ok_or_else(|| "response did not contain a model list".to_owned())?;
    let mut models: Vec<ModelInfo> = Vec::new();
    for item in items {
        let name = if provider == Provider::Ollama {
            item.get("name").and_then(Value::as_str)
        } else {
            item.get("id").and_then(Value::as_str)
        };
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            continue;
        };
        if models.iter().any(|existing| existing.id == name) {
            continue;
        }
        let display_name =
            first_text(item, &["display_name", "name"]).unwrap_or_else(|| name.to_owned());
        let context_window = first_token_limit(
            item,
            &[
                "context_window",
                "context_length",
                "max_input_tokens",
                "context_size",
            ],
        );
        let context_window = if context_window > 0 {
            context_window
        } else {
            item.get("top_provider")
                .map(|top| first_token_limit(top, &["context_length", "max_input_tokens"]))
                .unwrap_or(0)
        };
        let max_output_tokens = first_token_limit(
            item,
            &["max_output_tokens", "max_completion_tokens", "max_tokens"],
        );
        let max_output_tokens = if max_output_tokens > 0 {
            max_output_tokens
        } else {
            item.get("top_provider")
                .map(|top| first_token_limit(top, &["max_completion_tokens", "max_output_tokens"]))
                .unwrap_or(0)
        };
        let (input_text, input_image) = model_modalities(item);
        let mut level_tags: Vec<String> = item
            .get("reasoning_levels")
            .and_then(Value::as_array)
            .map(|values| tag_strings(values, Some("effort")))
            .unwrap_or_default();
        if let Some(values) = item
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
        {
            for level in tag_strings(values, Some("effort")) {
                if !level_tags.contains(&level) {
                    level_tags.push(level);
                }
            }
        }
        let reasoning_levels: Vec<ReasoningLevel> = level_tags
            .into_iter()
            .map(ReasoningLevel::from_tier)
            .collect();
        let reasoning = item
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || !reasoning_levels.is_empty();
        let supported_parameters = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|values| tag_strings(values, None))
            .unwrap_or_default();
        let mut info = ModelInfo::from_id(name);
        info.display_name = display_name;
        info.context_window = context_window;
        info.max_output_tokens = max_output_tokens;
        info.input_text = input_text;
        info.input_image = input_image;
        info.reasoning = reasoning;
        info.reasoning_levels = reasoning_levels;
        info.supported_parameters = supported_parameters;
        models.push(info);
    }
    Ok(models)
}

/// Lists models offered by the configured chat provider.
pub async fn list_models(cfg: &PluginConfig, key: Option<&str>) -> Result<Vec<ModelInfo>, String> {
    let chat = ChatModelConfig::resolve(cfg);
    let provider = chat.provider;
    let base = chat.base_url.trim();
    if base.is_empty() {
        return Err("base URL is empty".to_owned());
    }
    if provider == Provider::Custom && !base.contains("://") {
        return Err("invalid base URL (include http:// or https://)".to_owned());
    }
    let endpoint = resolve_models_endpoint(provider, base);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(10))
        .user_agent(concat!("winc-complete/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("could not create HTTP client: {e}"))?;
    let mut builder = http.get(&endpoint);
    match provider {
        Provider::Anthropic => {
            if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
                builder = builder.header("x-api-key", key);
            }
            builder = builder.header("anthropic-version", "2023-06-01");
        }
        Provider::Ollama => {}
        _ => {
            if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
                builder = builder.bearer_auth(key);
            }
        }
    }
    let response = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            "request timed out after 10s".to_owned()
        } else if e.is_connect() {
            format!("connection failed: {e}")
        } else {
            e.to_string()
        }
    })?;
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
            404 => format!("HTTP 404: {msg} (check base URL)"),
            429 => format!("HTTP 429: {msg} (rate limit or quota)"),
            _ => format!("HTTP {code}: {msg}"),
        });
    }
    let text = response.text().await.map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        let snippet: String = text.chars().take(120).collect();
        format!("invalid JSON response: {snippet}")
    })?;
    let models = parse_model_list(&value, provider)?;
    if models.is_empty() {
        return Err("provider returned no models".to_owned());
    }
    Ok(models)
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
            json!({
                "model": cfg.model,
                "messages": [{ "role": "user", "content": "ping" }],
                "stream": false,
                "options": { "num_predict": 1 }
            })
        } else {
            json!({
                "model": cfg.model,
                "messages": [{ "role": "user", "content": "ping" }],
                "stream": false,
                "max_tokens": 1
            })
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
            .chat_stream(&title_cfg, api_key, messages, None, None, |delta| {
                if streamed.len() < 4096 {
                    streamed.push_str(delta);
                }
            })
            .await?;
        Ok(if !result.content.trim().is_empty() {
            result.content
        } else {
            streamed
        })
    }

    pub async fn chat_stream<F>(
        &self,
        cfg: &ChatModelConfig,
        api_key: &str,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        reasoning_effort: Option<&str>,
        mut on_delta: F,
    ) -> Result<ChatTurnResult, FimError>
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
                .attempt(
                    cfg,
                    model,
                    api_key,
                    messages,
                    tools,
                    reasoning_effort,
                    &mut |delta| {
                        emitted = true;
                        on_delta(delta);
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

    #[allow(clippy::too_many_arguments)]
    async fn attempt<F>(
        &self,
        cfg: &ChatModelConfig,
        model: &str,
        api_key: &str,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        reasoning_effort: Option<&str>,
        on_delta: &mut F,
    ) -> Result<(ChatTurnResult, Option<TokenUsage>), FimError>
    where
        F: FnMut(&str),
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
            let mut turn = crate::chat::anthropic::stream_messages(
                &self.http,
                &cfg.base_url,
                model,
                api_key,
                messages,
                tools,
                max_tokens,
                reasoning_effort,
                on_delta,
            )
            .await?;
            let usage = turn.usage.clone();
            turn.usage = usage.clone();
            return Ok((turn, usage));
        }
        let is_ollama_native = endpoint.ends_with("/api/chat");
        let wire_messages: Vec<Value> = messages.iter().map(ChatMessage::to_wire).collect();
        let mut builder = self.http.post(&endpoint);
        if is_ollama_native {
            let num_predict = if cfg.max_output_tokens > 0 {
                cfg.max_output_tokens.min(u32::MAX as u64) as u32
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
            builder = builder.json(&body);
        } else {
            let mut body = json!({
                "model": model,
                "messages": wire_messages,
                "stream": true
            });
            if let Some(tools) = tools {
                body["tools"] = tools.clone();
            }
            if cfg.max_output_tokens > 0 {
                body["max_tokens"] = json!(cfg.max_output_tokens);
            }
            if let Some(effort) = reasoning_effort.map(str::trim).filter(|e| !e.is_empty()) {
                body["reasoning_effort"] = json!(effort);
            }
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
            let (content, complete_tools, usage) = extract_chat_json(&value, is_ollama_native);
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
                if state.push(parse_chat_stream_line(&line, is_ollama_native), on_delta) {
                    let usage = state.usage.clone();
                    return Ok((state.finish(usage.clone()), usage));
                }
            }
        }
        if !line_buf.is_empty() {
            let line = String::from_utf8_lossy(&line_buf).trim().to_owned();
            let _ = state.push(parse_chat_stream_line(&line, is_ollama_native), on_delta);
        }
        let usage = state.usage.clone();
        Ok((state.finish(usage.clone()), usage))
    }
}

#[derive(Default)]
struct ToolCallAccum {
    id: Option<String>,
    name: String,
    arguments: String,
}

struct ToolCallDelta {
    index: usize,
    id: Option<String>,
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Debug, Clone)]
struct CompleteToolCall {
    name: String,
    arguments: String,
}

#[derive(Default)]
struct StreamState {
    acc: String,
    usage: Option<TokenUsage>,
    tool_acc: BTreeMap<usize, ToolCallAccum>,
    complete_tools: Vec<CompleteToolCall>,
}

impl StreamState {
    /// Returns `true` when the stream is logically done.
    fn push<F: FnMut(&str)>(&mut self, event: ChatStreamEvent, on_delta: &mut F) -> bool {
        match event {
            ChatStreamEvent::Done => true,
            ChatStreamEvent::Ignore => false,
            ChatStreamEvent::Chunk {
                delta,
                usage,
                done,
                tool_deltas,
                complete_tools,
            } => {
                if let Some(u) = usage {
                    self.usage = Some(u);
                }
                if let Some(d) = delta {
                    if !d.is_empty() {
                        self.acc.push_str(&d);
                        on_delta(&d);
                    }
                }
                for td in tool_deltas {
                    let entry = self.tool_acc.entry(td.index).or_default();
                    if let Some(id) = td.id {
                        entry.id = Some(id);
                    }
                    if let Some(name) = td.name {
                        entry.name.push_str(&name);
                    }
                    if let Some(arguments) = td.arguments {
                        entry.arguments.push_str(&arguments);
                    }
                }
                self.complete_tools.extend(complete_tools);
                done
            }
        }
    }

    fn finish(self, usage: Option<TokenUsage>) -> ChatTurnResult {
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        for (idx, acc) in self.tool_acc {
            if acc.name.is_empty() {
                continue;
            }
            tool_calls.push(ToolCall {
                id: acc.id.unwrap_or_else(|| format!("call_{idx}")),
                name: acc.name,
                arguments: acc.arguments,
            });
        }
        if tool_calls.is_empty() {
            for (i, c) in self.complete_tools.into_iter().enumerate() {
                tool_calls.push(ToolCall {
                    id: format!("call_{}", i + 1),
                    name: c.name,
                    arguments: c.arguments,
                });
            }
        }
        ChatTurnResult {
            content: self.acc,
            tool_calls,
            usage,
        }
    }
}

enum ChatStreamEvent {
    Chunk {
        delta: Option<String>,
        usage: Option<TokenUsage>,
        done: bool,
        tool_deltas: Vec<ToolCallDelta>,
        complete_tools: Vec<CompleteToolCall>,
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
        let (content, complete_tools, usage) = extract_chat_json(&val, true);
        let done = val.get("done").and_then(Value::as_bool).unwrap_or(false);
        return ChatStreamEvent::Chunk {
            delta: content,
            usage,
            done,
            tool_deltas: Vec::new(),
            complete_tools,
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
        usage,
        done: false,
        tool_deltas,
        complete_tools: Vec::new(),
    }
}

fn extract_chat_json(
    val: &Value,
    is_ollama: bool,
) -> (Option<String>, Vec<CompleteToolCall>, Option<TokenUsage>) {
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
    let mut tools = Vec::new();
    let tool_calls = val
        .pointer("/choices/0/message/tool_calls")
        .and_then(Value::as_array)
        .or_else(|| {
            if is_ollama {
                val.pointer("/message/tool_calls").and_then(Value::as_array)
            } else {
                None
            }
        });
    if let Some(arr) = tool_calls {
        for item in arr {
            let name = item
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if name.is_empty() {
                continue;
            }
            let arguments = match item.pointer("/function/arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) if !other.is_null() => other.to_string(),
                _ => "{}".to_owned(),
            };
            tools.push(CompleteToolCall { name, arguments });
        }
    }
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
    (content, tools, usage)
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
        prompt_tokens,
        completion_tokens,
        cache_hit_tokens,
        cache_miss_tokens,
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

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = socket.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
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

    async fn spawn_models_server(
        status: &'static str,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_http_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            use tokio::io::AsyncWriteExt;
            socket.write_all(response.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            request
        });
        (format!("http://{addr}"), handle)
    }

    #[test]
    fn resolves_model_listing_endpoints() {
        assert_eq!(
            resolve_models_endpoint(Provider::DeepSeek, DEEPSEEK_CHAT_BASE),
            "https://api.deepseek.com/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Codestral, CODESTRAL_DEFAULT_BASE),
            "https://api.mistral.ai/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Custom, "http://localhost:8000/v1/"),
            "http://localhost:8000/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Custom, "http://localhost:8000/v1/models"),
            "http://localhost:8000/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Anthropic, "https://api.anthropic.com"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Anthropic, "https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Anthropic, "http://host/gateway/v1/"),
            "http://host/gateway/v1/models"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Ollama, "http://localhost:11434"),
            "http://localhost:11434/api/tags"
        );
        assert_eq!(
            resolve_models_endpoint(Provider::Ollama, "http://localhost:11434/api/chat"),
            "http://localhost:11434/api/tags"
        );
    }

    fn model_ids(models: &[ModelInfo]) -> Vec<String> {
        models.iter().map(|model| model.id.clone()).collect()
    }

    #[tokio::test]
    async fn lists_openai_compatible_models_with_bearer_key() {
        let (base, server) = spawn_models_server(
            "200 OK",
            r#"{"data":[{"id":"model-b"},{"id":"model-a"},{"id":"model-b"},{"id":""}]}"#,
        )
        .await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": format!("{base}/v1")
        }));
        let models = list_models(&cfg, Some("sk-secret")).await.unwrap();
        assert_eq!(
            model_ids(&models),
            vec!["model-b".to_owned(), "model-a".to_owned()]
        );
        let request = server.await.unwrap();
        assert!(
            request.starts_with("GET /v1/models "),
            "unexpected request: {request}"
        );
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains("authorization: bearer") && lower.contains("sk-secret"),
            "missing bearer key: {request}"
        );

        // No key means no Authorization header.
        let (base, server) = spawn_models_server("200 OK", r#"{"data":[{"id":"m"}]}"#).await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": base
        }));
        assert_eq!(
            model_ids(&list_models(&cfg, None).await.unwrap()),
            vec!["m".to_owned()]
        );
        let request = server.await.unwrap();
        assert!(
            !request.to_ascii_lowercase().contains("authorization:"),
            "unexpected auth header: {request}"
        );
    }

    #[tokio::test]
    async fn parses_model_metadata_from_models_response() {
        let body = r#"{"data":[
            {
                "id":"group/deepseek-flash",
                "display_name":"永不卡住",
                "name":"永不卡住",
                "context_length":1000000,
                "context_window":1000000,
                "max_input_tokens":1000000,
                "max_output_tokens":393216,
                "modalities":{"input":["text","image","pdf"],"output":["text"]},
                "reasoning":true,
                "reasoning_levels":["low","high","max"],
                "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"max"}],
                "supported_parameters":["tools","tool_choice","reasoning"],
                "tool_call":true
            },
            {
                "id":"group/translate",
                "display_name":"翻译",
                "context_window":1048576,
                "max_output_tokens":524288,
                "modalities":{"input":["image"]}
            },
            {
                "id":"plain"
            },
            {
                "id":"or/model",
                "name":"OR Model",
                "context_length":128000,
                "top_provider":{"max_completion_tokens":4096},
                "architecture":{"modality":"text+image->text"},
                "supported_reasoning_levels":[{"effort":"high"}],
                "vision":true
            }
        ]}"#;
        let (base, server) = spawn_models_server("200 OK", body).await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": format!("{base}/v1")
        }));
        let models = list_models(&cfg, None).await.unwrap();
        let _ = server.await;
        assert_eq!(
            models[0],
            ModelInfo {
                id: "group/deepseek-flash".into(),
                display_name: "永不卡住".into(),
                context_window: 1_000_000,
                max_output_tokens: 393_216,
                input_text: true,
                input_image: true,
                reasoning: true,
                reasoning_levels: vec![
                    ReasoningLevel::from_tier("low"),
                    ReasoningLevel::from_tier("high"),
                    ReasoningLevel::from_tier("max"),
                ],
                supported_parameters: vec![
                    "tools".into(),
                    "tool_choice".into(),
                    "reasoning".into(),
                ],
            }
        );
        assert_eq!(
            models[1],
            ModelInfo {
                id: "group/translate".into(),
                display_name: "翻译".into(),
                context_window: 1_048_576,
                max_output_tokens: 524_288,
                input_text: false,
                input_image: true,
                reasoning: false,
                reasoning_levels: vec![],
                supported_parameters: vec![],
            }
        );
        assert_eq!(
            models[2],
            ModelInfo {
                id: "plain".into(),
                display_name: "plain".into(),
                context_window: 0,
                max_output_tokens: 0,
                input_text: true,
                input_image: false,
                reasoning: false,
                reasoning_levels: vec![],
                supported_parameters: vec![],
            }
        );
        assert_eq!(
            models[3],
            ModelInfo {
                id: "or/model".into(),
                display_name: "OR Model".into(),
                context_window: 128_000,
                max_output_tokens: 4096,
                input_text: true,
                input_image: true,
                reasoning: true,
                reasoning_levels: vec![ReasoningLevel::from_tier("high")],
                supported_parameters: vec![],
            }
        );
    }

    #[tokio::test]
    async fn lists_anthropic_models_with_anthropic_headers() {
        let (base, server) = spawn_models_server(
            "200 OK",
            r#"{"data":[{"id":"claude-a","display_name":"Claude A"},{"id":"claude-b"}]}"#,
        )
        .await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "anthropic",
            "baseUrl": base
        }));
        let models = list_models(&cfg, Some("sk-ant")).await.unwrap();
        assert_eq!(
            model_ids(&models),
            vec!["claude-a".to_owned(), "claude-b".to_owned()]
        );
        assert_eq!(models[0].display_name, "Claude A");
        assert_eq!(models[1].display_name, "claude-b");
        let request = server.await.unwrap();
        assert!(
            request.starts_with("GET /v1/models "),
            "unexpected request: {request}"
        );
        let lower = request.to_ascii_lowercase();
        assert!(lower.contains("x-api-key: sk-ant"), "{request}");
        assert!(lower.contains("anthropic-version: 2023-06-01"), "{request}");
    }

    #[tokio::test]
    async fn lists_ollama_models_without_auth() {
        let (base, server) = spawn_models_server(
            "200 OK",
            r#"{"models":[{"name":"qwen2.5-coder:7b"},{"name":"llama3"},{"name":"qwen2.5-coder:7b"}]}"#,
        )
        .await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "ollama",
            "baseUrl": base
        }));
        let models = list_models(&cfg, Some("ignored")).await.unwrap();
        assert_eq!(
            model_ids(&models),
            vec!["qwen2.5-coder:7b".to_owned(), "llama3".to_owned()]
        );
        let request = server.await.unwrap();
        assert!(
            request.starts_with("GET /api/tags "),
            "unexpected request: {request}"
        );
        assert!(
            !request.to_ascii_lowercase().contains("authorization:"),
            "unexpected auth header: {request}"
        );
    }

    #[tokio::test]
    async fn list_models_reports_readable_errors_without_key() {
        let (base, server) = spawn_models_server(
            "401 Unauthorized",
            r#"{"error":{"message":"invalid api key"}}"#,
        )
        .await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": format!("{base}/v1")
        }));
        let err = list_models(&cfg, Some("sk-super-secret"))
            .await
            .unwrap_err();
        assert!(err.contains("HTTP 401"), "{err}");
        assert!(err.contains("invalid api key"), "{err}");
        assert!(!err.contains("sk-super-secret"), "{err}");
        let _ = server.await;

        let (base, server) = spawn_models_server("200 OK", r#"{"data":[]}"#).await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": base
        }));
        let err = list_models(&cfg, None).await.unwrap_err();
        assert!(err.contains("no models"), "{err}");
        let _ = server.await;

        let (base, server) = spawn_models_server("200 OK", "not json").await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": base
        }));
        let err = list_models(&cfg, None).await.unwrap_err();
        assert!(err.contains("invalid JSON"), "{err}");
        let _ = server.await;

        let (base, server) = spawn_models_server("200 OK", r#"{"foo":1}"#).await;
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": base
        }));
        let err = list_models(&cfg, None).await.unwrap_err();
        assert!(err.contains("model list"), "{err}");
        let _ = server.await;
    }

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
        assert_eq!(
            resolve_chat_endpoint(Provider::Anthropic, "https://api.anthropic.com"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_chat_endpoint(Provider::Anthropic, "https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            resolve_chat_endpoint(Provider::Anthropic, "http://localhost:9000/v1/messages"),
            "http://localhost:9000/v1/messages"
        );
        let cfg = PluginConfig::from_settings(&json!({
            "provider": "anthropic",
            "chatModel": "claude-sonnet-4-5"
        }));
        let chat = ChatModelConfig::resolve(&cfg);
        assert_eq!(chat.provider, Provider::Anthropic);
        assert_eq!(chat.api_key_secret.as_deref(), Some("anthropicApiKey"));
        assert_eq!(chat.model, "claude-sonnet-4-5");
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
    fn accumulates_streamed_tool_call_deltas() {
        let mut state = StreamState::default();
        let mut deltas = String::new();
        let mut cb = |d: &str| deltas.push_str(d);
        let line1 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_9","type":"function","function":{"name":"read_file","arguments":""}}]}}]}"#;
        let line2 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"a.rs\"}"}}]}}]}"#;
        assert!(!state.push(parse_chat_stream_line(line1, false), &mut cb));
        assert!(!state.push(parse_chat_stream_line(line2, false), &mut cb));
        let turn = state.finish(None);
        assert_eq!(turn.tool_calls.len(), 1);
        assert_eq!(turn.tool_calls[0].id, "call_9");
        assert_eq!(turn.tool_calls[0].name, "read_file");
        assert_eq!(turn.tool_calls[0].arguments, r#"{"path":"a.rs"}"#);
        assert!(deltas.is_empty());
    }

    #[test]
    fn parses_openai_cache_usage_details() {
        let usage = parse_usage(Some(&json!({
            "prompt_tokens": 34,
            "completion_tokens": 9,
            "prompt_cache_hit_tokens": 16,
            "prompt_cache_miss_tokens": 18
        })))
        .unwrap();
        assert_eq!(usage.cache_hit_tokens, 16);
        assert_eq!(usage.cache_miss_tokens, 18);
        let usage = parse_usage(Some(&json!({
            "prompt_tokens": 20,
            "completion_tokens": 2,
            "prompt_tokens_details": { "cached_tokens": 5 }
        })))
        .unwrap();
        assert_eq!(usage.cache_hit_tokens, 5);
        assert_eq!(usage.cache_miss_tokens, 15);
        let usage = parse_usage(Some(&json!({
            "prompt_tokens": 10,
            "completion_tokens": 3
        })))
        .unwrap();
        assert_eq!(usage.cache_hit_tokens, 0);
        assert_eq!(usage.cache_miss_tokens, 10);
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
