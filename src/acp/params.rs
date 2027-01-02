use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::types::Capabilities;

/// Params of `session/list`: `{ cwd, cursor? }`.
pub fn session_list_params(cwd: &str, cursor: Option<&str>) -> Value {
    let mut params = json!({ "cwd": cwd });
    if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
        params["cursor"] = json!(cursor);
    }
    params
}

/// Params of `session/list` including archived sessions when supported.
pub fn session_list_params_with_archived(
    cwd: &str,
    cursor: Option<&str>,
    include_archived: bool,
) -> Value {
    let mut params = session_list_params(cwd, cursor);
    if include_archived {
        params["archived"] = json!("include");
    }
    params
}

/// Params of `session/options`: `{ cwd, additionalDirectories?, sessionId? }`.
pub fn session_options_params(
    cwd: &str,
    additional_directories: &[String],
    session_id: Option<&str>,
) -> Value {
    let mut params = json!({ "cwd": cwd });
    if !additional_directories.is_empty() {
        params["additionalDirectories"] = json!(additional_directories);
    }
    if let Some(session_id) = session_id.map(str::trim).filter(|id| !id.is_empty()) {
        params["sessionId"] = json!(session_id);
    }
    params
}

/// Params of `session/new`: `{ cwd, mcpServers }`.
pub fn session_new_params(cwd: &str, mcp_servers: &[Value]) -> Value {
    json!({ "cwd": cwd, "mcpServers": mcp_servers })
}

/// Params of `session/load`: `{ sessionId, cwd, mcpServers }`.
pub fn session_load_params(session_id: &str, cwd: &str, mcp_servers: &[Value]) -> Value {
    json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers })
}

/// Params of `session/resume`: `{ sessionId, cwd, mcpServers }`.
pub fn session_resume_params(session_id: &str, cwd: &str, mcp_servers: &[Value]) -> Value {
    json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers })
}

/// Params of experimental `session/fork`: `{ sessionId, cwd, mcpServers }`.
pub fn session_fork_params(session_id: &str, cwd: &str, mcp_servers: &[Value]) -> Value {
    json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers })
}

/// Adds `systemPrompt` to a session lifecycle request when the agent advertises
/// `sessionCapabilities.systemPrompt`. `"override"` is only sent when the agent also advertises
/// `sessionCapabilities.systemPrompt.mode.override`; otherwise it falls back to `"append"`.
pub fn with_system_prompt(
    mut params: Value,
    capabilities: &Capabilities,
    text: &str,
    mode: &str,
) -> Value {
    if text.trim().is_empty() || !capabilities.system_prompt {
        return params;
    }
    let mode = if mode.trim().eq_ignore_ascii_case("override") && capabilities.system_prompt_override
    {
        "override"
    } else {
        "append"
    };
    params["systemPrompt"] = json!({
        "mode": mode,
        "content": [{ "type": "text", "text": text }]
    });
    params
}

/// Adds `additionalDirectories` when the caller has extra workspace roots supported by the agent.
fn with_additional_directories(mut params: Value, additional_directories: &[String]) -> Value {
    if !additional_directories.is_empty() {
        params["additionalDirectories"] = json!(additional_directories);
    }
    params
}

/// Params of `session/new` with optional additional workspace roots.
pub fn session_new_params_with_dirs(
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Value {
    with_additional_directories(session_new_params(cwd, mcp_servers), additional_directories)
}

/// Params of `session/load` with optional additional workspace roots.
pub fn session_load_params_with_dirs(
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Value {
    with_additional_directories(
        session_load_params(session_id, cwd, mcp_servers),
        additional_directories,
    )
}

/// Params of `session/resume` with optional additional workspace roots.
pub fn session_resume_params_with_dirs(
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Value {
    with_additional_directories(
        session_resume_params(session_id, cwd, mcp_servers),
        additional_directories,
    )
}

/// Params of experimental `session/fork` with optional additional workspace roots.
pub fn session_fork_params_with_dirs(
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Value {
    with_additional_directories(
        session_fork_params(session_id, cwd, mcp_servers),
        additional_directories,
    )
}

/// Params of `session/set_mode`: `{ sessionId, modeId }`.
pub fn session_set_mode_params(session_id: &str, mode_id: &str) -> Value {
    json!({ "sessionId": session_id, "modeId": mode_id })
}

/// Params of `session/set_config_option`: `{ sessionId, configId, value }` (boolean values also
/// carry `"type": "boolean"` as required when the client advertises boolean config support).
pub fn session_set_config_option_params(session_id: &str, config_id: &str, value: &Value) -> Value {
    let mut params = json!({ "sessionId": session_id, "configId": config_id, "value": value });
    if value.is_boolean() {
        params["type"] = json!("boolean");
    }
    params
}

/// Builds the URI used for a persisted chat context item embedded in an ACP prompt resource.
/// Workspace files get `file://` URIs (with a line-range fragment when the label has one);
/// other context kinds use a stable `winc-complete://context/...` URI.
pub fn context_resource_uri(label: &str, workspace_root: Option<&Path>) -> String {
    let raw = label.trim();
    let raw = raw.strip_suffix(" (current file)").unwrap_or(raw);
    let raw = raw.strip_suffix(" (file)").unwrap_or(raw);
    let (path_part, range) = match raw.rsplit_once(':') {
        Some((left, right))
            if !left.is_empty()
                && !right.is_empty()
                && right.chars().all(|ch| ch.is_ascii_digit() || ch == '-')
                && right.chars().any(|ch| ch.is_ascii_digit()) =>
        {
            (left, right)
        }
        _ => (raw, ""),
    };
    if !path_part.is_empty()
        && !path_part.starts_with("symbol:")
        && !path_part.starts_with("prompt:")
        && !path_part.starts_with("codebase")
    {
        let path = PathBuf::from(path_part);
        let candidate = if path.is_absolute() {
            Some(path)
        } else {
            workspace_root.map(|root| root.join(&path))
        };
        if let Some(candidate) = candidate.filter(|candidate| candidate.is_file()) {
            let mut uri = crate::autocomplete::lsp_context::file_uri_from_path(&candidate);
            if !range.is_empty() {
                uri.push_str("#L");
                match range.split_once('-') {
                    Some((start, end)) => {
                        uri.push_str(start);
                        uri.push_str("-L");
                        uri.push_str(end);
                    }
                    None => uri.push_str(range),
                }
            }
            return uri;
        }
    }
    let mut uri = String::from("winc-complete://context/");
    for byte in label.trim().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            uri.push(*byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Embedded-context prompt block for an attached chat context item. Agents that do not
/// advertise `embeddedContext` receive the text fallback through prompt block filtering.
pub fn context_resource_block(label: &str, code: &str, workspace_root: Option<&Path>) -> Value {
    json!({
        "type": "resource",
        "resource": {
            "uri": context_resource_uri(label, workspace_root),
            "mimeType": "text/plain",
            "text": code
        }
    })
}

/// Params of `session/close` / `session/delete`: `{ sessionId }`.
pub fn session_id_params(session_id: &str) -> Value {
    json!({ "sessionId": session_id })
}

/// Params of `authenticate`: `{ methodId }`.
pub fn authenticate_params(method_id: &str) -> Value {
    json!({ "methodId": method_id })
}
