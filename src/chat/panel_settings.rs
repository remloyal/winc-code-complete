//! In-page chat settings: values edited from the chat panel are stored in a small JSON file
//! under the plugin's user data directory and laid over the Winc plugin settings. Only fields
//! that differ from the Winc settings are persisted, so unrelated Winc settings keep working.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::chat::llm::ModelInfo;
pub use crate::config::{format_always_allow_tools, parse_always_allow_tools};
use crate::config::{
    normalize_acp_agent_preset, normalize_always_allow_list, AgentBackend, ApprovalPolicy,
    ContextSize, MultilineMode, PluginConfig, Provider,
};

pub const PROVIDER_VALUES: &[&str] = &["deepseek", "codestral", "ollama", "custom", "anthropic"];
pub const APPROVAL_VALUES: &[&str] = &["ask", "edits", "auto"];
pub const BACKEND_VALUES: &[&str] = &["builtin", "acp"];
pub const ACP_AGENT_VALUES: &[&str] = &[
    "claude",
    "codex",
    "gemini",
    "copilot",
    "cursor",
    "opencode",
    "pi",
    "cline",
    "qwen",
    "kimi",
    "goose",
    "amp",
    "auggie",
    "kilo",
    "antigravity",
    "mi",
    "custom",
];

/// One reasoning effort option: UI tier and the value sent to the provider API.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReasoningLevel {
    pub tier: String,
    pub api_value: String,
}

impl ReasoningLevel {
    pub fn from_tier(tier: impl Into<String>) -> Self {
        let tier = tier.into();
        Self {
            api_value: tier.clone(),
            tier,
        }
    }
}

impl<'de> Deserialize<'de> for ReasoningLevel {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Entry {
            Text(String),
            Object {
                #[serde(default, alias = "level")]
                tier: String,
                #[serde(default, alias = "value", alias = "effort")]
                api_value: String,
            },
        }
        match Entry::deserialize(deserializer)? {
            Entry::Text(text) => Ok(Self::from_tier(text.trim())),
            Entry::Object { tier, api_value } => {
                let tier = tier.trim().to_owned();
                let api_value = api_value.trim().to_owned();
                Ok(Self {
                    api_value: if api_value.is_empty() {
                        tier.clone()
                    } else {
                        api_value
                    },
                    tier,
                })
            }
        }
    }
}

pub const REASONING_TIERS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Fixed tier options plus any extra tier names already present in `levels`.
pub fn reasoning_tier_options(levels: &[ReasoningLevel]) -> Vec<String> {
    let mut options: Vec<String> = REASONING_TIERS
        .iter()
        .map(|tier| (*tier).to_owned())
        .collect();
    for level in levels {
        let tier = level.tier.trim();
        if !tier.is_empty() && !options.iter().any(|existing| existing == tier) {
            options.push(tier.to_owned());
        }
    }
    options
}

pub fn default_reasoning_levels() -> Vec<ReasoningLevel> {
    vec![
        ReasoningLevel::from_tier("low"),
        ReasoningLevel::from_tier("medium"),
        ReasoningLevel::from_tier("high"),
    ]
}

/// One model entry configured under a provider profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelProfile {
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub input_text: bool,
    pub input_image: bool,
    pub reasoning: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasoning_levels: Vec<ReasoningLevel>,
    /// API value selected in the composer for this model (None = default).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_selected: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub supported_parameters: Vec<String>,
}

impl Default for ModelProfile {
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
            reasoning_selected: None,
            supported_parameters: Vec::new(),
        }
    }
}

impl<'de> Deserialize<'de> for ModelProfile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(default)]
        struct Wire {
            id: String,
            display_name: String,
            context_window: u64,
            max_output_tokens: u64,
            input_text: bool,
            input_image: bool,
            reasoning: Option<bool>,
            reasoning_levels: Vec<ReasoningLevel>,
            reasoning_selected: Option<String>,
            supported_parameters: Vec<String>,
        }
        impl Default for Wire {
            fn default() -> Self {
                Self {
                    id: String::new(),
                    display_name: String::new(),
                    context_window: 0,
                    max_output_tokens: 0,
                    input_text: true,
                    input_image: false,
                    reasoning: None,
                    reasoning_levels: Vec::new(),
                    reasoning_selected: None,
                    supported_parameters: Vec::new(),
                }
            }
        }
        let wire = Wire::deserialize(deserializer)?;
        let reasoning = wire.reasoning.unwrap_or(!wire.reasoning_levels.is_empty());
        Ok(Self {
            id: wire.id,
            display_name: wire.display_name,
            context_window: wire.context_window,
            max_output_tokens: wire.max_output_tokens,
            input_text: wire.input_text,
            input_image: wire.input_image,
            reasoning,
            reasoning_levels: wire.reasoning_levels,
            reasoning_selected: wire.reasoning_selected,
            supported_parameters: wire.supported_parameters,
        })
    }
}

/// A provider service profile shown as a card in the Model & service settings tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    /// One of `PROVIDER_VALUES` (`deepseek` / `codestral` / `ollama` / `custom` / `anthropic`).
    pub provider: String,
    pub base_url: String,
    /// Default chat model id (must match one of `models`).
    pub chat_model: String,
    /// Default inline-completion model id; empty means use `chat_model`.
    pub completion_model: String,
    pub models: Vec<ModelProfile>,
}

