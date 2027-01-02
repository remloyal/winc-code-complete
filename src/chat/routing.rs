//! ACP agent routing configuration: choose which external ACP agent handles a turn
//! manually, by suggestion, or automatically based on role/request.

use std::collections::BTreeMap;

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
    /// Per-route session model override applied before prompting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Per-route session mode override applied before prompting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Extra `session/set_config_option` overrides keyed by config option id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config_options: BTreeMap<String, serde_json::Value>,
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
            model: None,
            mode: None,
            config_options: BTreeMap::new(),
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
    let config_options = agent
        .config_options
        .iter()
        .filter(|(key, value)| !key.trim().is_empty() && !value.is_null())
        .map(|(key, value)| (key.trim().to_owned(), value.clone()))
        .collect();
    AcpRouteAgent {
        preset: normalize_preset(&agent.preset),
        label: trim_non_empty(&agent.label),
        roles: normalize_roles(&agent.roles),
        command: trim_non_empty(&agent.command),
        init_command: trim_non_empty(&agent.init_command),
        model: trim_non_empty(&agent.model),
        mode: trim_non_empty(&agent.mode),
        config_options,
        enabled: agent.enabled,
        is_default: agent.is_default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn route_agent_overrides_normalize_and_skip_nulls() {
        let mut agent = AcpRouteAgent::new("claude");
        agent.model = Some("  mock-model-2  ".to_owned());
        agent.mode = Some("   ".to_owned());
        agent.config_options = BTreeMap::from([
            (" fast ".to_owned(), json!(true)),
            ("empty".to_owned(), Value::Null),
            ("  ".to_owned(), json!("ignored")),
        ]);
        let normalized = AcpRoutingConfig {
            mode: RoutingMode::Auto,
            decision_model: None,
            agents: vec![agent],
        }
        .normalized();
        let agent = &normalized.agents[0];
        assert_eq!(agent.model.as_deref(), Some("mock-model-2"));
        assert_eq!(agent.mode, None);
        assert_eq!(agent.config_options.len(), 1);
        assert_eq!(agent.config_options.get("fast"), Some(&json!(true)));

        // Empty overrides are omitted from serialized config and default when missing.
        let empty = AcpRouteAgent::default();
        let value = serde_json::to_value(&empty).unwrap();
        assert!(value.get("model").is_none());
        assert!(value.get("mode").is_none());
        assert!(value.get("config_options").is_none());
        let decoded: AcpRouteAgent = serde_json::from_value(json!({"preset": "codex"})).unwrap();
        assert_eq!(decoded.model, None);
        assert!(decoded.config_options.is_empty());
    }
}
