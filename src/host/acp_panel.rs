//! External ACP agent backend for the chat panel: spawns an ACP agent process, runs
//! `initialize` / `session/new` / `session/prompt`, streams `session/update` notifications into
//! the existing chat session, maps permission requests to the approval card, and routes
//! `fs/read_text_file` / `fs/write_text_file` through the editor and staged writes.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant as StdInstant};

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::acp::{
    auth_error, choose_permission_option, launch_for_command, launch_for_shell_line,
    permission_request, update, AcpError, AcpEvent, Connection, Content, Incoming,
    PermissionDecision, Update, INTERNAL, INVALID_PARAMS, METHOD_NOT_FOUND,
};
use crate::autocomplete::WorkerEvent;
use crate::chat::page;
use crate::chat::session::{ChatMessage, ToolCall};
use crate::chat::tools;
use crate::chat::{AcpPermission, AcpRuntime, CHAT_FLUSH_INTERVAL};
use crate::i18n::UiLocale;
use crate::{log_debug, log_warn};

use super::{Engine, PendingRpcEntry, PendingRpcRequest};

const MAX_TERMINAL_OUTPUT: usize = 1 << 20;
const TERMINAL_POLL: Duration = Duration::from_millis(50);
const ACP_SETUP_TIMEOUT: Duration = Duration::from_secs(45);

fn acp_setup_timeout() -> Duration {
    std::env::var("WINC_COMPLETE_ACP_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms.clamp(50, 600_000)))
        .unwrap_or(ACP_SETUP_TIMEOUT)
}

type TerminalMap = HashMap<String, Arc<TerminalEntry>>;

static TERMINALS: OnceLock<Mutex<TerminalMap>> = OnceLock::new();
static NEXT_TERMINAL: AtomicU64 = AtomicU64::new(0);

struct TerminalOutput {
    bytes: Vec<u8>,
    truncated: bool,
    limit: usize,
}

impl TerminalOutput {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            truncated: false,
            limit,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() <= self.limit {
            return;
        }
        let drop = self.bytes.len() - self.limit;
        self.bytes.drain(..drop);
        self.truncated = true;
        // Keep the retained output valid UTF-8 by dropping a partial leading character.
        let mut start = 0;
        while start < self.bytes.len() && (self.bytes[start] & 0xC0) == 0x80 {
            start += 1;
        }
        if start > 0 {
            self.bytes.drain(..start);
        }
    }

    fn snapshot(&self) -> (String, bool) {
        let text = match std::str::from_utf8(&self.bytes) {
            Ok(text) => text.to_owned(),
            Err(err) if err.error_len().is_none() => {
                String::from_utf8_lossy(&self.bytes[..err.valid_up_to()]).into_owned()
            }
            Err(_) => String::from_utf8_lossy(&self.bytes).into_owned(),
        };
        (text, self.truncated)
    }
}

struct TerminalEntry {
    /// ACP connection (tab) that created this terminal.
    owner: u64,
    child: Mutex<Child>,
    output: Mutex<TerminalOutput>,
    exit: Mutex<Option<Option<i32>>>,
}

impl TerminalEntry {
    fn record_exit(&self, code: Option<i32>) {
        let mut exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        if exit.is_none() {
            *exit = Some(code);
        }
    }

    fn exit_code(&self) -> Option<Option<i32>> {
        *self.exit.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn kill(&self) {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        let status = match child.try_wait() {
            Ok(Some(status)) => Some(status),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                child.wait().ok()
            }
        };
        drop(child);
        if let Some(status) = status {
            self.record_exit(status.code());
        }
    }

    fn wait_for_exit(&self) -> Option<i32> {
        loop {
            if let Some(code) = self.exit_code() {
                return code;
            }
            thread::sleep(TERMINAL_POLL);
        }
    }
}

fn terminals() -> &'static Mutex<TerminalMap> {
    TERMINALS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn terminal_lookup(params: &Value, owner: u64) -> Result<Arc<TerminalEntry>, AcpError> {
    let id = params
        .get("terminalId")
        .and_then(Value::as_str)
        .unwrap_or("");
    terminals()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .filter(|entry| entry.owner == owner)
        .cloned()
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "Unknown terminal."))
}

fn terminal_snapshot_text(id: &str) -> Option<String> {
    let entry = terminals()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .cloned()?;
    let (output, truncated) = entry
        .output
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .snapshot();
    let mut text = format!("[terminal {id}]");
    let output = output.trim();
    if !output.is_empty() {
        text.push('\n');
        text.push_str(output);
    }
    if truncated {
        text.push_str("\n[output truncated]");
    }
    if let Some(code) = entry.exit_code().flatten() {
        text.push_str(&format!("\nexit code: {code}"));
    }
    Some(text)
}

fn format_tool_content(items: &[Content]) -> Vec<String> {
    let mut parts = Vec::new();
    for item in items {
        match item {
            Content::Text(text) => {
                if !text.trim().is_empty() {
                    parts.push(text.clone());
                }
            }
            Content::Diff { path, old, new } => {
                let mut text = format!("diff {path}");
                if let Some(old) = old.as_deref().filter(|old| !old.trim().is_empty()) {
                    text.push_str("\n--- old\n");
                    text.push_str(&tools::truncate_output(old, 4000));
                }
                text.push_str("\n+++ new\n");
                text.push_str(&tools::truncate_output(new, 6000));
                parts.push(text);
            }
            Content::Terminal(id) => {
                parts
                    .push(terminal_snapshot_text(id).unwrap_or_else(|| format!("[terminal {id}]")));
            }
        }
    }
    parts
}

fn kill_terminals(owner: u64) {
    let entries: Vec<Arc<TerminalEntry>> = terminals()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .filter(|entry| entry.owner == owner)
        .cloned()
        .collect();
    for entry in entries {
        entry.kill();
    }
}

pub(super) fn cleanup_terminals(owner: u64) {
    let mut map = terminals().lock().unwrap_or_else(PoisonError::into_inner);
    let ids: Vec<String> = map
        .iter()
        .filter(|(_, entry)| entry.owner == owner)
        .map(|(id, _)| id.clone())
        .collect();
    let entries: Vec<Arc<TerminalEntry>> =
        ids.into_iter().filter_map(|id| map.remove(&id)).collect();
    drop(map);
    for entry in entries {
        entry.kill();
    }
}

fn terminal_cwd(workspace_root: Option<&Path>, params: &Value) -> Result<PathBuf, AcpError> {
    let root = workspace_root
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let Some(raw) = params.get("cwd").and_then(Value::as_str) else {
        return Ok(root);
    };
    let requested = Path::new(raw);
    if raw.trim().is_empty() || !requested.is_absolute() {
        return Err(AcpError::new(
            INVALID_PARAMS,
            format!("{raw} is not an absolute path inside the workspace folder."),
        ));
    }
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.clone());
    let canon_cwd = requested.canonicalize().map_err(|err| {
        AcpError::new(
            INVALID_PARAMS,
            format!("{raw} is not an accessible directory: {err}"),
        )
    })?;
    if !canon_cwd.starts_with(&canon_root) {
        return Err(AcpError::new(
            INVALID_PARAMS,
            format!("{raw} is not an absolute path inside the workspace folder."),
        ));
    }
    Ok(canon_cwd)
}

fn read_terminal_stream(entry: &TerminalEntry, mut reader: impl Read) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                entry
                    .output
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(&buf[..n]);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn acp_terminal_create(owner: u64, workspace_root: Option<&Path>, params: &Value) -> Result<Value, AcpError> {
    let command = params
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if command.is_empty() {
        return Err(AcpError::new(INVALID_PARAMS, "command must not be empty."));
    }
    let args: Vec<String> = params
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let env: Vec<(String, String)> = params
        .get("env")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name").and_then(Value::as_str)?;
                    let reserved = ["PATH", "HOME", "USERPROFILE"]
                        .iter()
                        .any(|known| known.eq_ignore_ascii_case(name));
                    (!reserved).then(|| {
                        (
                            name.to_owned(),
                            item.get("value")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let cwd = terminal_cwd(workspace_root, params)?;
    let limit = params
        .get("outputByteLimit")
        .and_then(Value::as_u64)
        .map(|limit| {
            usize::try_from(limit)
                .unwrap_or(MAX_TERMINAL_OUTPUT)
                .clamp(1, MAX_TERMINAL_OUTPUT)
        })
        .unwrap_or(MAX_TERMINAL_OUTPUT);
    let mut process = Command::new(command);
    process
        .args(&args)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in &env {
        process.env(name, value);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        process.creation_flags(0x0800_0000);
    }
    let mut child = process
        .spawn()
        .map_err(|err| AcpError::new(INTERNAL, format!("failed to start `{command}`: {err}")))?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(AcpError::new(
            INTERNAL,
            "terminal output pipes are unavailable",
        ));
    };
    let id = format!("term-{}", NEXT_TERMINAL.fetch_add(1, Ordering::Relaxed) + 1);
    let entry = Arc::new(TerminalEntry {
        owner,
        child: Mutex::new(child),
        output: Mutex::new(TerminalOutput::new(limit)),
        exit: Mutex::new(None),
    });
    terminals()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id.clone(), entry.clone());
    let (done_tx, done_rx) = channel::<()>();
    let spawn_reader =
        |stream: Box<dyn Read + Send>, entry: Arc<TerminalEntry>, done: Sender<()>| {
            thread::spawn(move || {
                read_terminal_stream(&entry, stream);
                let _ = done.send(());
            });
        };
    spawn_reader(Box::new(stdout), entry.clone(), done_tx.clone());
    spawn_reader(Box::new(stderr), entry.clone(), done_tx);
    let waiter = entry.clone();
    thread::spawn(move || {
        let code = loop {
            let status = {
                let mut child = waiter.child.lock().unwrap_or_else(PoisonError::into_inner);
                match child.try_wait() {
                    Ok(Some(status)) => Some(Ok(status)),
                    Ok(None) => None,
                    Err(err) => Some(Err(err)),
                }
            };
            match status {
                Some(Ok(status)) => break status.code(),
                Some(Err(_)) => break None,
                None => thread::sleep(TERMINAL_POLL),
            }
        };
        // Give the reader threads a short moment to drain the pipes before publishing exit.
        let deadline = StdInstant::now() + Duration::from_millis(200);
        let mut finished = 0;
        while finished < 2 {
            let remaining = deadline.saturating_duration_since(StdInstant::now());
            if remaining.is_zero() || done_rx.recv_timeout(remaining).is_err() {
                break;
            }
            finished += 1;
        }
        waiter.record_exit(code);
    });
    Ok(json!({ "terminalId": id }))
}

fn acp_terminal_output(owner: u64, params: &Value) -> Result<Value, AcpError> {
    let entry = terminal_lookup(params, owner)?;
    let (output, truncated) = entry
        .output
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .snapshot();
    let mut reply = json!({ "output": output, "truncated": truncated });
    if let Some(code) = entry.exit_code() {
        reply["exitStatus"] = json!({ "exitCode": code, "signal": null });
    }
    Ok(reply)
}

fn acp_terminal_kill(owner: u64, params: &Value) -> Result<Value, AcpError> {
    let entry = terminal_lookup(params, owner)?;
    entry.kill();
    Ok(json!({}))
}

fn acp_terminal_release(owner: u64, params: &Value) -> Result<Value, AcpError> {
    let id = params
        .get("terminalId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut map = terminals().lock().unwrap_or_else(PoisonError::into_inner);
    let owned = map.get(id).is_some_and(|entry| entry.owner == owner);
    let entry = map
        .remove(id)
        .filter(|_| owned)
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "Unknown terminal."))?;
    drop(map);
    entry.kill();
    Ok(json!({}))
}