/// Applies the active profile's provider, base URL, models and context window to `config`.
pub fn apply_profile_to_config(profile: &ProviderProfile, config: &mut PluginConfig) {
    if !profile.provider.trim().is_empty() {
        config.provider = Provider::parse(&profile.provider);
    }
    config.base_url = normalize_url(&profile.base_url);
    let chat = profile.chat_model.trim().to_owned();
    config.chat_model = chat.clone();
    let completion = if profile.completion_model.trim().is_empty() {
        chat.clone()
    } else {
        profile.completion_model.trim().to_owned()
    };
    config.model_override = completion;
    if let Some(model) = profile
        .models
        .iter()
        .find(|model| !chat.is_empty() && model.id.trim() == chat)
    {
        if model.context_window > 0 {
            config.context_window = model.context_window;
        }
        config.max_output_tokens = model.max_output_tokens;
        config.input_text = model.input_text;
        config.input_image = model.input_image;
        config.supported_parameters = model.supported_parameters.clone();
        config.reasoning_effort = model.reasoning_selected.clone().filter(|effort| {
            model.reasoning
                && model
                    .reasoning_levels
                    .iter()
                    .any(|level| level.api_value == *effort)
        });
    }
}

/// Builds one provider profile from the effective config (used for migration and defaults).
pub fn default_provider_profiles(config: &PluginConfig) -> Vec<ProviderProfile> {
    let chat = crate::chat::llm::ChatModelConfig::resolve(config);
    let base_url = config.base_url.trim().trim_end_matches('/').to_owned();
    let chat_model = chat.model.clone();
    let completion_model = config
        .effective_model()
        .unwrap_or(chat_model.as_str())
        .to_owned();
    let mut models = vec![ModelProfile {
        id: chat_model.clone(),
        display_name: chat_model.clone(),
        context_window: config.context_window,
        max_output_tokens: config.max_output_tokens,
        input_text: config.input_text,
        input_image: config.input_image,
        reasoning: false,
        reasoning_levels: Vec::new(),
        reasoning_selected: None,
        supported_parameters: config.supported_parameters.clone(),
    }];
    if completion_model != chat_model && !completion_model.is_empty() {
        models.push(ModelProfile {
            id: completion_model.clone(),
            display_name: completion_model.clone(),
            context_window: 0,
            max_output_tokens: 0,
            input_text: true,
            input_image: false,
            reasoning: false,
            reasoning_levels: Vec::new(),
            reasoning_selected: None,
            supported_parameters: Vec::new(),
        });
    }
    let name = match config.provider {
        Provider::Custom => base_url
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "Custom".to_owned()),
        Provider::DeepSeek => "DeepSeek".to_owned(),
        Provider::Codestral => "Codestral".to_owned(),
        Provider::Ollama => "Ollama".to_owned(),
        Provider::Anthropic => "Anthropic".to_owned(),
    };
    vec![ProviderProfile {
        id: "p1".to_owned(),
        name,
        provider: config.provider.as_str().to_owned(),
        base_url,
        chat_model,
        completion_model,
        models,
    }]
}

/// Returns the active profile's model matching the effective chat model (falling back to the
/// profile's first model). Used by the composer reasoning-level selector and request wiring.
pub fn active_model_profile(
    config: &PluginConfig,
    saved: Option<&SavedPanelSettings>,
) -> Option<ModelProfile> {
    let profiles = match saved.and_then(|saved| saved.provider_profiles.as_ref()) {
        Some(profiles) if !profiles.is_empty() => profiles.clone(),
        _ => default_provider_profiles(config),
    };
    let profile = saved
        .and_then(|saved| saved.active_profile.as_deref())
        .and_then(|id| profiles.iter().find(|profile| profile.id == id))
        .or_else(|| profiles.first())?;
    let chat = crate::chat::llm::ChatModelConfig::resolve(config);
    let model_id = chat.model.trim();
    profile
        .models
        .iter()
        .find(|model| !model_id.is_empty() && model.id.trim() == model_id)
        .cloned()
        .or_else(|| profile.models.first().cloned())
}

/// One selectable model in the composer quick-switch dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickModelChoice {
    pub profile_id: String,
    pub profile_name: String,
    pub model_id: String,
    pub label: String,
}

/// Flattened provider-profile models in profile/model order for the composer quick switch.
pub fn quick_model_choices(profiles: &[ProviderProfile]) -> Vec<QuickModelChoice> {
    let mut choices = Vec::new();
    for profile in profiles {
        for model in &profile.models {
            let model_id = model.id.trim();
            if model_id.is_empty() {
                continue;
            }
            let display = model.display_name.trim();
            let label = if !display.is_empty() && display != model_id {
                format!("{display} · {model_id}")
            } else {
                model_id.to_owned()
            };
            choices.push(QuickModelChoice {
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                model_id: model_id.to_owned(),
                label,
            });
        }
    }
    choices
}

