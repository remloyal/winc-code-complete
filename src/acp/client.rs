use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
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

use super::types::{AcpError, Incoming, Launch, CLOSED, TIMEOUT};

const STDERR_TAIL: usize = 64 * 1024;
const MAX_STDOUT_LINE: usize = 64 << 20;
const MAX_STDERR_LINE: usize = 64 << 10;
const EXIT_GRACE: Duration = Duration::from_millis(1500);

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
