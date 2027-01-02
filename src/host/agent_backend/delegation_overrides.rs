//! Pure route launch-command resolution and session override request building, plus the
//! blocking session-setup runner that applies overrides before `session/prompt`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::acp::{ConfigOption, ConfigOptionKind, Incoming};
use crate::autocomplete::WorkerEvent;
use crate::chat::routing::AcpRouteAgent;
use crate::config::{normalize_acp_agent_preset, PluginConfig};
use crate::{log_debug, log_warn};

/// Synthetic notification method sent over `WorkerEvent::DelegatedAcp` so the setup thread
/// can append step lines to the task card on the Engine thread without new WorkerEvent types.
pub(super) const STEP_METHOD: &str = "winc/delegated_step";

pub(super) fn send_step_event(
    tx: &UnboundedSender<WorkerEvent>,
    tab_id: u64,
    task_id: u64,
    line: &str,
) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    let _ = tx.send(WorkerEvent::DelegatedAcp {
        tab_id,
        task_id,
        incoming: Incoming::Notification {
            method: STEP_METHOD.to_owned(),
            params: json!({ "line": line }),
        },
    });
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct RouteOverrides {
    pub model: Option<String>,
    pub mode: Option<String>,
    pub config_options: BTreeMap<String, Value>,
}

impl RouteOverrides {
    pub fn from_route(route: &AcpRouteAgent) -> Self {
        Self {
            model: route
                .model
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            mode: route
                .mode
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            config_options: route.config_options.clone(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.mode.is_none() && self.config_options.is_empty()
    }
}

/// Applies `route.command` and `route.init_command` to the launch config.
/// A non-empty command override forces `acp_agent = "custom"` so `acp_command_line()`
/// uses `acp_command` instead of the preset's npx command. Display names still use
/// `route.display_name()` (label/preset) via the caller.
pub(super) fn apply_route_launch(config: &mut PluginConfig, route: &AcpRouteAgent) {
    config.acp_agent = normalize_acp_agent_preset(&route.preset);
    if let Some(command) = route
        .command
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        config.acp_agent = "custom".to_owned();
        config.acp_command = command.to_owned();
    }
    if let Some(init) = route
        .init_command
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        config.acp_init_command = init.to_owned();
    }
}

/// One session configuration request (`method` + JSON params) to run before prompting.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum OverrideRequest {
    ConfigOption { id: String, value: Value },
    SetModel { model_id: String },
    SetMode { mode_id: String },
}

impl OverrideRequest {
    pub fn method(&self) -> &'static str {
        match self {
            Self::ConfigOption { .. } => "session/set_config_option",
            Self::SetModel { .. } => "session/set_model",
            Self::SetMode { .. } => "session/set_mode",
        }
    }

    pub fn params(&self, session_id: &str) -> Value {
        match self {
            Self::ConfigOption { id, value } => {
                crate::acp::session_set_config_option_params(session_id, id, value)
            }
            Self::SetModel { model_id } => {
                json!({ "sessionId": session_id, "modelId": model_id })
            }
            Self::SetMode { mode_id } => {
                crate::acp::session_set_mode_params(session_id, mode_id)
            }
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::ConfigOption { id, value } => {
                format!("{id}={}", value_display(value))
            }
            Self::SetModel { model_id } => format!("model={model_id}"),
            Self::SetMode { mode_id } => format!("mode={mode_id}"),
        }
    }
}

fn value_display(value: &Value) -> String {
    match value.as_str() {
        Some(text) => text.to_owned(),
        None => value.to_string(),
    }
}