/// Replaces a profile's model list with the picked provider models, backfilling metadata from
/// `/models` while keeping older values when the provider omits fields and preserving custom
/// display names or image flags the user already set.
pub fn merge_picked_models(existing: &[ModelProfile], picked: &[ModelInfo]) -> Vec<ModelProfile> {
    let mut models = Vec::with_capacity(picked.len());
    for info in picked {
        let id = info.id.trim();
        if id.is_empty() {
            continue;
        }
        let old = existing.iter().find(|model| model.id.trim() == id);
        let old_name = old.map(|model| model.display_name.trim()).unwrap_or("");
        let api_name = info.display_name.trim();
        let display_name = if !old_name.is_empty() && old_name != id {
            old_name.to_owned()
        } else if !api_name.is_empty() {
            api_name.to_owned()
        } else if !old_name.is_empty() {
            old_name.to_owned()
        } else {
            id.to_owned()
        };
        let context_window = if info.context_window > 0 {
            info.context_window
        } else {
            old.map(|model| model.context_window).unwrap_or(0)
        };
        let max_output_tokens = if info.max_output_tokens > 0 {
            info.max_output_tokens
        } else {
            old.map(|model| model.max_output_tokens).unwrap_or(0)
        };
        let input_text = info.input_text && old.map(|model| model.input_text).unwrap_or(true);
        let input_image = info.input_image || old.map(|model| model.input_image).unwrap_or(false);
        let reasoning_levels = if info.reasoning_levels.is_empty() {
            old.map(|model| model.reasoning_levels.clone())
                .unwrap_or_default()
        } else {
            info.reasoning_levels.clone()
        };
        let reasoning = info.reasoning
            || !reasoning_levels.is_empty()
            || old.map(|model| model.reasoning).unwrap_or(false);
        let reasoning_selected = old
            .and_then(|model| model.reasoning_selected.clone())
            .filter(|effort| {
                reasoning
                    && reasoning_levels
                        .iter()
                        .any(|level| level.api_value == *effort)
            });
        let supported_parameters = if info.supported_parameters.is_empty() {
            old.map(|model| model.supported_parameters.clone())
                .unwrap_or_default()
        } else {
            info.supported_parameters.clone()
        };
        models.push(ModelProfile {
            id: id.to_owned(),
            display_name,
            context_window,
            max_output_tokens,
            input_text,
            input_image,
            reasoning,
            reasoning_levels,
            reasoning_selected,
            supported_parameters,
        });
    }
    models
}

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
    pub agent_backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_init_command: Option<String>,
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
    /// Remembered ACP config-option values keyed by agent preset and option id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acp_prefs: Option<BTreeMap<String, BTreeMap<String, String>>>,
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
            && self.agent_backend.is_none()
            && self.acp_agent.is_none()
            && self.acp_command.is_none()
            && self.acp_init_command.is_none()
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
            && self.acp_prefs.is_none()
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

fn normalize_template(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "auto".to_owned()
    } else {
        trimmed
    }
}

fn normalize_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_owned()
}

