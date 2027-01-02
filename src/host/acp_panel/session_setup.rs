use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::acp::{
    launch_for_command, launch_for_shell_line, AcpError, AcpEvent, Connection, INTERNAL,
};
use crate::autocomplete::WorkerEvent;
use crate::chat::page;
use crate::chat::AcpRuntime;
use crate::i18n::UiLocale;
use crate::{log_debug, log_warn};

use super::Engine;

mod connection;
mod prompt;

const ACP_SETUP_TIMEOUT: Duration = Duration::from_secs(45);

pub(in crate::host) fn acp_setup_timeout() -> Duration {
    std::env::var("WINC_COMPLETE_ACP_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms.clamp(50, 600_000)))
        .unwrap_or(ACP_SETUP_TIMEOUT)
}

/// Checks whether `program` (a bare name looked up on `path_var`, or an explicit path) exists.
fn program_exists_in_path(program: &str, path_var: Option<&std::ffi::OsStr>) -> bool {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return std::path::Path::new(trimmed).is_file();
    }
    let Some(path_var) = path_var else {
        return false;
    };
    let mut names = vec![trimmed.to_owned()];
    if cfg!(windows) {
        let exts = std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
        for ext in exts.split(';').map(str::trim).filter(|ext| !ext.is_empty()) {
            names.push(format!("{trimmed}{ext}"));
        }
    }
    std::env::split_paths(path_var).any(|dir| {
        names
            .iter()
            .any(|name| dir.join(name).is_file())
    })
}

