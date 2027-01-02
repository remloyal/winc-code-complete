use serde_json::{json, Value};

use super::super::types::INVALID_PARAMS;
use super::Mock;

pub(super) fn handle(mock: &mut Mock<'_>, method: &str, id: &Value, params: &Value) {
    match method {
        "initialize" => initialize(mock, id, params),
        "session/new" => session_new(mock, id, params),
        "session/set_mode" => set_mode(mock, id, params),
        "session/set_config_option" => set_config_option(mock, id, params),
        "session/list" => list_sessions(mock, id, params),
        "session/load" | "session/resume" => load_or_resume(mock, method, id, params),
        "session/close" | "session/delete" => close_or_delete(mock, method, id, params),
        "session/fork" => fork(mock, id, params),
        "session/status" => session_status(mock, id, params),
        "session/set_title" => set_title(mock, id, params),
        "session/options" => options(mock, id, params),
        "session/archive" => archive(mock, id, params),
        "session/unarchive" => unarchive(mock, id, params),
        "session/cancel" => cancel(mock, id, params),
        _ => {}
    }
}

fn modes_payload(current: &str) -> Value {
    json!({
        "currentModeId": current,
        "availableModes": [
            { "id": "ask", "name": "Ask", "description": "Ask before acting" },
            { "id": "code", "name": "Code", "description": "Edit files directly" }
        ]
    })
}

pub(super) fn config_payload(model: &str, verbosity: &str, fast: bool) -> Value {
    let many_models = std::env::var("WINC_ACP_MOCK_MANY_MODELS")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let models: Vec<Value> = if many_models {
        (1..=40)
            .map(|number| {
                json!({
                    "value": format!("mock-model-{number}"),
                    "name": format!("Mock Model {number}"),
                    "description": format!("Generated model {number}")
                })
            })
            .collect()
    } else {
        vec![
            json!({ "value": "mock-model-1", "name": "Mock Model 1", "description": "Fast model" }),
            json!({ "value": "mock-model-2", "name": "Mock Model 2", "description": "Smart model" }),
        ]
    };
    json!([
        {
            "id": "model",
            "name": "Model",
            "description": "Model used by the agent",
            "category": "model",
            "type": "select",
            "currentValue": model,
            "options": models
        },
        {
            "id": "verbosity",
            "name": "Verbosity",
            "category": "behavior",
            "type": "select",
            "currentValue": verbosity,
            "options": [
                { "value": "low", "name": "Low" },
                { "value": "high", "name": "High" }
            ]
        },
        {
            "id": "fast",
            "name": "Fast mode",
            "description": "Prefer faster responses",
            "category": "behavior",
            "type": "boolean",
            "currentValue": fast
        }
    ])
}

fn mcp_servers_present(params: &Value) -> bool {
    params
        .get("mcpServers")
        .and_then(Value::as_array)
        .is_some_and(|servers| !servers.is_empty())
}

fn initialize(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("initialize: {params}"));
    if mock.hang_init {
        mock.log("initialize hang");
        return;
    }
    let result = json!({
        "protocolVersion": mock.protocol_version.clone(),
        "agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": {
                "list": {},
                "resume": mock.resume_capability.clone(),
                "close": {},
                "delete": {},
                "fork": {},
                "additionalDirectories": {},
                "status": mock.status_capability.clone(),
                "title": mock.title_capability.clone(),
                "systemPrompt": mock.system_prompt_capability.clone(),
                "options": mock.options_capability.clone(),
                "archive": mock.archive_cap.clone()
            },
            "promptCapabilities": { "image": true, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": false, "acp": mock.mcp_acp },
            "providers": mock.providers_capability.clone(),
            "auth": mock.auth_capability.clone(),
            "quota": mock.quota_capability.clone()
        },
        "authMethods": if mock.terminal_auth {
            json!([
                {
                    "id": "mock-terminal-login",
                    "name": "Mock terminal login",
                    "description": "Sign in from a terminal",
                    "type": "terminal",
                    "args": ["--terminal-login"],
                    "env": { "WINC_ACP_MOCK_LOGIN": "1" }
                }
            ])
        } else {
            json!([
                { "id": "mock-auth", "name": "Mock login", "description": "Mock sign-in" }
            ])
        }
    });
    mock.reply(id, result);
}

