use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{
    normalize_acp_agent_preset, normalize_always_allow_list, AgentBackend, ApprovalPolicy,
    ContextSize, MultilineMode, PluginConfig, Provider,
};

use super::{
    draft::{normalize_template, parse_languages},
    profiles::{apply_profile_to_config, normalize_url, ProviderProfile},
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedPanelSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_context: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_title: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concise_chat: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_caching: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_init_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_system_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_system_prompt_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_retention: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debounce_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_languages: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_context: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clipboard_context: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub always_allow_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_profiles: Option<Vec<ProviderProfile>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_disabled: Option<Vec<String>>,
    /// MCP tool names disabled for the default Agent, formatted as `server::tool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_disabled_tools: Option<Vec<String>>,
    /// Remembered ACP config-option values keyed by agent preset and option id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_prefs: Option<BTreeMap<String, BTreeMap<String, String>>>,
    /// ACP agent routing (mode, candidate agents and decision model).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_routing: Option<crate::chat::routing::AcpRoutingConfig>,
}

impl SavedPanelSettings {
    pub fn is_empty(&self) -> bool {
        self.provider.is_none()
            && self.model.is_none()
            && self.chat_model.is_none()
            && self.base_url.is_none()
            && self.rules_file.is_none()
            && self.approval_policy.is_none()
            && self.auto_context.is_none()
            && self.auto_title.is_none()
            && self.concise_chat.is_none()
            && self.prompt_caching.is_none()
            && self.agent_backend.is_none()
            && self.acp_agent.is_none()
            && self.acp_command.is_none()
            && self.acp_init_command.is_none()
            && self.acp_system_prompt.is_none()
            && self.acp_system_prompt_mode.is_none()
            && self.prompt_cache_key.is_none()
            && self.prompt_cache_retention.is_none()
            && self.context_size.is_none()
            && self.template.is_none()
            && self.multiline.is_none()
            && self.debounce_ms.is_none()
            && self.candidates.is_none()
            && self.context_window.is_none()
            && self.disabled_languages.is_none()
            && self.config_file.is_none()
            && self.embedding_model.is_none()
            && self.embedding_base_url.is_none()
            && self.terminal_context.is_none()
            && self.clipboard_context.is_none()
            && self.always_allow_tools.is_none()
            && self.provider_profiles.is_none()
            && self.active_profile.is_none()
            && self.mcp_disabled.is_none()
            && self.mcp_disabled_tools.is_none()
            && self.acp_prefs.is_none()
            && self.acp_routing.is_none()
    }

    pub fn load() -> Option<Self> {
        Self::load_from(&settings_path())
    }

    pub fn load_from(path: &std::path::Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let saved: Self = serde_json::from_str(&text).ok()?;
        (!saved.is_empty()).then_some(saved)
    }

    pub fn save(&self) -> Result<(), String> {
        if self.is_empty() {
            return remove_stored();
        }
        self.save_to(&settings_path())
    }

    pub fn save_to(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        fs::write(path, text).map_err(|err| err.to_string())
    }

    pub fn apply_to(&self, config: &mut PluginConfig) {
        if let Some(value) = &self.provider {
            config.provider = Provider::parse(value);
        }
        if let Some(value) = &self.model {
            config.model_override = value.trim().to_owned();
        }
        if let Some(value) = &self.chat_model {
            config.chat_model = value.trim().to_owned();
        }
        if let Some(value) = &self.base_url {
            config.base_url = value.trim().trim_end_matches('/').to_owned();
        }
        if let Some(value) = &self.rules_file {
            config.rules_file = value.trim().to_owned();
        }
        if let Some(value) = &self.approval_policy {
            config.approval_policy = ApprovalPolicy::parse(value);
        }
        if let Some(value) = self.auto_context {
            config.auto_context = value;
        }
        if let Some(value) = self.auto_title {
            config.auto_title = value;
        }
        if let Some(value) = self.concise_chat {
            config.concise_chat = value;
        }
        if let Some(value) = self.prompt_caching {
            config.prompt_caching = value;
        }
        if let Some(value) = &self.agent_backend {
            config.agent_backend = AgentBackend::parse(value);
        }
        if let Some(value) = &self.acp_agent {
            config.acp_agent = normalize_acp_agent_preset(value);
        }
        if let Some(value) = &self.acp_command {
            config.acp_command = value.trim().to_owned();
        }
        if let Some(value) = &self.acp_init_command {
            config.acp_init_command = value.trim().to_owned();
        }
        if let Some(value) = &self.acp_system_prompt {
            config.acp_system_prompt = value.clone();
        }
        if let Some(value) = &self.acp_system_prompt_mode {
            config.acp_system_prompt_mode = if value.trim().eq_ignore_ascii_case("override") {
                "override".to_owned()
            } else {
                "append".to_owned()
            };
        }
        if let Some(value) = &self.prompt_cache_key {
            config.prompt_cache_key = value.trim().to_owned();
        }
        if let Some(value) = &self.prompt_cache_retention {
            config.prompt_cache_retention = match value.trim().to_ascii_lowercase().as_str() {
                "in_memory" => "in_memory".to_owned(),
                "24h" => "24h".to_owned(),
                _ => String::new(),
            };
        }
        if let Some(value) = &self.context_size {
            config.context_size = ContextSize::parse(value);
        }
        if let Some(value) = &self.template {
            config.template = normalize_template(value);
        }
        if let Some(value) = &self.multiline {
            config.multiline = MultilineMode::parse(value);
        }
        if let Some(value) = self.debounce_ms {
            config.debounce_ms = value.clamp(50, 3000);
        }
        if let Some(value) = self.candidates {
            config.candidate_count = value.clamp(1, 4);
        }
        if let Some(value) = self.context_window {
            config.context_window = value;
        }
        if let Some(value) = &self.disabled_languages {
            config.disabled_languages = parse_languages(value);
        }
        if let Some(value) = &self.config_file {
            config.config_file = value.trim().to_owned();
        }
        if let Some(value) = &self.embedding_model {
            config.embedding_model = value.trim().to_owned();
        }
        if let Some(value) = &self.embedding_base_url {
            config.embedding_base_url = normalize_url(value);
        }
        if let Some(value) = self.terminal_context {
            config.terminal_context = value;
        }
        if let Some(value) = self.clipboard_context {
            config.clipboard_context = value;
        }
        if let Some(value) = &self.always_allow_tools {
            config.always_allow_tools = normalize_always_allow_list(value);
        }
        if let Some(profiles) = &self.provider_profiles {
            if !profiles.is_empty() {
                let active = self
                    .active_profile
                    .as_deref()
                    .and_then(|id| profiles.iter().find(|profile| profile.id == id))
                    .or_else(|| profiles.first());
                if let Some(profile) = active {
                    apply_profile_to_config(profile, config);
                }
            }
        }
    }
}

/// Removes the stored in-page overrides file.
pub fn remove_stored() -> Result<(), String> {
    let path = settings_path();
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

fn settings_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("WINC_COMPLETE_PANEL_SETTINGS").filter(|s| !s.is_empty())
    {
        return PathBuf::from(custom);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("winc-complete").join("panel-settings.json")
}
