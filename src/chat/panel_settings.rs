//! In-page chat settings: values edited from the chat panel are stored in a small JSON file
//! under the plugin's user data directory and laid over the Winc plugin settings. Only fields
//! that differ from the Winc settings are persisted, so unrelated Winc settings keep working.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{AgentBackend, ApprovalPolicy, PluginConfig, Provider};

pub const PROVIDER_VALUES: &[&str] = &["deepseek", "codestral", "ollama", "custom", "anthropic"];
pub const APPROVAL_VALUES: &[&str] = &["ask", "edits", "auto"];
pub const BACKEND_VALUES: &[&str] = &["builtin", "acp"];
pub const ACP_AGENT_VALUES: &[&str] = &["claude", "codex", "gemini", "cline", "qwen", "custom"];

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
    pub agent_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_command: Option<String>,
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
            && self.agent_backend.is_none()
            && self.acp_agent.is_none()
            && self.acp_command.is_none()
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
        if let Some(value) = &self.agent_backend {
            config.agent_backend = AgentBackend::parse(value);
        }
        if let Some(value) = &self.acp_agent {
            config.acp_agent = value.trim().to_ascii_lowercase();
        }
        if let Some(value) = &self.acp_command {
            config.acp_command = value.trim().to_owned();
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

/// Editable copy of the settings shown on the in-page settings form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub provider: String,
    pub model: String,
    pub chat_model: String,
    pub base_url: String,
    pub rules_file: String,
    pub approval_policy: String,
    pub auto_context: bool,
    pub agent_backend: String,
    pub acp_agent: String,
    pub acp_command: String,
}

impl SettingsDraft {
    pub fn from_config(config: &PluginConfig) -> Self {
        Self {
            provider: config.provider.as_str().to_owned(),
            model: config.model_override.clone(),
            chat_model: config.chat_model.clone(),
            base_url: config.base_url.clone(),
            rules_file: config.rules_file.clone(),
            approval_policy: approval_policy_name(config.approval_policy).to_owned(),
            auto_context: config.auto_context,
            agent_backend: agent_backend_name(config.agent_backend).to_owned(),
            acp_agent: config.acp_agent.clone(),
            acp_command: config.acp_command.clone(),
        }
    }

    /// Applies every draft field onto `config` (used for connection tests before saving).
    pub fn apply_to(&self, config: &mut PluginConfig) {
        config.provider = Provider::parse(&self.provider);
        config.model_override = self.model.trim().to_owned();
        config.chat_model = self.chat_model.trim().to_owned();
        config.base_url = self.base_url.trim().trim_end_matches('/').to_owned();
        config.rules_file = self.rules_file.trim().to_owned();
        config.approval_policy = ApprovalPolicy::parse(&self.approval_policy);
        config.auto_context = self.auto_context;
        config.agent_backend = AgentBackend::parse(&self.agent_backend);
        config.acp_agent = self.acp_agent.trim().to_ascii_lowercase();
        config.acp_command = self.acp_command.trim().to_owned();
    }

    /// Returns overrides for fields that differ from the Winc settings `base`.
    pub fn to_overrides(&self, base: &PluginConfig) -> SavedPanelSettings {
        let diff_str = |value: &str, base: &str| {
            let value = value.trim();
            (value != base.trim()).then(|| value.to_owned())
        };
        SavedPanelSettings {
            provider: (self.provider != base.provider.as_str()).then(|| self.provider.clone()),
            model: diff_str(&self.model, &base.model_override),
            chat_model: diff_str(&self.chat_model, &base.chat_model),
            base_url: diff_str(
                self.base_url.trim().trim_end_matches('/'),
                base.base_url.trim().trim_end_matches('/'),
            ),
            rules_file: diff_str(&self.rules_file, &base.rules_file),
            approval_policy: (self.approval_policy != approval_policy_name(base.approval_policy))
                .then(|| self.approval_policy.clone()),
            auto_context: (self.auto_context != base.auto_context).then_some(self.auto_context),
            agent_backend: (self.agent_backend != agent_backend_name(base.agent_backend))
                .then(|| self.agent_backend.clone()),
            acp_agent: (self.acp_agent != base.acp_agent).then(|| self.acp_agent.clone()),
            acp_command: diff_str(&self.acp_command, &base.acp_command),
        }
    }
}

pub fn approval_policy_name(policy: ApprovalPolicy) -> &'static str {
    match policy {
        ApprovalPolicy::Ask => "ask",
        ApprovalPolicy::Edits => "edits",
        ApprovalPolicy::Auto => "auto",
    }
}

pub fn agent_backend_name(backend: AgentBackend) -> &'static str {
    match backend {
        AgentBackend::Builtin => "builtin",
        AgentBackend::Acp => "acp",
    }
}

pub fn value_index(values: &[&str], value: &str) -> usize {
    values
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(value.trim()))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_overrides_only_changed_fields_and_apply() {
        let base = PluginConfig::default();
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());

        draft.provider = "custom".into();
        draft.chat_model = "mock-model".into();
        draft.approval_policy = "auto".into();
        draft.auto_context = false;
        draft.agent_backend = "acp".into();
        draft.acp_command = "my-agent --acp".into();
        let overrides = draft.to_overrides(&base);
        assert_eq!(overrides.provider.as_deref(), Some("custom"));
        assert_eq!(overrides.chat_model.as_deref(), Some("mock-model"));
        assert_eq!(overrides.approval_policy.as_deref(), Some("auto"));
        assert_eq!(overrides.auto_context, Some(false));
        assert_eq!(overrides.agent_backend.as_deref(), Some("acp"));
        assert_eq!(overrides.acp_command.as_deref(), Some("my-agent --acp"));
        assert!(overrides.base_url.is_none());
        assert!(overrides.rules_file.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.provider, Provider::Custom);
        assert_eq!(merged.chat_model, "mock-model");
        assert_eq!(merged.approval_policy, ApprovalPolicy::Auto);
        assert!(!merged.auto_context);
        assert_eq!(merged.agent_backend, AgentBackend::Acp);
        assert_eq!(merged.acp_command, "my-agent --acp");
        // Untouched fields keep the Winc settings.
        assert_eq!(merged.rules_file, base.rules_file);
    }

    #[test]
    fn saves_and_loads_override_file_roundtrip() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_panel_settings_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);

        assert!(SavedPanelSettings::load_from(&path).is_none());
        let saved = SavedPanelSettings {
            approval_policy: Some("edits".into()),
            ..Default::default()
        };
        saved.save_to(&path).unwrap();
        assert_eq!(SavedPanelSettings::load_from(&path), Some(saved));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("edits"), "{text}");
        assert!(!text.contains("chat_model"), "{text}");
        let _ = fs::remove_file(&path);
    }
}