fn session_new(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    if let Some(dir) = params.get("cwd").and_then(Value::as_str) {
        mock.cwd = dir.to_owned();
    }
    mock.log(&format!("session/new: {params}"));
    if !mock.authenticated && !mock.auth_marker.is_file() {
        mock.log("session/new auth required");
        mock.error_reply(id, -32000, "Authentication required");
        return;
    }
    if mock.fail_mcp && mcp_servers_present(params) {
        mock.log("session/new mcp servers rejected");
        mock.error_reply(
            id,
            INVALID_PARAMS,
            "MCP servers are not supported by the mock agent",
        );
        return;
    }
    mock.session = "mock-session-1".to_owned();
    let result = json!({
        "sessionId": mock.session,
        "modes": modes_payload(&mock.mode_current),
        "configOptions": config_payload(&mock.model_current, &mock.verbosity_current, mock.fast_current)
    });
    mock.reply(id, result);
}

fn set_mode(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("set_mode: {params}"));
    if mock.fail_control {
        mock.log("set_mode failed");
        mock.error_reply(id, -32000, "Mock control request failed");
        return;
    }
    if let Some(mode) = params.get("modeId").and_then(Value::as_str) {
        mock.mode_current = mode.to_owned();
    }
    let session = mock.session.clone();
    let current = mock.mode_current.clone();
    mock.update(
        &session,
        json!({ "sessionUpdate": "current_mode_update", "currentModeId": current }),
    );
    mock.reply(id, json!({}));
}

fn set_config_option(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("set_config_option: {params}"));
    if mock.fail_control {
        mock.log("set_config_option failed");
        mock.error_reply(id, -32000, "Mock control request failed");
        return;
    }
    if let (Some(config_id), Some(value)) = (
        params.get("configId").and_then(Value::as_str),
        params.get("value"),
    ) {
        if config_id == "model" {
            if let Some(value) = value.as_str() {
                mock.model_current = value.to_owned();
            }
        } else if config_id == "verbosity" {
            if let Some(value) = value.as_str() {
                mock.verbosity_current = value.to_owned();
            }
        } else if config_id == "fast" {
            if let Some(value) = value.as_bool() {
                mock.fast_current = value;
            }
        }
    }
    let result = json!({
        "configOptions": config_payload(&mock.model_current, &mock.verbosity_current, mock.fast_current)
    });
    mock.reply(id, result);
}

fn list_sessions(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/list: {params}"));
    let many_sessions = std::env::var("WINC_ACP_MOCK_MANY_SESSIONS")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let include_archived = params.get("archived").and_then(Value::as_str) == Some("include");
    let session = mock.session.clone();
    let cwd = mock.cwd.clone();
    let mut entries: Vec<(String, String, String)> = Vec::new();
    if many_sessions {
        entries.push((
            session.clone(),
            "Alpha Session".to_owned(),
            "2026-01-03T00:00:00Z".to_owned(),
        ));
        entries.push((
            "mock-session-2".to_owned(),
            "Beta Session".to_owned(),
            "2026-01-02T00:00:00Z".to_owned(),
        ));
        entries.push((
            "mock-session-3".to_owned(),
            "Gamma Session".to_owned(),
            "2026-01-01T00:00:00Z".to_owned(),
        ));
    } else {
        entries.push((
            session.clone(),
            "Mock session".to_owned(),
            "2026-01-01T00:00:00Z".to_owned(),
        ));
    }
    if mock.archive_capability
        && !entries
            .iter()
            .any(|(id, _, _)| id == "mock-session-archived")
    {
        entries.push((
            "mock-session-archived".to_owned(),
            "Archived Session".to_owned(),
            "2025-12-31T00:00:00Z".to_owned(),
        ));
    }
    let sessions: Vec<Value> = entries
        .into_iter()
        .filter_map(|(id, title, updated)| {
            let archived = mock.archived_sessions.contains(&id);
            if archived && !include_archived {
                return None;
            }
            let mut entry = json!({
                "sessionId": id,
                "cwd": cwd,
                "title": title,
                "updatedAt": updated
            });
            if archived {
                entry["archived"] = json!(true);
            }
            Some(entry)
        })
        .collect();
    let result = json!({
        "sessions": sessions,
        "nextCursor": null
    });
    mock.reply(id, result);
}

