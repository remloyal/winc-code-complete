use crate::config::{
    format_always_allow_tools, normalize_acp_agent_preset, normalize_always_allow_list,
    parse_always_allow_tools, AgentBackend, ApprovalPolicy, ContextSize, MultilineMode,
    PluginConfig,
};

use super::{
    model::{agent_backend_name, approval_policy_name},
    profiles::{apply_profile_to_config, default_provider_profiles, normalize_url, ProviderProfile},
    storage::SavedPanelSettings,
};
use crate::chat::routing::AcpRoutingConfig;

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
    pub prompt_caching: bool,
    pub agent_backend: String,
    pub acp_agent: String,
    pub acp_command: String,
    pub acp_init_command: String,
    pub acp_system_prompt: String,
    pub acp_system_prompt_mode: String,
    pub prompt_cache_key: String,
    pub prompt_cache_retention: String,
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
    pub routing: AcpRoutingConfig,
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
            prompt_caching: config.prompt_caching,
            agent_backend: agent_backend_name(config.agent_backend).to_owned(),
            acp_agent: normalize_acp_agent_preset(&config.acp_agent),
            acp_command: config.acp_command.clone(),
            acp_init_command: config.acp_init_command.clone(),
            acp_system_prompt: config.acp_system_prompt.clone(),
            acp_system_prompt_mode: if config.acp_system_prompt_mode == "override" {
                "override".to_owned()
            } else {
                "append".to_owned()
            },
            prompt_cache_key: config.prompt_cache_key.clone(),
            prompt_cache_retention: config.prompt_cache_retention.clone(),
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
            routing: saved
                .and_then(|saved| saved.acp_routing.clone())
                .unwrap_or_default()
                .normalized(),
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
        config.prompt_caching = self.prompt_caching;
        config.agent_backend = AgentBackend::parse(&self.agent_backend);
        config.acp_agent = normalize_acp_agent_preset(&self.acp_agent);
        config.acp_command = self.acp_command.trim().to_owned();
        config.acp_init_command = self.acp_init_command.trim().to_owned();
        config.acp_system_prompt = self.acp_system_prompt.clone();
        config.acp_system_prompt_mode = if self.acp_system_prompt_mode.trim().eq_ignore_ascii_case("override") {
            "override".to_owned()
        } else {
            "append".to_owned()
        };
        config.prompt_cache_key = self.prompt_cache_key.trim().to_owned();
        config.prompt_cache_retention = match self.prompt_cache_retention.trim().to_ascii_lowercase().as_str() {
            "in_memory" => "in_memory".to_owned(),
            "24h" => "24h".to_owned(),
            _ => String::new(),
        };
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
        let routing = self.routing.normalized();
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
            prompt_caching: (self.prompt_caching != base.prompt_caching)
                .then_some(self.prompt_caching),
            agent_backend: (self.agent_backend != agent_backend_name(base.agent_backend))
                .then(|| self.agent_backend.clone()),
            acp_agent: {
                let agent = normalize_acp_agent_preset(&self.acp_agent);
                let base_agent = normalize_acp_agent_preset(&base.acp_agent);
                (agent != base_agent).then_some(agent)
            },
            acp_command: diff_str(&self.acp_command, &base.acp_command),
            acp_init_command: diff_str(&self.acp_init_command, &base.acp_init_command),
            acp_system_prompt: (self.acp_system_prompt != base.acp_system_prompt)
                .then(|| self.acp_system_prompt.clone()),
            acp_system_prompt_mode: (self.acp_system_prompt_mode
                != if base.acp_system_prompt_mode == "override" { "override" } else { "append" })
                .then(|| self.acp_system_prompt_mode.clone()),
            prompt_cache_key: diff_str(&self.prompt_cache_key, &base.prompt_cache_key),
            prompt_cache_retention: diff_str(&self.prompt_cache_retention, &base.prompt_cache_retention),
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
            mcp_disabled_tools: None,
            acp_prefs: None,
            acp_routing: (routing != AcpRoutingConfig::default()).then_some(routing),
        }
    }
}

pub(super) fn normalize_template(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "auto".to_owned()
    } else {
        trimmed
    }
}

pub(super) fn parse_languages(raw: &str) -> Vec<String> {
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
