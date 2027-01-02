use crate::autocomplete::generate::TokenUsage;
use crate::chat::session::ToolCall;
use crate::config::{
    load_role, Provider, ALLOWED_SECRET_KEYS, ANTHROPIC_DEFAULT_BASE, ANTHROPIC_DEFAULT_MODEL,
    CODESTRAL_DEFAULT_BASE, OLLAMA_DEFAULT_BASE,
};

/// Result of one chat completion turn: assistant prose and/or requested tool calls.
#[derive(Debug, Clone, Default)]
pub struct ChatTurnResult {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
    /// Model reasoning/thinking text streamed or returned with this turn (not sent to the model).
    pub reasoning: String,
}

pub const DEEPSEEK_CHAT_BASE: &str = "https://api.deepseek.com";
pub const DEEPSEEK_DEFAULT_CHAT_MODEL: &str = "deepseek-flash";
pub const CODESTRAL_DEFAULT_CHAT_MODEL: &str = "codestral-latest";
pub const OLLAMA_DEFAULT_CHAT_MODEL: &str = "qwen2.5-coder:7b";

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
    /// Enable explicit provider prompt caching breakpoints.
    pub prompt_caching: bool,
    /// Optional OpenAI-compatible `prompt_cache_key`.
    pub prompt_cache_key: String,
    /// Optional prompt cache retention (`in_memory` / `24h` / empty).
    pub prompt_cache_retention: String,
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
            prompt_caching: cfg.prompt_caching,
            prompt_cache_key: cfg.prompt_cache_key.trim().to_owned(),
            prompt_cache_retention: cfg.prompt_cache_retention.trim().to_owned(),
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
pub(super) fn resolve_models_endpoint(provider: Provider, base_url: &str) -> String {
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