/// Builds the ordered override requests for a freshly created session:
/// 1. model (config option id/category `model` if present, else `session/set_model`);
/// 2. mode (config option id/category `mode` if present, else `session/set_mode`);
/// 3. extra `config_options` entries in sorted key order (nulls skipped).
pub(super) fn build_route_override_requests(
    session_options: &[ConfigOption],
    model: Option<&str>,
    mode: Option<&str>,
    config_options: &BTreeMap<String, Value>,
) -> Vec<OverrideRequest> {
    let mut out = Vec::new();
    if let Some(model) = model.map(str::trim).filter(|value| !value.is_empty()) {
        let found = session_options.iter().find(|option| {
            option.id == "model" || option.category.as_deref() == Some("model")
        });
        match found {
            Some(option) => out.push(OverrideRequest::ConfigOption {
                id: option.id.clone(),
                value: Value::String(model.to_owned()),
            }),
            None => out.push(OverrideRequest::SetModel {
                model_id: model.to_owned(),
            }),
        }
    }
    if let Some(mode) = mode.map(str::trim).filter(|value| !value.is_empty()) {
        let found = session_options.iter().find(|option| {
            option.id == "mode" || option.category.as_deref() == Some("mode")
        });
        match found {
            Some(option) => out.push(OverrideRequest::ConfigOption {
                id: option.id.clone(),
                value: Value::String(mode.to_owned()),
            }),
            None => out.push(OverrideRequest::SetMode {
                mode_id: mode.to_owned(),
            }),
        }
    }
    for (key, raw_value) in config_options {
        let key = key.trim();
        if key.is_empty() || raw_value.is_null() {
            continue;
        }
        let option = session_options.iter().find(|option| option.id == key);
        let is_boolean = raw_value.is_boolean()
            || option.is_some_and(|opt| matches!(opt.kind, ConfigOptionKind::Boolean));
        let value = if is_boolean {
            raw_value
                .as_bool()
                .or_else(|| {
                    raw_value
                        .as_str()
                        .and_then(|text| text.trim().to_ascii_lowercase().parse::<bool>().ok())
                })
                .map(Value::Bool)
                .unwrap_or_else(|| raw_value.clone())
        } else {
            Value::String(value_display(raw_value))
        };
        out.push(OverrideRequest::ConfigOption {
            id: key.to_owned(),
            value,
        });
    }
    out
}