fn parse_languages(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

fn join_languages(languages: &[String]) -> String {
    languages.join(", ")
}

fn parse_candidates(raw: &str) -> Option<usize> {
    raw.trim().parse::<usize>().ok().map(|n| n.clamp(1, 4))
}

fn parse_debounce(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok().map(|n| n.clamp(50, 3000))
}

fn parse_context_window(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

/// Parses comma-separated metadata tags (supported parameters), lowercased
/// without duplicates while preserving order.
pub fn parse_tag_list(raw: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in raw.split(',') {
        let tag = part.trim().to_ascii_lowercase();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

pub fn format_tag_list(tags: &[String]) -> String {
    tags.join(", ")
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
    pub profiles: Vec<ProviderProfile>,
    pub active_profile: String,
    pub rules_file: String,
    pub approval_policy: String,
    pub auto_context: bool,
    pub auto_title: bool,
    pub concise_chat: bool,
    pub agent_backend: String,
    pub acp_agent: String,
    pub acp_command: String,
    pub acp_init_command: String,
    pub context_size: String,
    pub template: String,
    pub multiline: String,
    pub debounce_ms: String,
    pub candidates: String,
    pub context_window: String,
    pub disabled_languages: String,
    pub config_file: String,
    pub embedding_model: String,
    pub embedding_base_url: String,
    pub terminal_context: bool,
    pub clipboard_context: bool,
    pub always_allow_tools: String,
}

impl Default for SettingsDraft {
    fn default() -> Self {
        Self::from_config(&PluginConfig::default())
    }
}

impl SettingsDraft {
    pub fn from_config(config: &PluginConfig) -> Self {
        Self::from_config_with_saved(config, None)
    }

    /// Builds the draft from the effective config and, when present, persisted provider profiles.
    pub fn from_config_with_saved(
        config: &PluginConfig,
        saved: Option<&SavedPanelSettings>,
    ) -> Self {
        let (profiles, active_profile) =
            match saved.and_then(|saved| saved.provider_profiles.as_ref()) {
                Some(profiles) if !profiles.is_empty() => {
                    let active = saved
                        .and_then(|saved| saved.active_profile.clone())
                        .filter(|id| profiles.iter().any(|profile| &profile.id == id))
                        .unwrap_or_else(|| profiles[0].id.clone());
                    (profiles.clone(), active)
                }
                _ => {
                    let profiles = default_provider_profiles(config);
                    let active = profiles
                        .first()
                        .map(|profile| profile.id.clone())
                        .unwrap_or_default();
                    (profiles, active)
                }
            };
        Self {
            profiles,
            active_profile,
            rules_file: config.rules_file.clone(),
            approval_policy: approval_policy_name(config.approval_policy).to_owned(),
            auto_context: config.auto_context,
            auto_title: config.auto_title,
            concise_chat: config.concise_chat,
            agent_backend: agent_backend_name(config.agent_backend).to_owned(),
            acp_agent: normalize_acp_agent_preset(&config.acp_agent),
            acp_command: config.acp_command.clone(),
            acp_init_command: config.acp_init_command.clone(),
            context_size: config.context_size.as_str().to_owned(),
            template: config.template.clone(),
            multiline: config.multiline.as_str().to_owned(),
            debounce_ms: config.debounce_ms.to_string(),
            candidates: config.candidate_count.to_string(),
            context_window: config.context_window.to_string(),
            disabled_languages: join_languages(&config.disabled_languages),
            config_file: config.config_file.clone(),
            embedding_model: config.embedding_model.clone(),
            embedding_base_url: config.embedding_base_url.clone(),
            terminal_context: config.terminal_context,
            clipboard_context: config.clipboard_context,
            always_allow_tools: format_always_allow_tools(&config.always_allow_tools),
        }
    }

    /// Applies every draft field onto `config` (used for connection tests before saving).
    pub fn apply_to(&self, config: &mut PluginConfig) {
        let base_profiles = default_provider_profiles(config);
        config.rules_file = self.rules_file.trim().to_owned();
        config.approval_policy = ApprovalPolicy::parse(&self.approval_policy);
        config.auto_context = self.auto_context;
        config.auto_title = self.auto_title;
        config.concise_chat = self.concise_chat;
        config.agent_backend = AgentBackend::parse(&self.agent_backend);
        config.acp_agent = normalize_acp_agent_preset(&self.acp_agent);
        config.acp_command = self.acp_command.trim().to_owned();
        config.acp_init_command = self.acp_init_command.trim().to_owned();
        config.context_size = ContextSize::parse(&self.context_size);
        config.template = normalize_template(&self.template);
        config.multiline = MultilineMode::parse(&self.multiline);
        if let Some(value) = parse_debounce(&self.debounce_ms) {
            config.debounce_ms = value;
        }
        if let Some(value) = parse_candidates(&self.candidates) {
            config.candidate_count = value;
        }
        if let Some(value) = parse_context_window(&self.context_window) {
            config.context_window = value;
        }
        config.disabled_languages = parse_languages(&self.disabled_languages);
        config.config_file = self.config_file.trim().to_owned();
        config.embedding_model = self.embedding_model.trim().to_owned();
        config.embedding_base_url = normalize_url(&self.embedding_base_url);
        config.terminal_context = self.terminal_context;
        config.clipboard_context = self.clipboard_context;
        config.always_allow_tools = parse_always_allow_tools(&self.always_allow_tools);
        if self.profiles != base_profiles {
            let active = self
                .profiles
                .iter()
                .find(|profile| profile.id == self.active_profile)
                .or_else(|| self.profiles.first());
            if let Some(profile) = active {
                apply_profile_to_config(profile, config);
            }
        }
    }

    /// Returns overrides for fields that differ from the Winc settings `base`.
    pub fn to_overrides(&self, base: &PluginConfig) -> SavedPanelSettings {
        let diff_str = |value: &str, base: &str| {
            let value = value.trim();
            (value != base.trim()).then(|| value.to_owned())
        };
        let context_size = ContextSize::parse(&self.context_size);
        let template = normalize_template(&self.template);
        let multiline = MultilineMode::parse(&self.multiline);
        let disabled_languages = parse_languages(&self.disabled_languages);
        let embedding_base_url = normalize_url(&self.embedding_base_url);
        let always_allow_tools = parse_always_allow_tools(&self.always_allow_tools);
        let base_always_allow_tools = normalize_always_allow_list(&base.always_allow_tools);
        let base_profiles = default_provider_profiles(base);
        let profiles_differ = self.profiles != base_profiles;
        let active = profiles_differ.then(|| self.active_profile.clone());
        SavedPanelSettings {
            provider: None,
            model: None,
            chat_model: None,
            base_url: None,
            rules_file: diff_str(&self.rules_file, &base.rules_file),
            approval_policy: (self.approval_policy != approval_policy_name(base.approval_policy))
                .then(|| self.approval_policy.clone()),
            auto_context: (self.auto_context != base.auto_context).then_some(self.auto_context),
            auto_title: (self.auto_title != base.auto_title).then_some(self.auto_title),
            concise_chat: (self.concise_chat != base.concise_chat).then_some(self.concise_chat),
            agent_backend: (self.agent_backend != agent_backend_name(base.agent_backend))
                .then(|| self.agent_backend.clone()),
            acp_agent: {
                let agent = normalize_acp_agent_preset(&self.acp_agent);
                let base_agent = normalize_acp_agent_preset(&base.acp_agent);
                (agent != base_agent).then_some(agent)
            },
            acp_command: diff_str(&self.acp_command, &base.acp_command),
            acp_init_command: diff_str(&self.acp_init_command, &base.acp_init_command),
            context_size: (context_size != base.context_size)
                .then(|| context_size.as_str().to_owned()),
            template: (template != normalize_template(&base.template)).then_some(template),
            multiline: (multiline != base.multiline).then(|| multiline.as_str().to_owned()),
            debounce_ms: parse_debounce(&self.debounce_ms)
                .filter(|value| *value != base.debounce_ms),
            candidates: parse_candidates(&self.candidates)
                .filter(|value| *value != base.candidate_count),
            context_window: parse_context_window(&self.context_window)
                .filter(|value| *value != base.context_window),
            disabled_languages: (disabled_languages != base.disabled_languages)
                .then(|| join_languages(&disabled_languages)),
            config_file: diff_str(&self.config_file, &base.config_file),
            embedding_model: diff_str(&self.embedding_model, &base.embedding_model),
            embedding_base_url: (embedding_base_url != normalize_url(&base.embedding_base_url))
                .then_some(embedding_base_url),
            terminal_context: (self.terminal_context != base.terminal_context)
                .then_some(self.terminal_context),
            clipboard_context: (self.clipboard_context != base.clipboard_context)
                .then_some(self.clipboard_context),
            always_allow_tools: (always_allow_tools != base_always_allow_tools)
                .then_some(always_allow_tools),
            provider_profiles: profiles_differ.then(|| self.profiles.clone()),
            active_profile: active,
            mcp_disabled: None,
            acp_prefs: None,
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
    fn merges_picked_model_metadata_and_backfills_existing() {
        let existing = vec![
            ModelProfile {
                id: "group/a".into(),
                display_name: "group/a".into(),
                context_window: 0,
                max_output_tokens: 0,
                input_text: true,
                input_image: false,
                reasoning: false,
                reasoning_levels: vec![],
                reasoning_selected: None,
                supported_parameters: vec![],
            },
            ModelProfile {
                id: "custom".into(),
                display_name: "My Name".into(),
                context_window: 4096,
                max_output_tokens: 1024,
                input_text: true,
                input_image: false,
                reasoning: true,
                reasoning_levels: vec![ReasoningLevel::from_tier("medium")],
                reasoning_selected: Some("medium".into()),
                supported_parameters: vec!["tools".into()],
            },
        ];
        let picked = vec![
            ModelInfo {
                id: "group/a".into(),
                display_name: "Model A".into(),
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
            },
            ModelInfo {
                id: "custom".into(),
                display_name: "API Name".into(),
                context_window: 8192,
                max_output_tokens: 0,
                input_text: true,
                input_image: false,
                reasoning: false,
                reasoning_levels: vec![],
                supported_parameters: vec![],
            },
            ModelInfo {
                id: "new/b".into(),
                display_name: String::new(),
                context_window: 0,
                max_output_tokens: 2048,
                input_text: true,
                input_image: false,
                reasoning: true,
                reasoning_levels: vec![ReasoningLevel::from_tier("high")],
                supported_parameters: vec!["tools".into()],
            },
        ];
        let merged = merge_picked_models(&existing, &picked);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, "group/a");
        assert_eq!(merged[0].display_name, "Model A");
        assert_eq!(merged[0].context_window, 1_000_000);
        assert_eq!(merged[0].max_output_tokens, 393_216);
        assert!(merged[0].input_image);
        assert!(merged[0].reasoning);
        assert_eq!(
            merged[0].reasoning_levels,
            vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("high"),
                ReasoningLevel::from_tier("max"),
            ]
        );
        assert_eq!(
            merged[0].supported_parameters,
            vec!["tools", "tool_choice", "reasoning"]
        );
        // User display name is kept, API context window backfills, omitted max output stays.
        assert_eq!(merged[1].display_name, "My Name");
        assert_eq!(merged[1].context_window, 8192);
        assert_eq!(merged[1].max_output_tokens, 1024);
        assert!(merged[1].reasoning);
        assert_eq!(
            merged[1].reasoning_levels,
            vec![ReasoningLevel::from_tier("medium")]
        );
        assert_eq!(merged[1].reasoning_selected.as_deref(), Some("medium"));
        assert_eq!(merged[1].supported_parameters, vec!["tools"]);
        // New model falls back to its id and uses the API values.
        assert_eq!(merged[2].display_name, "new/b");
        assert_eq!(merged[2].max_output_tokens, 2048);
        assert_eq!(merged[2].context_window, 0);
        assert!(merged[2].input_text);
        assert!(!merged[2].input_image);
        assert!(merged[2].reasoning);
        assert_eq!(
            merged[2].reasoning_levels,
            vec![ReasoningLevel::from_tier("high")]
        );
        assert_eq!(merged[2].supported_parameters, vec!["tools"]);
    }

    #[test]
    fn applies_model_metadata_to_config_and_validates_reasoning_selection() {
        let profile = ProviderProfile {
            id: "p1".into(),
            name: "svc".into(),
            provider: "custom".into(),
            base_url: "http://localhost:1/v1".into(),
            chat_model: "m1".into(),
            completion_model: String::new(),
            models: vec![ModelProfile {
                id: "m1".into(),
                display_name: "Model One".into(),
                context_window: 128_000,
                max_output_tokens: 8192,
                input_text: false,
                input_image: true,
                reasoning: true,
                reasoning_levels: vec![
                    ReasoningLevel::from_tier("low"),
                    ReasoningLevel::from_tier("high"),
                ],
                reasoning_selected: Some("high".into()),
                supported_parameters: vec!["tools".into(), "reasoning".into()],
            }],
        };
        let mut config = PluginConfig::default();
        apply_profile_to_config(&profile, &mut config);
        assert_eq!(config.context_window, 128_000);
        assert_eq!(config.max_output_tokens, 8192);
        assert!(!config.input_text);
        assert!(config.input_image);
        assert_eq!(config.supported_parameters, vec!["tools", "reasoning"]);
        assert_eq!(config.reasoning_effort.as_deref(), Some("high"));
        assert!(config.supports_tools());

        let mut invalid = profile.clone();
        invalid.models[0].reasoning_selected = Some("max".into());
        let mut config = PluginConfig::default();
        apply_profile_to_config(&invalid, &mut config);
        assert_eq!(config.reasoning_effort, None);

        let mut disabled = profile;
        disabled.models[0].reasoning = false;
        let mut config = PluginConfig::default();
        apply_profile_to_config(&disabled, &mut config);
        assert_eq!(config.reasoning_effort, None);
    }

    #[test]
    fn parses_and_formats_metadata_tag_lists() {
        assert_eq!(
            parse_tag_list(" Low, HIGH, low ,  max "),
            vec!["low", "high", "max"]
        );
        assert!(parse_tag_list(" , ").is_empty());
        assert_eq!(
            format_tag_list(&["low".into(), "high".into(), "max".into()]),
            "low, high, max"
        );
    }

    #[test]
    fn reasoning_levels_support_legacy_strings_and_custom_api_values() {
        let legacy: ModelProfile = serde_json::from_value(serde_json::json!({
            "id": "m",
            "reasoning_levels": ["low", "high"]
        }))
        .unwrap();
        assert!(legacy.reasoning);
        assert_eq!(
            legacy.reasoning_levels,
            vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("high")
            ]
        );

        let custom: ModelProfile = serde_json::from_value(serde_json::json!({
            "id": "m",
            "reasoning": true,
            "reasoning_levels": [{"tier": "high", "api_value": "high-2025"}]
        }))
        .unwrap();
        assert!(custom.reasoning);
        assert_eq!(custom.reasoning_levels[0].tier, "high");
        assert_eq!(custom.reasoning_levels[0].api_value, "high-2025");

        let serialized = serde_json::to_string(&custom).unwrap();
        assert!(serialized.contains("\"api_value\":\"high-2025\""));

        let disabled: ModelProfile = serde_json::from_value(serde_json::json!({
            "id": "m",
            "reasoning": false,
            "reasoning_levels": [{"tier": "low", "api_value": "low"}]
        }))
        .unwrap();
        assert!(!disabled.reasoning);

        let options = reasoning_tier_options(&[ReasoningLevel::from_tier("ultra")]);
        assert!(options.contains(&"off".to_owned()));
        assert!(options.contains(&"xhigh".to_owned()));
        assert!(options.contains(&"ultra".to_owned()));
        assert!(options.ends_with(&["ultra".to_owned()]));
        assert_eq!(
            default_reasoning_levels(),
            vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("medium"),
                ReasoningLevel::from_tier("high"),
            ]
        );
    }

    #[test]
    fn diff_overrides_only_changed_fields_and_apply() {
        let base = PluginConfig::default();
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());

        let profile = &mut draft.profiles[0];
        profile.provider = "custom".into();
        profile.base_url = "http://127.0.0.1:1234/v1".into();
        profile.chat_model = "mock-model".into();
        profile.completion_model = "mock-model".into();
        profile.models[0].id = "mock-model".into();
        profile.models[0].display_name = "mock-model".into();
        draft.approval_policy = "auto".into();
        draft.auto_context = false;
        draft.agent_backend = "acp".into();
        draft.acp_command = "my-agent --acp".into();
        draft.acp_init_command = "fnm use 26".into();
        let overrides = draft.to_overrides(&base);
        assert!(overrides.provider_profiles.is_some());
        assert_eq!(overrides.active_profile.as_deref(), Some("p1"));
        assert_eq!(overrides.approval_policy.as_deref(), Some("auto"));
        assert_eq!(overrides.auto_context, Some(false));
        assert_eq!(overrides.agent_backend.as_deref(), Some("acp"));
        assert_eq!(overrides.acp_command.as_deref(), Some("my-agent --acp"));
        assert_eq!(overrides.acp_init_command.as_deref(), Some("fnm use 26"));
        assert!(overrides.provider.is_none());
        assert!(overrides.base_url.is_none());
        assert!(overrides.rules_file.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.provider, Provider::Custom);
        assert_eq!(merged.base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(merged.chat_model, "mock-model");
        assert_eq!(merged.model_override, "mock-model");
        assert_eq!(merged.approval_policy, ApprovalPolicy::Auto);
        assert!(!merged.auto_context);
        assert_eq!(merged.agent_backend, AgentBackend::Acp);
        assert_eq!(merged.acp_command, "my-agent --acp");
        assert_eq!(merged.acp_init_command, "fnm use 26");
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

    #[test]
    fn diff_saves_extended_fields_and_applies_consistently() {
        let base = PluginConfig::default();
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());

        draft.context_size = "large".into();
        draft.template = " Qwen-Coder ".into();
        draft.multiline = "always".into();
        draft.debounce_ms = "10".into();
        draft.candidates = "9".into();
        draft.context_window = "32768".into();
        draft.disabled_languages = " JSON, Markdown ".into();
        draft.config_file = " models.json ".into();
        draft.embedding_model = " nomic-embed-text ".into();
        draft.embedding_base_url = " http://localhost:11434/v1/ ".into();
        draft.terminal_context = false;
        draft.clipboard_context = true;

        let overrides = draft.to_overrides(&base);
        assert!(!overrides.is_empty());
        assert_eq!(overrides.context_size.as_deref(), Some("large"));
        assert_eq!(overrides.template.as_deref(), Some("qwen-coder"));
        assert_eq!(overrides.multiline.as_deref(), Some("always"));
        assert_eq!(overrides.debounce_ms, Some(50));
        assert_eq!(overrides.candidates, Some(4));
        assert_eq!(overrides.context_window, Some(32_768));
        assert_eq!(
            overrides.disabled_languages.as_deref(),
            Some("json, markdown")
        );
        assert_eq!(overrides.config_file.as_deref(), Some("models.json"));
        assert_eq!(
            overrides.embedding_model.as_deref(),
            Some("nomic-embed-text")
        );
        assert_eq!(
            overrides.embedding_base_url.as_deref(),
            Some("http://localhost:11434/v1")
        );
        assert_eq!(overrides.terminal_context, Some(false));
        assert_eq!(overrides.clipboard_context, Some(true));
        // Existing fields stay untouched when unchanged.
        assert!(overrides.provider.is_none());
        assert!(overrides.chat_model.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.context_size, ContextSize::Large);
        assert_eq!(merged.template, "qwen-coder");
        assert_eq!(merged.multiline, MultilineMode::Always);
        assert_eq!(merged.debounce_ms, 50);
        assert_eq!(merged.candidate_count, 4);
        assert_eq!(merged.context_window, 32_768);
        assert_eq!(merged.disabled_languages, vec!["json", "markdown"]);
        assert_eq!(merged.config_file, "models.json");
        assert_eq!(merged.embedding_model, "nomic-embed-text");
        assert_eq!(merged.embedding_base_url, "http://localhost:11434/v1");
        assert!(!merged.terminal_context);
        assert!(merged.clipboard_context);

        // Applying the saved draft directly onto config yields the same values.
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied, merged);
        // A roundtripped draft still reports no further differences.
        assert!(SettingsDraft::from_config(&applied)
            .to_overrides(&applied)
            .is_empty());
    }

    #[test]
    fn applied_config_keeps_untouched_extended_fields() {
        let base = PluginConfig::from_settings(&serde_json::json!({
            "template": "codestral",
            "contextSize": "compact",
            "multiline": "never",
            "debounceMs": 500,
            "candidates": 2,
            "contextWindow": 16384,
            "disabledLanguages": "markdown, json",
            "configFile": "base.json",
            "embeddingModel": "embed-a",
            "embeddingBaseUrl": "http://base/",
            "terminalContext": false,
            "clipboardContext": true
        }));
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());
        draft.candidates = "3".into();
        draft.clipboard_context = false;
        let overrides = draft.to_overrides(&base);
        assert_eq!(overrides.candidates, Some(3));
        assert_eq!(overrides.clipboard_context, Some(false));
        assert!(overrides.context_size.is_none());
        assert!(overrides.template.is_none());
        assert!(overrides.multiline.is_none());
        assert!(overrides.debounce_ms.is_none());
        assert!(overrides.context_window.is_none());
        assert!(overrides.disabled_languages.is_none());
        assert!(overrides.config_file.is_none());
        assert!(overrides.embedding_model.is_none());
        assert!(overrides.embedding_base_url.is_none());
        assert!(overrides.terminal_context.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(merged, applied);
        assert_eq!(merged.candidate_count, 3);
        assert!(!merged.clipboard_context);
        assert_eq!(merged.template, "codestral");
        assert_eq!(merged.debounce_ms, 500);
        assert_eq!(merged.context_window, 16_384);
    }

    #[test]
    fn clamps_enums_and_ranges_when_saving_and_applying() {
        let base = PluginConfig::from_settings(&serde_json::json!({ "candidates": 2 }));
        let mut draft = SettingsDraft::from_config(&base);
        draft.context_size = "nonsense".into();
        draft.multiline = "sometimes".into();
        draft.debounce_ms = "99999".into();
        draft.candidates = "0".into();
        draft.context_window = "not-a-number".into();
        let overrides = draft.to_overrides(&base);
        assert!(overrides.context_size.is_none());
        assert!(overrides.multiline.is_none());
        assert_eq!(overrides.debounce_ms, Some(3000));
        assert_eq!(overrides.candidates, Some(1));
        assert!(overrides.context_window.is_none());

        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied.context_size, ContextSize::Balanced);
        assert_eq!(applied.multiline, MultilineMode::Auto);
        assert_eq!(applied.debounce_ms, 3000);
        assert_eq!(applied.candidate_count, 1);
        assert_eq!(applied.context_window, 0);

        // Raw SavedPanelSettings values are clamped too.
        let raw = SavedPanelSettings {
            context_size: Some("LARGE".into()),
            multiline: Some("Never".into()),
            debounce_ms: Some(1),
            candidates: Some(99),
            context_window: Some(65_536),
            ..Default::default()
        };
        let mut config = base;
        raw.apply_to(&mut config);
        assert_eq!(config.context_size, ContextSize::Large);
        assert_eq!(config.multiline, MultilineMode::Never);
        assert_eq!(config.debounce_ms, 50);
        assert_eq!(config.candidate_count, 4);
        assert_eq!(config.context_window, 65_536);
    }

    #[test]
    fn extended_override_file_roundtrips() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_panel_ext_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let saved = SavedPanelSettings {
            context_size: Some("compact".into()),
            template: Some("deepseek".into()),
            multiline: Some("always".into()),
            debounce_ms: Some(750),
            candidates: Some(3),
            context_window: Some(131_072),
            disabled_languages: Some("markdown".into()),
            config_file: Some("cfg.json".into()),
            embedding_model: Some("embed".into()),
            embedding_base_url: Some("http://localhost:1234/v1".into()),
            terminal_context: Some(true),
            clipboard_context: Some(true),
            ..Default::default()
        };
        saved.save_to(&path).unwrap();
        assert_eq!(SavedPanelSettings::load_from(&path), Some(saved.clone()));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("context_window"), "{text}");
        assert!(text.contains("clipboard_context"), "{text}");
        assert!(!text.contains("provider"), "{text}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn always_allow_tools_diff_apply_and_clear() {
        let base = PluginConfig::from_settings(&serde_json::json!({
            "alwaysAllowTools": ["read_file", "run_command"]
        }));
        let mut draft = SettingsDraft::from_config(&base);
        assert_eq!(draft.always_allow_tools, "read_file, run_command");
        assert!(draft.to_overrides(&base).is_empty());

        // Whitespace or duplicate edits normalize to the same list and save nothing.
        draft.always_allow_tools = " read_file , run_command, READ_FILE ".into();
        assert!(draft.to_overrides(&base).is_empty());

        // Adding a tool saves only the normalized list.
        draft.always_allow_tools = " read_file , edit_file, BAD TOOL, edit_file ".into();
        let overrides = draft.to_overrides(&base);
        assert_eq!(
            overrides.always_allow_tools,
            Some(vec!["read_file".to_owned(), "edit_file".to_owned()])
        );
        assert!(overrides.provider.is_none());
        assert!(overrides.disabled_languages.is_none());
        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.always_allow_tools, vec!["read_file", "edit_file"]);
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied.always_allow_tools, merged.always_allow_tools);
        assert!(SettingsDraft::from_config(&merged)
            .to_overrides(&merged)
            .is_empty());

        // Clearing the text field stores an empty list override that clears the base.
        draft.always_allow_tools = "  ".into();
        let cleared = draft.to_overrides(&base);
        assert_eq!(cleared.always_allow_tools, Some(vec![]));
        let mut cleared_config = base.clone();
        cleared.apply_to(&mut cleared_config);
        assert!(cleared_config.always_allow_tools.is_empty());

        // An empty field against a base without tools saves no override.
        let base_empty = PluginConfig::default();
        let mut empty_draft = SettingsDraft::from_config(&base_empty);
        empty_draft.always_allow_tools = "".into();
        assert!(empty_draft
            .to_overrides(&base_empty)
            .always_allow_tools
            .is_none());
    }

    #[test]
    fn always_allow_tools_saved_settings_roundtrip() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_panel_always_allow_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let saved = SavedPanelSettings {
            always_allow_tools: Some(vec!["run_command".into(), "edit_file".into()]),
            ..Default::default()
        };
        assert!(!saved.is_empty());
        saved.save_to(&path).unwrap();
        assert_eq!(SavedPanelSettings::load_from(&path), Some(saved.clone()));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("always_allow_tools"), "{text}");
        let _ = fs::remove_file(&path);

        let mut config = PluginConfig::default();
        saved.apply_to(&mut config);
        assert_eq!(config.always_allow_tools, vec!["run_command", "edit_file"]);

        // An explicit empty list is persisted and clears the config.
        let empty = SavedPanelSettings {
            always_allow_tools: Some(vec![]),
            ..Default::default()
        };
        assert!(!empty.is_empty());
        let mut config = PluginConfig::from_settings(&serde_json::json!({
            "alwaysAllowTools": ["read_file"]
        }));
        empty.apply_to(&mut config);
        assert!(config.always_allow_tools.is_empty());

        // Saved entries are normalized on apply.
        let raw = SavedPanelSettings {
            always_allow_tools: Some(vec![
                " Run_Command ".into(),
                "bad tool".into(),
                "run_command".into(),
            ]),
            ..Default::default()
        };
        let mut config = PluginConfig::default();
        raw.apply_to(&mut config);
        assert_eq!(config.always_allow_tools, vec!["run_command"]);

        // A saved file without the field leaves the configured list untouched.
        let mut config = PluginConfig::from_settings(&serde_json::json!({
            "alwaysAllowTools": ["read_file"]
        }));
        SavedPanelSettings::default().apply_to(&mut config);
        assert_eq!(config.always_allow_tools, vec!["read_file"]);
    }
}
