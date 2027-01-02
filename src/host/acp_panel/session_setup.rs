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

/// Creates a session on an initialized connection and optionally sends a prompt.
#[allow(clippy::too_many_arguments)]
fn acp_session_and_prompt(
    conn: Arc<Connection>,
    worker_tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    tab_id: u64,
    seq: u64,
    cwd: String,
    mcp_servers: Vec<Value>,
    additional_directories: Vec<String>,
    blocks: Option<Vec<Value>>,
    capabilities: crate::acp::Capabilities,
    auth_methods: Vec<crate::acp::AuthMethod>,
    resume: Option<crate::chat::AcpResumeCandidate>,
    prefs: Vec<(String, String)>,
    system_prompt: (String, String),
) {
    let auth_methods = if auth_methods.is_empty() {
        resume
            .as_ref()
            .map(|candidate| candidate.auth_methods.clone())
            .unwrap_or_default()
    } else {
        auth_methods
    };
    let additional_directories = if capabilities.additional_directories {
        additional_directories
    } else {
        Vec::new()
    };
    let mcp_servers = filter_acp_mcp_servers(mcp_servers, &capabilities);
    let started = (|| -> Result<String, AcpError> {
        let mut resumed = None;
        if capabilities.resume {
            if let Some(candidate) = resume
                .as_ref()
                .filter(|candidate| !candidate.session_id.trim().is_empty())
            {
                if acp_session_status_unavailable(&conn, &candidate.session_id, &capabilities) {
                    log_debug!(
                        "acp session/status reports stored session {} unavailable; starting a new session",
                        candidate.session_id
                    );
                } else {
                    crate::log_debug!(
                        "acp session/resume start session={} cwd={}",
                        candidate.session_id,
                        cwd
                    );
                    match request_session_with_mcp_fallback(
                        &conn,
                        "session/resume",
                        |servers| {
                            crate::acp::with_system_prompt(
                                crate::acp::session_resume_params_with_dirs(
                                    &candidate.session_id,
                                    &cwd,
                                    servers,
                                    &additional_directories,
                                ),
                                &capabilities,
                                &system_prompt.0,
                                &system_prompt.1,
                            )
                        },
                        &mcp_servers,
                        acp_setup_timeout(),
                    ) {
                        Ok(value) => {
                            let session_id = value
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| candidate.session_id.clone());
                            let modes = crate::acp::session_modes(&value["modes"])
                                .or_else(|| candidate.modes.clone());
                            let mut config_options =
                                crate::acp::config_options(&value["configOptions"]);
                            if config_options.is_empty() {
                                config_options = candidate.config_options.clone();
                            }
                            crate::log_debug!(
                                "acp session/resume ok session={} modes={} configs={}",
                                session_id,
                                modes.as_ref().map_or(0, |m| m.available_modes.len()),
                                config_options.len()
                            );
                            resumed = Some((session_id, modes, config_options));
                        }
                        Err(err) if err.code == crate::acp::TIMEOUT => return Err(err),
                        Err(err) => {
                            log_warn!(
                                "acp session/resume failed ({}): {}",
                                err.code,
                                err.message
                            );
                        }
                    }
                }
            }
        }
        let (session_id, modes, mut config_options) = if let Some(resumed) = resumed {
            resumed
        } else {
            crate::log_debug!(
                "acp session/new start cwd={} mcp_servers={}",
                cwd,
                mcp_servers.len()
            );
            let session = request_session_with_mcp_fallback(
                &conn,
                "session/new",
                |servers| {
                    crate::acp::with_system_prompt(
                        crate::acp::session_new_params_with_dirs(
                            &cwd,
                            servers,
                            &additional_directories,
                        ),
                        &capabilities,
                        &system_prompt.0,
                        &system_prompt.1,
                    )
                },
                &mcp_servers,
                acp_setup_timeout(),
            )?;
            let session_id = session
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| AcpError::new(INTERNAL, "session/new did not return a sessionId"))?;
            let modes = crate::acp::session_modes(&session["modes"]);
            let config_options = crate::acp::config_options(&session["configOptions"]);
            crate::log_debug!(
                "acp session/new ok session={} modes={} configs={}",
                session_id,
                modes.as_ref().map_or(0, |m| m.available_modes.len()),
                config_options.len()
            );
            (session_id, modes, config_options)
        };
        apply_remembered_acp_options(&conn, &session_id, &mut config_options, &prefs);
        let _ = worker_tx.send(WorkerEvent::Acp {
            tab_id,
            event: AcpEvent::SessionReady {
                seq,
                session_id: session_id.clone(),
                capabilities: capabilities.clone(),
                auth_methods,
                modes,
                config_options,
            },
        });
        Ok(session_id)
    })();
    match started {
        Ok(session_id) => {
            if let Some(blocks) = blocks {
                let blocks = filter_acp_prompt_blocks(blocks, &capabilities);
                let result = conn.request(
                    "session/prompt",
                    json!({ "sessionId": session_id, "prompt": blocks }),
                );
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id,
                    event: AcpEvent::PromptDone { seq, result },
                });
            }
        }
        Err(err) => {
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::PromptDone {
                    seq,
                    result: Err(err),
                },
            });
        }
    }
}

