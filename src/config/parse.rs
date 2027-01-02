use serde_json::Value;

use super::provider::{normalize_acp_agent_preset, Provider};
use super::types::{AgentBackend, ApprovalPolicy, ContextSize, MultilineMode, PluginConfig};

/// Normalizes a single tool name to lowercase safe ASCII (alphanumeric, `_`, `-`), 1-64 chars.
fn normalize_tool_name(raw: &str) -> Option<String> {
    let name = raw.trim().to_ascii_lowercase();
    (1..=64)
        .contains(&name.len())
        .then_some(name)
        .filter(|name| {
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        })
}

fn push_tool_name(tools: &mut Vec<String>, raw: &str) {
    if let Some(name) = normalize_tool_name(raw) {
        if !tools.contains(&name) {
            tools.push(name);
        }
    }
}

/// Parses a comma-separated list of tool names, keeping first-seen order and ignoring invalid items.
pub fn parse_always_allow_tools(raw: &str) -> Vec<String> {
    let mut tools = Vec::new();
    for part in raw.split(',') {
        push_tool_name(&mut tools, part);
    }
    tools
}

/// Formats tool names for display in a text input.
pub fn format_always_allow_tools(tools: &[String]) -> String {
    tools.join(", ")
}

/// Normalizes and deduplicates an existing list of tool names.
pub fn normalize_always_allow_list(tools: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for tool in tools {
        push_tool_name(&mut normalized, tool);
    }
    normalized
}

fn parse_always_allow_setting(value: &Value) -> Vec<String> {
    let mut tools = Vec::new();
    match value {
        Value::Array(items) => {
            for item in items {
                if let Some(raw) = item.as_str() {
                    push_tool_name(&mut tools, raw);
                }
            }
            tools
        }
        Value::String(raw) => parse_always_allow_tools(raw),
        _ => tools,
    }
}

impl PluginConfig {
    pub fn from_settings(value: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(obj) = value.as_object() else {
            return cfg;
        };

        if let Some(v) = obj.get("provider").and_then(Value::as_str) {
            if !v.trim().is_empty() {
                cfg.provider = Provider::parse(v);
            }
        }
        if let Some(v) = obj.get("baseUrl").and_then(Value::as_str) {
            cfg.base_url = v.trim().trim_end_matches('/').to_owned();
        }
        if let Some(v) = obj.get("model").and_then(Value::as_str) {
            cfg.model_override = v.trim().to_owned();
        }
        if let Some(v) = obj.get("template").and_then(Value::as_str) {
            if !v.trim().is_empty() {
                cfg.template = v.trim().to_ascii_lowercase();
            }
        }
        if let Some(v) = obj.get("contextSize").and_then(Value::as_str) {
            cfg.context_size = ContextSize::parse(v);
        }
        if let Some(v) = obj.get("multiline").and_then(Value::as_str) {
            cfg.multiline = MultilineMode::parse(v);
        }
        if let Some(v) = obj.get("debounceMs").and_then(Value::as_u64) {
            cfg.debounce_ms = v.clamp(50, 3000);
        }
        if let Some(v) = obj.get("disabledLanguages").and_then(Value::as_str) {
            cfg.disabled_languages = v
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(v) = obj.get("configFile").and_then(Value::as_str) {
            cfg.config_file = v.trim().to_owned();
        }
        if let Some(v) = obj.get("chatModel").and_then(Value::as_str) {
            cfg.chat_model = v.trim().to_owned();
        }
        if let Some(v) = obj.get("rulesFile").and_then(Value::as_str) {
            cfg.rules_file = v.trim().to_owned();
        }
        if let Some(v) = obj.get("autoContext").and_then(Value::as_bool) {
            cfg.auto_context = v;
        }
        if let Some(v) = obj.get("autoTitle").and_then(Value::as_bool) {
            cfg.auto_title = v;
        }
        if let Some(v) = obj.get("conciseChat").and_then(Value::as_bool) {
            cfg.concise_chat = v;
        }
        if let Some(v) = obj.get("promptCaching").and_then(Value::as_bool) {
            cfg.prompt_caching = v;
        }
        if let Some(v) = obj.get("approvalPolicy").and_then(Value::as_str) {
            cfg.approval_policy = ApprovalPolicy::parse(v);
        }
        if let Some(v) = obj.get("agentBackend").and_then(Value::as_str) {
            cfg.agent_backend = AgentBackend::parse(v);
        }
        if let Some(v) = obj.get("acpAgent").and_then(Value::as_str) {
            let preset = normalize_acp_agent_preset(v);
            if !preset.is_empty() {
                cfg.acp_agent = preset;
            }
        }
        if let Some(v) = obj.get("acpCommand").and_then(Value::as_str) {
            cfg.acp_command = v.trim().to_owned();
        }
        if let Some(v) = obj.get("acpInitCommand").and_then(Value::as_str) {
            cfg.acp_init_command = v.trim().to_owned();
        }
        if let Some(v) = obj.get("acpSystemPrompt").and_then(Value::as_str) {
            cfg.acp_system_prompt = v.to_owned();
        }
        if let Some(v) = obj.get("acpSystemPromptMode").and_then(Value::as_str) {
            cfg.acp_system_prompt_mode = if v.trim().eq_ignore_ascii_case("override") {
                "override".to_owned()
            } else {
                "append".to_owned()
            };
        }
        if let Some(v) = obj.get("promptCacheKey").and_then(Value::as_str) {
            cfg.prompt_cache_key = v.trim().to_owned();
        }
        if let Some(v) = obj.get("promptCacheRetention").and_then(Value::as_str) {
            cfg.prompt_cache_retention = match v.trim().to_ascii_lowercase().as_str() {
                "in_memory" => "in_memory".to_owned(),
                "24h" => "24h".to_owned(),
                _ => String::new(),
            };
        }
        if let Some(v) = obj.get("embeddingModel").and_then(Value::as_str) {
            cfg.embedding_model = v.trim().to_owned();
        }
        if let Some(v) = obj.get("embeddingBaseUrl").and_then(Value::as_str) {
            cfg.embedding_base_url = v.trim().trim_end_matches('/').to_owned();
        }
        if let Some(v) = obj.get("terminalContext").and_then(Value::as_bool) {
            cfg.terminal_context = v;
        }
        if let Some(v) = obj.get("candidates").and_then(Value::as_u64) {
            cfg.candidate_count = (v as usize).clamp(1, 4);
        }
        if let Some(v) = obj.get("contextWindow") {
            let tokens = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
            if let Some(tokens) = tokens {
                cfg.context_window = tokens;
            }
        }
        if let Some(v) = obj.get("clipboardContext").and_then(Value::as_bool) {
            cfg.clipboard_context = v;
        }
        if let Some(v) = obj.get("alwaysAllowTools") {
            cfg.always_allow_tools = parse_always_allow_setting(v);
        }

        cfg
    }
}
