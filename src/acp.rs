//! Agent Client Protocol (ACP) v1 client: line-delimited JSON-RPC 2.0 over the standard streams
//! of an external agent process, plus the typed readers for session updates and permission
//! requests.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const INVALID_PARAMS: i64 = -32602;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INTERNAL: i64 = -32603;
/// The code of an agent error that asks the client to authenticate first.
pub const AUTH_REQUIRED: i64 = -32001;
/// The code of a request that did not finish within the client timeout.
pub const TIMEOUT: i64 = -32098;
/// The code of the error of a request cut short by the end of the agent process.
pub const CLOSED: i64 = -32099;
const STDERR_TAIL: usize = 64 * 1024;
const MAX_STDOUT_LINE: usize = 64 << 20;
const MAX_STDERR_LINE: usize = 64 << 10;
const EXIT_GRACE: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpError {
    pub code: i64,
    pub message: String,
}

impl AcpError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn from_value(error: &Value) -> Self {
        Self {
            code: error
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(INTERNAL),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Agent error")
                .to_owned(),
        }
    }

    fn to_value(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }
}

/// Whether an agent error means the agent needs the user to sign in.
pub fn auth_error(err: &AcpError) -> bool {
    if err.code == AUTH_REQUIRED {
        return true;
    }
    let message = err.message.to_ascii_lowercase();
    [
        "auth",
        "login",
        "sign in",
        "unauthorized",
        "unauthenticated",
        "credentials",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// A message of the agent that is not a response to our request.
#[derive(Debug)]
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// The agent closed its output.
    Closed,
}

/// The command that starts an ACP agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Arguments appended verbatim on Windows (for `cmd /C` command lines with quotes).
    pub raw_args: Vec<String>,
}

type Waiting = Sender<Result<Value, AcpError>>;

/// A running agent process and its in-flight requests.
pub struct Connection {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Waiting>>,
    stopped: AtomicBool,
    errors: Mutex<String>,
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    unsafe extern "C" {
        fn killpg(pgrp: i32, sig: i32) -> i32;
    }
    if let Ok(pgrp) = i32::try_from(pid) {
        if pgrp > 0 {
            unsafe {
                killpg(pgrp, 9);
            }
        }
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").finish_non_exhaustive()
    }
}

pub fn kill_child(child: &mut Child) {
    #[cfg(unix)]
    kill_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

fn read_line_capped(reader: &mut impl BufRead, buf: &mut Vec<u8>, max: usize) -> bool {
    buf.clear();
    loop {
        let chunk = match reader.fill_buf() {
            Ok([]) => return !buf.is_empty(),
            Ok(chunk) => chunk,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        };
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(at) => (at + 1, true),
            None => (chunk.len(), false),
        };
        if buf.len() + take <= max {
            buf.extend_from_slice(&chunk[..take]);
        }
        reader.consume(take);
        if done {
            return true;
        }
    }
}

fn preview_log_line(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("… [truncated]");
    out
}

impl Connection {
    /// Starts the agent in `cwd`. `sink` receives every message on the reader thread.
    pub fn spawn(
        launch: &Launch,
        cwd: &str,
        sink: impl Fn(Incoming) + Send + 'static,
    ) -> std::io::Result<Arc<Self>> {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let _ = &launch.raw_args;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            for raw in &launch.raw_args {
                command.raw_arg(raw);
            }
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
        crate::log_debug!(
            "acp process started: pid={} program={} cwd={}",
            child.id(),
            launch.program,
            cwd
        );
        let stdin = child.stdin.take();
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let (Some(stdout), Some(stderr)) = (stdout, stderr) else {
            kill_child(&mut child);
            return Err(std::io::Error::other("the process has no output pipes"));
        };
        let conn = Arc::new(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            next: AtomicU64::new(0),
            pending: Mutex::default(),
            stopped: AtomicBool::new(false),
            errors: Mutex::default(),
        });
        let reader = conn.clone();
        thread::spawn(move || {
            let mut input = BufReader::new(stdout);
            let mut line = Vec::new();
            while read_line_capped(&mut input, &mut line, MAX_STDOUT_LINE) {
                match serde_json::from_slice::<Value>(&line) {
                    Ok(message) => reader.route(message, &sink),
                    Err(_) => {
                        let text = String::from_utf8_lossy(&line);
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            crate::log_debug!(
                                "acp stdout (non-JSON): {}",
                                preview_log_line(trimmed, 4000)
                            );
                        }
                    }
                }
                if line.capacity() > 1 << 20 {
                    line.clear();
                    line.shrink_to(64 * 1024);
                }
            }
            reader.finish();
            sink(Incoming::Closed);
        });
        let tail = conn.clone();
        thread::spawn(move || {
            let mut input = BufReader::new(stderr);
            let mut line = Vec::new();
            while read_line_capped(&mut input, &mut line, MAX_STDERR_LINE) {
                let text = String::from_utf8_lossy(&line);
                crate::log_debug!("acp stderr: {}", text.trim_end());
                let mut errors = tail.errors.lock().unwrap_or_else(PoisonError::into_inner);
                errors.push_str(&text);
                if errors.len() > STDERR_TAIL {
                    let mut cut = errors.len() - STDERR_TAIL;
                    while !errors.is_char_boundary(cut) {
                        cut += 1;
                    }
                    errors.drain(..cut);
                }
            }
        });
        Ok(conn)
    }

    fn route(self: &Arc<Self>, mut message: Value, sink: &impl Fn(Incoming)) {
        let params = message
            .get_mut("params")
            .map(Value::take)
            .unwrap_or_default();
        match (
            message.get("method").and_then(Value::as_str),
            message.get("id"),
        ) {
            (Some(method), Some(id)) => {
                crate::log_debug!("acp <- request `{}` id={}", method, id);
                sink(Incoming::Request {
                    id: id.clone(),
                    method: method.to_owned(),
                    params,
                })
            }
            (Some(method), None) => sink(Incoming::Notification {
                method: method.to_owned(),
                params,
            }),
            (None, Some(id)) => {
                let Some(id) = id.as_u64() else {
                    return;
                };
                let Some(waiting) = self.lock_pending().remove(&id) else {
                    return;
                };
                let reply = match message.get("error") {
                    Some(error) => Err(AcpError::from_value(error)),
                    None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = waiting.send(reply);
            }
            _ => {}
        }
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Waiting>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clear_pending(&self) {
        let waiters = std::mem::take(&mut *self.lock_pending());
        drop(waiters);
    }

    fn finish(&self) {
        self.clear_pending();
        if let Ok(mut child) = self.child.lock() {
            if child.try_wait().ok().flatten().is_none() {
                kill_child(&mut child);
            }
        }
    }

    fn write(&self, message: &Value) -> Result<(), AcpError> {
        let mut text = serde_json::to_string(message).unwrap_or_default();
        text.push('\n');
        let mut stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let closed = || AcpError::new(CLOSED, "The agent process has ended.");
        let pipe = stdin.as_mut().ok_or_else(closed)?;
        pipe.write_all(text.as_bytes())
            .and_then(|()| pipe.flush())
            .map_err(|_| closed())
    }

    /// Sends a request and waits for its reply (blocking; call from a worker thread).
    pub fn request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        self.request_with_timeout(method, params, None)
    }

    /// Sends a request and gives up after `timeout`.
    pub fn request_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AcpError> {
        self.request_with_timeout(method, params, Some(timeout))
    }

    fn request_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, AcpError> {
        if self.stopped.load(Acquire) {
            return Err(AcpError::new(CLOSED, "The agent process has ended."));
        }
        let id = self.next.fetch_add(1, Relaxed) + 1;
        crate::log_debug!("acp -> {} id={}", method, id);
        let (tx, rx) = channel();
        self.lock_pending().insert(id, tx);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.write(&message) {
            self.lock_pending().remove(&id);
            crate::log_warn!(
                "acp {} write failed ({}): {}",
                method,
                error.code,
                error.message
            );
            return Err(error);
        }
        if self.stopped.load(Acquire) {
            self.clear_pending();
        }
        match timeout {
            Some(timeout) => match rx.recv_timeout(timeout) {
                Ok(result) => result,
                Err(RecvTimeoutError::Timeout) => {
                    self.lock_pending().remove(&id);
                    let waited = if timeout.as_secs() == 0 && timeout.subsec_millis() > 0 {
                        format!("{}ms", timeout.as_millis())
                    } else {
                        format!("{}s", timeout.as_secs())
                    };
                    let message = format!("Timed out waiting for `{method}` after {waited}.");
                    crate::log_warn!("acp request timeout: {}", message);
                    Err(AcpError::new(TIMEOUT, message))
                }
                Err(RecvTimeoutError::Disconnected) => {
                    Err(AcpError::new(CLOSED, "The agent process has ended."))
                }
            },
            None => rx
                .recv()
                .unwrap_or_else(|_| Err(AcpError::new(CLOSED, "The agent process has ended."))),
        }
    }

    pub fn notify(&self, method: &str, params: Value) {
        let _ = self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Answers a request of the agent.
    pub fn respond(&self, id: &Value, result: Result<Value, AcpError>) {
        let message = match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error.to_value()}),
        };
        let _ = self.write(&message);
    }

    /// Ends the process and waits for it, cancelling the running turn first.
    pub fn end(self: &Arc<Self>, turn: Option<String>) {
        self.stopped.store(true, Release);
        let conn = self.clone();
        thread::spawn(move || {
            if let Some(session) = turn {
                conn.notify("session/cancel", json!({"sessionId": session}));
            }
            conn.stdin
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        });
        let deadline = Instant::now() + EXIT_GRACE;
        loop {
            let Ok(mut child) = self.child.lock() else {
                break;
            };
            if child.try_wait().ok().flatten().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                kill_child(&mut child);
                break;
            }
            drop(child);
            thread::sleep(Duration::from_millis(20));
        }
        self.clear_pending();
    }

    /// [`Connection::end`] on a thread of its own.
    pub fn stop(self: &Arc<Self>, turn: Option<String>) {
        self.stopped.store(true, Release);
        let conn = self.clone();
        thread::spawn(move || conn.end(turn));
    }

    /// The end of what the agent wrote to its error output.
    pub fn error_output(&self) -> String {
        self.errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .trim()
            .to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Diff {
        path: String,
        old: Option<String>,
        new: String,
    },
    Terminal(String),
}

