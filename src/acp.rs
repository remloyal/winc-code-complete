//! Agent Client Protocol (ACP) v1 client: line-delimited JSON-RPC 2.0 over the standard streams
//! of an external agent process, plus the typed readers for session updates and permission
//! requests.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

pub const INVALID_PARAMS: i64 = -32602;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INTERNAL: i64 = -32603;
/// The code of the error of a request cut short by the end of the agent process.
pub const CLOSED: i64 = -32099;
const STDERR_TAIL: usize = 4000;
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
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn()?;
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
                if let Ok(message) = serde_json::from_slice::<Value>(&line) {
                    reader.route(message, &sink);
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
                let mut errors = tail.errors.lock().unwrap_or_else(PoisonError::into_inner);
                errors.push_str(&String::from_utf8_lossy(&line));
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
            (Some(method), Some(id)) => sink(Incoming::Request {
                id: id.clone(),
                method: method.to_owned(),
                params,
            }),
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
        if self.stopped.load(Acquire) {
            return Err(AcpError::new(CLOSED, "The agent process has ended."));
        }
        let id = self.next.fetch_add(1, Relaxed) + 1;
        let (tx, rx) = channel();
        self.lock_pending().insert(id, tx);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.write(&message) {
            self.lock_pending().remove(&id);
            return Err(error);
        }
        if self.stopped.load(Acquire) {
            self.clear_pending();
        }
        rx.recv()
            .unwrap_or_else(|_| Err(AcpError::new(CLOSED, "The agent process has ended.")))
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

/// The reported fields of a tool call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolReport {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub content: Option<Vec<Content>>,
    /// Raw input of the tool as indented JSON.
    pub input: Option<String>,
    pub target: Option<String>,
}

/// What a `session/update` notification says (the subset rendered by the chat panel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    Message(String),
    Thought(String),
    Tool(ToolReport),
    Plan(Vec<(String, String)>),
    Commands(Vec<(String, String)>),
    Ignored,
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
                        let text = item.pointer("/content/text").and_then(Value::as_str)?;
                        Some(Content::Text(text.to_owned()))
                    }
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
        content,
        input: (!empty).then(|| serde_json::to_string_pretty(&raw).unwrap_or_default()),
        target,
    })
}

/// Reads the `update` object of a `session/update` notification.
pub fn update(update: &Value) -> Update {
    let chunk = || {
        update
            .pointer("/content/text")
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => chunk().map_or(Update::Ignored, Update::Message),
        Some("agent_thought_chunk") => chunk().map_or(Update::Ignored, Update::Thought),
        Some("tool_call" | "tool_call_update") => {
            tool_report(update).map_or(Update::Ignored, Update::Tool)
        }
        Some("plan") => Update::Plan(
            update
                .get("entries")
                .and_then(Value::as_array)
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
                .unwrap_or_default(),
        ),
        Some("available_commands_update") => Update::Commands(
            update
                .get("availableCommands")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|item| {
                            let name = item
                                .get("name")
                                .and_then(Value::as_str)?
                                .trim()
                                .trim_start_matches('/');
                            (!name.is_empty()).then(|| {
                                (
                                    name.to_owned(),
                                    item.get("description")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned(),
                                )
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        ),
        _ => Update::Ignored,
    }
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
            });
        }
    }
    Ok(Launch {
        program: program.clone(),
        args: words[1..].to_vec(),
        env: Vec::new(),
    })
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
            });
        }
    }
    Ok(Launch {
        program: program.to_owned(),
        args: args.to_vec(),
        env,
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

/// Events sent from ACP worker/reader threads to the plugin's main event loop.
#[derive(Debug)]
pub enum AcpEvent {
    Incoming {
        incoming: Incoming,
    },
    SessionReady {
        seq: u64,
        session_id: String,
    },
    PromptDone {
        seq: u64,
        result: Result<Value, AcpError>,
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
                reply(
                    &mut out,
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {},
                        "authMethods": []
                    }),
                );
            }
            "session/new" => {
                if let Some(dir) = params.get("cwd").and_then(Value::as_str) {
                    cwd = dir.to_owned();
                }
                log(&format!("session/new: {params}"));
                session = "mock-session-1".to_owned();
                reply(&mut out, &id, json!({ "sessionId": session }));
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
                log(&format!("prompt: {prompt}"));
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
                log("session/cancel");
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
}