fn select_index(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .map(|n| n as usize)
        .or_else(|| value.as_f64().filter(|n| *n >= 0.0).map(|n| n as usize))
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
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
                crate::log_debug!(
                    "acp session/resume start session={} cwd={}",
                    candidate.session_id,
                    cwd
                );
                match conn.request_timeout(
                    "session/resume",
                    crate::acp::session_resume_params_with_dirs(
                        &candidate.session_id,
                        &cwd,
                        &mcp_servers,
                        &additional_directories,
                    ),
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
                        log_warn!("acp session/resume failed ({}): {}", err.code, err.message);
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
            let session = conn.request_timeout(
                "session/new",
                crate::acp::session_new_params_with_dirs(
                    &cwd,
                    &mcp_servers,
                    &additional_directories,
                ),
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
    fn acp_text(&self, en: &str, zh: &str) -> String {
        match self.locale {
            UiLocale::En => en.to_owned(),
            UiLocale::Zh => zh.to_owned(),
        }
    }

    /// Stops the ACP agent process (if any) and clears ACP state. Called when a conversation is
    /// reset/switched, the mode changes, settings change, the workspace changes, or on exit.
    pub fn chat_reset_acp(&mut self) {
        self.chat.acp_permission = None;
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.acp_subagents.clear();
        self.chat.acp_subagent_open = None;
        self.chat.acp_deferred_load_seq = None;
        self.chat.symbol_lookup = None;
        self.chat.mcp_prompt_lookup = None;
        self.chat.model_picker = None;
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.pending_models_profile = None;
        self.chat.agent_in_flight.clear();
        self.chat.acp_resume_candidate = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_prewarm_seq = None;
        self.chat.acp_pending_prompt = None;
        self.close_acp_auth_terminal();
        page::set_chat_search(false, String::new());
        if let Some(owner) = self.chat.acp.as_ref().map(|rt| rt.conn_id) {
            cleanup_terminals(owner);
        }
        page::set_acp_view(None);
        if let Some(rt) = self.chat.acp.take() {
            rt.conn.stop(rt.session_id);
        }
    }

    /// Closes the Winc terminal opened for a terminal-based ACP sign-in, if still tracked.
    pub(super) fn close_acp_auth_terminal(&mut self) {
        let Some(terminal_id) = self.chat.acp_auth_terminal.take() else {
            return;
        };
        log_debug!("closing acp auth terminal {}", terminal_id);
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            request_id,
            "winc/closeTerminal",
            json!({ "id": terminal_id }),
        );
    }

    fn acp_set_notice(&mut self, en: &str, zh: &str) {
        let message = self.acp_text(en, zh);
        self.chat.session.notice = Some(message);
    }

    fn acp_auth_hint(&self) -> String {
        self.acp_text(
            "ACP agent requires sign-in — open + → Sign in to ACP agent.",
            "ACP agent 需要登录认证——请点击右上角 + → ACP 登录认证。",
        )
    }

    /// Reports why an ACP control request cannot run and repaints the panel when open.
    fn acp_unavailable(&mut self, en: &str, zh: &str) -> bool {
        self.acp_set_notice(en, zh);
        if self.chat.open {
            self.render_chat_full();
        }
        false
    }

    /// Discards streaming turn, thought, error and usage state of the ACP session.
    fn acp_clear_turn_state(&mut self) {
        self.chat.acp_permission = None;
        self.chat.session.streaming = false;
        self.chat.session.stream_buf.clear();
        self.chat.session.last_error = None;
        self.chat.agent_turn_active = false;
        self.chat.agent_steps = 0;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.pending_apply_target = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_prewarm_seq = None;
        self.chat.acp_pending_prompt = None;
        self.chat.stream_seq = self.chat.stream_seq.wrapping_add(1);
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.thought.clear();
            rt.usage = None;
        }
    }

    /// Builds the ACP `mcpServers` entries from the workspace MCP config plus the built-in
    /// read-only workspace server, honoring the MCP enabled switches.
    fn acp_workspace_mcp_servers(&self) -> Vec<Value> {
        self.acp_workspace_mcp_servers_for(&crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            ..Default::default()
        })
    }

    /// Workspace MCP servers filtered by the transports the agent advertises.
    fn acp_workspace_mcp_servers_for(
        &self,
        capabilities: &crate::acp::Capabilities,
    ) -> Vec<Value> {
        let Some(root) = self.workspace_root.as_deref() else {
            return Vec::new();
        };
        let disabled = &self.chat.mcp_disabled;
        let mut servers: Vec<Value> = crate::mcp::workspace_mcp_servers_for_capabilities(
            root,
            capabilities.mcp_http,
            capabilities.mcp_sse,
        )
        .into_iter()
        .filter(|server| {
            let name = server.get("name").and_then(Value::as_str).unwrap_or("");
            !disabled.iter().any(|off| off == name)
        })
        .collect();
        let builtin_name = crate::workspace_mcp::SERVER_NAME;
        if !disabled.iter().any(|off| off == builtin_name)
            && !servers
                .iter()
                .any(|server| server.get("name").and_then(Value::as_str) == Some(builtin_name))
        {
            let extra: Vec<std::path::PathBuf> = self
                .workspace_folders
                .iter()
                .filter(|folder| folder.is_dir())
                .cloned()
                .collect();
            if let Some(entry) = crate::mcp::builtin_winc_server_entry(root, &extra) {
                servers.insert(0, entry);
            }
        }
        servers
    }

    /// Extra local workspace folders converted for ACP `additionalDirectories`.
    fn acp_additional_directories(&self) -> Vec<String> {
        self.workspace_folders
            .iter()
            .filter(|folder| folder.is_dir())
            .map(|folder| folder.to_string_lossy().into_owned())
            .collect()
    }

    /// Mirrors the active ACP session state into the page snapshot used by the renderer.
    pub(super) fn sync_acp_view(&self) {
        let view = if self.active_acp_backend() && self.chat.agent_mode {
            self.chat
                .acp
                .as_ref()
                .filter(|rt| rt.session_id.is_some())
                .map(|rt| page::AcpView {
                    modes: rt.modes.clone(),
                    config_options: rt.config_options.clone(),
                    commands: rt.commands.clone(),
                    thought: rt.thought.clone(),
                })
        } else {
            None
        };
        page::set_acp_view(view);
    }

    /// True when the input starts with a slash command advertised by the active ACP agent.
    pub(super) fn acp_advertises_command(&self, input: &str) -> bool {
        if !(self.chat.agent_mode && self.active_acp_backend()) {
            return false;
        }
        let Some(name) = input
            .split_whitespace()
            .next()
            .and_then(|token| token.strip_prefix('/'))
        else {
            return false;
        };
        !name.is_empty()
            && self.chat.acp.as_ref().is_some_and(|rt| {
                rt.commands
                    .iter()
                    .any(|command| command.name.eq_ignore_ascii_case(name))
            })
    }

    /// Updates the active mode (and any mirrored mode/thought config option) after an agent
    /// mode change or `session/set_mode`.
    fn acp_apply_mode_state(&mut self, mode_id: &str) {
        let Some(rt) = self.chat.acp.as_mut() else {
            return;
        };
        match &mut rt.modes {
            Some(modes) => {
                if !modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                    modes.available_modes.push(crate::acp::ModeOption {
                        id: mode_id.to_owned(),
                        name: mode_id.to_owned(),
                        description: String::new(),
                    });
                }
                modes.current_mode_id = mode_id.to_owned();
            }
            None => {
                rt.modes = Some(crate::acp::SessionModes {
                    current_mode_id: mode_id.to_owned(),
                    available_modes: vec![crate::acp::ModeOption {
                        id: mode_id.to_owned(),
                        name: mode_id.to_owned(),
                        description: String::new(),
                    }],
                });
            }
        }
        for option in &mut rt.config_options {
            let category = option.category.as_deref().unwrap_or("");
            let is_mode_option = category == "thought_level"
                || category == "mode"
                || option.id == "thought_level"
                || option.id == "mode";
            if matches!(option.kind, crate::acp::ConfigOptionKind::Select)
                && is_mode_option
                && option.options.iter().any(|value| value.value == mode_id)
            {
                option.current_value = mode_id.to_owned();
            }
        }
    }

    /// Replaces the ACP config options and mirrors a mode-like option back to `rt.modes`.
    fn acp_apply_config_options(&mut self, options: Vec<crate::acp::ConfigOption>) {
        let Some(rt) = self.chat.acp.as_mut() else {
            return;
        };
        rt.config_options = options;
        let new_mode = rt.config_options.iter().find_map(|option| {
            let category = option.category.as_deref().unwrap_or("");
            let is_mode_option = category == "thought_level"
                || category == "mode"
                || option.id == "thought_level"
                || option.id == "mode";
            (matches!(option.kind, crate::acp::ConfigOptionKind::Select) && is_mode_option)
                .then(|| option.current_value.clone())
        });
        if let (Some(modes), Some(mode_id)) = (rt.modes.as_mut(), new_mode) {
            if modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                modes.current_mode_id = mode_id;
            }
        }
        let picker_id = self
            .chat
            .acp_option_picker
            .as_ref()
            .map(|picker| picker.option.id.clone());
        if let Some(config_id) = picker_id {
            let updated = self.chat.acp.as_ref().and_then(|rt| {
                rt.config_options
                    .iter()
                    .find(|option| option.id == config_id)
                    .cloned()
            });
            match updated {
                Some(option) => {
                    if let Some(picker) = self.chat.acp_option_picker.as_mut() {
                        picker.option = option;
                    }
                }
                None => self.chat.acp_option_picker = None,
            }
        }
    }

    /// Applies `winc/change` on the ACP mode / config option selects.
    pub fn acp_handle_change(&mut self, id: &str, value: &Value) -> bool {
        if self.chat.session.streaming {
            return true;
        }
        if id == "acp_mode" {
            let Some(index) = select_index(value) else {
                return true;
            };
            let mode = self
                .chat
                .acp
                .as_ref()
                .and_then(|rt| rt.modes.as_ref())
                .and_then(|modes| modes.available_modes.get(index))
                .map(|mode| mode.id.clone());
            if let Some(mode) = mode {
                self.acp_set_mode(mode);
            }
            return true;
        }
        if let Some(config_id) = id.strip_prefix("acp_config:") {
            let Some(option) = self
                .chat
                .acp
                .as_ref()
                .and_then(|rt| rt.config_options.iter().find(|item| item.id == config_id))
                .cloned()
            else {
                return true;
            };
            match option.kind {
                crate::acp::ConfigOptionKind::Boolean => {
                    if let Some(flag) = value.as_bool() {
                        self.acp_set_config_option(config_id.to_owned(), Value::Bool(flag));
                    }
                }
                crate::acp::ConfigOptionKind::Select => {
                    let Some(index) = select_index(value) else {
                        return true;
                    };
                    if let Some(option) = option.options.get(index) {
                        self.acp_set_config_option(
                            config_id.to_owned(),
                            Value::String(option.value.clone()),
                        );
                    }
                }
            }
            return true;
        }
        false
    }

    /// Sends `session/set_mode`; the state updates when the agent responds.
    pub fn acp_set_mode(&mut self, mode_id: String) -> bool {
        if self.chat.session.streaming {
            return false;
        }
        let Some((conn, session_id)) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| Some((rt.conn.clone(), rt.session_id.clone()?)))
        else {
            return false;
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::SetMode(mode_id.clone());
        thread::spawn(move || {
            let result = crate::acp::session_set_mode(&conn, &session_id, &mode_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Sends `session/set_config_option`; the state updates when the agent responds.
    pub fn acp_set_config_option(&mut self, config_id: String, value: Value) -> bool {
        if self.chat.session.streaming {
            return false;
        }
        self.chat.acp_option_picker = None;
        let Some((conn, session_id)) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| Some((rt.conn.clone(), rt.session_id.clone()?)))
        else {
            return false;
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::SetConfig {
            id: config_id.clone(),
            value: value.clone(),
        };
        thread::spawn(move || {
            let result =
                crate::acp::session_set_config_option(&conn, &session_id, &config_id, &value);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls `session/list` when the agent advertises the capability.
    #[allow(dead_code)]
    pub fn acp_list_sessions(&mut self, cwd: String, cursor: Option<String>) -> bool {
        let Some((supported, conn)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.list, rt.conn.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support listing sessions.",
                "ACP agent 不支持列出会话。",
            );
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let append = cursor.as_deref().is_some_and(|cursor| !cursor.is_empty());
        thread::spawn(move || {
            let result = crate::acp::session_list(&conn, &cwd, cursor.as_deref());
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ListDone { result, append },
            });
        });
        true
    }

    /// Calls `session/load` when the agent advertises the capability.
    #[allow(dead_code)]
    pub fn acp_load_session(&mut self, session_id: String, cwd: String) -> bool {
        self.acp_reopen_session(session_id, cwd, true)
    }

    /// Calls `session/resume` when the agent advertises the capability.
    #[allow(dead_code)]
    pub fn acp_resume_session(&mut self, session_id: String, cwd: String) -> bool {
        self.acp_reopen_session(session_id, cwd, false)
    }

    #[allow(dead_code)]
    fn acp_reopen_session(&mut self, session_id: String, cwd: String, load: bool) -> bool {
        let Some((supported, conn, capabilities)) = self.chat.acp.as_ref().map(|rt| {
            (
                if load {
                    rt.capabilities.load
                } else {
                    rt.capabilities.resume
                },
                rt.conn.clone(),
                rt.capabilities.clone(),
            )
        }) else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return if load {
                self.acp_unavailable(
                    "The ACP agent does not support loading sessions.",
                    "ACP agent 不支持加载会话。",
                )
            } else {
                self.acp_unavailable(
                    "The ACP agent does not support resuming sessions.",
                    "ACP agent 不支持恢复会话。",
                )
            };
        }
        let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
        let supports_additional = capabilities.additional_directories;
        let additional_directories = if supports_additional {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let previous_messages = self.chat.session.current().messages.clone();
        let previous_summary = self.chat.session.current().summary.clone();
        self.acp_clear_turn_state();
        self.chat.session.clear_current();
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.reopen_backup = Some(crate::chat::AcpSessionBackup {
                session_id: rt.session_id.clone(),
                modes: rt.modes.clone(),
                config_options: rt.config_options.clone(),
                commands: rt.commands.clone(),
                usage: rt.usage.clone(),
                thought: rt.thought.clone(),
                messages: previous_messages,
                summary: previous_summary,
            });
            rt.session_id = Some(session_id.clone());
            rt.modes = None;
            rt.config_options.clear();
            rt.usage = None;
            rt.thought.clear();
        }
        self.sync_acp_view();
        let worker_tx = self.worker_tx.clone();
        let kind = if load {
            crate::acp::ControlKind::Load {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
            }
        } else {
            crate::acp::ControlKind::Resume {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
            }
        };
        let tab_id = self.active_tab_id;
        thread::spawn(move || {
            let result = if load {
                crate::acp::session_load_with_dirs(
                    &conn,
                    &session_id,
                    &cwd,
                    &mcp_servers,
                    &additional_directories,
                )
            } else {
                crate::acp::session_resume_with_dirs(
                    &conn,
                    &session_id,
                    &cwd,
                    &mcp_servers,
                    &additional_directories,
                )
            };
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        self.render_chat_full();
        true
    }

    /// Calls `session/close` when the agent advertises the capability.
    #[allow(dead_code)]
    pub fn acp_close_session(&mut self, session_id: String) -> bool {
        let Some((supported, conn)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.close, rt.conn.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support closing sessions.",
                "ACP agent 不支持关闭会话。",
            );
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Close(session_id.clone());
        thread::spawn(move || {
            let result = crate::acp::session_close(&conn, &session_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls `session/delete` when the agent advertises the capability.
    #[allow(dead_code)]
    pub fn acp_delete_session(&mut self, session_id: String) -> bool {
        let Some((supported, conn)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.delete, rt.conn.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support deleting sessions.",
                "ACP agent 不支持删除会话。",
            );
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Delete(session_id.clone());
        thread::spawn(move || {
            let result = crate::acp::session_delete(&conn, &session_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Starts a deferred `session/load` for a persisted conversation whose agent supports
    /// `session/load` but not `session/resume`. Local history is backed up before replay and
    /// restored on failure or when the agent replays no messages.
    fn acp_start_deferred_load(&mut self, seq: u64, session_id: String, cwd: String) {
        let Some((conn, capabilities)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.capabilities.clone()))
        else {
            return;
        };
        if !capabilities.load {
            log_warn!("deferred session/load requested but agent does not advertise loadSession");
            self.chat.session.set_current_acp_session_id(None);
            self.chat.acp_prewarm_seq = Some(seq);
            if !self.spawn_acp_session_setup(seq, None) {
                self.chat.acp_prewarm_seq = None;
            }
            return;
        }
        let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
        let additional_directories = if capabilities.additional_directories {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let previous_messages = self.chat.session.current().messages.clone();
        let previous_summary = self.chat.session.current().summary.clone();
        {
            let conversation = self.chat.session.current_mut();
            conversation.messages.clear();
            conversation.summary = None;
        }
        self.chat.session.last_error = None;
        self.chat.session.notice = Some(self.acp_text(
            "Restoring ACP session from saved conversation…",
            "正在从已保存对话恢复 ACP 会话…",
        ));
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.reopen_backup = Some(crate::chat::AcpSessionBackup {
                session_id: rt.session_id.clone(),
                modes: rt.modes.clone(),
                config_options: rt.config_options.clone(),
                commands: rt.commands.clone(),
                usage: rt.usage.clone(),
                thought: rt.thought.clone(),
                messages: previous_messages,
                summary: previous_summary,
            });
            rt.session_id = Some(session_id.clone());
            rt.modes = None;
            rt.config_options.clear();
            rt.usage = None;
            rt.thought.clear();
        }
        self.chat.acp_deferred_load_seq = Some(seq);
        self.chat.acp_prewarm_seq = Some(seq);
        self.sync_acp_view();
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Load {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
        };
        std::thread::spawn(move || {
            let result = crate::acp::session_load_with_dirs(
                &conn,
                &session_id,
                &cwd,
                &mcp_servers,
                &additional_directories,
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Calls experimental `session/fork` when the agent advertises the capability.
    #[allow(dead_code)]
    pub fn acp_fork_session(&mut self, session_id: String, cwd: String) -> bool {
        let Some((supported, conn, capabilities)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.fork, rt.conn.clone(), rt.capabilities.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support forking sessions.",
                "ACP agent 不支持派生会话。",
            );
        }
        let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
        let supports_additional = capabilities.additional_directories;
        let additional_directories = if supports_additional {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Fork {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
        };
        thread::spawn(move || {
            let result = crate::acp::session_fork_with_dirs(
                &conn,
                &session_id,
                &cwd,
                &mcp_servers,
                &additional_directories,
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls `authenticate` for one of the sign-in methods of `initialize`.
    #[allow(dead_code)]
    pub fn acp_authenticate(&mut self, method_id: String) -> bool {
        let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Authenticate(method_id.clone());
        thread::spawn(move || {
            let result = crate::acp::authenticate(&conn, &method_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Re-sends the ACP prompt that failed with an auth error once sign-in succeeds.
    fn retry_acp_after_auth(&mut self, blocks: Vec<Value>) -> bool {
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
        self.chat.agent_steps = 0;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.acp_permission = None;
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        log_debug!("acp auth retry seq={}", seq);
        self.start_acp_prompt(seq, blocks)
    }

    fn acp_setup_failed(&mut self, is_prompt: bool, message: String) {
        if is_prompt {
            self.chat.acp_prompt_blocks = None;
            self.finish_chat_error(message);
        } else {
            self.chat.acp_prewarm_seq = None;
            self.chat.acp_pending_prompt = None;
            self.chat.session.notice = Some(message);
            if self.chat.open {
                self.render_chat_full();
            }
        }
    }

    fn send_acp_prompt_on_session(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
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
    fn spawn_acp_session_setup(&mut self, seq: u64, blocks: Option<Vec<Value>>) -> bool {
        let is_prompt = blocks.is_some();
        let prefs = self.acp_prefs_for_active_agent();
        let acp_config = self.active_acp_config();
        let Some(command) = acp_config.acp_command_line() else {
            let message = self.acp_text(
                "ACP agent command is not configured (set acpAgent or acpCommand in plugin settings).",
                "未配置 ACP agent 命令（请在插件设置中选择 acpAgent 或填写 acpCommand）。",
            );
            self.acp_setup_failed(is_prompt, message);
            return false;
        };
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
            let mcp_servers = self.acp_workspace_mcp_servers();
            let resume_candidate = self
                .chat
                .acp_resume_candidate
                .take()
                .or_else(|| self.stored_resume_candidate());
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
            let display_line = launch_line.as_deref().unwrap_or(&command);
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
                    let display = launch_line.as_deref().unwrap_or(&command);
                    let message = match self.locale {
                        UiLocale::En => format!("Could not start ACP agent `{display}`: {err}"),
                        UiLocale::Zh => format!("无法启动 ACP agent `{display}`：{err}"),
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
            let thread_additional = additional_directories.clone();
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
                if blocks.is_none() && !capabilities.resume && capabilities.load {
                    if let Some(candidate) = resume_candidate
                        .as_ref()
                        .filter(|candidate| !candidate.session_id.trim().is_empty())
                    {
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
            let mcp_servers = self.acp_workspace_mcp_servers();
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
            if blocks.is_none() && !capabilities.resume && capabilities.load {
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
    pub(super) fn prewarm_acp(&mut self) {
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
            || self.active_acp_command_line().is_none()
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
    pub(super) fn start_acp_prompt(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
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
        self.spawn_acp_session_setup(seq, Some(blocks))
    }

    pub fn chat_acp_event(&mut self, event: AcpEvent) {
        match event {
            AcpEvent::Initialized {
                seq,
                capabilities,
                auth_methods,
            } => {
                let is_prewarm = self.chat.acp_prewarm_seq == Some(seq);
                if seq == self.chat.stream_seq || is_prewarm {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        rt.capabilities = capabilities;
                        rt.auth_methods = auth_methods;
                    }
                    if is_prewarm {
                        self.sync_acp_view();
                        if self.chat.open {
                            self.render_chat_full();
                        }
                    }
                }
            }
            AcpEvent::DeferredLoad {
                seq,
                session_id,
                cwd,
            } => {
                if self.chat.acp_prewarm_seq != Some(seq) {
                    return;
                }
                if self.chat.acp_pending_prompt.is_some() {
                    log_debug!("acp deferred session/load skipped: prompt already queued");
                    self.chat.session.set_current_acp_session_id(None);
                    if !self.spawn_acp_session_setup(seq, None) {
                        self.chat.acp_prewarm_seq = None;
                    }
                } else {
                    self.acp_start_deferred_load(seq, session_id, cwd);
                }
            }
            AcpEvent::SessionReady {
                seq,
                session_id,
                capabilities,
                auth_methods,
                modes,
                config_options,
            } => {
                let is_prewarm = self.chat.acp_prewarm_seq == Some(seq);
                if seq == self.chat.stream_seq || is_prewarm {
                    log_debug!(
                        "acp session ready seq={} prewarm={} session={} modes={} configs={}",
                        seq,
                        is_prewarm,
                        session_id,
                        modes.as_ref().map_or(0, |m| m.available_modes.len()),
                        config_options.len()
                    );
                    if let Some(rt) = self.chat.acp.as_mut() {
                        rt.session_id = Some(session_id.clone());
                        rt.capabilities = capabilities;
                        rt.auth_methods = auth_methods;
                        rt.modes = modes;
                        rt.config_options = config_options;
                        rt.usage = None;
                    }
                    self.chat
                        .session
                        .set_current_acp_session_id(Some(session_id));
                    if is_prewarm {
                        self.chat.acp_prewarm_seq = None;
                    }
                    self.sync_acp_view();
                    if is_prewarm {
                        if let Some((pseq, pblocks)) = self.chat.acp_pending_prompt.take() {
                            if pseq == self.chat.stream_seq && self.chat.session.streaming {
                                self.chat.session.notice = None;
                                if self.send_acp_prompt_on_session(pseq, pblocks) {
                                    if self.chat.open {
                                        self.render_chat_full();
                                    }
                                    return;
                                }
                                let message = self.acp_text(
                                    "No ACP session is available.",
                                    "当前没有可用的 ACP 会话。",
                                );
                                self.finish_chat_error(message);
                                return;
                            }
                        }
                        self.chat.session.notice = None;
                    } else if self.chat.session.streaming {
                        self.chat.session.notice = None;
                    }
                    if self.chat.open {
                        self.render_chat_full();
                    }
                }
            }
            AcpEvent::PromptDone { seq, result } => self.acp_prompt_done(seq, result),
            AcpEvent::ControlDone { kind, result } => self.acp_control_done(kind, result),
            AcpEvent::ListDone { result, append } => self.acp_list_done(result, append),
            AcpEvent::Incoming { conn_id, incoming } => {
                let current = self.chat.acp.as_ref().map(|rt| rt.conn_id);
                if current != Some(conn_id) {
                    return;
                }
                match incoming {
                    Incoming::Notification { method, params } => {
                        self.acp_notification(&method, &params);
                    }
                    Incoming::Request { id, method, params } => {
                        self.acp_request(id, &method, &params);
                    }
                    Incoming::Closed => self.acp_closed(),
                }
            }
        }
    }

    fn acp_error_message(&self, err: &AcpError, stderr: &str) -> String {
        let base = match self.locale {
            UiLocale::En => format!("ACP agent error ({}): {}", err.code, err.message),
            UiLocale::Zh => format!("ACP agent 错误（{}）：{}", err.code, err.message),
        };
        let process_error = err.code == crate::acp::CLOSED || err.code == crate::acp::TIMEOUT;
        if !process_error && stderr.trim().is_empty() {
            return base;
        }
        let mut message = base;
        if process_error || !stderr.trim().is_empty() {
            let acp_config = self.active_acp_config();
            if let Some(command) = acp_config.acp_command_line() {
                let line = acp_config.acp_launch_line(&command).unwrap_or(command);
                message.push_str(&match self.locale {
                    UiLocale::En => format!("\nCommand: {line}"),
                    UiLocale::Zh => format!("\n命令：{line}"),
                });
            }
        }
        if !stderr.trim().is_empty() {
            message.push_str("\nstderr:\n");
            message.push_str(stderr.trim_end());
        }
        message
    }

    fn acp_prompt_done(&mut self, seq: u64, result: Result<Value, AcpError>) {
        if self.chat.acp_prewarm_seq == Some(seq) {
            self.chat.acp_prewarm_seq = None;
            let pending = self.chat.acp_pending_prompt.take();
            if let Err(err) = result {
                log_warn!(
                    "acp session setup failed seq={} ({}): {}",
                    seq,
                    err.code,
                    err.message
                );
                let stderr = self
                    .chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.conn.error_output())
                    .unwrap_or_default();
                let message = self.acp_error_message(&err, &stderr);
                if !auth_error(&err) {
                    let resume = self.chat.acp_resume_candidate.take();
                    self.chat_reset_acp();
                    self.chat.acp_resume_candidate = resume;
                }
                if let Some((pseq, _)) = pending {
                    if pseq == self.chat.stream_seq && self.chat.session.streaming {
                        let attempted = self.chat.acp_prompt_blocks.take();
                        if auth_error(&err) {
                            if self.chat.acp.is_some() {
                                self.chat.acp_auth_retry = attempted;
                            }
                            self.chat.session.notice = Some(self.acp_auth_hint());
                        }
                        self.finish_chat_error(message);
                        return;
                    }
                }
                self.chat.session.notice = Some(if auth_error(&err) {
                    self.acp_auth_hint()
                } else {
                    message
                });
            }
            self.sync_acp_view();
            if self.chat.open {
                self.render_chat_full();
            }
            return;
        }
        if seq != self.chat.stream_seq || !self.chat.session.streaming {
            return;
        }
        self.chat.acp_permission = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.thought.clear();
        }
        self.sync_acp_view();
        match result {
            Ok(value) => {
                self.chat.acp_prompt_blocks = None;
                self.chat.acp_auth_retry = None;
                let stop = value
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn");
                let cancelled = stop == "cancelled";
                match stop {
                    "end_turn" => {
                        if self.chat.session.stream_buf.trim().is_empty() {
                            let message = self.acp_text(
                                "ACP agent returned an empty reply.",
                                "ACP agent 返回了空回复。",
                            );
                            self.chat.session.finish_stream(Err(message));
                        } else {
                            self.chat.session.finish_stream(Ok(String::new()));
                        }
                    }
                    "cancelled" => {
                        self.chat.session.stop_stream();
                        self.chat.session.notice = Some(self.acp_text("Stopped.", "已停止。"));
                    }
                    other => {
                        let message = match self.locale {
                            UiLocale::En => format!("ACP agent stopped: {other}"),
                            UiLocale::Zh => format!("ACP agent 已停止：{other}"),
                        };
                        self.chat.session.finish_stream(Err(message));
                    }
                }
                self.render_chat_full();
                self.acp_queue_after_turn(cancelled);
            }
            Err(err) => {
                let attempted = self.chat.acp_prompt_blocks.take();
                let stderr = self
                    .chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.conn.error_output())
                    .unwrap_or_default();
                if err.code == crate::acp::CLOSED || err.code == crate::acp::TIMEOUT {
                    self.acp_capture_resume_candidate();
                    let resume = self.chat.acp_resume_candidate.take();
                    self.chat_reset_acp();
                    self.chat.acp_resume_candidate = resume;
                }
                if auth_error(&err) {
                    if self.chat.acp.is_some() {
                        self.chat.acp_auth_retry = attempted;
                    }
                    self.chat.session.notice = Some(self.acp_auth_hint());
                }
                let message = self.acp_error_message(&err, &stderr);
                self.finish_chat_error(message);
            }
        }
    }

    fn acp_control_failed(&mut self, action: &str, err: &AcpError) {
        log_warn!("acp {} failed ({}): {}", action, err.code, err.message);
        let detail = match self.locale {
            UiLocale::En => format!("ACP {action} failed ({}): {}", err.code, err.message),
            UiLocale::Zh => format!("ACP {action} 失败（{}）：{}", err.code, err.message),
        };
        let message = if auth_error(err) {
            match self.locale {
                UiLocale::En => format!("{} ({detail})", self.acp_auth_hint()),
                UiLocale::Zh => format!("{}（{detail}）", self.acp_auth_hint()),
            }
        } else {
            detail
        };
        self.chat.session.notice = Some(message);
    }

    fn acp_control_done(&mut self, kind: crate::acp::ControlKind, result: Result<Value, AcpError>) {
        use crate::acp::ControlKind;
        let mut start_prewarm = false;
        match kind {
            ControlKind::SetMode(mode_id) => match result {
                Ok(value) => {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        if let Some(modes) = crate::acp::session_modes(&value["modes"]) {
                            rt.modes = Some(modes);
                        }
                    }
                    self.acp_apply_mode_state(&mode_id);
                }
                Err(err) => self.acp_control_failed("set_mode", &err),
            },
            ControlKind::SetConfig { id, value } => match result {
                Ok(result) => {
                    let updated = crate::acp::config_options(&result["configOptions"]);
                    if !updated.is_empty() {
                        self.acp_apply_config_options(updated);
                    } else if let Some(rt) = self.chat.acp.as_mut() {
                        let mut mirrored_mode = None;
                        if let Some(option) =
                            rt.config_options.iter_mut().find(|item| item.id == id)
                        {
                            match option.kind {
                                crate::acp::ConfigOptionKind::Boolean => {
                                    option.boolean_value = value.as_bool().unwrap_or(false);
                                    option.current_value = option.boolean_value.to_string();
                                }
                                crate::acp::ConfigOptionKind::Select => {
                                    if let Some(text) = value.as_str() {
                                        option.current_value = text.to_owned();
                                        let category = option.category.as_deref().unwrap_or("");
                                        let is_mode_option = category == "thought_level"
                                            || category == "mode"
                                            || option.id == "thought_level"
                                            || option.id == "mode";
                                        if is_mode_option {
                                            mirrored_mode = Some(text.to_owned());
                                        }
                                    }
                                }
                            }
                        }
                        if let (Some(modes), Some(mode_id)) = (rt.modes.as_mut(), mirrored_mode) {
                            if modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                                modes.current_mode_id = mode_id;
                            }
                        }
                    }
                    let remembered = self
                        .chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.config_options.iter().find(|option| option.id == id))
                        .filter(|option| option.category.as_deref() != Some("mode"))
                        .map(|_| match &value {
                            Value::Bool(flag) => flag.to_string(),
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        });
                    if let Some(text) = remembered {
                        self.remember_acp_option(&id, &text);
                    }
                }
                Err(err) => self.acp_control_failed("set_config_option", &err),
            },
            ControlKind::Authenticate(method_id) => match result {
                Ok(_) => {
                    let retried = self
                        .chat
                        .acp_auth_retry
                        .take()
                        .is_some_and(|blocks| self.retry_acp_after_auth(blocks));
                    let message = match (self.locale, retried) {
                        (UiLocale::En, true) => format!(
                            "ACP authentication completed: {method_id} — retrying the last prompt…"
                        ),
                        (UiLocale::Zh, true) => {
                            format!("ACP 认证完成：{method_id} — 正在重试上一条消息…")
                        }
                        (UiLocale::En, false) => {
                            format!("ACP authentication completed: {method_id}")
                        }
                        (UiLocale::Zh, false) => format!("ACP 认证完成：{method_id}"),
                    };
                    self.chat.session.notice = Some(message);
                    if !retried {
                        start_prewarm = true;
                    }
                }
                Err(err) => self.acp_control_failed("authenticate", &err),
            },
            ControlKind::List { .. } => {}
            ControlKind::Load { session_id, .. } => {
                let deferred_seq = self.chat.acp_deferred_load_seq.take();
                let pending = if deferred_seq.is_some() {
                    self.chat.acp_pending_prompt.take()
                } else {
                    None
                };
                let fallback_messages = if deferred_seq.is_some() {
                    self.chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.reopen_backup.as_ref())
                        .and_then(|backup| {
                            (!backup.messages.is_empty())
                                .then(|| (backup.messages.clone(), backup.summary.clone()))
                        })
                } else {
                    None
                };
                let ok = result.is_ok();
                self.acp_reopen_done(session_id, result, true);
                if let Some(seq) = deferred_seq {
                    if ok {
                        if self.chat.session.current().messages.is_empty() {
                            if let Some((messages, summary)) = fallback_messages {
                                let conversation = self.chat.session.current_mut();
                                conversation.messages = messages;
                                conversation.summary = summary;
                                self.chat.session.save();
                            }
                        }
                        if let Some((pseq, pblocks)) = pending {
                            self.chat.stream_seq = pseq;
                            self.chat.session.begin_stream();
                            self.chat.acp_prompt_blocks = Some(pblocks.clone());
                            self.chat.session.notice = None;
                            if self.send_acp_prompt_on_session(pseq, pblocks) {
                                if self.chat.open {
                                    self.render_chat_full();
                                }
                            } else {
                                let message = self.acp_text(
                                    "No ACP session is available.",
                                    "当前没有可用的 ACP 会话。",
                                );
                                self.finish_chat_error(message);
                            }
                        }
                    } else {
                        // A stored session can no longer be loaded (for example the agent
                        // deleted it). Start a fresh session instead of retrying load forever.
                        self.chat.session.set_current_acp_session_id(None);
                        self.chat.acp_prewarm_seq = Some(seq);
                        self.chat.acp_resume_candidate = None;
                        if let Some((pseq, pblocks)) = pending {
                            self.chat.stream_seq = pseq;
                            self.chat.session.begin_stream();
                            self.chat.acp_prompt_blocks = Some(pblocks.clone());
                            self.chat.acp_pending_prompt = Some((pseq, pblocks));
                        }
                        if !self.spawn_acp_session_setup(seq, None) {
                            self.chat.acp_prewarm_seq = None;
                        }
                    }
                }
            }
            ControlKind::Resume { session_id, .. } => {
                self.acp_reopen_done(session_id, result, false);
            }
            ControlKind::Close(session_id) => match result {
                Ok(_) => {
                    let current =
                        self.chat.acp.as_ref().is_some_and(|rt| {
                            rt.session_id.as_deref() == Some(session_id.as_str())
                        });
                    if current {
                        self.acp_clear_current_session();
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => "Closed the active ACP session.".to_owned(),
                            UiLocale::Zh => "已关闭当前 ACP 会话。".to_owned(),
                        });
                    } else {
                        self.acp_set_notice("ACP session closed.", "已关闭 ACP 会话。");
                    }
                }
                Err(err) => self.acp_control_failed("close", &err),
            },
            ControlKind::Delete(session_id) => match result {
                Ok(_) => {
                    let current = self.chat.acp.as_mut().is_some_and(|rt| {
                        rt.sessions.retain(|item| item.id != session_id);
                        rt.session_id.as_deref() == Some(session_id.as_str())
                    });
                    if current {
                        self.acp_clear_current_session();
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => "Deleted the active ACP session.".to_owned(),
                            UiLocale::Zh => "已删除当前 ACP 会话。".to_owned(),
                        });
                    } else {
                        self.acp_set_notice("ACP session deleted.", "已删除 ACP 会话。");
                    }
                }
                Err(err) => self.acp_control_failed("delete", &err),
            },
            ControlKind::Fork { .. } => match result {
                Ok(value) => {
                    let resolved = value["sessionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                    if let Some(resolved) = resolved {
                        if let Some(rt) = self.chat.acp.as_mut() {
                            rt.session_id = Some(resolved.clone());
                            if let Some(modes) = crate::acp::session_modes(&value["modes"]) {
                                rt.modes = Some(modes);
                            }
                            let configs = crate::acp::config_options(&value["configOptions"]);
                            if !configs.is_empty() {
                                rt.config_options = configs;
                            }
                            rt.usage = None;
                            rt.thought.clear();
                            rt.reopen_backup = None;
                        }
                        self.chat
                            .session
                            .set_current_acp_session_id(Some(resolved.clone()));
                        self.acp_set_notice(
                            &format!("Forked ACP session: {resolved}"),
                            &format!("已派生 ACP 会话：{resolved}"),
                        );
                    } else {
                        self.chat.session.notice = Some(self.acp_text(
                            "ACP session/fork did not return a sessionId.",
                            "ACP session/fork 未返回 sessionId。",
                        ));
                    }
                }
                Err(err) => self.acp_control_failed("fork", &err),
            },
        }
        self.sync_acp_view();
        if self.chat.open {
            self.render_chat_full();
        }
        if start_prewarm {
            self.prewarm_acp();
        }
    }

    /// Applies a `session/load`/`session/resume` result, rolling back on failure.
    fn acp_reopen_done(&mut self, session_id: String, result: Result<Value, AcpError>, load: bool) {
        match result {
            Ok(value) => {
                let resolved = value["sessionId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or(session_id);
                let modes = crate::acp::session_modes(&value["modes"]);
                let configs = crate::acp::config_options(&value["configOptions"]);
                // Flush any replayed assistant message received while session/load was in flight.
                if self.chat.session.streaming && !self.chat.session.stream_buf.trim().is_empty() {
                    self.chat.session.finish_stream(Ok(String::new()));
                }
                self.acp_clear_turn_state();
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.session_id = Some(resolved.clone());
                    if let Some(modes) = modes {
                        rt.modes = Some(modes);
                    }
                    if !configs.is_empty() {
                        rt.config_options = configs;
                    }
                    rt.usage = None;
                    rt.thought.clear();
                    rt.reopen_backup = None;
                }
                self.chat
                    .session
                    .set_current_acp_session_id(Some(resolved.clone()));
                self.acp_sync_listed_title(&resolved);
                if load {
                    self.acp_set_notice("ACP session loaded.", "已加载 ACP 会话。");
                } else {
                    self.acp_set_notice("ACP session resumed.", "已恢复 ACP 会话。");
                }
            }
            Err(err) => {
                let mut restored_messages = None;
                let mut restored_summary = None;
                self.acp_clear_turn_state();
                if let Some(rt) = self.chat.acp.as_mut() {
                    if let Some(backup) = rt.reopen_backup.take() {
                        rt.session_id = backup.session_id;
                        rt.modes = backup.modes;
                        rt.config_options = backup.config_options;
                        rt.commands = backup.commands;
                        rt.usage = backup.usage;
                        rt.thought = backup.thought;
                        restored_messages = Some(backup.messages);
                        restored_summary = Some(backup.summary);
                    }
                }
                if let Some(messages) = restored_messages {
                    let conv = self.chat.session.current_mut();
                    conv.messages = messages;
                    conv.summary = restored_summary.flatten();
                    self.chat.session.save();
                }
                self.acp_control_failed(if load { "load" } else { "resume" }, &err);
            }
        }
    }

    /// Clears the active session state after its `session/close`/`session/delete` succeeds.
    fn acp_clear_current_session(&mut self) {
        self.chat.session.set_current_acp_session_id(None);
        self.chat.acp_session_picker = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.session_id = None;
            rt.modes = None;
            rt.config_options.clear();
            rt.commands.clear();
            rt.thought.clear();
            rt.usage = None;
            rt.reopen_backup = None;
        }
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.acp_deferred_load_seq = None;
        self.chat.acp_resume_candidate = None;
        self.acp_clear_turn_state();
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

    fn acp_capture_resume_candidate(&mut self) {
        let Some(rt) = self.chat.acp.as_ref() else {
            return;
        };
        let Some(session_id) = rt
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        self.chat.acp_resume_candidate = Some(crate::chat::AcpResumeCandidate {
            session_id,
            modes: rt.modes.clone(),
            config_options: rt.config_options.clone(),
            auth_methods: rt.auth_methods.clone(),
        });
    }

    fn acp_list_done(
        &mut self,
        result: Result<(Vec<crate::acp::ListedSession>, Option<String>), AcpError>,
        append: bool,
    ) {
        match result {
            Ok((sessions, next)) => {
                log_debug!(
                    "acp session/list: {} session(s), next={:?}",
                    sessions.len(),
                    next
                );
                if let Some(rt) = self.chat.acp.as_mut() {
                    if append {
                        for session in sessions {
                            if let Some(existing) =
                                rt.sessions.iter_mut().find(|item| item.id == session.id)
                            {
                                *existing = session;
                            } else {
                                rt.sessions.push(session);
                            }
                        }
                    } else {
                        rt.sessions = sessions;
                    }
                    rt.sessions_next = next;
                }
                let total = self.chat.acp.as_ref().map_or(0, |rt| rt.sessions.len());
                if let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone()) {
                    self.acp_sync_listed_title(&session_id);
                }
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Loaded {total} ACP session(s)."),
                    UiLocale::Zh => format!("已加载 {total} 个 ACP 会话。"),
                });
            }
            Err(err) => self.acp_control_failed("session/list", &err),
        }
        self.sync_acp_view();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Applies a `session/list` title to the current conversation when the user has not locked
    /// the title with a manual rename.
    fn acp_sync_listed_title(&mut self, session_id: &str) {
        let title = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| rt.sessions.iter().find(|item| item.id == session_id))
            .and_then(|item| item.title.clone());
        if let Some(title) = title {
            let conv_id = self.chat.session.current().id;
            self.chat.session.set_session_title(conv_id, &title);
        }
    }

    fn acp_notification(&mut self, method: &str, params: &Value) {
        if method == "$/cancel_request" {
            self.acp_cancel_request(params);
            return;
        }
        if method != "session/update" {
            return;
        }
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(rt) = self.chat.acp.as_ref() else {
            return;
        };
        let mut subagent_index = None;
        match &rt.session_id {
            Some(current) if !session.is_empty() && current != session => {
                subagent_index = self
                    .chat
                    .acp_subagents
                    .iter()
                    .position(|sub| !sub.session_id.is_empty() && sub.session_id == session);
                if subagent_index.is_none() {
                    return;
                }
            }
            None if !session.is_empty() => {
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.session_id = Some(session.to_owned());
                }
            }
            _ => {}
        }
        let Some(update_value) = params.get("update") else {
            return;
        };
        if let Some(index) = subagent_index {
            self.acp_apply_subagent_update(index, update_value);
            return;
        }
        match update(update_value) {
            Update::Message(text) => {
                let replaying = self
                    .chat
                    .acp
                    .as_ref()
                    .is_some_and(|rt| rt.reopen_backup.is_some());
                if (!self.chat.session.streaming && !replaying) || text.is_empty() {
                    return;
                }
                if !self.chat.session.streaming {
                    self.chat.session.begin_stream();
                }
                self.chat.session.append_delta(&text);
                if self.chat.open {
                    self.chat.dirty_stream = true;
                    if self.chat.flush_at.is_none() {
                        self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
                    }
                }
            }
            Update::Image(image) => {
                self.acp_record_message_image(image, false);
            }
            Update::UserImage(image) => {
                self.acp_record_message_image(image, true);
            }
            Update::UserMessage(text) => {
                if text.is_empty() {
                    return;
                }
                let replaying = self
                    .chat
                    .acp
                    .as_ref()
                    .is_some_and(|rt| rt.reopen_backup.is_some());
                if !replaying
                    && self
                        .chat
                        .session
                        .current()
                        .messages
                        .last()
                        .is_some_and(|message| message.role == "user" && message.content == text)
                {
                    return;
                }
                if replaying {
                    if let Some(last) = self
                        .chat
                        .session
                        .current_mut()
                        .messages
                        .last_mut()
                        .filter(|message| message.role == "user")
                    {
                        last.content.push_str(&text);
                    } else {
                        self.chat
                            .session
                            .current_mut()
                            .messages
                            .push(ChatMessage::new("user", text));
                    }
                } else {
                    self.chat
                        .session
                        .current_mut()
                        .messages
                        .push(ChatMessage::new("user", text));
                }
                self.chat.session.save();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Tool(report) => self.acp_record_tool(&report),
            Update::Plan(entries) => {
                self.chat.acp_plans.clear();
                self.chat.acp_plans.push(("default".to_owned(), entries));
                self.rebuild_acp_plan_todos();
                self.render_chat_full();
            }
            Update::PlanEntries { plan_id, entries } => {
                let plan_id = if plan_id.trim().is_empty() {
                    "default".to_owned()
                } else {
                    plan_id.trim().to_owned()
                };
                if let Some(existing) = self
                    .chat
                    .acp_plans
                    .iter_mut()
                    .find(|(existing_id, _)| existing_id == &plan_id)
                {
                    existing.1 = entries;
                } else {
                    self.chat.acp_plans.push((plan_id, entries));
                }
                self.rebuild_acp_plan_todos();
                self.render_chat_full();
            }
            Update::PlanRemoved(plan_id) => {
                let plan_id = if plan_id.trim().is_empty() {
                    "default"
                } else {
                    plan_id.trim()
                };
                self.chat
                    .acp_plans
                    .retain(|(existing_id, _)| existing_id != plan_id);
                self.rebuild_acp_plan_todos();
                self.render_chat_full();
            }
            Update::Notice { severity, title } => {
                log_debug!("acp notice ({}): {}", severity, title);
                self.chat.session.notice = Some(title);
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Compaction {
                id,
                status,
                summary,
                error,
            } => {
                let existing = self.chat.acp_compaction.take();
                let mut state = existing
                    .filter(|state| {
                        id.is_empty()
                            || state.compaction_id == id
                            || state.compaction_id.is_empty()
                    })
                    .unwrap_or_default();
                if !id.is_empty() {
                    state.compaction_id = id;
                }
                state.status = status.clone();
                if let Some(summary) = summary {
                    state.summary = summary.unwrap_or_default();
                }
                if let Some(error) = error {
                    state.error = error.unwrap_or_default();
                }
                let message = match status.to_ascii_lowercase().as_str() {
                    "in_progress" => self.acp_text("Compacting context…", "正在压缩上下文…"),
                    "completed" => self.acp_text("Context compacted.", "上下文已压缩。"),
                    "failed" => {
                        let detail = state.error.trim();
                        if detail.is_empty() {
                            self.acp_text("Context compaction failed.", "上下文压缩失败。")
                        } else {
                            match self.locale {
                                UiLocale::En => format!("Context compaction failed: {detail}"),
                                UiLocale::Zh => format!("上下文压缩失败：{detail}"),
                            }
                        }
                    }
                    "cancelled" => self.acp_text("Context compaction cancelled.", "上下文压缩已取消。"),
                    other => format!("ACP compaction: {other}"),
                };
                self.chat.acp_compaction = Some(state);
                self.chat.session.notice = Some(message);
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::CompactionSummary { id, text } => {
                let existing = self.chat.acp_compaction.take();
                let mut state = existing
                    .filter(|state| {
                        id.is_empty()
                            || state.compaction_id == id
                            || state.compaction_id.is_empty()
                    })
                    .unwrap_or_default();
                if !id.is_empty() {
                    state.compaction_id = id;
                }
                if state.status.is_empty() {
                    state.status = "in_progress".to_owned();
                }
                state.summary.push_str(&text);
                self.chat.acp_compaction = Some(state);
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Thought(text) => {
                if text.is_empty() {
                    return;
                }
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.thought.push_str(&text);
                }
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Commands(commands) => {
                log_debug!(
                    "acp available commands: {} ({:?})",
                    commands.len(),
                    commands
                        .iter()
                        .map(|command| command.name.as_str())
                        .collect::<Vec<_>>()
                );
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.commands = commands;
                }
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::ConfigOptions(options) => {
                if options.is_empty() {
                    return;
                }
                log_debug!(
                    "acp config options: {:?}",
                    options
                        .iter()
                        .map(|option| (option.id.as_str(), option.current_value.as_str()))
                        .collect::<Vec<_>>()
                );
                self.acp_apply_config_options(options);
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Mode(mode_id) => {
                log_debug!("acp current mode: {}", mode_id);
                self.acp_apply_mode_state(&mode_id);
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Usage(usage) => {
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.usage = Some(usage);
                }
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::SessionInfo { title, updated } => {
                self.acp_apply_session_info(title, updated);
            }
            Update::Subagent(report) => {
                self.acp_report_subagent(report);
            }
            // Directed session messages are handled on the child session that receives them.
            Update::Directed { .. } => {}
            Update::Ignored => {}
        }
    }

    /// Registers or updates a subagent child session reported by `subagent_update`.
    fn acp_report_subagent(&mut self, report: crate::acp::SubagentReport) {
        let replaying = self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.reopen_backup.is_some());
        let at = match self
            .chat
            .acp_subagents
            .iter()
            .position(|sub| sub.session_id == report.session)
        {
            Some(at) => at,
            None => {
                self.chat.acp_subagents.push(crate::chat::AcpSubagent {
                    session_id: report.session,
                    status: "unknown".to_owned(),
                    ..Default::default()
                });
                self.chat.acp_subagents.len() - 1
            }
        };
        let ended_session = {
            let sub = &mut self.chat.acp_subagents[at];
            if let Some(title) = report.title {
                sub.title = title;
            }
            if let Some(description) = report.description {
                sub.description = description;
            }
            if let Some(cancel) = report.cancel {
                sub.can_cancel = cancel && !replaying;
            }
            if let Some((status, error)) = report.work {
                sub.status = if replaying && matches!(status.as_str(), "in_progress" | "pending") {
                    "unknown".to_owned()
                } else {
                    status
                };
                sub.error = error;
            }
            if replaying && sub.active() {
                sub.status = "unknown".to_owned();
                sub.can_cancel = false;
            }
            matches!(sub.status.as_str(), "failed" | "cancelled")
                .then(|| sub.session_id.clone())
        };
        if let Some(session_id) = ended_session {
            self.acp_cancel_subagent_permission(&session_id);
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Applies updates that arrive on a subagent child session to its inline card log.
    fn acp_apply_subagent_update(&mut self, index: usize, update_value: &Value) {
        if index >= self.chat.acp_subagents.len() {
            return;
        }
        let message_id = update_value
            .get("messageId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let session_update = update_value
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        log_debug!(
            "acp subagent update index={} kind={} status={}",
            index,
            session_update,
            update_value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
        );
        match update(update_value) {
            Update::Message(text) => {
                if text.is_empty() {
                    return;
                }
                if let Some(sub) = self.chat.acp_subagents.get_mut(index) {
                    sub.push_message(message_id, &text);
                }
                self.acp_schedule_subagent_render();
            }
            Update::Thought(text) => {
                if text.is_empty() {
                    return;
                }
                if let Some(sub) = self.chat.acp_subagents.get_mut(index) {
                    sub.push_thought(message_id, &text);
                }
                self.acp_schedule_subagent_render();
            }
            Update::Tool(report) => {
                if let Some(sub) = self.chat.acp_subagents.get_mut(index) {
                    sub.push_tool(&report);
                }
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Directed {
                id,
                sender,
                text,
                more,
                ..
            } => {
                let Some(sub) = self.chat.acp_subagents.get_mut(index) else {
                    return;
                };
                let from_child = sender.as_deref() == Some(sub.session_id.as_str());
                if !text.is_empty() {
                    sub.push_directed(&id, &text, more, from_child);
                }
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Subagent(report) => {
                self.acp_report_subagent(report);
            }
            _ => {}
        }
    }

    fn acp_schedule_subagent_render(&mut self) {
        if self.chat.open && !self.background_dispatch {
            self.chat.dirty_full = true;
            if self.chat.flush_at.is_none() {
                self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
            }
        }
    }

    /// Answers a pending permission request that belongs to the given child session as cancelled.
    fn acp_cancel_subagent_permission(&mut self, session_id: &str) {
        let matches = self
            .chat
            .acp_permission
            .as_ref()
            .is_some_and(|pending| pending.session_id.as_deref() == Some(session_id));
        if matches {
            if let Some(pending) = self.chat.acp_permission.take() {
                pending.conn.respond(
                    &pending.request_id,
                    Ok(json!({ "outcome": { "outcome": "cancelled" } })),
                );
            }
        }
    }

    /// Marks active subagents unknown after the ACP connection is lost.
    fn acp_lose_subagents(&mut self) {
        for sub in &mut self.chat.acp_subagents {
            sub.session_id.clear();
            sub.can_cancel = false;
            if sub.active() {
                sub.status = "unknown".to_owned();
            }
        }
    }

    /// Expands or collapses a subagent's inline log card.
    pub(super) fn acp_subagent_toggle(&mut self, index: usize) {
        if index >= self.chat.acp_subagents.len() {
            return;
        }
        self.chat.acp_subagent_open = if self.chat.acp_subagent_open == Some(index) {
            None
        } else {
            Some(index)
        };
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Stops one subagent child session without cancelling the main session.
    pub(super) fn acp_subagent_stop(&mut self, index: usize) {
        let Some(sub) = self.chat.acp_subagents.get(index) else {
            return;
        };
        if !sub.can_stop() || sub.session_id.is_empty() {
            return;
        }
        let session_id = sub.session_id.clone();
        self.acp_cancel_subagent_permission(&session_id);
        if let Some(rt) = &self.chat.acp {
            rt.conn
                .notify("session/cancel", json!({ "sessionId": session_id }));
            log_debug!("acp subagent cancel: {}", session_id);
        }
        self.chat.session.notice = Some(self.acp_text("Stopping subagent…", "正在停止子代理…"));
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Rebuilds the visible todo card from all ACP plan entries in order.
    fn rebuild_acp_plan_todos(&mut self) {
        let mut items = Vec::new();
        for (_, entries) in &self.chat.acp_plans {
            for (content, status) in entries {
                let text: String = content.trim().chars().take(160).collect();
                if text.is_empty() {
                    continue;
                }
                items.push(crate::chat::TodoItem {
                    text,
                    status: match status.as_str() {
                        "completed" => crate::chat::TodoStatus::Completed,
                        "in_progress" | "in-progress" => crate::chat::TodoStatus::InProgress,
                        _ => crate::chat::TodoStatus::Pending,
                    },
                });
            }
        }
        self.chat.todo_items = items;
    }

    /// Applies `session_info_update` (experimental): updates the session-list entry and, when the user has not
    /// manually renamed the conversation, the active conversation title (shown on the tab).
    fn acp_apply_session_info(
        &mut self,
        title: Option<String>,
        updated: Option<String>,
    ) -> bool {
        let mut changed = false;
        let mut title_applied = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            let session_id = rt.session_id.clone().unwrap_or_default();
            if let Some(entry) = rt
                .sessions
                .iter_mut()
                .find(|entry| entry.id == session_id)
            {
                if let Some(title) = &title {
                    if entry.title.as_deref() != Some(title.as_str()) {
                        entry.title = Some(title.clone());
                        changed = true;
                    }
                }
                if let Some(updated) = &updated {
                    if entry.updated.as_deref() != Some(updated.as_str()) {
                        entry.updated = Some(updated.clone());
                        changed = true;
                    }
                }
            }
            if let Some(title) = title {
                title_applied = Some(title);
            }
        }
        if let Some(title) = title_applied {
            let conv_id = self.chat.session.current().id;
            if self.chat.session.set_session_title(conv_id, &title) {
                changed = true;
            }
        }
        if changed {
            self.sync_acp_view();
            if self.chat.open {
                self.render_chat_full();
            }
        }
        changed
    }

    fn acp_record_tool(&mut self, report: &crate::acp::ToolReport) {
        if report.id.is_empty() {
            return;
        }
        let id = report.id.clone();
        let title = report
            .title
            .clone()
            .or_else(|| report.target.clone())
            .or_else(|| report.kind.clone())
            .unwrap_or_else(|| "tool".to_owned());
        let known = self
            .chat
            .session
            .current()
            .messages
            .iter()
            .any(|message| message.tool_calls.iter().any(|call| call.id == id));
        if !known {
            self.chat
                .session
                .current_mut()
                .messages
                .push(ChatMessage::assistant_tool_calls(
                    "",
                    vec![ToolCall {
                        id: id.clone(),
                        name: title,
                        arguments: report.input.clone().unwrap_or_default(),
                    }],
                ));
            self.chat.session.save();
        }
        let mut parts = Vec::new();
        if let Some(status) = report
            .status
            .as_deref()
            .filter(|status| !status.trim().is_empty())
        {
            parts.push(format!("status: {status}"));
        }
        if let Some(items) = &report.content {
            parts.extend(format_tool_content(items));
        }
        let text = parts.join("\n");
        let tool_images: Vec<crate::chat::image::ImageAttachment> = report
            .images
            .iter()
            .filter_map(|image| {
                crate::chat::image::ImageAttachment::from_base64(
                    &image.mime,
                    &image.data,
                    Some("tool image"),
                )
                .map_err(|err| log_warn!("acp tool image skipped: {}", err))
                .ok()
            })
            .collect();
        if !text.trim().is_empty() || !tool_images.is_empty() {
            let clipped = tools::truncate_output(&text, tools::MAX_TOOL_RESULT_CHARS);
            let has_tool_message = {
                let messages = &self.chat.session.current().messages;
                messages.iter().any(|message| {
                    message.role == "tool"
                        && message.tool_call_id.as_deref() == Some(id.as_str())
                })
            };
            if !has_tool_message {
                self.chat.session.push_tool_result(&id, &clipped);
            }
            let messages = &mut self.chat.session.current_mut().messages;
            if let Some(existing) = messages.iter_mut().rev().find(|message| {
                message.role == "tool" && message.tool_call_id.as_deref() == Some(id.as_str())
            }) {
                let mut changed = false;
                if !text.trim().is_empty() && existing.content != clipped {
                    existing.content = clipped;
                    changed = true;
                }
                for image in tool_images {
                    if !existing
                        .images
                        .iter()
                        .any(|known| known.path == image.path)
                    {
                        existing.images.push(image);
                        changed = true;
                    }
                }
                if changed {
                    self.chat.session.save();
                }
            }
        }
        self.render_chat_full();
    }

    fn acp_record_message_image(&mut self, image: crate::acp::ImageData, user: bool) {
        let replaying = self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.reopen_backup.is_some());
        if user && !replaying {
            return;
        }
        let role = if user { "user" } else { "assistant" };
        let attachment = match crate::chat::image::ImageAttachment::from_base64(
            &image.mime,
            &image.data,
            Some(if user { "user image" } else { "agent image" }),
        ) {
            Ok(attachment) => attachment,
            Err(err) => {
                log_warn!("acp message image skipped: {}", err);
                return;
            }
        };
        let mut appended = false;
        if user {
            if let Some(last) = self
                .chat
                .session
                .current_mut()
                .messages
                .last_mut()
                .filter(|message| message.role == role)
            {
                if !last.images.iter().any(|known| known.path == attachment.path) {
                    last.images.push(attachment.clone());
                }
                appended = true;
            }
        }
        if !appended {
            let mut message = ChatMessage::new(role, "");
            message.images.push(attachment);
            self.chat.session.current_mut().messages.push(message);
        }
        self.chat.session.save();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn acp_request(&mut self, id: Value, method: &str, params: &Value) {
        let Some((conn, owner)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.conn_id))
        else {
            return;
        };
        match method {
            "session/request_permission" => {
                let session = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let subagent_name = if session.is_empty() {
                    None
                } else {
                    self.chat
                        .acp_subagents
                        .iter()
                        .find(|sub| !sub.session_id.is_empty() && sub.session_id == session)
                        .map(crate::chat::AcpSubagent::name)
                };
                if let Some(rt) = self.chat.acp.as_ref() {
                    if let Some(current) = &rt.session_id {
                        if !session.is_empty() && current != session && subagent_name.is_none() {
                            conn.respond(&id, Ok(json!({ "outcome": { "outcome": "cancelled" } })));
                            return;
                        }
                    }
                }
                if let Some(old) = self.chat.acp_permission.take() {
                    old.conn.respond(
                        &old.request_id,
                        Ok(json!({ "outcome": { "outcome": "cancelled" } })),
                    );
                }
                let Some((tool, options)) = permission_request(params) else {
                    conn.respond(
                        &id,
                        Err(AcpError::new(INVALID_PARAMS, "invalid permission request")),
                    );
                    return;
                };
                let mut summary = tool
                    .title
                    .clone()
                    .or_else(|| tool.target.clone())
                    .or_else(|| tool.kind.clone())
                    .unwrap_or_else(|| "tool".to_owned());
                if let Some(name) = &subagent_name {
                    summary = format!("{name} · {summary}");
                }
                let mut detail = String::new();
                if let Some(kind) = &tool.kind {
                    detail.push_str(&format!("kind: {kind}\n"));
                }
                if let Some(target) = &tool.target {
                    detail.push_str(&format!("target: {target}\n"));
                }
                if let Some(input) = &tool.input {
                    detail.push_str(input);
                    detail.push('\n');
                }
                if let Some(items) = &tool.content {
                    let content = format_tool_content(items).join("\n");
                    if !content.trim().is_empty() {
                        detail.push_str("content: ");
                        detail.push_str(&tools::truncate_output(&content, 4000));
                        detail.push('\n');
                    }
                }
                detail.push_str("options: ");
                detail.push_str(
                    &options
                        .iter()
                        .map(|option| option.name.clone())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
                self.chat.acp_permission = Some(AcpPermission {
                    request_id: id,
                    conn,
                    session_id: (!session.is_empty()).then(|| session.to_owned()),
                    summary,
                    detail,
                    options,
                });
                self.render_chat_full();
            }
            "fs/read_text_file" => {
                let result = self.acp_read_text_file(params);
                match result {
                    Ok(content) => conn.respond(&id, Ok(json!({ "content": content }))),
                    Err(err) => conn.respond(&id, Err(err)),
                }
            }
            "fs/write_text_file" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let content = params
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                match self.acp_resolve_path(&path) {
                    Ok((resolved, display)) => {
                        let root = self.workspace_root.clone().unwrap_or_default();
                        let before = tools::read_file_text(&root, &resolved, &self.docs).ok();
                        let abs_path = resolved.to_string_lossy().replace('\\', "/");
                        let id_rpc = self.alloc_id();
                        self.pending.insert(
                            id_rpc,
                            PendingRpcEntry {
                                sent_at: Instant::now(),
                                tab_id: self.active_tab_id,
                                request: PendingRpcRequest::AcpWrite {
                                    request_id: id,
                                    conn,
                                    abs_path: abs_path.clone(),
                                    display_path: display,
                                    before,
                                    after: content.clone(),
                                },
                            },
                        );
                        self.rpc.request(
                            id_rpc,
                            "winc/writeFile",
                            json!({ "path": abs_path, "text": content }),
                        );
                    }
                    Err(message) => {
                        conn.respond(&id, Err(AcpError::new(INVALID_PARAMS, message)));
                    }
                }
            }
            "terminal/create" => {
                let result = acp_terminal_create(owner, self.workspace_root.as_deref(), params);
                match result {
                    Ok(value) => conn.respond(&id, Ok(value)),
                    Err(err) => conn.respond(&id, Err(err)),
                }
            }
            "terminal/output" => match acp_terminal_output(owner, params) {
                Ok(value) => conn.respond(&id, Ok(value)),
                Err(err) => conn.respond(&id, Err(err)),
            },
            "terminal/wait_for_exit" => match terminal_lookup(params, owner) {
                Ok(entry) => {
                    let conn = conn.clone();
                    let id = id.clone();
                    thread::spawn(move || {
                        let code = entry.wait_for_exit();
                        conn.respond(&id, Ok(json!({ "exitCode": code, "signal": null })));
                    });
                }
                Err(err) => conn.respond(&id, Err(err)),
            },
            "terminal/kill" => match acp_terminal_kill(owner, params) {
                Ok(value) => conn.respond(&id, Ok(value)),
                Err(err) => conn.respond(&id, Err(err)),
            },
            "terminal/release" => match acp_terminal_release(owner, params) {
                Ok(value) => conn.respond(&id, Ok(value)),
                Err(err) => conn.respond(&id, Err(err)),
            },
            other => {
                conn.respond(
                    &id,
                    Err(AcpError::new(
                        METHOD_NOT_FOUND,
                        format!("unsupported method {other}"),
                    )),
                );
            }
        }
    }

    fn acp_resolve_path(&mut self, input: &str) -> Result<(PathBuf, String), String> {
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            return Err("no workspace folder is open".to_owned());
        };
        let root_canon = root
            .canonicalize()
            .map_err(|e| format!("workspace root unavailable: {e}"))?;
        let resolved = tools::resolve_path(&root, input)?;
        let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
        let check = root.join(rel);
        let name = check.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check), name) {
            return Err("blocked by privacy policy".to_owned());
        }
        let display = tools::display_rel(&root, &resolved);
        Ok((resolved, display))
    }

    fn acp_read_text_file(&mut self, params: &Value) -> Result<String, AcpError> {
        let path = params.get("path").and_then(Value::as_str).unwrap_or("");
        let (resolved, _) = self
            .acp_resolve_path(path)
            .map_err(|message| AcpError::new(INVALID_PARAMS, message))?;
        let root = self.workspace_root.clone().unwrap_or_default();
        let text = tools::read_file_text(&root, &resolved, &self.docs)
            .map_err(|message| AcpError::new(INTERNAL, message))?;
        let line = params
            .get("line")
            .and_then(Value::as_u64)
            .map(|n| n.max(1) as usize);
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        if line.is_none() && limit.is_none() {
            return Ok(text);
        }
        let start = line.unwrap_or(1);
        let take = limit.unwrap_or(usize::MAX);
        Ok(text
            .lines()
            .skip(start - 1)
            .take(take)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub(super) fn acp_write_response(
        &mut self,
        request_id: &Value,
        conn: &Arc<Connection>,
        target: (&str, &str),
        staged: (Option<String>, String),
        msg: &Value,
    ) {
        let (abs_path, display_path) = target;
        let (before, after) = staged;
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            conn.respond(
                request_id,
                Err(AcpError::new(
                    INTERNAL,
                    format!("failed to write {display_path}: {detail}"),
                )),
            );
            return;
        }
        if let Some(existing) = self
            .chat
            .edited_paths
            .iter_mut()
            .find(|file| file.abs == abs_path)
        {
            existing.before = before;
            existing.after = after;
            existing.refresh_hunks();
        } else {
            self.chat.edited_paths.push(crate::chat::EditedFile::new(
                abs_path.to_owned(),
                display_path.to_owned(),
                before,
                after,
            ));
        }
        conn.respond(request_id, Ok(json!({})));
        self.render_chat_full();
    }

    pub(super) fn answer_acp_permission(&mut self, decision: PermissionDecision) {
        let Some(pending) = self.chat.acp_permission.take() else {
            return;
        };
        let result = match choose_permission_option(&pending.options, decision) {
            Some(option) => {
                json!({ "outcome": { "outcome": "selected", "optionId": option.id } })
            }
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        };
        pending.conn.respond(&pending.request_id, Ok(result));
        self.render_chat_full();
    }

    fn acp_cancel_request(&mut self, params: &Value) {
        let Some(request_id) = params.get("requestId") else {
            return;
        };
        let matches = self
            .chat
            .acp_permission
            .as_ref()
            .is_some_and(|pending| &pending.request_id == request_id);
        if !matches {
            return;
        }
        if let Some(pending) = self.chat.acp_permission.take() {
            pending.conn.respond(
                &pending.request_id,
                Ok(json!({ "outcome": { "outcome": "cancelled" } })),
            );
            self.render_chat_full();
        }
    }

    /// Cancels a running ACP turn: answers a pending permission as cancelled and sends
    /// `session/cancel`; the agent process stays alive for the next prompt.
    pub(super) fn stop_acp_turn(&mut self) {
        if let Some(pending) = self.chat.acp_permission.take() {
            pending.conn.respond(
                &pending.request_id,
                Ok(json!({ "outcome": { "outcome": "cancelled" } })),
            );
        }
        if let Some(owner) = self.chat.acp.as_ref().map(|rt| rt.conn_id) {
            kill_terminals(owner);
        }
        if let Some(rt) = &self.chat.acp {
            if let Some(session_id) = &rt.session_id {
                rt.conn
                    .notify("session/cancel", json!({ "sessionId": session_id }));
            }
        }
    }

    /// Handles `winc/terminalExited` for the terminal opened by terminal-based ACP sign-in.
    /// A zero exit code retries the prompt that previously failed with an auth error.
    pub(super) fn acp_terminal_exited(
        &mut self,
        terminal_id: u64,
        code: Option<i64>,
        signal: Option<&str>,
    ) -> bool {
        if self.chat.acp_auth_terminal != Some(terminal_id) {
            return false;
        }
        self.chat.acp_auth_terminal = None;
        let succeeded = code == Some(0) && signal.is_none();
        if succeeded {
            log_debug!("acp terminal auth completed: terminal={}", terminal_id);
            let retried = self
                .chat
                .acp_auth_retry
                .take()
                .is_some_and(|blocks| self.retry_acp_after_auth(blocks));
            let message = match (self.locale, retried) {
                (UiLocale::En, true) => {
                    "ACP sign-in completed — retrying the last prompt…".to_owned()
                }
                (UiLocale::Zh, true) => "ACP 登录完成——正在重试上一条消息…".to_owned(),
                (UiLocale::En, false) => "ACP sign-in completed.".to_owned(),
                (UiLocale::Zh, false) => "ACP 登录完成。".to_owned(),
            };
            self.chat.session.notice = Some(message);
            if !retried {
                self.prewarm_acp();
            }
        } else {
            let detail = if let Some(code) = code {
                format!("exit code {code}")
            } else if let Some(signal) = signal {
                format!("signal {signal}")
            } else {
                "closed".to_owned()
            };
            log_warn!(
                "acp terminal auth ended without success: terminal={} {}",
                terminal_id,
                detail
            );
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "ACP terminal sign-in ended without success ({detail}). You can sign in again from + → Sign in to ACP agent."
                ),
                UiLocale::Zh => format!(
                    "ACP 终端登录未成功（{detail}）。可以再次点击右上角 + → ACP 登录认证。"
                ),
            });
        }
        if self.chat.open {
            self.render_chat_full();
        }
        true
    }

    fn acp_closed(&mut self) {
        self.acp_pause_queue();
        self.acp_lose_subagents();
        if let Some(owner) = self.chat.acp.as_ref().map(|rt| rt.conn_id) {
            cleanup_terminals(owner);
        }
        page::set_acp_view(None);
        self.acp_capture_resume_candidate();
        let resumed_next = self.chat.acp_resume_candidate.is_some();
        let was_prewarm = self.chat.acp_prewarm_seq.take().is_some();
        let Some(rt) = self.chat.acp.take() else {
            return;
        };
        let stderr = rt.conn.error_output();
        self.chat.acp_permission = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_pending_prompt = None;
        let stderr_text = stderr.trim();
        let detail = if stderr_text.is_empty() {
            self.acp_text("the agent closed its output", "agent 已关闭输出")
        } else {
            match self.locale {
                UiLocale::En => format!("agent exited:\n{stderr_text}"),
                UiLocale::Zh => format!("agent 已退出：\n{stderr_text}"),
            }
        };
        log_warn!("acp agent closed: {}", detail);
        if self.chat.session.streaming {
            let message = match self.locale {
                UiLocale::En => format!("ACP agent disconnected ({detail})."),
                UiLocale::Zh => format!("ACP agent 已断开（{detail}）。"),
            };
            self.finish_chat_error(message);
        } else if self.chat.open {
            if was_prewarm {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("ACP agent disconnected ({detail})."),
                    UiLocale::Zh => format!("ACP agent 已断开（{detail}）。"),
                });
            } else if resumed_next {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => {
                        "ACP agent disconnected — the next message will reconnect and resume the session."
                            .to_owned()
                    }
                    UiLocale::Zh => {
                        "ACP agent 已断开——发送下一条消息时会尝试重新连接并恢复会话。".to_owned()
                    }
                });
            }
            self.render_chat_full();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::filter_acp_prompt_blocks;
    use serde_json::json;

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
}