/// An ACP image content block (`type: "image"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    pub mime: String,
    pub data: String,
}

/// The reported fields of a tool call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolReport {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub content: Option<Vec<Content>>,
    /// Images returned inside tool content blocks.
    pub images: Vec<ImageData>,
    /// Raw input of the tool as indented JSON.
    pub input: Option<String>,
    pub target: Option<String>,
}

/// What a session reports about one of its subagent child sessions (`subagent_update`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentReport {
    pub session: String,
    /// Outer `None` = field omitted; inner `None` = explicit null.
    pub title: Option<Option<String>>,
    pub description: Option<Option<String>>,
    pub cwd: Option<Option<String>>,
    /// Whether the client may cancel the child session alone.
    pub cancel: Option<bool>,
    /// Work state (`in_progress`/`pending`/`completed`/`cancelled`/`failed`/`unknown`)
    /// and optional error message.
    pub work: Option<(String, Option<String>)>,
}

/// Agent capabilities reported by `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `session/load` is available.
    pub load: bool,
    /// `session/list` is available.
    pub list: bool,
    /// `session/resume` is available.
    pub resume: bool,
    /// `session/close` is available.
    pub close: bool,
    /// `session/delete` is available.
    pub delete: bool,
    /// `session/fork` (experimental) is available.
    pub fork: bool,
    /// Session lifecycle requests accept `additionalDirectories`.
    pub additional_directories: bool,
    /// Prompts may contain images.
    pub image: bool,
    /// Prompts may contain embedded resources.
    pub embedded_context: bool,
    /// MCP servers may use the HTTP transport.
    pub mcp_http: bool,
    /// MCP servers may use the legacy SSE transport.
    pub mcp_sse: bool,
}

/// Reads the capabilities of an `initialize` result.
pub fn capabilities(init: &Value) -> Capabilities {
    let caps = &init["agentCapabilities"];
    let session = &caps["sessionCapabilities"];
    let present = |value: &Value| value.is_object() || value == true;
    Capabilities {
        load: caps["loadSession"] == true,
        list: present(&session["list"]),
        resume: present(&session["resume"]),
        close: present(&session["close"]),
        delete: present(&session["delete"]),
        fork: present(&session["fork"]),
        additional_directories: present(&session["additionalDirectories"]),
        image: caps["promptCapabilities"]["image"] == true,
        embedded_context: caps["promptCapabilities"]["embeddedContext"] == true,
        mcp_http: caps["mcpCapabilities"]["http"] == true,
        mcp_sse: caps["mcpCapabilities"]["sse"] == true,
    }
}

/// A sign-in method of an `initialize` result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: String,
    /// `agent` for `authenticate`, or `terminal` for an interactive sign-in command.
    pub kind: String,
    /// Extra arguments appended to the agent invocation for terminal sign-in.
    pub args: Vec<String>,
    /// Extra environment variables merged into the agent invocation for terminal sign-in.
    pub env: Vec<(String, String)>,
}

/// Reads the sign-in methods of an `initialize` result.
pub fn auth_methods(value: &Value) -> Vec<AuthMethod> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = item["name"].as_str().unwrap_or_default();
            let args = item["args"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|arg| arg.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let env = item["env"]
                .as_object()
                .map(|map| {
                    map.iter()
                        .filter_map(|(key, value)| {
                            let key = key.trim();
                            let value = value.as_str()?;
                            (!key.is_empty() && !key.contains(['=', '\0']))
                                .then(|| (key.to_owned(), value.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(AuthMethod {
                id: id.to_owned(),
                name: if name.trim().is_empty() {
                    id.to_owned()
                } else {
                    name.to_owned()
                },
                description: item["description"].as_str().unwrap_or_default().to_owned(),
                kind: item["type"].as_str().unwrap_or("agent").to_owned(),
                args,
                env,
            })
        })
        .collect()
}

/// One selectable mode of a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModeOption {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// The session modes reported by `session/new`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionModes {
    pub current_mode_id: String,
    pub available_modes: Vec<ModeOption>,
}

/// Reads the `modes` object of a `session/new` result.
pub fn session_modes(value: &Value) -> Option<SessionModes> {
    let modes: Vec<ModeOption> = value["availableModes"]
        .as_array()?
        .iter()
        .filter_map(|mode| {
            let id = mode["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = mode["name"].as_str().unwrap_or_default();
            Some(ModeOption {
                id: id.to_owned(),
                name: if name.trim().is_empty() {
                    id.to_owned()
                } else {
                    name.to_owned()
                },
                description: mode["description"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect();
    if modes.is_empty() {
        return None;
    }
    let current = value["currentModeId"].as_str().unwrap_or_default();
    let current_mode_id = if modes.iter().any(|mode| mode.id == current) {
        current.to_owned()
    } else {
        modes[0].id.clone()
    };
    Some(SessionModes {
        current_mode_id,
        available_modes: modes,
    })
}

/// A selectable value of a config option.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigValue {
    pub value: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigOptionKind {
    #[default]
    Select,
    Boolean,
}

/// A config option reported by `session/new` or `config_option_update`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: Option<String>,
    pub kind: ConfigOptionKind,
    pub current_value: String,
    pub boolean_value: bool,
    pub options: Vec<ConfigValue>,
}

/// A slash command advertised by the ACP agent (`available_commands_update`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpCommand {
    pub name: String,
    pub description: String,
    /// Present when the command accepts unstructured text input; the string is the agent's hint.
    pub input_hint: Option<String>,
}

/// Reads the `availableCommands` array of an `available_commands_update`.
pub fn available_commands(value: &Value) -> Vec<AcpCommand> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let name = item
                .get("name")
                .and_then(Value::as_str)?
                .trim()
                .trim_start_matches('/');
            if name.is_empty() {
                return None;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_owned();
            let input_hint = item.get("input").and_then(|input| {
                if input.is_null() {
                    return None;
                }
                if let Some(hint) = input.get("hint").and_then(Value::as_str) {
                    return Some(hint.trim().to_owned());
                }
                input
                    .as_str()
                    .map(|hint| hint.trim().to_owned())
                    .or(Some(String::new()))
            });
            Some(AcpCommand {
                name: name.to_owned(),
                description,
                input_hint,
            })
        })
        .collect()
}

/// Selectable argument values parsed from an enumerated `input.hint` such as
/// `"on|off|toggle"` or `"(no args to show) all | one-at-a-time"`. Free-form hints return empty.
pub fn command_argument_choices(command: &AcpCommand) -> Vec<String> {
    let Some(hint) = command
        .input_hint
        .as_deref()
        .map(str::trim)
        .filter(|hint| !hint.is_empty())
    else {
        return Vec::new();
    };
    if !hint.contains('|') {
        return Vec::new();
    }
    let mut choices = Vec::new();
    for part in hint.split('|') {
        let mut text = part.trim();
        while let Some(rest) = text.strip_prefix('(') {
            let Some(close) = rest.find(')') else { break };
            text = rest[close + 1..].trim();
        }
        let text = text.trim_matches(|c: char| matches!(c, '`' | '"' | '\''));
        if text.is_empty() || text.chars().count() > 40 {
            return Vec::new();
        }
        choices.push(text.to_owned());
    }
    if (2..=8).contains(&choices.len()) {
        choices
    } else {
        Vec::new()
    }
}

/// Reads the select and boolean entries of a `configOptions` array.
pub fn config_options(value: &Value) -> Vec<ConfigOption> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = item["name"].as_str().unwrap_or_default();
            let name = if name.trim().is_empty() {
                id.to_owned()
            } else {
                name.to_owned()
            };
            let description = item["description"].as_str().unwrap_or_default().to_owned();
            let category = item["category"].as_str().map(str::to_owned);
            match item["type"].as_str() {
                Some("boolean") => {
                    let boolean_value = item["currentValue"].as_bool().unwrap_or(false);
                    Some(ConfigOption {
                        id: id.to_owned(),
                        name,
                        description,
                        category,
                        kind: ConfigOptionKind::Boolean,
                        current_value: boolean_value.to_string(),
                        boolean_value,
                        options: Vec::new(),
                    })
                }
                Some("select") => {
                    let mut options = Vec::new();
                    for entry in item["options"].as_array()?.iter() {
                        let group = entry["options"].as_array();
                        for option in group.map_or(std::slice::from_ref(entry), Vec::as_slice) {
                            let Some(value) = option["value"].as_str() else {
                                continue;
                            };
                            let option_name = option["name"].as_str().unwrap_or_default();
                            options.push(ConfigValue {
                                value: value.to_owned(),
                                name: if option_name.trim().is_empty() {
                                    value.to_owned()
                                } else {
                                    option_name.to_owned()
                                },
                                description: option["description"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                            });
                        }
                    }
                    if options.is_empty() {
                        return None;
                    }
                    let current = item["currentValue"].as_str().unwrap_or_default();
                    let current_value = if options.iter().any(|option| option.value == current) {
                        current.to_owned()
                    } else {
                        options[0].value.clone()
                    };
                    Some(ConfigOption {
                        id: id.to_owned(),
                        name,
                        description,
                        category,
                        kind: ConfigOptionKind::Select,
                        current_value,
                        boolean_value: false,
                        options,
                    })
                }
                _ => None,
            }
        })
        .collect()
}

/// A session entry of a `session/list` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub updated: Option<String>,
}

/// Reads a `session/list` result into sessions and the next cursor.
pub fn listed_sessions(result: &Value) -> (Vec<ListedSession>, Option<String>) {
    let sessions = result["sessions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["sessionId"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let title = item["title"]
                .as_str()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_owned);
            Some(ListedSession {
                id: id.to_owned(),
                cwd: item["cwd"].as_str().unwrap_or_default().to_owned(),
                title,
                updated: item["updatedAt"].as_str().map(str::to_owned),
            })
        })
        .collect();
    let next = result["nextCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_owned);
    (sessions, next)
}

/// Token usage and optional cost reported by a `usage_update` notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpUsage {
    pub used: u64,
    pub size: u64,
    /// Cost amount when the agent reports one.
    pub cost: Option<f64>,
    /// Currency of `cost` when reported (for example `USD`).
    pub currency: Option<String>,
}