impl Engine {
    /// Configured ACP system prompt `(text, mode)` for new/resumed/loaded/forked sessions.
    pub(in crate::host) fn acp_system_prompt_settings(&self) -> (String, String) {
        let config = self.active_acp_config();
        (config.acp_system_prompt, config.acp_system_prompt_mode)
    }

    /// Re-sends the ACP prompt that failed with an auth error once sign-in succeeds.
    pub(super) fn retry_acp_after_auth(&mut self, blocks: Vec<Value>) -> bool {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || !self.chat.agent_mode
            || !self.active_acp_backend()
        {
            self.chat.acp_auth_retry = Some(blocks);
            return false;
        }
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        self.chat.agent_turn_active = false;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.acp_permissions.clear();
        self.chat.acp_pref_queue.clear();
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        log_debug!("acp auth retry seq={}", seq);
        self.start_acp_prompt(seq, blocks)
    }

    fn acp_setup_failed(&mut self, is_prompt: bool, message: String) {
        if is_prompt {
            self.chat.acp_prompt_blocks = None;
            self.chat.acp_pending_prompt = None;
            self.finish_chat_error(message);
        } else {
            self.chat.acp_prewarm_seq = None;
            let pending = self.chat.acp_pending_prompt.take();
            self.acp_pause_queue();
            if pending.is_some_and(|(pseq, _)| {
                pseq == self.chat.stream_seq && self.chat.session.streaming
            }) {
                self.finish_chat_error(message);
                return;
            }
            self.chat.session.notice = Some(message);
            if self.chat.open {
                self.render_chat_full();
            }
        }
    }

