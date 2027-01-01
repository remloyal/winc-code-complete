use serde::{Deserialize, Serialize};

use crate::config::{AgentBackend, AgentEngine, ApprovalPolicy};

pub const PROVIDER_VALUES: &[&str] = &["deepseek", "codestral", "ollama", "custom", "anthropic"];
pub const APPROVAL_VALUES: &[&str] = &["ask", "edits", "auto"];
pub const BACKEND_VALUES: &[&str] = &["builtin", "acp"];
pub const ENGINE_VALUES: &[&str] = &["builtin", "rig"];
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

pub fn agent_engine_name(engine: AgentEngine) -> &'static str {
    engine.as_str()
}

pub fn value_index(values: &[&str], value: &str) -> usize {
    values
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(value.trim()))
        .unwrap_or(0)
}