/// Applies overrides sequentially on the setup thread after `session/new` and before
/// `session/prompt`. Individual failures are reported as warning step lines and never
/// abort the task.
pub(super) fn apply_route_overrides(
    conn: &Arc<crate::acp::Connection>,
    session_id: &str,
    created: &Value,
    overrides: &RouteOverrides,
    timeout: Duration,
    emit: &dyn Fn(String),
) {
    if overrides.is_empty() {
        return;
    }
    let session_options = crate::acp::config_options(&created["configOptions"]);
    let requests = build_route_override_requests(
        &session_options,
        overrides.model.as_deref(),
        overrides.mode.as_deref(),
        &overrides.config_options,
    );
    let mut applied = Vec::new();
    for request in &requests {
        let summary = request.summary();
        match conn.request_timeout(request.method(), request.params(session_id), timeout) {
            Ok(_) => {
                log_debug!("delegated route override applied: {summary}");
                applied.push(summary);
            }
            Err(err) => {
                log_warn!("delegated route override failed ({summary}): {}", err.message);
                emit(format!("options warning: {summary} failed ({})", err.message));
            }
        }
    }
    if !applied.is_empty() {
        emit(format!("options: {}", applied.join(", ")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_command_override_forces_custom_and_keeps_init_command() {
        let mut config = PluginConfig {
            acp_agent: "codex".to_owned(),
            acp_command: "old-command".to_owned(),
            acp_init_command: String::new(),
            ..Default::default()
        };
        let mut route = AcpRouteAgent::new("claude");
        route.label = Some("My Reviewer".to_owned());
        route.command = Some("  npx -y custom-acp --stdio  ".to_owned());
        route.init_command = Some("  custom-env run -- {command} --extra  ".to_owned());
        apply_route_launch(&mut config, &route);

        assert_eq!(config.acp_agent, "custom");
        assert_eq!(config.acp_command, "npx -y custom-acp --stdio");
        assert_eq!(
            config.acp_command_line().as_deref(),
            Some("npx -y custom-acp --stdio")
        );
        assert_eq!(
            config.acp_launch_line("npx -y custom-acp --stdio").as_deref(),
            Some("custom-env run -- npx -y custom-acp --stdio --extra")
        );
        // Display name still comes from label/preset, not the overridden command.
        assert_eq!(route.display_name(), "My Reviewer");

        // Init command without `{command}` is prepended with `&&`.
        route.init_command = Some("custom-env run".to_owned());
        apply_route_launch(&mut config, &route);
        assert_eq!(
            config
                .acp_launch_line(&config.acp_command_line().unwrap())
                .as_deref(),
            Some("custom-env run && npx -y custom-acp --stdio")
        );
    }

    #[test]
    fn empty_command_override_keeps_preset_command() {
        let mut config = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: "npx custom-acp".to_owned(),
            ..Default::default()
        };
        let mut route = AcpRouteAgent::new("claude");
        route.command = Some("   ".to_owned());
        apply_route_launch(&mut config, &route);
        assert_eq!(config.acp_agent, "claude");
        let resolved = config.acp_command_line().unwrap();
        assert_ne!(resolved, "npx custom-acp");
        assert!(resolved.contains("claude"), "{resolved}");
    }

    #[test]
    fn override_builder_prefers_config_options_and_falls_back_to_methods() {
        let session_options = crate::acp::config_options(&json!([
            {
                "id": "model", "name": "Model", "category": "model", "type": "select",
                "currentValue": "mock-model-1",
                "options": [{"value": "mock-model-1"}, {"value": "mock-model-2"}]
            },
            {
                "id": "fast", "name": "Fast", "type": "boolean", "currentValue": false
            }
        ]));
        let extras = BTreeMap::from([
            ("verbosity".to_owned(), json!("high")),
            ("fast".to_owned(), json!("true")),
            ("skipped".to_owned(), Value::Null),
        ]);
        let requests = build_route_override_requests(
            &session_options,
            Some(" mock-model-2 "),
            Some("architect"),
            &extras,
        );
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[0].method(), "session/set_config_option");
        assert_eq!(
            requests[0].params("s1"),
            json!({"sessionId": "s1", "configId": "model", "value": "mock-model-2"})
        );
        // No `mode` config option exposed by the session -> session/set_mode fallback.
        assert_eq!(requests[1].method(), "session/set_mode");
        assert_eq!(
            requests[1].params("s1"),
            json!({"sessionId": "s1", "modeId": "architect"})
        );
        // Remaining keys follow BTreeMap sorted order: "fast" then "verbosity".
        assert_eq!(
            requests[2].params("s1"),
            json!({"sessionId": "s1", "configId": "fast", "value": true, "type": "boolean"})
        );
        assert_eq!(
            requests[3].params("s1"),
            json!({"sessionId": "s1", "configId": "verbosity", "value": "high"})
        );

        // With a mode config option (category `mode`) and no model config option:
        // model falls back to session/set_model, mode uses set_config_option.
        let options_no_model = crate::acp::config_options(&json!([
            {
                "id": "agent_mode", "name": "Mode", "category": "mode", "type": "select",
                "currentValue": "code",
                "options": [{"value": "code"}, {"value": "architect"}]
            }
        ]));
        let requests = build_route_override_requests(
            &options_no_model,
            Some("gpt-x"),
            Some("architect"),
            &BTreeMap::new(),
        );
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method(), "session/set_model");
        assert_eq!(
            requests[0].params("s2"),
            json!({"sessionId": "s2", "modelId": "gpt-x"})
        );
        assert_eq!(requests[1].method(), "session/set_config_option");
        assert_eq!(
            requests[1].params("s2"),
            json!({"sessionId": "s2", "configId": "agent_mode", "value": "architect"})
        );

        assert!(build_route_override_requests(&[], None, None, &BTreeMap::new()).is_empty());
    }
}
