//! ACP agent routing configuration: choose which external ACP agent handles a turn
//! manually, by suggestion, or automatically based on role/request.

use serde::{Deserialize, Serialize};

use crate::config::normalize_acp_agent_preset;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutingMode {
    Manual,
    #[default]
    Suggest,
    Auto,
}

impl RoutingMode {
    /// Parses `manual`, `suggest` or `auto` (case-insensitive); unknown values fall back to Suggest.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" => Self::Manual,
            "auto" => Self::Auto,
            _ => Self::Suggest,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Suggest => "suggest",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpRouteAgent {
    pub preset: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub roles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init_command: Option<String>,
    pub enabled: bool,
    pub is_default: bool,
}

impl Default for AcpRouteAgent {
    fn default() -> Self {
        Self {
            preset: "claude".to_owned(),
            label: None,
            roles: Vec::new(),
            command: None,
            init_command: None,
            enabled: true,
            is_default: false,
        }
    }
}

impl AcpRouteAgent {
    pub fn new(preset: impl Into<String>) -> Self {
        Self {
            preset: normalize_preset(&preset.into()),
            ..Self::default()
        }
    }

    /// Trimmed non-empty label, falling back to the preset key.
    pub fn display_name(&self) -> String {
        self.label
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| self.preset.trim().to_owned())
    }

    /// Case-insensitive match against the preset (accepting aliases) or the label.
    pub fn matches(&self, query: &str) -> bool {
        let raw = query.trim();
        if raw.is_empty() {
            return false;
        }
        let normalized = normalize_preset(raw);
        normalize_preset(&self.preset) == normalized
            || self
                .label
                .as_deref()
                .map(str::trim)
                .is_some_and(|label| !label.is_empty() && label.eq_ignore_ascii_case(raw))
    }

    /// Case-insensitive role match.
    pub fn has_role(&self, role: &str) -> bool {
        let role = role.trim();
        !role.is_empty()
            && self
                .roles
                .iter()
                .any(|candidate| candidate.trim().eq_ignore_ascii_case(role))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcpRoutingConfig {
    pub mode: RoutingMode,
    /// Model used for automatic routing decisions; `None`/empty disables it,
    /// otherwise `active` or a provider profile id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_model: Option<String>,
    pub agents: Vec<AcpRouteAgent>,
}

impl Default for AcpRoutingConfig {
    fn default() -> Self {
        Self {
            mode: RoutingMode::Suggest,
            decision_model: None,
            agents: Vec::new(),
        }
    }
}

impl AcpRoutingConfig {
    pub fn enabled_agents(&self) -> Vec<&AcpRouteAgent> {
        self.agents.iter().filter(|agent| agent.enabled).collect()
    }

    pub fn has_configured_agents(&self) -> bool {
        self.agents.iter().any(|agent| agent.enabled)
    }

    /// First enabled default agent, else the first enabled agent.
    pub fn default_agent(&self) -> Option<&AcpRouteAgent> {
        let enabled = self.enabled_agents();
        enabled
            .iter()
            .copied()
            .find(|agent| agent.is_default)
            .or_else(|| enabled.first().copied())
    }

    /// Priority: explicit requested agent matching an enabled entry, then role match
    /// (default agent first), then the default agent.
    pub fn resolve(
        &self,
        requested_agent: Option<&str>,
        role: Option<&str>,
    ) -> Option<&AcpRouteAgent> {
        let enabled = self.enabled_agents();
        if let Some(requested) = requested_agent {
            if let Some(agent) = enabled.iter().copied().find(|agent| agent.matches(requested)) {
                return Some(agent);
            }
        }
        if let Some(role) = role {
            if let Some(agent) = enabled
                .iter()
                .copied()
                .find(|agent| agent.is_default && agent.has_role(role))
                .or_else(|| {
                    enabled
                        .iter()
                        .copied()
                        .find(|agent| agent.has_role(role))
                })
            {
                return Some(agent);
            }
        }
        self.default_agent()
    }

    /// Normalizes presets, roles, labels and commands. All agents are preserved.
    pub fn normalized(&self) -> Self {
        Self {
            mode: self.mode,
            decision_model: trim_non_empty(&self.decision_model),
            agents: self.agents.iter().map(normalize_agent).collect(),
        }
    }
}

/// Comma-separated role list: trimmed, lowercased, empty entries removed, de-duplicated.
pub fn parse_roles(raw: &str) -> Vec<String> {
    let mut roles = Vec::new();
    for part in raw.split(',') {
        let role = part.trim().to_ascii_lowercase();
        if !role.is_empty() && !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles
}

pub fn join_roles(roles: &[String]) -> String {
    roles.join(", ")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteSuggestion {
    /// Query string accepted by routing resolution (usually the entry label or preset).
    pub agent: String,
    /// Human-readable target label shown on the suggestion card.
    pub label: String,
    pub role: Option<String>,
    pub reason: String,
}

fn normalize_preset(raw: &str) -> String {
    let normalized = normalize_acp_agent_preset(raw);
    if normalized.is_empty() {
        "claude".to_owned()
    } else {
        normalized
    }
}

fn trim_non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn normalize_roles(roles: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for role in roles {
        let role = role.trim().to_ascii_lowercase();
        if !role.is_empty() && !out.contains(&role) {
            out.push(role);
        }
    }
    out
}

fn normalize_agent(agent: &AcpRouteAgent) -> AcpRouteAgent {
    AcpRouteAgent {
        preset: normalize_preset(&agent.preset),
        label: trim_non_empty(&agent.label),
        roles: normalize_roles(&agent.roles),
        command: trim_non_empty(&agent.command),
        init_command: trim_non_empty(&agent.init_command),
        enabled: agent.enabled,
        is_default: agent.is_default,
    }
}