fn usage_report(update: &Value) -> AcpUsage {
    let used = update.get("used").and_then(Value::as_u64).unwrap_or(0);
    let size = update.get("size").and_then(Value::as_u64).unwrap_or(0);
    let (cost, currency) = match update.get("cost") {
        Some(Value::Object(map)) => {
            let amount = map.get("amount").and_then(Value::as_f64);
            let currency = map
                .get("currency")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|currency| !currency.is_empty())
                .map(str::to_owned);
            (amount, currency)
        }
        Some(value) => (value.as_f64(), None),
        None => (None, None),
    };
    AcpUsage {
        used,
        size,
        cost,
        currency,
    }
}

/// What a `session/update` notification says (the subset rendered by the chat panel).
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Message(String),
    UserMessage(String),
    Thought(String),
    /// An image in a message of the agent (`agent_message_chunk` with image content).
    Image(ImageData),
    /// An image in a replayed user message (`user_message_chunk` with image content).
    UserImage(ImageData),
    Tool(ToolReport),
    Plan(Vec<(String, String)>),
    /// `plan_update` (experimental): entries of one plan id.
    PlanEntries {
        plan_id: String,
        entries: Vec<(String, String)>,
    },
    /// `plan_removed` (experimental): remove all entries of one plan id.
    PlanRemoved(String),
    /// Experimental `compaction_update` (one entry per compaction id).
    Compaction {
        id: String,
        status: String,
        summary: Option<Option<String>>,
        error: Option<Option<String>>,
    },
    /// Experimental `compaction_summary_chunk` appended to an in-progress compaction summary.
    CompactionSummary {
        id: String,
        text: String,
    },
    /// ACP `notice` update (newer protocol): user-visible warning/info during a session.
    Notice {
        severity: String,
        title: String,
    },
    Commands(Vec<AcpCommand>),
    ConfigOptions(Vec<ConfigOption>),
    Mode(String),
    Usage(AcpUsage),
    /// `session_info_update`: authoritative session title and/or last-activity time.
    SessionInfo {
        title: Option<String>,
        updated: Option<String>,
    },
    /// `subagent_update`: a child session in which a subagent works.
    Subagent(SubagentReport),
    /// `session_message` / `session_message_chunk`: a message between sessions.
    Directed {
        id: String,
        sender: Option<String>,
        recipient: Option<String>,
        text: String,
        more: bool,
    },
    Ignored,
}

fn content_value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().filter_map(content_value_text).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        Value::Object(_) => match value.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => value.get("text").and_then(Value::as_str).map(str::to_owned),
            "image" => Some("[image]".to_owned()),
            "resource_link" => value
                .get("uri")
                .or_else(|| value.get("name"))
                .and_then(Value::as_str)
                .map(|uri| format!("[resource link: {uri}]")),
            "resource" => {
                if let Some(text) = value
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                {
                    Some(text.to_owned())
                } else if let Some(uri) = value.pointer("/resource/uri").and_then(Value::as_str) {
                    Some(format!("[resource: {uri}]"))
                } else {
                    value.get("text").and_then(Value::as_str).map(str::to_owned)
                }
            }
            _ => value.get("text").and_then(Value::as_str).map(str::to_owned),
        },
        _ => None,
    }
}

fn image_block(value: &Value) -> Option<ImageData> {
    if value.get("type").and_then(Value::as_str) != Some("image") {
        return None;
    }
    let mime = value
        .get("mimeType")
        .or_else(|| value.get("mime"))
        .and_then(Value::as_str)
        .unwrap_or("image/png")
        .to_owned();
    let raw = value.get("data").and_then(Value::as_str)?.trim();
    let raw = if raw.starts_with("data:") {
        raw.split_once(',')
            .filter(|(header, _)| header.contains("base64"))
            .map(|(_, body)| body)
            .unwrap_or(raw)
    } else {
        raw
    };
    let data: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
    (!data.is_empty()).then_some(ImageData { mime, data })
}

fn tool_report(update: &Value) -> Option<ToolReport> {
    let text = |key: &str| update.get(key).and_then(Value::as_str).map(str::to_owned);
    let content = update
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| match item.get("type").and_then(Value::as_str)? {
                    "content" => {
                        let inner = item.get("content")?;
                        if image_block(inner).is_some() {
                            return None;
                        }
                        let text = content_value_text(inner)?;
                        Some(Content::Text(text))
                    }
                    "resource_link" | "resource" => {
                        content_value_text(item).map(Content::Text)
                    }
                    "image" => None,
                    "diff" => Some(Content::Diff {
                        path: item.get("path").and_then(Value::as_str)?.to_owned(),
                        old: item
                            .get("oldText")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        new: item.get("newText").and_then(Value::as_str)?.to_owned(),
                    }),
                    "terminal" => Some(Content::Terminal(
                        item.get("terminalId").and_then(Value::as_str)?.to_owned(),
                    )),
                    _ => None,
                })
                .collect()
        });
    let raw = update.get("rawInput").cloned().unwrap_or(Value::Null);
    let empty = match &raw {
        Value::Null => true,
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    };
    let location = update
        .get("locations")
        .and_then(Value::as_array)
        .and_then(|list| list.first());
    let target = location
        .and_then(|loc| {
            let path = loc.get("path").and_then(Value::as_str)?;
            Some(
                match loc.get("line").and_then(Value::as_u64).filter(|n| *n > 0) {
                    Some(line) => format!("{path}:{line}"),
                    None => path.to_owned(),
                },
            )
        })
        .or_else(|| {
            [
                "path",
                "file_path",
                "filePath",
                "file",
                "target",
                "pattern",
                "query",
                "url",
            ]
            .iter()
            .find_map(|key| raw.get(*key).and_then(Value::as_str))
            .map(str::to_owned)
        });
    Some(ToolReport {
        id: text("toolCallId")?,
        title: text("title"),
        status: text("status"),
        kind: text("kind"),
        images: update
            .get("content")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| match item.get("type").and_then(Value::as_str) {
                        Some("content") => item.get("content").and_then(image_block),
                        Some("image") => image_block(item),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        content,
        input: (!empty).then(|| serde_json::to_string_pretty(&raw).unwrap_or_default()),
        target,
    })
}

/// Reads the content text of a message chunk (plain string, text block, resource, or image).
pub fn chunk_text(update: &Value) -> Option<String> {
    update.get("content").and_then(content_value_text)
}

fn optional_string_field(update: &Value, key: &str) -> Option<Option<String>> {
    update.get(key).map(|value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    })
}

fn subagent_report(update: &Value) -> Option<SubagentReport> {
    let work = update.get("state").map(|state| {
        let status = match (
            state.get("state").and_then(Value::as_str),
            state.get("stopReason").and_then(Value::as_str),
        ) {
            (Some("running"), _) => "in_progress",
            (Some("requires_action"), _) => "pending",
            (Some("idle"), Some("end_turn")) => "completed",
            (Some("idle"), Some("cancelled")) => "cancelled",
            (Some("idle"), Some("error" | "refusal" | "max_tokens" | "max_turn_requests")) => {
                "failed"
            }
            _ => "unknown",
        };
        let error = state
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .map(str::to_owned);
        (status.to_owned(), error)
    });
    Some(SubagentReport {
        session: update.get("sessionId").and_then(Value::as_str)?.to_owned(),
        title: optional_string_field(update, "title"),
        description: optional_string_field(update, "description"),
        cwd: optional_string_field(update, "cwd"),
        cancel: update
            .get("capabilities")
            .map(|capabilities| capabilities.get("cancel").is_some_and(Value::is_object)),
        work,
    })
}