    pub(super) fn send_acp_prompt_on_session(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
        let Some((session_id, conn, capabilities)) = self.chat.acp.as_ref().and_then(|rt| {
            rt.session_id
                .as_ref()
                .map(|session_id| (session_id.clone(), rt.conn.clone(), rt.capabilities.clone()))
        }) else {
            return false;
        };
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.thought.clear();
        }
        self.sync_acp_view();
        let blocks = filter_acp_prompt_blocks(blocks, &capabilities);
        self.chat.acp_prompt_in_flight = true;
        self.chat.acp_prompt_seq = seq;
        self.chat.acp_stop_sent_at = None;
        self.chat.acp_stop_deadline = None;
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let result = conn.request(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": blocks }),
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::PromptDone { seq, result },
            });
        });
        true
    }

    /// Starts the ACP connection / session setup and optionally sends the first prompt.
    pub(super) fn spawn_acp_session_setup(&mut self, seq: u64, blocks: Option<Vec<Value>>) -> bool {
        let is_prompt = blocks.is_some();
        let prefs = self.acp_prefs_for_active_agent();
        let acp_config = self.active_acp_config();
        let system_prompt = (
            acp_config.acp_system_prompt.clone(),
            acp_config.acp_system_prompt_mode.clone(),
        );
        let cwd = self
            .workspace_root
            .as_ref()
            .map(|root| root.to_string_lossy().into_owned())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|dir| dir.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| ".".to_owned());
        let additional_directories = self.acp_additional_directories();
        if self.chat.acp.is_none() {
            let Some(command) = acp_config.acp_command_line() else {
                let message = self.acp_text(
                    "ACP agent command is not configured (set acpAgent or acpCommand in plugin settings).",
                    "未配置 ACP agent 命令（请在插件设置中选择 acpAgent 或填写 acpCommand）。",
                );
                self.acp_setup_failed(is_prompt, message);
                return false;
            };
            let launch_line = acp_config.acp_launch_line(&command);
            let launch = if let Some(line) = &launch_line {
                launch_for_shell_line(line)
            } else {
                match launch_for_command(&command) {
                    Ok(launch) => launch,
                    Err(err) => {
                        let message = match self.locale {
                            UiLocale::En => format!("Invalid ACP agent command: {err}"),
                            UiLocale::Zh => format!("ACP agent 命令无效：{err}"),
                        };
                        self.acp_setup_failed(is_prompt, message);
                        return false;
                    }
                }
            };
            let mut launch = launch;
            launch.env.extend(acp_config.acp_environment());
            if launch_line.is_none() {
                if let Some(missing) = missing_command_program(
                    &command,
                    std::env::var_os("PATH").as_deref(),
                ) {
                    log_warn!(
                        "acp executable not found on PATH: {missing} ({})",
                        acp_config.acp_agent
                    );
                    let message = acp_missing_executable_message(
                        self.locale,
                        &missing,
                        &command,
                        &acp_config.acp_agent,
                    );
                    self.acp_setup_failed(is_prompt, message);
                    return false;
                }
            }
            let display_line = launch_line.unwrap_or_else(|| command.clone());
            let (command, launch, display_line) = (command, launch, display_line);
            let mcp_servers = self.acp_workspace_mcp_servers();
            let mcp_servers_acp = self.acp_workspace_mcp_servers_with_acp();
            let resume_candidate = self
                .chat
                .acp_resume_candidate
                .take()
                .or_else(|| self.stored_resume_candidate());
            log_debug!(
                "acp launch: preset={} command={} launch={} cwd={} env={:?}",
                acp_config.acp_agent,
                command,
                display_line,
                cwd,
                launch.env
            );
            let tab_id = self.active_tab_id;
            let worker_tx = self.worker_tx.clone();
            self.chat.next_acp_conn_id = self.chat.next_acp_conn_id.wrapping_add(1);
            let conn_id = self.chat.next_acp_conn_id;
            let conn = match Connection::spawn(&launch, &cwd, move |incoming| {
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id,
                    event: AcpEvent::Incoming { conn_id, incoming },
                });
            }) {
                Ok(conn) => conn,
                Err(err) => {
                    log_warn!("acp spawn failed: {}", err);
                    let message = if err.kind() == std::io::ErrorKind::NotFound {
                        format!(
                            "{}\n({err})",
                            acp_missing_executable_message(
                                self.locale,
                                &launch.program,
                                &display_line,
                                &acp_config.acp_agent,
                            )
                        )
                    } else {
                        match self.locale {
                            UiLocale::En => {
                                format!("Could not start ACP agent `{display_line}`: {err}")
                            }
                            UiLocale::Zh => format!("无法启动 ACP agent `{display_line}`：{err}"),
                        }
                    };
                    self.acp_setup_failed(is_prompt, message);
                    return false;
                }
            };
            log_debug!("acp connection ready: conn_id={}", conn_id);
            self.chat.acp = Some(AcpRuntime {
                conn: conn.clone(),
                conn_id,
                session_id: None,
                capabilities: crate::acp::Capabilities::default(),
                auth_methods: Vec::new(),
                modes: None,
                config_options: Vec::new(),
                commands: Vec::new(),
                thought: String::new(),
                usage: None,
                sessions: Vec::new(),
                sessions_next: None,
                reopen_backup: None,
            });
            page::set_acp_view(None);
            let worker_tx = self.worker_tx.clone();
            let thread_conn = conn.clone();
            let thread_tab_id = tab_id;
            let thread_cwd = cwd.clone();
            let thread_mcp = mcp_servers;
            let thread_mcp_acp = mcp_servers_acp;
            let thread_additional = additional_directories.clone();
            let thread_system_prompt = system_prompt.clone();
            std::thread::spawn(move || {
                log_debug!("acp initialize start seq={}", seq);
                let init = match thread_conn.request_timeout(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {
                            "fs": { "readTextFile": true, "writeTextFile": true },
                            "terminal": true,
                            "auth": { "terminal": true },
                            "plan": {},
                            "subagents": {},
                            "session": {
                                "notices": {},
                                "compaction": {},
                                "configOptions": { "boolean": {} }
                            }
                        },
                        "clientInfo": {
                            "name": "winc-complete",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }),
                    acp_setup_timeout(),
                ) {
                    Ok(init) => init,
                    Err(err) => {
                        log_warn!("acp initialize failed ({}): {}", err.code, err.message);
                        let _ = worker_tx.send(WorkerEvent::Acp {
                            tab_id: thread_tab_id,
                            event: AcpEvent::PromptDone {
                                seq,
                                result: Err(err),
                            },
                        });
                        return;
                    }
                };
                if let Err(message) = validate_initialize_protocol(&init) {
                    log_warn!("acp initialize rejected: {}", message);
                    let _ = worker_tx.send(WorkerEvent::Acp {
                        tab_id: thread_tab_id,
                        event: AcpEvent::PromptDone {
                            seq,
                            result: Err(AcpError::new(INTERNAL, message)),
                        },
                    });
                    return;
                }
                log_debug!("acp initialize ok: {}", init);
                let capabilities = crate::acp::capabilities(&init);
                let auth_methods = crate::acp::auth_methods(&init["authMethods"]);
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id: thread_tab_id,
                    event: AcpEvent::Initialized {
                        seq,
                        capabilities: capabilities.clone(),
                        auth_methods: auth_methods.clone(),
                    },
                });
                let thread_mcp = if capabilities.mcp_acp {
                    thread_mcp_acp
                } else {
                    thread_mcp
                };
                let mut resume_candidate = resume_candidate;
                if !capabilities.resume && capabilities.load {
                    if let Some(candidate) = resume_candidate
                        .as_ref()
                        .filter(|candidate| !candidate.session_id.trim().is_empty())
                    {
                        if acp_session_status_unavailable(
                            &thread_conn,
                            &candidate.session_id,
                            &capabilities,
                        ) {
                            log_debug!(
                                "acp session/status reports stored session {} unavailable; starting a new session",
                                candidate.session_id
                            );
                            resume_candidate = None;
                        } else {
                            log_debug!(
                                "acp deferred session/load start session={}",
                                candidate.session_id
                            );
                            let _ = worker_tx.send(WorkerEvent::Acp {
                                tab_id: thread_tab_id,
                                event: AcpEvent::DeferredLoad {
                                    seq,
                                    session_id: candidate.session_id.clone(),
                                    cwd: thread_cwd.clone(),
                                },
                            });
                            return;
                        }
                    }
                }
                acp_session_and_prompt(
                    thread_conn,
                    worker_tx,
                    thread_tab_id,
                    seq,
                    thread_cwd,
                    thread_mcp,
                    thread_additional,
                    blocks,
                    capabilities,
                    auth_methods,
                    resume_candidate,
                    prefs.clone(),
                    thread_system_prompt,
                );
            });
        } else {
            let Some((conn, capabilities, auth_methods)) = self.chat.acp.as_ref().map(|rt| {
                (
                    rt.conn.clone(),
                    rt.capabilities.clone(),
                    rt.auth_methods.clone(),
                )
            }) else {
                return false;
            };
            let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
            if let Some(rt) = self.chat.acp.as_mut() {
                rt.thought.clear();
            }
            self.sync_acp_view();
            log_debug!(
                "acp reuse connection: conn_id={} seq={} session={:?}",
                self.chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.conn_id)
                    .unwrap_or_default(),
                seq,
                self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
            );
            let worker_tx = self.worker_tx.clone();
            let tab_id = self.active_tab_id;
            let resume = self
                .chat
                .acp_resume_candidate
                .take()
                .or_else(|| self.stored_resume_candidate());
            if !capabilities.resume && capabilities.load {
                if let Some(candidate) = resume
                    .as_ref()
                    .filter(|candidate| !candidate.session_id.trim().is_empty())
                {
                    log_debug!(
                        "acp deferred session/load start session={} (reused connection)",
                        candidate.session_id
                    );
                    self.chat.acp_prewarm_seq = Some(seq);
                    let _ = self.worker_tx.send(WorkerEvent::Acp {
                        tab_id,
                        event: AcpEvent::DeferredLoad {
                            seq,
                            session_id: candidate.session_id.clone(),
                            cwd,
                        },
                    });
                    return true;
                }
            }
            std::thread::spawn(move || {
                acp_session_and_prompt(
                    conn,
                    worker_tx,
                    tab_id,
                    seq,
                    cwd,
                    mcp_servers,
                    additional_directories,
                    blocks,
                    capabilities,
                    auth_methods,
                    resume,
                    prefs,
                    system_prompt,
                );
            });
        }
        self.chat.session.notice =
            Some(self.acp_text("Connecting to the ACP agent…", "正在连接 ACP agent…"));
        self.render_chat_full();
        true
    }

    /// Connects to the configured ACP agent and creates a session before the first prompt so
    /// model/mode/configOptions are available in the composer.
    pub(in crate::host) fn prewarm_acp(&mut self) {
        if !(self.chat.agent_mode && self.active_acp_backend()) {
            return;
        }
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.acp_prewarm_seq.is_some()
        {
            return;
        }
        if self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.session_id.is_some())
            || (self.active_acp_command_line().is_none()
                && self.active_acp_agent() == "custom")
        {
            return;
        }
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        log_debug!("acp prewarm start seq={}", seq);
        self.chat.acp_prewarm_seq = Some(seq);
        if !self.spawn_acp_session_setup(seq, None) {
            self.chat.acp_prewarm_seq = None;
        }
    }

    /// Sends a prompt to the ACP agent, starting it (and a new session) on first use.
    pub(in crate::host) fn start_acp_prompt(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
        self.chat.acp_prompt_blocks = Some(blocks.clone());
        self.chat.acp_auth_retry = None;
        if self.chat.acp_prewarm_seq.is_some() {
            self.chat.acp_pending_prompt = Some((seq, blocks));
            self.chat.session.notice =
                Some(self.acp_text("Connecting to the ACP agent…", "正在连接 ACP agent…"));
            self.render_chat_full();
            return true;
        }
        if self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.session_id.is_some())
        {
            if self.send_acp_prompt_on_session(seq, blocks) {
                return true;
            }
            self.chat.acp_prompt_blocks = None;
            let message =
                self.acp_text("No ACP session is available.", "当前没有可用的 ACP 会话。");
            self.finish_chat_error(message);
            return false;
        }
        let started = self.spawn_acp_session_setup(seq, Some(blocks));
        if started {
            self.chat.acp_prompt_in_flight = true;
            self.chat.acp_prompt_seq = seq;
            self.chat.acp_stop_sent_at = None;
            self.chat.acp_stop_deadline = None;
        }
        started
    }

    /// Builds a resume candidate from the ACP session id persisted on the current conversation,
    /// used when reopening a history conversation or after a plugin restart.
    fn stored_resume_candidate(&self) -> Option<crate::chat::AcpResumeCandidate> {
        let session_id = self
            .chat
            .session
            .current()
            .acp_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())?
            .to_owned();
        Some(crate::chat::AcpResumeCandidate {
            session_id,
            modes: None,
            config_options: Vec::new(),
            auth_methods: self
                .chat
                .acp
                .as_ref()
                .map(|rt| rt.auth_methods.clone())
                .unwrap_or_default(),
        })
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
