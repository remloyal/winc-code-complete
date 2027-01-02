use serde_json::Value;

use super::client::Connection;
use super::params::{
    authenticate_params, session_fork_params, session_fork_params_with_dirs, session_id_params,
    session_list_params, session_load_params, session_load_params_with_dirs, session_resume_params,
    session_resume_params_with_dirs, session_set_config_option_params, session_set_mode_params,
};
use super::parse::{listed_sessions, tool_report};
use super::types::{AcpError, ListedSession, PermissionDecision, PermissionOption, ToolReport};

/// Calls `session/list` and reads its result.
#[allow(dead_code)]
pub fn session_list(
    conn: &Connection,
    cwd: &str,
    cursor: Option<&str>,
) -> Result<(Vec<ListedSession>, Option<String>), AcpError> {
    let result = conn.request("session/list", session_list_params(cwd, cursor))?;
    Ok(listed_sessions(&result))
}

/// Calls `session/load`.
#[allow(dead_code)]
pub fn session_load(
    conn: &Connection,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
) -> Result<Value, AcpError> {
    conn.request(
        "session/load",
        session_load_params(session_id, cwd, mcp_servers),
    )
}

/// Calls `session/resume`.
#[allow(dead_code)]
pub fn session_resume(
    conn: &Connection,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
) -> Result<Value, AcpError> {
    conn.request(
        "session/resume",
        session_resume_params(session_id, cwd, mcp_servers),
    )
}

/// Calls `session/load` with optional additional workspace roots.
#[allow(dead_code)]
pub fn session_load_with_dirs(
    conn: &Connection,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Result<Value, AcpError> {
    conn.request(
        "session/load",
        session_load_params_with_dirs(session_id, cwd, mcp_servers, additional_directories),
    )
}

/// Calls `session/resume` with optional additional workspace roots.
#[allow(dead_code)]
pub fn session_resume_with_dirs(
    conn: &Connection,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Result<Value, AcpError> {
    conn.request(
        "session/resume",
        session_resume_params_with_dirs(session_id, cwd, mcp_servers, additional_directories),
    )
}

/// Calls experimental `session/fork` with optional additional workspace roots.
#[allow(dead_code)]
pub fn session_fork_with_dirs(
    conn: &Connection,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
    additional_directories: &[String],
) -> Result<Value, AcpError> {
    conn.request(
        "session/fork",
        session_fork_params_with_dirs(session_id, cwd, mcp_servers, additional_directories),
    )
}

/// Calls experimental `session/fork`.
#[allow(dead_code)]
pub fn session_fork(
    conn: &Connection,
    session_id: &str,
    cwd: &str,
    mcp_servers: &[Value],
) -> Result<Value, AcpError> {
    conn.request(
        "session/fork",
        session_fork_params(session_id, cwd, mcp_servers),
    )
}

/// Calls `session/set_mode`.
pub fn session_set_mode(
    conn: &Connection,
    session_id: &str,
    mode_id: &str,
) -> Result<Value, AcpError> {
    conn.request(
        "session/set_mode",
        session_set_mode_params(session_id, mode_id),
    )
}

/// Calls `session/set_config_option`.
pub fn session_set_config_option(
    conn: &Connection,
    session_id: &str,
    config_id: &str,
    value: &Value,
) -> Result<Value, AcpError> {
    conn.request(
        "session/set_config_option",
        session_set_config_option_params(session_id, config_id, value),
    )
}

/// Calls `session/close`.
#[allow(dead_code)]
pub fn session_close(conn: &Connection, session_id: &str) -> Result<Value, AcpError> {
    conn.request("session/close", session_id_params(session_id))
}

/// Calls `session/delete`.
#[allow(dead_code)]
pub fn session_delete(conn: &Connection, session_id: &str) -> Result<Value, AcpError> {
    conn.request("session/delete", session_id_params(session_id))
}

/// Calls `authenticate`.
#[allow(dead_code)]
pub fn authenticate(conn: &Connection, method_id: &str) -> Result<Value, AcpError> {
    conn.request("authenticate", authenticate_params(method_id))
}

/// The tool call and the options of a `session/request_permission` request.
pub fn permission_request(params: &Value) -> Option<(ToolReport, Vec<PermissionOption>)> {
    let mut tool = tool_report(params.get("toolCall")?)?;
    // Permission requests always include the tool call id inside `toolCall`.
    if tool.title.is_none() {
        tool.title = tool.target.clone();
    }
    let options = params
        .get("options")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|option| {
            Some(PermissionOption {
                id: option.get("optionId").and_then(Value::as_str)?.to_owned(),
                name: option
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                kind: option
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        })
        .collect::<Vec<_>>();
    (!options.is_empty()).then_some((tool, options))
}

/// Selects the option for an allow-once / allow-always / deny decision.
pub fn choose_permission_option(
    options: &[PermissionOption],
    decision: PermissionDecision,
) -> Option<&PermissionOption> {
    let find = |pred: &dyn Fn(&str) -> bool| {
        options.iter().find(|option| {
            pred(option.kind.as_str()) || pred(option.id.to_ascii_lowercase().as_str())
        })
    };
    match decision {
        PermissionDecision::AllowOnce => find(&|kind| {
            kind.eq_ignore_ascii_case("allow_once")
                || kind.eq_ignore_ascii_case("allow")
                || (kind.contains("allow") && kind.contains("once"))
        })
        .or_else(|| find(&|kind| kind.contains("allow"))),
        PermissionDecision::AllowAlways => find(&|kind| {
            kind.eq_ignore_ascii_case("allow_always")
                || (kind.contains("allow") && kind.contains("always"))
        })
        .or_else(|| {
            find(&|kind| {
                kind.eq_ignore_ascii_case("allow_once")
                    || (kind.contains("allow") && kind.contains("once"))
            })
        })
        .or_else(|| find(&|kind| kind.contains("allow"))),
        PermissionDecision::Deny => find(&|kind| {
            kind.eq_ignore_ascii_case("reject_once")
                || (kind.contains("reject") && kind.contains("once"))
        })
        .or_else(|| find(&|kind| kind.contains("reject"))),
    }
}