fn directed(update: &Value, more: bool) -> Option<Update> {
    let content = update.get("content")?;
    let parts = content
        .as_array()
        .map_or(std::slice::from_ref(content), Vec::as_slice);
    let texts: Vec<&str> = parts
        .iter()
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .collect();
    Some(Update::Directed {
        id: update.get("messageId").and_then(Value::as_str)?.to_owned(),
        sender: update
            .get("senderSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        recipient: update
            .get("recipientSessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        text: texts.join("\n"),
        more,
    })
}

/// Reads `entries` of a legacy `plan` update or `plan_update` items payload.
fn plan_entries(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some((
                        entry.get("content").and_then(Value::as_str)?.to_owned(),
                        entry
                            .get("status")
                            .and_then(Value::as_str)
                            .unwrap_or("pending")
                            .to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Converts markdown plan content into entries, preferring `- [ ]` / `- [x]` checklist lines
/// and falling back to plain bullet/body lines when no checklist is present.
fn plan_markdown_entries(content: &str) -> Vec<(String, String)> {
    let mut checklist = Vec::new();
    let mut fallback = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed
            .strip_prefix("- [ ]")
            .or_else(|| trimmed.strip_prefix("* [ ]"))
        {
            checklist.push((rest.trim().to_owned(), "pending".to_owned()));
        } else if let Some(rest) = trimmed
            .strip_prefix("- [x]")
            .or_else(|| trimmed.strip_prefix("- [X]"))
            .or_else(|| trimmed.strip_prefix("* [x]"))
            .or_else(|| trimmed.strip_prefix("* [X]"))
        {
            checklist.push((rest.trim().to_owned(), "completed".to_owned()));
        } else if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            fallback.push((rest.trim().to_owned(), "pending".to_owned()));
        } else if !trimmed.starts_with('#') && !trimmed.starts_with("```") {
            fallback.push((trimmed.to_owned(), "pending".to_owned()));
        }
    }
    if checklist.is_empty() {
        fallback
    } else {
        checklist
    }
}

/// Reads the `update` object of a `session/update` notification.
pub fn update(update: &Value) -> Update {
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            if let Some(image) = update.get("content").and_then(image_block) {
                Update::Image(image)
            } else {
                chunk_text(update).map_or(Update::Ignored, Update::Message)
            }
        }
        Some("user_message_chunk") => {
            if let Some(image) = update.get("content").and_then(image_block) {
                Update::UserImage(image)
            } else {
                chunk_text(update).map_or(Update::Ignored, Update::UserMessage)
            }
        }
        Some("agent_thought_chunk") => chunk_text(update).map_or(Update::Ignored, Update::Thought),
        Some("tool_call" | "tool_call_update") => {
            tool_report(update).map_or(Update::Ignored, Update::Tool)
        }
        Some("plan") => Update::Plan(plan_entries(&update["entries"])),
        Some("plan_update") => {
            let plan = &update["plan"];
            let plan_id = plan
                .get("planId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            match plan.get("type").and_then(Value::as_str) {
                Some("items") => Update::PlanEntries {
                    plan_id,
                    entries: plan_entries(&plan["entries"]),
                },
                Some("markdown") => Update::PlanEntries {
                    plan_id,
                    entries: plan_markdown_entries(
                        plan.get("content").and_then(Value::as_str).unwrap_or(""),
                    ),
                },
                Some("file") => {
                    let uri = plan
                        .get("uri")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|uri| !uri.is_empty());
                    Update::PlanEntries {
                        plan_id,
                        entries: uri
                            .map(|uri| vec![(format!("Plan file: {uri}"), "pending".to_owned())])
                            .unwrap_or_default(),
                    }
                }
                _ => Update::Ignored,
            }
        }
        Some("plan_removed") => update
            .get("planId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| Update::PlanRemoved(id.to_owned()))
            .unwrap_or(Update::Ignored),
        Some("config_option_update") => {
            Update::ConfigOptions(config_options(&update["configOptions"]))
        }
        Some("current_mode_update") => update["currentModeId"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .map_or(Update::Ignored, |id| Update::Mode(id.to_owned())),
        Some("usage_update") => Update::Usage(usage_report(update)),
        Some("available_commands_update") => {
            Update::Commands(available_commands(&update["availableCommands"]))
        }
        Some("compaction_update") => Update::Compaction {
            id: update
                .get("compactionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            status: update
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("in_progress")
                .to_owned(),
            summary: update.as_object().and_then(|fields| {
                fields
                    .get("summary")
                    .map(|value| content_value_text(value).filter(|text| !text.trim().is_empty()))
            }),
            error: update.as_object().and_then(|fields| {
                fields.get("error").map(|value| {
                    value
                        .as_str()
                        .map(str::trim)
                        .filter(|error| !error.is_empty())
                        .map(str::to_owned)
                })
            }),
        },
        Some("compaction_summary_chunk") => {
            let id = update
                .get("compactionId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            match update.get("content").and_then(content_value_text) {
                Some(text) if !text.is_empty() => Update::CompactionSummary { id, text },
                _ => Update::Ignored,
            }
        }
        Some("notice") => {
            let title = ["title", "message", "text"]
                .iter()
                .find_map(|key| update.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .filter(|title| !title.is_empty());
            match title {
                Some(title) => Update::Notice {
                    severity: update
                        .get("severity")
                        .and_then(Value::as_str)
                        .unwrap_or("info")
                        .to_owned(),
                    title: title.to_owned(),
                },
                None => Update::Ignored,
            }
        }
        Some("session_info_update") => Update::SessionInfo {
            title: update
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_owned),
            updated: update
                .get("updatedAt")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|updated| !updated.is_empty())
                .map(str::to_owned),
        },
        Some("subagent_update") => {
            subagent_report(update).map_or(Update::Ignored, Update::Subagent)
        }
        Some("session_message") => directed(update, false).unwrap_or(Update::Ignored),
        Some("session_message_chunk") => directed(update, true).unwrap_or(Update::Ignored),
        _ => Update::Ignored,
    }
}

/// Params of `session/list`: `{ cwd, cursor? }`.
pub fn session_list_params(cwd: &str, cursor: Option<&str>) -> Value {
    let mut params = json!({ "cwd": cwd });
    if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
        params["cursor"] = json!(cursor);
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
    with_additional_directories(
        session_new_params(cwd, mcp_servers),
        additional_directories,
    )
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

/// The kind of an active client request, used to apply its result.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlKind {
    SetMode(String),
    SetConfig { id: String, value: Value },
    Authenticate(String),
    List { cwd: String },
    Load { session_id: String, cwd: String },
    Resume { session_id: String, cwd: String },
    Close(String),
    Delete(String),
    /// Experimental `session/fork`: fork the active session into a new session id.
    Fork {
        session_id: String,
        cwd: String,
    },
}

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

/// An option of a `session/request_permission` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: String,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

/// Splits a command line into words, honouring single and double quotes.
pub fn parse_command_line(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut has_text = false;
    for ch in command.chars() {
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) => {
                current.push(ch);
                has_text = true;
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                has_text = true;
            }
            None if ch.is_whitespace() => {
                if has_text {
                    words.push(std::mem::take(&mut current));
                    has_text = false;
                }
            }
            None => {
                current.push(ch);
                has_text = true;
            }
        }
    }
    if has_text {
        words.push(current);
    }
    words
}

/// Builds the process launch for an ACP agent command line. On Windows, a bare program name
/// such as `npx` goes through `cmd /C` (so `.cmd` shims resolve), while explicit executable
/// paths are spawned directly to avoid shell quoting issues.
pub fn launch_for_command(command: &str) -> Result<Launch, String> {
    let command = command.trim();
    let words = parse_command_line(command);
    let Some(program) = words.first() else {
        return Err("empty ACP command".to_owned());
    };
    #[cfg(windows)]
    {
        let direct = std::path::Path::new(program).is_file()
            || program.to_ascii_lowercase().ends_with(".exe")
            || program.contains('/')
            || program.contains('\\');
        if !direct {
            return Ok(Launch {
                program: "cmd".to_owned(),
                args: vec!["/C".to_owned(), command.to_owned()],
                env: Vec::new(),
                raw_args: Vec::new(),
            });
        }
    }
    Ok(Launch {
        program: program.clone(),
        args: words[1..].to_vec(),
        env: Vec::new(),
        raw_args: Vec::new(),
    })
}

/// Builds a shell launch for a full command line (used for ACP init commands, which may
/// contain shell syntax and quotes).
pub fn launch_for_shell_line(line: &str) -> Launch {
    #[cfg(windows)]
    {
        Launch {
            program: "cmd".to_owned(),
            args: vec!["/C".to_owned()],
            env: Vec::new(),
            raw_args: vec![line.to_owned()],
        }
    }
    #[cfg(not(windows))]
    {
        Launch {
            program: "sh".to_owned(),
            args: vec!["-c".to_owned(), line.to_owned()],
            env: Vec::new(),
            raw_args: Vec::new(),
        }
    }
}

/// Builds a process launch from an explicit program and argument list, applying the same
/// Windows `cmd /C` handling for bare program names.
pub fn launch_for_program(
    program: &str,
    args: &[String],
    env: Vec<(String, String)>,
) -> Result<Launch, String> {
    let program = program.trim();
    if program.is_empty() {
        return Err("empty command".to_owned());
    }
    #[cfg(windows)]
    {
        let direct = std::path::Path::new(program).is_file()
            || program.to_ascii_lowercase().ends_with(".exe")
            || program.contains('/')
            || program.contains('\\');
        if !direct {
            let mut line = quote_cmd_arg(program);
            for arg in args {
                line.push(' ');
                line.push_str(&quote_cmd_arg(arg));
            }
            return Ok(Launch {
                program: "cmd".to_owned(),
                args: vec!["/C".to_owned(), line],
                env,
                raw_args: Vec::new(),
            });
        }
    }
    Ok(Launch {
        program: program.to_owned(),
        args: args.to_vec(),
        env,
        raw_args: Vec::new(),
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn quote_cmd_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_owned();
    }
    if arg.chars().any(|c| c.is_whitespace() || c == '"') {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_owned()
    }
}

/// Appends arguments to an ACP agent command line with platform shell quoting (used for
/// terminal-based sign-in where the agent command is reproduced in an interactive terminal).
pub fn append_command_args(command: &str, args: &[String]) -> String {
    let mut line = command.trim().to_owned();
    for arg in args {
        line.push(' ');
        #[cfg(windows)]
        line.push_str(&quote_cmd_arg(arg));
        #[cfg(not(windows))]
        {
            if !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c))
            {
                line.push_str(arg);
            } else {
                line.push('\'');
                line.push_str(&arg.replace('\'', "'\\''"));
                line.push('\'');
            }
        }
    }
    line
}

/// Process launch for a terminal-based ACP sign-in command, sent to `winc/openTerminal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLaunch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Human-readable command line for logs and error messages.
    pub display: String,
}

/// Events sent from ACP worker/reader threads to the plugin's main event loop.
#[derive(Debug)]
pub enum AcpEvent {
    Incoming {
        conn_id: u64,
        incoming: Incoming,
    },
    /// The agent answered `initialize` with its capabilities and sign-in methods.
    Initialized {
        seq: u64,
        capabilities: Capabilities,
        auth_methods: Vec<AuthMethod>,
    },
    /// The agent supports `session/load` but not `session/resume` for a persisted session.
    /// The engine clears local history, backs it up, and performs the load request itself.
    DeferredLoad {
        seq: u64,
        session_id: String,
        cwd: String,
    },
    SessionReady {
        seq: u64,
        session_id: String,
        capabilities: Capabilities,
        auth_methods: Vec<AuthMethod>,
        modes: Option<SessionModes>,
        config_options: Vec<ConfigOption>,
    },
    PromptDone {
        seq: u64,
        result: Result<Value, AcpError>,
    },
    ControlDone {
        kind: ControlKind,
        result: Result<Value, AcpError>,
    },
    #[allow(dead_code)]
    ListDone {
        result: Result<(Vec<ListedSession>, Option<String>), AcpError>,
        append: bool,
    },
}