/// Returns the first program token when it is an external binary that is not on `PATH`.
fn missing_command_program(
    command: &str,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<String> {
    let first = crate::acp::parse_command_line(command).into_iter().next()?;
    // Shell builtins run inside `cmd`/`sh` without an executable on PATH.
    const BUILTINS: [&str; 12] = [
        "echo", "cd", "dir", "set", "call", "type", "cls", "ver", "exit", "true", ":", "export",
    ];
    let base = first.rsplit(['/', '\\']).next().unwrap_or(first.as_str());
    if BUILTINS.iter().any(|name| name.eq_ignore_ascii_case(base)) {
        return None;
    }
    (!program_exists_in_path(&first, path_var)).then_some(first)
}

fn acp_missing_executable_message(
    locale: UiLocale,
    program: &str,
    display_line: &str,
    preset: &str,
) -> String {
    match locale {
        UiLocale::En => {
            let hint = if preset != "custom" && !preset.trim().is_empty() {
                format!(
                    "Executable '{program}' not found on PATH — install it or choose another ACP agent (preset `{preset}`) / set acpCommand to a custom command."
                )
            } else {
                format!(
                    "Executable '{program}' not found on PATH — install it or choose another ACP agent / set acpCommand to a valid command."
                )
            };
            format!("{hint}\nCommand: {display_line}")
        }
        UiLocale::Zh => {
            let hint = if preset != "custom" && !preset.trim().is_empty() {
                format!(
                    "未在 PATH 中找到可执行文件 '{program}'——请先安装它、改用其他 ACP agent（当前预设 `{preset}`），或在插件设置中配置 acpCommand。"
                )
            } else {
                format!(
                    "未在 PATH 中找到可执行文件 '{program}'——请先安装它、改用其他 ACP agent，或在插件设置中配置正确的 acpCommand。"
                )
            };
            format!("{hint}\n命令：{display_line}")
        }
    }
}

fn filter_acp_prompt_blocks(
    blocks: Vec<Value>,
    capabilities: &crate::acp::Capabilities,
) -> Vec<Value> {
    let keep_images = capabilities.image;
    let keep_resources = capabilities.embedded_context;
    if keep_images && keep_resources {
        return blocks;
    }
    blocks
        .into_iter()
        .map(|block| match block.get("type").and_then(Value::as_str) {
            Some("image") if !keep_images => json!({
                "type": "text",
                "text": "[image omitted: ACP agent does not advertise image prompt support]"
            }),
            Some("resource") if !keep_resources => {
                let uri = block
                    .pointer("/resource/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("context");
                let text = block
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                json!({
                    "type": "text",
                    "text": format!("<code uri=\"{uri}\">\n{text}\n</code>")
                })
            }
            _ => block,
        })
        .collect()
}

fn filter_acp_mcp_servers(
    servers: Vec<Value>,
    capabilities: &crate::acp::Capabilities,
) -> Vec<Value> {
    servers
        .into_iter()
        .filter(|server| match server.get("type").and_then(Value::as_str) {
            Some("http") => capabilities.mcp_http,
            Some("sse") => capabilities.mcp_sse,
            _ => true,
        })
        .collect()
}

/// Error code an agent uses when a session no longer exists.
pub(super) const ACP_SESSION_NOT_FOUND_CODE: i64 = -32002;

/// True when a `session/status` or load/resume error means the session is gone.
pub(super) fn acp_session_error_unavailable(err: &AcpError) -> bool {
    if err.code == ACP_SESSION_NOT_FOUND_CODE {
        return true;
    }
    let message = err.message.to_ascii_lowercase();
    [
        "unknown session",
        "session not found",
        "no such session",
        "session does not exist",
        "does not exist",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn acp_session_status_value(value: &Value) -> Option<bool> {
    let status = value
        .get("status")
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    match status.as_str() {
        "open" | "saved" => Some(true),
        "closed" | "deleted" | "missing" | "not_found" | "notfound" | "unknown"
        | "unavailable" => Some(false),
        _ => None,
    }
}

/// Checks a stored session through `session/status` when the agent advertises the capability.
/// Returns true only when the agent clearly reports the session as unavailable; inconclusive
/// results (timeout, closed process, other errors) return false so resume/load can proceed.
pub(super) fn acp_session_status_unavailable(
    conn: &Connection,
    session_id: &str,
    capabilities: &crate::acp::Capabilities,
) -> bool {
    if !capabilities.status || session_id.trim().is_empty() {
        return false;
    }
    match conn.request_timeout(
        "session/status",
        crate::acp::session_id_params(session_id),
        acp_setup_timeout(),
    ) {
        Ok(value) => acp_session_status_value(&value) == Some(false),
        Err(err) if acp_session_error_unavailable(&err) => true,
        Err(err) => {
            log_debug!(
                "acp session/status check inconclusive for {} ({}): {}",
                session_id,
                err.code,
                err.message
            );
            false
        }
    }
}

/// Sends a session request with MCP servers, retrying once with `mcpServers: []` when the agent
/// rejects them (except auth, closed-process and timeout errors).
fn request_session_with_mcp_fallback(
    conn: &Connection,
    method: &str,
    params: impl Fn(&[Value]) -> Value,
    mcp_servers: &[Value],
    timeout: Duration,
) -> Result<Value, AcpError> {
    match conn.request_timeout(method, params(mcp_servers), timeout) {
        Ok(value) => Ok(value),
        Err(err)
            if !mcp_servers.is_empty()
                && err.code != crate::acp::AUTH_REQUIRED
                && err.code != crate::acp::CLOSED
                && err.code != crate::acp::TIMEOUT
                && !crate::acp::auth_error(&err) =>
        {
            log_warn!(
                "acp {} failed with {} MCP server(s) ({}): {}; retrying without MCP servers",
                method,
                mcp_servers.len(),
                err.code,
                err.message
            );
            let value = conn.request_timeout(method, params(&[]), timeout)?;
            log_warn!(
                "acp {} succeeded without MCP servers after first error ({}): {}",
                method,
                err.code,
                err.message
            );
            Ok(value)
        }
        Err(err) => Err(err),
    }
}

/// ACP v1 clients only accept protocol version 1.
fn validate_initialize_protocol(init: &Value) -> Result<(), String> {
    match init.get("protocolVersion").and_then(Value::as_u64) {
        Some(1) => Ok(()),
        Some(version) => Err(format!(
            "Unsupported ACP protocolVersion {version} (expected 1)"
        )),
        None => Err("Missing ACP protocolVersion (expected 1)".to_owned()),
    }
}

/// Applies remembered config-option values for this agent on a freshly created/resumed session.
/// Session mode (category `mode`) is intentionally not remembered across chats.
fn apply_remembered_acp_options(
    conn: &Connection,
    session_id: &str,
    options: &mut Vec<crate::acp::ConfigOption>,
    prefs: &[(String, String)],
) {
    let ids: Vec<String> = options
        .iter()
        .filter(|option| option.category.as_deref() != Some("mode"))
        .map(|option| option.id.clone())
        .collect();
    for id in ids {
        let Some(wanted) = prefs.iter().find(|(known, _)| known == &id).map(|(_, value)| value) else {
            continue;
        };
        let Some(option) = options.iter().find(|option| option.id == id).cloned() else {
            continue;
        };
        let value = match option.kind {
            crate::acp::ConfigOptionKind::Boolean => {
                let Ok(flag) = wanted.parse::<bool>() else {
                    continue;
                };
                if option.boolean_value == flag {
                    continue;
                }
                Value::Bool(flag)
            }
            crate::acp::ConfigOptionKind::Select => {
                if option.current_value == *wanted
                    || !option.options.iter().any(|choice| choice.value == *wanted)
                {
                    continue;
                }
                Value::String(wanted.clone())
            }
        };
        match crate::acp::session_set_config_option(conn, session_id, &id, &value) {
            Ok(result) => {
                let updated = crate::acp::config_options(&result["configOptions"]);
                if !updated.is_empty() {
                    *options = updated;
                } else if let Some(option) = options.iter_mut().find(|option| option.id == id) {
                    match option.kind {
                        crate::acp::ConfigOptionKind::Boolean => {
                            option.boolean_value = value.as_bool().unwrap_or(false);
                            option.current_value = option.boolean_value.to_string();
                        }
                        crate::acp::ConfigOptionKind::Select => {
                            if let Some(text) = value.as_str() {
                                option.current_value = text.to_owned();
                            }
                        }
                    }
                }
                crate::log_debug!(
                    "acp remembered option {}={} applied to {}",
                    id,
                    wanted,
                    session_id
                );
            }
            Err(err) => crate::log_debug!(
                "acp remembered option {}={} could not be applied: {}",
                id,
                wanted,
                err.message
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        acp_missing_executable_message, acp_session_error_unavailable, acp_session_status_value,
        filter_acp_prompt_blocks, missing_command_program, ACP_SESSION_NOT_FOUND_CODE,
    };
    use crate::acp::AcpError;
    use crate::i18n::UiLocale;
    use serde_json::json;

    #[test]
    fn missing_command_program_detects_uninstalled_binary() {
        let empty_dir = std::env::temp_dir().join(format!(
            "winc_acp_missing_bin_test_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&empty_dir);
        let path = std::env::join_paths([&empty_dir]).unwrap();

        let missing = missing_command_program("mi acp", Some(path.as_os_str()));
        assert_eq!(missing.as_deref(), Some("mi"));

        // Shell builtins and explicit existing executables are not reported as missing.
        assert!(missing_command_program("echo hi", Some(path.as_os_str())).is_none());
        let exe = std::env::current_exe().unwrap();
        let existing_cmd = format!("\"{}\" --version", exe.display());
        assert!(
            missing_command_program(&existing_cmd, Some(path.as_os_str())).is_none(),
            "explicit existing executable path should pass"
        );

        let en = acp_missing_executable_message(UiLocale::En, "mi", "mi acp", "mi");
        assert!(en.contains("Executable 'mi' not found on PATH"), "{en}");
        assert!(en.contains("acpCommand"), "{en}");
        assert!(en.contains("preset `mi`"), "{en}");
        assert!(en.contains("Command: mi acp"), "{en}");

        let en_custom = acp_missing_executable_message(UiLocale::En, "mi", "mi acp", "custom");
        assert!(en_custom.contains("Executable 'mi' not found on PATH"));
        assert!(!en_custom.contains("preset"));

        let zh = acp_missing_executable_message(UiLocale::Zh, "mi", "mi acp", "mi");
        assert!(zh.contains("未在 PATH 中找到可执行文件 'mi'"), "{zh}");
        assert!(zh.contains("acpCommand"), "{zh}");
        assert!(zh.contains("命令：mi acp"), "{zh}");

        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn converts_resource_blocks_to_text_without_embedded_context() {
        let blocks = vec![crate::acp::context_resource_block(
            "codebase",
            "fn x() {}",
            None,
        )];
        let filtered = filter_acp_prompt_blocks(blocks.clone(), &crate::acp::Capabilities::default());
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["type"], "text");
        let text = filtered[0]["text"].as_str().unwrap_or("");
        assert!(text.contains("winc-complete://context/codebase"), "{text}");
        assert!(text.contains("fn x() {}"), "{text}");

        let supported = crate::acp::Capabilities {
            image: true,
            embedded_context: true,
            ..Default::default()
        };
        let kept = filter_acp_prompt_blocks(blocks.clone(), &supported);
        assert_eq!(kept[0]["type"], "resource");
        assert_eq!(kept[0]["resource"]["text"], json!("fn x() {}"));

        let with_image = vec![
            json!({ "type": "image", "mimeType": "image/png", "data": "AA==" }),
            blocks[0].clone(),
        ];
        let only_image_supported = crate::acp::Capabilities {
            image: true,
            embedded_context: false,
            ..Default::default()
        };
        let mixed = filter_acp_prompt_blocks(with_image, &only_image_supported);
        assert_eq!(mixed[0]["type"], "image");
        assert_eq!(mixed[1]["type"], "text");
    }

    #[test]
    fn classifies_session_status_and_unavailable_errors() {
        assert_eq!(acp_session_status_value(&json!({ "status": "open" })), Some(true));
        assert_eq!(acp_session_status_value(&json!({ "status": "saved" })), Some(true));
        assert_eq!(
            acp_session_status_value(&json!({ "status": " SAVED " })),
            Some(true)
        );
        assert_eq!(
            acp_session_status_value(&json!({ "status": "closed" })),
            Some(false)
        );
        assert_eq!(
            acp_session_status_value(&json!({ "status": "not_found" })),
            Some(false)
        );
        assert_eq!(
            acp_session_status_value(&json!({ "status": "unknown" })),
            Some(false)
        );
        assert_eq!(acp_session_status_value(&json!({})), None);

        assert!(acp_session_error_unavailable(&AcpError::new(
            ACP_SESSION_NOT_FOUND_CODE,
            "anything"
        )));
        assert!(acp_session_error_unavailable(&AcpError::new(
            -32000,
            "Unknown session."
        )));
        assert!(acp_session_error_unavailable(&AcpError::new(
            -32000,
            "session not found"
        )));
        assert!(!acp_session_error_unavailable(&AcpError::new(
            -32000,
            "Authentication required"
        )));
        assert!(!acp_session_error_unavailable(&AcpError::new(
            crate::acp::TIMEOUT,
            "Timed out"
        )));
    }
}