fn load_or_resume(mock: &mut Mock<'_>, method: &str, id: &Value, params: &Value) {
    mock.log(&format!("{method}: {params}"));
    if mock.fail_mcp && mcp_servers_present(params) {
        mock.log(&format!("{method} mcp servers rejected"));
        mock.error_reply(
            id,
            INVALID_PARAMS,
            "MCP servers are not supported by the mock agent",
        );
        return;
    }
    if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
        mock.session = s.to_owned();
    }
    let session = mock.session.clone();
    if method == "session/load" {
        mock.update(
            &session,
            json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "Previous question" }
            }),
        );
        mock.update(
            &session,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Replayed session." }
            }),
        );
    }
    if mock.reset_config_on_reopen {
        mock.model_current = "mock-model-1".to_owned();
        mock.verbosity_current = "low".to_owned();
        mock.fast_current = false;
    }
    let result = json!({
        "sessionId": session,
        "modes": modes_payload(&mock.mode_current),
        "configOptions": config_payload(&mock.model_current, &mock.verbosity_current, mock.fast_current)
    });
    mock.reply(id, result);
}

fn close_or_delete(mock: &mut Mock<'_>, method: &str, id: &Value, params: &Value) {
    mock.log(&format!("{method}: {params}"));
    mock.reply(id, json!({}));
}

fn fork(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/fork: {params}"));
    if mock.fail_mcp && mcp_servers_present(params) {
        mock.log("session/fork mcp servers rejected");
        mock.error_reply(
            id,
            INVALID_PARAMS,
            "MCP servers are not supported by the mock agent",
        );
        return;
    }
    let forked = "mock-session-forked".to_owned();
    mock.session = forked.clone();
    let result = json!({
        "sessionId": forked,
        "modes": modes_payload(&mock.mode_current),
        "configOptions": config_payload(&mock.model_current, &mock.verbosity_current, mock.fast_current)
    });
    mock.reply(id, result);
}

fn session_status(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/status: {params}"));
    match mock.session_status_mode.as_deref() {
        Some("notfound") | Some("not_found") | Some("unknown") | Some("missing") => {
            mock.error_reply(id, -32002, "Session not found");
        }
        Some(status) => {
            let status = status.to_owned();
            mock.reply(id, json!({ "status": status }));
        }
        None => mock.reply(id, json!({ "status": "saved" })),
    }
}

fn set_title(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/set_title: {params}"));
    mock.reply(id, json!({}));
}

fn options(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/options: {params}"));
    let result = json!({
        "modes": modes_payload(&mock.mode_current),
        "configOptions": config_payload(&mock.model_current, &mock.verbosity_current, mock.fast_current)
    });
    mock.reply(id, result);
}

fn archive(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/archive: {params}"));
    if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
        mock.archived_sessions.insert(session_id.to_owned());
    }
    mock.reply(id, json!({}));
}

fn unarchive(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    mock.log(&format!("session/unarchive: {params}"));
    if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
        mock.archived_sessions.remove(session_id);
    }
    mock.reply(id, json!({}));
}

fn cancel(mock: &mut Mock<'_>, _id: &Value, params: &Value) {
    mock.log(&format!("session/cancel: {params}"));
    let target = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    if mock.subagent_active && mock.subagent_session.as_deref() == Some(target) {
        mock.subagent_active = false;
        let session = mock.session.clone();
        let target = target.to_owned();
        mock.update(
            &session,
            json!({
                "sessionUpdate": "subagent_update",
                "sessionId": target,
                "state": { "state": "idle", "stopReason": "cancelled" }
            }),
        );
    }
}