/// Hidden mock ACP agent used by the e2e tests (`winc-complete --acp-mock`).
pub fn run_mock_agent() {
    fn send(out: &mut impl Write, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap_or_default();
        line.push('\n');
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    fn reply(out: &mut impl Write, id: &Value, result: Value) {
        send(out, json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
    fn error_reply(out: &mut impl Write, id: &Value, code: i64, message: &str) {
        send(
            out,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": message }
            }),
        );
    }
    fn update(out: &mut impl Write, session: &str, update: Value) {
        send(
            out,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": session, "update": update }
            }),
        );
    }
    fn chunk(out: &mut impl Write, session: &str, text: &str) {
        update(
            out,
            session,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            }),
        );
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
    fn config_payload(model: &str, verbosity: &str, fast: bool) -> Value {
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
    fn wait_reply(reader: &mut impl BufRead, id: u64, log: &dyn Fn(&str)) -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return Value::Null;
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_none()
                && message.get("id").and_then(Value::as_u64) == Some(id)
            {
                log(&format!("reply {id}: {message}"));
                return message;
            }
        }
    }

    let log_path = std::env::var_os("WINC_ACP_MOCK_LOG");
    let log = move |line: &str| {
        if let Some(path) = &log_path {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    };
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut session = String::from("mock-session-1");
    let mut cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut mode_current = String::from("ask");
    let mut model_current = String::from("mock-model-1");
    let mut verbosity_current = String::from("low");
    let mut fast_current = false;
    let mut subagent_session: Option<String> = None;
    let mut subagent_active = false;
    let mut subagent_count: u64 = 0;
    let mut authenticated = std::env::var("WINC_ACP_MOCK_AUTH_REQUIRED")
        .map(|value| value != "1" && !value.eq_ignore_ascii_case("true"))
        .unwrap_or(true);
    let terminal_auth = std::env::var("WINC_ACP_MOCK_TERMINAL_AUTH")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let no_resume = std::env::var("WINC_ACP_MOCK_NO_RESUME")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let resume_capability = if no_resume {
        Value::Null
    } else {
        json!({})
    };
    let auth_marker = std::env::var_os("WINC_ACP_MOCK_AUTH_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("winc-complete-acp-mock-auth"));
    let fail_control = std::env::var("WINC_ACP_MOCK_FAIL_CONTROL")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let hang_init = std::env::var("WINC_ACP_MOCK_HANG_INIT")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mut next_id = 100u64;
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            line.clear();
            continue;
        };
        line.clear();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                log(&format!("initialize: {params}"));
                if hang_init {
                    log("initialize hang");
                    continue;
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": true,
                "sessionCapabilities": {
                    "list": {},
                    "resume": resume_capability,
                    "close": {},
                    "delete": {},
                    "fork": {},
                    "additionalDirectories": {}
                },
                            "promptCapabilities": { "image": true, "embeddedContext": true },
                            "mcpCapabilities": { "http": true, "sse": false }
                        },
                        "authMethods": if terminal_auth {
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
                    }),
                );
            }
            "session/new" => {
                if let Some(dir) = params.get("cwd").and_then(Value::as_str) {
                    cwd = dir.to_owned();
                }
                log(&format!("session/new: {params}"));
                if !authenticated && !auth_marker.is_file() {
                    log("session/new auth required");
                    error_reply(&mut out, &id, -32000, "Authentication required");
                    continue;
                }
                session = "mock-session-1".to_owned();
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(&mode_current),
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "session/set_mode" => {
                log(&format!("set_mode: {params}"));
                if fail_control {
                    log("set_mode failed");
                    error_reply(&mut out, &id, -32000, "Mock control request failed");
                    continue;
                }
                if let Some(mode) = params.get("modeId").and_then(Value::as_str) {
                    mode_current = mode.to_owned();
                }
                update(
                    &mut out,
                    &session,
                    json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode_current }),
                );
                reply(&mut out, &id, json!({}));
            }
            "session/set_config_option" => {
                log(&format!("set_config_option: {params}"));
                if fail_control {
                    log("set_config_option failed");
                    error_reply(&mut out, &id, -32000, "Mock control request failed");
                    continue;
                }
                if let (Some(config_id), Some(value)) = (
                    params.get("configId").and_then(Value::as_str),
                    params.get("value"),
                ) {
                    if config_id == "model" {
                        if let Some(value) = value.as_str() {
                            model_current = value.to_owned();
                        }
                    } else if config_id == "verbosity" {
                        if let Some(value) = value.as_str() {
                            verbosity_current = value.to_owned();
                        }
                    } else if config_id == "fast" {
                        if let Some(value) = value.as_bool() {
                            fast_current = value;
                        }
                    }
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "session/list" => {
                log(&format!("session/list: {params}"));
                let many_sessions = std::env::var("WINC_ACP_MOCK_MANY_SESSIONS")
                    .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                let sessions = if many_sessions {
                    json!([
                        {
                            "sessionId": session,
                            "cwd": cwd,
                            "title": "Alpha Session",
                            "updatedAt": "2026-01-03T00:00:00Z"
                        },
                        {
                            "sessionId": "mock-session-2",
                            "cwd": cwd,
                            "title": "Beta Session",
                            "updatedAt": "2026-01-02T00:00:00Z"
                        },
                        {
                            "sessionId": "mock-session-3",
                            "cwd": cwd,
                            "title": "Gamma Session",
                            "updatedAt": "2026-01-01T00:00:00Z"
                        }
                    ])
                } else {
                    json!([
                        {
                            "sessionId": session,
                            "cwd": cwd,
                            "title": "Mock session",
                            "updatedAt": "2026-01-01T00:00:00Z"
                        }
                    ])
                };
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessions": sessions,
                        "nextCursor": null
                    }),
                );
            }
            "session/load" | "session/resume" => {
                log(&format!("{method}: {params}"));
                if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                    session = s.to_owned();
                }
                if method == "session/load" {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "user_message_chunk",
                            "content": { "type": "text", "text": "Previous question" }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Replayed session." }
                        }),
                    );
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(&mode_current),
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "session/close" | "session/delete" => {
                log(&format!("{method}: {params}"));
                reply(&mut out, &id, json!({}));
            }
            "session/fork" => {
                log(&format!("session/fork: {params}"));
                let forked = "mock-session-forked".to_owned();
                session = forked.clone();
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": forked,
                        "modes": modes_payload(&mode_current),
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "authenticate" => {
                log(&format!("authenticate: {params}"));
                authenticated = true;
                reply(&mut out, &id, json!({}));
            }
            "session/prompt" => {
                if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                    session = s.to_owned();
                }
                let prompt: String = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|block| block.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let block_types = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|block| block.get("type").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                log(&format!("prompt: {prompt}"));
                log(&format!("prompt blocks: {block_types}"));
                if prompt.contains("ACP_DISCONNECT") {
                    log("disconnect trigger");
                    let _ = out.flush();
                    std::process::exit(0);
                }
                if prompt.contains("ACP_MODES") {
                    let long_description =
                        "Detailed agent guidance for a very long command description. ".repeat(20);
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "content": { "type": "text", "text": "Inspecting modes and options." }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "available_commands_update",
                            "availableCommands": [
                                { "name": "review", "description": "Review current changes" },
                                { "name": "test", "description": "Run the test suite" },
                                { "name": "compact", "description": "Compact agent session context" },
                                { "name": "export", "description": "Export agent session" },
                                { "name": "session", "description": "Show session stats" },
                                {
                                    "name": "autocompact",
                                    "description": "Toggle automatic context compaction",
                                    "input": { "hint": "on|off|toggle" }
                                },
                                { "name": "morph:plan", "description": "Plan with morph" },
                                { "name": "morph:work", "description": "Work with morph" },
                                { "name": "goal", "description": "Start a goal workflow" },
                                { "name": "goal-contract", "description": "Create a goal contract" },
                                { "name": "goal-status", "description": "Show goal status" },
                                {
                                    "name": "longcmd",
                                    "description": long_description.as_str()
                                },
                                {
                                    "name": "name",
                                    "description": "Set session display name",
                                    "input": { "hint": "<name>" }
                                }
                            ]
                        }),
                    );
                    verbosity_current = "high".to_owned();
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "config_option_update",
                            "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                        }),
                    );
                }
                if prompt.contains("ACP_PLAN_REMOVE") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "plan_removed",
                            "planId": "mock-plan"
                        }),
                    );
                } else if prompt.contains("ACP_PLAN") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "plan_update",
                            "plan": {
                                "type": "items",
                                "planId": "mock-plan",
                                "entries": [
                                    { "content": "Inspect files", "status": "completed", "priority": "high" },
                                    { "content": "Implement change", "status": "in_progress", "priority": "high" },
                                    { "content": "Run tests", "status": "pending", "priority": "medium" }
                                ]
                            }
                        }),
                    );
                }
                if prompt.contains("ACP_NOTICE") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "notice",
                            "severity": "warning",
                            "title": "Notice from mock"
                        }),
                    );
                }
                if prompt.contains("ACP_COMPACT") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_update",
                            "compactionId": "mock-compact",
                            "status": "in_progress"
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_summary_chunk",
                            "compactionId": "mock-compact",
                            "content": { "type": "text", "text": "Draft summary" }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_update",
                            "compactionId": "mock-compact",
                            "status": "completed",
                            "summary": [{ "type": "text", "text": "Final summary" }]
                        }),
                    );
                }
                if prompt.contains("ACP_SESSION_TITLE") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "session_info_update",
                            "title": "ACP Named Session",
                            "updatedAt": "2027-01-01T00:00:00Z"
                        }),
                    );
                }
                if prompt.contains("ACP_USAGE") {
                    let usage = json!({
                        "sessionUpdate": "usage_update",
                        "used": 12000,
                        "size": 200000,
                        "cost": { "amount": 0.25, "currency": "USD" }
                    });
                    log(&format!("usage_update: {usage}"));
                    update(&mut out, &session, usage);
                }
                if prompt.contains("ACP_CURRENT_MODE") {
                    mode_current = "code".to_owned();
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "current_mode_update",
                            "currentModeId": mode_current
                        }),
                    );
                }
                if prompt.contains("ACP_SUBAGENT") {
                    subagent_count += 1;
                    let child = format!("mock-subagent-{subagent_count}");
                    subagent_session = Some(child.clone());
                    subagent_active = true;
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "subagent_update",
                            "sessionId": child,
                            "title": "Research helper",
                            "description": "Inspects repository",
                            "cwd": cwd,
                            "capabilities": { "cancel": {} },
                            "state": { "state": "running" }
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": "sub-msg-a",
                            "content": { "type": "text", "text": "Inspecting files." }
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "messageId": "sub-thought-a",
                            "content": { "type": "text", "text": "Looking for entry points." }
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "sub-tool-1",
                            "title": "Read repository",
                            "kind": "read",
                            "status": "in_progress"
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": "sub-tool-1",
                            "title": "Read repository",
                            "kind": "read",
                            "status": "completed",
                            "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }]
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "session_message",
                            "messageId": "sub-answer-1",
                            "senderSessionId": child,
                            "recipientSessionId": session,
                            "content": { "type": "text", "text": "Found 3 files." }
                        }),
                    );
                    if prompt.contains("ACP_SUBAGENT_PERMISSION") {
                        let rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": child,
                                    "toolCall": {
                                        "toolCallId": "sub-call-perm",
                                        "title": "Run subagent command",
                                        "kind": "execute",
                                        "status": "pending",
                                        "rawInput": { "command": "cargo test" }
                                    },
                                    "options": [
                                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                    ]
                                }
                            }),
                        );
                        let response = wait_reply(&mut reader, rid, &log);
                        log(&format!("subagent permission response: {response}"));
                    }
                    if !prompt.contains("ACP_SUBAGENT_HOLD") {
                        subagent_active = false;
                        update(
                            &mut out,
                            &session,
                            json!({
                                "sessionUpdate": "subagent_update",
                                "sessionId": child,
                                "state": { "state": "idle", "stopReason": "end_turn" }
                            }),
                        );
                    }
                }
                if prompt.contains("ACP_IMAGE") {
                    let png = crate::chat::image::base64_encode(&[
                        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4,
                    ]);
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "image", "mimeType": "image/png", "data": png }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "call_image",
                            "title": "Capture screenshot",
                            "kind": "execute",
                            "status": "completed",
                            "content": [
                                { "type": "content", "content": { "type": "text", "text": "screenshot ready" } },
                                { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": png } }
                            ]
                        }),
                    );
                }
                if prompt.contains("ACP_SLOW") {
                    log("slow trigger");
                    thread::sleep(Duration::from_millis(400));
                    log("slow done");
                }
                chunk(&mut out, &session, "Hello from ACP.");
                if prompt.contains("permission") {
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": session,
                                "toolCall": {
                                    "toolCallId": "call_perm",
                                    "title": "Run test command",
                                    "kind": "execute",
                                    "status": "pending",
                                    "rawInput": { "command": "cargo test" }
                                },
                                "options": [
                                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                    { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                                    { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                ]
                            }
                        }),
                    );
                    let response = wait_reply(&mut reader, rid, &log);
                    let outcome = response
                        .pointer("/result/outcome/optionId")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            response
                                .pointer("/result/outcome/outcome")
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("cancelled");
                    chunk(
                        &mut out,
                        &session,
                        &format!(" Permission outcome: {outcome}."),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "call_perm",
                            "title": "Run test command",
                            "kind": "execute",
                            "status": "completed",
                            "rawInput": { "command": "cargo test" },
                            "content": [{ "type": "content", "content": { "type": "text", "text": "test ok" } }]
                        }),
                    );
                }
                if prompt.contains("write") {
                    let rid = next_id;
                    next_id += 1;
                    let path = std::path::Path::new(&cwd).join("acp_written.txt");
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "fs/write_text_file",
                            "params": {
                                "sessionId": session,
                                "path": path.to_string_lossy(),
                                "content": "hello acp\n"
                            }
                        }),
                    );
                    let response = wait_reply(&mut reader, rid, &log);
                    log(&format!("write response: {response}"));
                    chunk(
                        &mut out,
                        &session,
                        if response.get("error").is_some() {
                            " Write failed."
                        } else {
                            " Wrote file."
                        },
                    );
                }
                if prompt.contains("read") {
                    let rid = next_id;
                    next_id += 1;
                    let path = std::path::Path::new(&cwd).join("src/main.rs");
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "fs/read_text_file",
                            "params": { "sessionId": session, "path": path.to_string_lossy() }
                        }),
                    );
                    let response = wait_reply(&mut reader, rid, &log);
                    let content = response
                        .pointer("/result/content")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let first = content.lines().next().unwrap_or("").to_owned();
                    chunk(&mut out, &session, &format!(" Read: {first}."));
                }
                if prompt.contains("ACP_TERMINAL") {
                    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
                        ("cmd", vec!["/C", "echo hello"])
                    } else {
                        ("sh", vec!["-c", "echo hello"])
                    };
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "terminal/create",
                            "params": {
                                "sessionId": session,
                                "command": program,
                                "args": args,
                                "cwd": cwd
                            }
                        }),
                    );
                    let created = wait_reply(&mut reader, rid, &log);
                    log(&format!("terminal create: {created}"));
                    let terminal_id = created
                        .pointer("/result/terminalId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if terminal_id.is_empty() {
                        chunk(&mut out, &session, " Terminal create failed.");
                    } else {
                        update(
                            &mut out,
                            &session,
                            json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": "call_terminal",
                                "title": "Run terminal command",
                                "kind": "execute",
                                "status": "in_progress",
                                "rawInput": { "command": "echo hello" },
                                "content": [{ "type": "terminal", "terminalId": terminal_id }]
                            }),
                        );
                        let wait_rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": wait_rid,
                                "method": "terminal/wait_for_exit",
                                "params": { "sessionId": session, "terminalId": terminal_id }
                            }),
                        );
                        let waited = wait_reply(&mut reader, wait_rid, &log);
                        log(&format!("terminal wait: {waited}"));
                        let code = waited.pointer("/result/exitCode").and_then(Value::as_i64);
                        let output_rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": output_rid,
                                "method": "terminal/output",
                                "params": { "sessionId": session, "terminalId": terminal_id }
                            }),
                        );
                        let output = wait_reply(&mut reader, output_rid, &log);
                        log(&format!("terminal output: {output}"));
                        let text = output
                            .pointer("/result/output")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let release_rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": release_rid,
                                "method": "terminal/release",
                                "params": { "sessionId": session, "terminalId": terminal_id }
                            }),
                        );
                        let released = wait_reply(&mut reader, release_rid, &log);
                        log(&format!("terminal release: {released}"));
                        let released_ok = released.get("error").is_none();
                        let exit_text = code.map_or_else(|| "null".to_owned(), |c| c.to_string());
                        chunk(
                            &mut out,
                            &session,
                            &format!(
                                " Terminal exit: {exit_text}, output: {text}, released: {released_ok}."
                            ),
                        );
                    }
                }
                chunk(&mut out, &session, " Done.");
                reply(&mut out, &id, json!({ "stopReason": "end_turn" }));
            }
            "session/cancel" => {
                log(&format!("session/cancel: {params}"));
                let target = params.get("sessionId").and_then(Value::as_str).unwrap_or("");
                if subagent_active && subagent_session.as_deref() == Some(target) {
                    subagent_active = false;
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "subagent_update",
                            "sessionId": target,
                            "state": { "state": "idle", "stopReason": "cancelled" }
                        }),
                    );
                }
            }
            other => {
                log(&format!("unsupported: {other}"));
                if message.get("id").is_some() {
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": METHOD_NOT_FOUND, "message": format!("unsupported method {other}") }
                        }),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_image_message_and_tool_image_blocks() {
        let Update::Image(img) = update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "image", "mimeType": "image/png", "data": "AAE=" }
        }))
        else {
            panic!("expected image update");
        };
        assert_eq!(img.mime, "image/png");
        assert_eq!(img.data, "AAE=");

        let Update::UserImage(user_img) = update(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "image", "mimeType": "image/jpeg", "data": "data:image/jpeg;base64,/9j/AA==" }
        }))
        else {
            panic!("expected user image update");
        };
        assert_eq!(user_img.mime, "image/jpeg");
        assert_eq!(user_img.data, "/9j/AA==");

        let Update::Tool(report) = update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t-img",
            "status": "completed",
            "content": [
                { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": "AAE=" } },
                { "type": "content", "content": { "type": "text", "text": "captured" } }
            ]
        }))
        else {
            panic!("expected tool image report");
        };
        assert_eq!(report.images.len(), 1);
        assert_eq!(report.images[0].data, "AAE=");
        assert_eq!(report.content, Some(vec![Content::Text("captured".into())]));
    }

    #[test]
    fn parses_subagent_and_directed_updates() {
        let Update::Subagent(report) = update(&json!({
            "sessionUpdate": "subagent_update",
            "sessionId": "child-1",
            "title": "Worker",
            "description": "Does work",
            "cwd": "/tmp",
            "capabilities": { "cancel": {} },
            "state": { "state": "running" }
        })) else {
            panic!("expected subagent update");
        };
        assert_eq!(report.session, "child-1");
        assert_eq!(report.title, Some(Some("Worker".into())));
        assert_eq!(report.description, Some(Some("Does work".into())));
        assert_eq!(report.cwd, Some(Some("/tmp".into())));
        assert_eq!(report.cancel, Some(true));
        assert_eq!(report.work, Some(("in_progress".into(), None)));

        let Update::Subagent(failed) = update(&json!({
            "sessionUpdate": "subagent_update",
            "sessionId": "child-1",
            "title": null,
            "state": {
                "state": "idle",
                "stopReason": "error",
                "error": { "message": "boom" }
            }
        })) else {
            panic!("expected failed subagent update");
        };
        assert_eq!(failed.title, Some(None));
        assert_eq!(failed.work, Some(("failed".into(), Some("boom".into()))));

        let Update::Directed {
            id,
            sender,
            recipient,
            text,
            more,
        } = update(&json!({
            "sessionUpdate": "session_message",
            "messageId": "m1",
            "senderSessionId": "child-1",
            "recipientSessionId": "parent-1",
            "content": { "type": "text", "text": "Found 3 files." }
        }))
        else {
            panic!("expected directed message");
        };
        assert_eq!(id, "m1");
        assert_eq!(sender.as_deref(), Some("child-1"));
        assert_eq!(recipient.as_deref(), Some("parent-1"));
        assert_eq!(text, "Found 3 files.");
        assert!(!more);

        let Update::Directed { more, text, .. } = update(&json!({
            "sessionUpdate": "session_message_chunk",
            "messageId": "m1",
            "content": [
                { "type": "text", "text": "part 1" },
                { "type": "text", "text": "part 2" }
            ]
        }))
        else {
            panic!("expected directed chunk");
        };
        assert!(more);
        assert_eq!(text, "part 1\npart 2");
    }

    #[test]
    fn parses_updates_and_permission_requests() {
        let message = update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "hello" }
        }));
        assert_eq!(message, Update::Message("hello".into()));

        let tool = update(&json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "t1",
            "title": "Edit file",
            "kind": "edit",
            "status": "completed",
            "locations": [{ "path": "src/main.rs", "line": 12 }],
            "rawInput": { "path": "src/main.rs" },
            "content": [
                { "type": "content", "content": { "type": "text", "text": "done" } },
                { "type": "diff", "path": "src/main.rs", "oldText": "a", "newText": "b" }
            ]
        }));
        let Update::Tool(report) = tool else {
            panic!("expected tool update, got {tool:?}");
        };
        assert_eq!(report.id, "t1");
        assert_eq!(report.title.as_deref(), Some("Edit file"));
        assert_eq!(report.target.as_deref(), Some("src/main.rs:12"));
        let content = report.content.unwrap();
        assert_eq!(content[0], Content::Text("done".into()));
        assert_eq!(
            content[1],
            Content::Diff {
                path: "src/main.rs".into(),
                old: Some("a".into()),
                new: "b".into()
            }
        );

        let Update::Tool(terminal) = update(&json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t2",
            "content": [{ "type": "terminal", "terminalId": "term-1" }]
        })) else {
            panic!("expected terminal tool update");
        };
        assert_eq!(
            terminal.content,
            Some(vec![Content::Terminal("term-1".into())])
        );

        let (tool, options) = permission_request(&json!({
            "sessionId": "s1",
            "toolCall": {
                "toolCallId": "t2",
                "title": "Run command",
                "kind": "execute",
                "rawInput": { "command": "cargo test" }
            },
            "options": [
                { "optionId": "a1", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "a2", "name": "Always", "kind": "allow_always" },
                { "optionId": "r1", "name": "Reject", "kind": "reject_once" }
            ]
        }))
        .unwrap();
        assert_eq!(tool.title.as_deref(), Some("Run command"));
        assert_eq!(
            choose_permission_option(&options, PermissionDecision::AllowOnce)
                .unwrap()
                .id,
            "a1"
        );
        assert_eq!(
            choose_permission_option(&options, PermissionDecision::AllowAlways)
                .unwrap()
                .id,
            "a2"
        );
        assert_eq!(
            choose_permission_option(&options, PermissionDecision::Deny)
                .unwrap()
                .id,
            "r1"
        );
        assert!(choose_permission_option(&options[..2], PermissionDecision::Deny).is_none());

        assert_eq!(
            parse_command_line(r#""C:\Program Files\agent.exe" --acp --flag 'two words'"#),
            vec![
                r"C:\Program Files\agent.exe".to_owned(),
                "--acp".to_owned(),
                "--flag".to_owned(),
                "two words".to_owned()
            ]
        );
        let launch = launch_for_command(r#""C:\Program Files\agent.exe" --acp"#).unwrap();
        assert_eq!(launch.program, r"C:\Program Files\agent.exe");
        assert_eq!(launch.args, vec!["--acp".to_owned()]);
        #[cfg(windows)]
        {
            let npx = launch_for_command("npx -y @agentclientprotocol/claude-agent-acp").unwrap();
            assert_eq!(npx.program, "cmd");
            assert_eq!(npx.args[0], "/C");
        }
    }

    #[test]
    fn parses_notice_and_compaction_updates() {
        assert_eq!(
            update(&json!({
                "sessionUpdate": "notice",
                "severity": "warning",
                "title": "Workspace warning"
            })),
            Update::Notice {
                severity: "warning".into(),
                title: "Workspace warning".into(),
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "notice",
                "message": "Fallback message"
            })),
            Update::Notice {
                severity: "info".into(),
                title: "Fallback message".into(),
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "compaction-1",
                "status": "in_progress"
            })),
            Update::Compaction {
                id: "compaction-1".into(),
                status: "in_progress".into(),
                summary: None,
                error: None,
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "compaction-1",
                "status": "completed",
                "summary": [{ "type": "text", "text": "Summary line" }]
            })),
            Update::Compaction {
                id: "compaction-1".into(),
                status: "completed".into(),
                summary: Some(Some("Summary line".into())),
                error: None,
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "compaction-1",
                "status": "completed",
                "summary": null,
                "error": null
            })),
            Update::Compaction {
                id: "compaction-1".into(),
                status: "completed".into(),
                summary: Some(None),
                error: Some(None),
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "compaction-1",
                "status": "failed",
                "error": "budget exceeded"
            })),
            Update::Compaction {
                id: "compaction-1".into(),
                status: "failed".into(),
                summary: None,
                error: Some(Some("budget exceeded".into())),
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "compaction_summary_chunk",
                "compactionId": "compaction-1",
                "content": { "type": "text", "text": "more summary" }
            })),
            Update::CompactionSummary {
                id: "compaction-1".into(),
                text: "more summary".into(),
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "compaction_summary_chunk",
                "compactionId": "compaction-1",
                "content": null
            })),
            Update::Ignored
        );
    }

    #[test]
    fn parses_plan_updates_and_removals() {
        assert_eq!(
            update(&json!({
                "sessionUpdate": "plan_update",
                "plan": {
                    "type": "items",
                    "planId": "plan-1",
                    "entries": [
                        { "content": "Inspect files", "status": "completed", "priority": "high" },
                        { "content": "Implement change", "status": "in_progress", "priority": "high" }
                    ]
                }
            })),
            Update::PlanEntries {
                plan_id: "plan-1".into(),
                entries: vec![
                    ("Inspect files".into(), "completed".into()),
                    ("Implement change".into(), "in_progress".into())
                ],
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "plan_update",
                "plan": {
                    "type": "markdown",
                    "planId": "plan-md",
                    "content": "# Plan\n- [x] Done item\n- [ ] Next item\n"
                }
            })),
            Update::PlanEntries {
                plan_id: "plan-md".into(),
                entries: vec![
                    ("Done item".into(), "completed".into()),
                    ("Next item".into(), "pending".into())
                ],
            }
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "plan_update",
                "plan": { "type": "file", "planId": "plan-file", "uri": "file:///plan.md" }
            })),
            Update::PlanEntries {
                plan_id: "plan-file".into(),
                entries: vec![("Plan file: file:///plan.md".into(), "pending".into())],
            }
        );
        assert_eq!(
            update(&json!({ "sessionUpdate": "plan_removed", "planId": " plan-1 " })),
            Update::PlanRemoved("plan-1".into())
        );
        assert_eq!(
            update(&json!({ "sessionUpdate": "plan_removed" })),
            Update::Ignored
        );
    }

    #[test]
    fn parses_user_message_chunk_and_auth_errors() {
        assert_eq!(
            update(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "Previous question" }
            })),
            Update::UserMessage("Previous question".into())
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "user_message_chunk",
                "content": "Replayed prompt"
            })),
            Update::UserMessage("Replayed prompt".into())
        );
        assert_eq!(
            update(&json!({ "sessionUpdate": "user_message_chunk" })),
            Update::Ignored
        );
        assert!(auth_error(&AcpError::new(
            -32000,
            "Authentication required"
        )));
        assert!(auth_error(&AcpError::new(AUTH_REQUIRED, "Nope")));
        assert!(auth_error(&AcpError::new(-32000, "Please sign in first")));
        assert!(!auth_error(&AcpError::new(-32000, "unsupported method")));
        assert!(!auth_error(&AcpError::new(
            METHOD_NOT_FOUND,
            "unsupported method session/foo"
        )));
    }

    #[test]
    fn parses_capabilities_modes_and_config_options() {
        let caps = capabilities(&json!({
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": {
                    "list": {},
                    "resume": true,
                    "close": { "supported": true },
                    "delete": false,
                    "fork": {},
                    "additionalDirectories": {}
                },
                "promptCapabilities": { "image": true, "embeddedContext": true },
                "mcpCapabilities": { "http": true, "sse": false }
            }
        }));
        assert_eq!(
            caps,
            Capabilities {
                load: true,
                list: true,
                resume: true,
                close: true,
                delete: false,
                fork: true,
                additional_directories: true,
                image: true,
                embedded_context: true,
                mcp_http: true,
                mcp_sse: false,
            }
        );
        assert_eq!(capabilities(&json!({})), Capabilities::default());

        let methods = auth_methods(&json!([
            { "id": "login", "name": "Login", "description": "Sign in" },
            {
                "id": "term",
                "name": "",
                "type": "terminal",
                "args": ["--terminal-login", "two words"],
                "env": { "MOCK_LOGIN": "1", "BAD=KEY": "x" }
            },
            { "name": "missing id" }
        ]));
        assert_eq!(methods.len(), 2);
        assert_eq!(methods[0].id, "login");
        assert_eq!(methods[0].kind, "agent");
        assert!(methods[0].args.is_empty());
        assert!(methods[0].env.is_empty());
        assert_eq!(methods[1].name, "term");
        assert_eq!(methods[1].kind, "terminal");
        assert_eq!(
            methods[1].args,
            vec!["--terminal-login".to_owned(), "two words".to_owned()]
        );
        assert_eq!(
            methods[1].env,
            vec![("MOCK_LOGIN".to_owned(), "1".to_owned())]
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "session_info_update",
                "title": "  Named session  ",
                "updatedAt": "2027-01-01T00:00:00Z"
            })),
            Update::SessionInfo {
                title: Some("Named session".to_owned()),
                updated: Some("2027-01-01T00:00:00Z".to_owned()),
            }
        );
        assert_eq!(
            update(&json!({ "sessionUpdate": "session_info_update", "title": null })),
            Update::SessionInfo {
                title: None,
                updated: None,
            }
        );

        let modes = session_modes(&json!({
            "currentModeId": "code",
            "availableModes": [
                { "id": "ask", "name": "Ask", "description": "Ask first" },
                { "id": "code", "name": "Code" }
            ]
        }))
        .unwrap();
        assert_eq!(modes.current_mode_id, "code");
        assert_eq!(modes.available_modes.len(), 2);
        assert_eq!(modes.available_modes[0].description, "Ask first");
        assert_eq!(modes.available_modes[1].name, "Code");
        assert!(session_modes(&json!({})).is_none());
        let fallback = session_modes(&json!({
            "availableModes": [{ "id": "ask", "name": "Ask" }]
        }))
        .unwrap();
        assert_eq!(fallback.current_mode_id, "ask");

        let configs = config_options(&json!([
            {
                "id": "model",
                "name": "Model",
                "description": "Model used",
                "category": "model",
                "type": "select",
                "currentValue": "m2",
                "options": [
                    { "group": "g", "name": "Group", "options": [
                        { "value": "m1", "name": "M1", "description": "fast" },
                        { "value": "m2", "name": "M2" }
                    ] },
                    { "value": "m3", "name": "M3" }
                ]
            },
            { "id": "fast", "name": "Fast", "type": "boolean", "currentValue": true }
        ]));
        assert_eq!(configs.len(), 2);
        assert_eq!(configs[0].id, "model");
        assert_eq!(configs[0].kind, ConfigOptionKind::Select);
        assert_eq!(configs[0].category.as_deref(), Some("model"));
        assert_eq!(configs[0].current_value, "m2");
        assert_eq!(configs[0].options.len(), 3);
        assert_eq!(configs[0].options[0].value, "m1");
        assert_eq!(configs[0].options[0].description, "fast");
        assert_eq!(configs[1].id, "fast");
        assert_eq!(configs[1].kind, ConfigOptionKind::Boolean);
        assert!(configs[1].boolean_value);
        assert_eq!(configs[1].current_value, "true");
        assert!(configs[1].options.is_empty());

        let (sessions, next) = listed_sessions(&json!({
            "sessions": [
                { "sessionId": "s1", "cwd": "/w", "title": "One", "updatedAt": "2026-01-01T00:00:00Z" },
                { "sessionId": "" }
            ],
            "nextCursor": "c2"
        }));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].title.as_deref(), Some("One"));
        assert_eq!(next.as_deref(), Some("c2"));

        assert_eq!(
            update(&json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "hmm" }
            })),
            Update::Thought("hmm".into())
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [
                    { "name": "review", "description": "Review" },
                    {
                        "name": "name",
                        "description": "Set session display name",
                        "input": { "hint": "<name>" }
                    }
                ]
            })),
            Update::Commands(vec![
                AcpCommand {
                    name: "review".into(),
                    description: "Review".into(),
                    input_hint: None,
                },
                AcpCommand {
                    name: "name".into(),
                    description: "Set session display name".into(),
                    input_hint: Some("<name>".into()),
                },
            ])
        );
        let Update::ConfigOptions(options) = update(&json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [{
                "id": "model", "name": "Model", "type": "select",
                "currentValue": "m1", "options": [{ "value": "m1", "name": "M1" }]
            }]
        })) else {
            panic!("expected config option update");
        };
        assert_eq!(options[0].current_value, "m1");
        assert_eq!(
            update(&json!({ "sessionUpdate": "current_mode_update", "currentModeId": "code" })),
            Update::Mode("code".into())
        );
        assert_eq!(
            update(&json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 })),
            Update::Usage(AcpUsage {
                used: 1,
                size: 2,
                cost: None,
                currency: None,
            })
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "usage_update",
                "used": 12000,
                "size": 200000,
                "cost": { "amount": 0.25, "currency": "USD" }
            })),
            Update::Usage(AcpUsage {
                used: 12000,
                size: 200000,
                cost: Some(0.25),
                currency: Some("USD".into()),
            })
        );
        assert_eq!(
            update(&json!({
                "sessionUpdate": "usage_update",
                "used": 5,
                "size": 10,
                "cost": 1.5
            })),
            Update::Usage(AcpUsage {
                used: 5,
                size: 10,
                cost: Some(1.5),
                currency: None,
            })
        );

        assert_eq!(session_list_params("/w", None), json!({ "cwd": "/w" }));
        assert_eq!(
            session_list_params("/w", Some("next")),
            json!({ "cwd": "/w", "cursor": "next" })
        );
        let mcp = vec![json!({
            "name": "fs",
            "command": "npx",
            "args": ["-y", "server-fs"]
        })];
        assert_eq!(
            session_new_params("/w", &[]),
            json!({ "cwd": "/w", "mcpServers": [] })
        );
        assert_eq!(
            session_new_params("/w", &mcp),
            json!({ "cwd": "/w", "mcpServers": mcp })
        );
        assert_eq!(
            session_load_params("s1", "/w", &[]),
            json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": [] })
        );
        assert_eq!(
            session_load_params("s1", "/w", &mcp),
            json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": mcp })
        );
        assert_eq!(
            session_resume_params("s1", "/w", &mcp),
            json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": mcp })
        );
        assert_eq!(
            session_fork_params("s1", "/w", &mcp),
            json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": mcp })
        );
        let extra = vec!["/extra-a".to_owned(), "/extra-b".to_owned()];
        assert_eq!(
            session_new_params_with_dirs("/w", &mcp, &extra),
            json!({
                "cwd": "/w",
                "mcpServers": mcp,
                "additionalDirectories": ["/extra-a", "/extra-b"]
            })
        );
        assert_eq!(
            session_resume_params_with_dirs("s1", "/w", &mcp, &extra),
            json!({
                "sessionId": "s1",
                "cwd": "/w",
                "mcpServers": mcp,
                "additionalDirectories": ["/extra-a", "/extra-b"]
            })
        );
        assert_eq!(
            session_load_params_with_dirs("s1", "/w", &mcp, &[]),
            session_load_params("s1", "/w", &mcp)
        );
        assert_eq!(
            session_fork_params_with_dirs("s1", "/w", &mcp, &extra)["additionalDirectories"],
            json!(["/extra-a", "/extra-b"])
        );
        assert_eq!(
            session_set_mode_params("s1", "code"),
            json!({ "sessionId": "s1", "modeId": "code" })
        );
        assert_eq!(
            session_set_config_option_params("s1", "model", &json!("m2")),
            json!({ "sessionId": "s1", "configId": "model", "value": "m2" })
        );
        assert_eq!(
            session_set_config_option_params("s1", "fast", &json!(true)),
            json!({
                "sessionId": "s1",
                "configId": "fast",
                "type": "boolean",
                "value": true
            })
        );
        assert_eq!(
            context_resource_uri("codebase", Some(Path::new("C:/tmp/proj"))),
            "winc-complete://context/codebase"
        );
        assert_eq!(
            context_resource_block("symbol:foo", "fn foo() {}", None),
            json!({
                "type": "resource",
                "resource": {
                    "uri": "winc-complete://context/symbol%3Afoo",
                    "mimeType": "text/plain",
                    "text": "fn foo() {}"
                }
            })
        );
        let file = std::env::temp_dir().join(format!(
            "winc_complete_context_uri_{}.rs",
            std::process::id()
        ));
        let _ = std::fs::write(&file, "fn main() {}\n");
        let uri = context_resource_uri(&format!("{}:2-4", file.to_string_lossy()), None);
        assert!(uri.starts_with("file://"), "{uri}");
        assert!(uri.ends_with(".rs#L2-L4"), "{uri}");
        let _ = std::fs::remove_file(&file);
        assert_eq!(session_id_params("s1"), json!({ "sessionId": "s1" }));
        assert_eq!(authenticate_params("login"), json!({ "methodId": "login" }));
    }

    #[test]
    fn parses_enumerated_argument_choices_from_input_hints() {
        let command = |hint: Option<&str>| AcpCommand {
            name: "demo".into(),
            description: "Demo".into(),
            input_hint: hint.map(str::to_owned),
        };
        assert_eq!(
            command_argument_choices(&command(Some("on|off|toggle"))),
            vec!["on", "off", "toggle"]
        );
        assert_eq!(
            command_argument_choices(&command(Some("(no args to show) all | one-at-a-time"))),
            vec!["all", "one-at-a-time"]
        );
        assert!(command_argument_choices(&command(Some("<name>"))).is_empty());
        assert!(command_argument_choices(&command(Some("optional arguments"))).is_empty());
        assert!(command_argument_choices(&command(None)).is_empty());
    }
}
