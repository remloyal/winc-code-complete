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

use crate::acp::{AcpError, Content, INTERNAL, INVALID_PARAMS};
use crate::chat::tools;

const MAX_TERMINAL_OUTPUT: usize = 1 << 20;
const TERMINAL_POLL: Duration = Duration::from_millis(50);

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

pub(super) struct TerminalEntry {
    /// ACP connection (tab) that created this terminal.
    owner: u64,
    /// ACP session that created this terminal (empty when the request omitted `sessionId`).
    session_id: String,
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

    pub(super) fn wait_for_exit(&self) -> Option<i32> {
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

fn terminal_session_matches(entry_session: &str, request_session: &str) -> bool {
    request_session.is_empty() || entry_session == request_session
}

pub(super) fn terminal_lookup(params: &Value, owner: u64) -> Result<Arc<TerminalEntry>, AcpError> {
    let id = params
        .get("terminalId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let session = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    terminals()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(id)
        .filter(|entry| {
            entry.owner == owner && terminal_session_matches(&entry.session_id, session)
        })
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

pub(super) fn format_tool_content(items: &[Content]) -> Vec<String> {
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

pub(super) fn kill_terminals(owner: u64) {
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

fn terminal_cwd(
    workspace_root: Option<&Path>,
    subagent_cwd: Option<&Path>,
    params: &Value,
) -> Result<PathBuf, AcpError> {
    let root = workspace_root
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let Some(raw) = params.get("cwd").and_then(Value::as_str) else {
        if let Some(cwd) = subagent_cwd {
            if !cwd.as_os_str().is_empty() {
                return Ok(cwd.to_path_buf());
            }
        }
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

pub(super) fn acp_terminal_create(
    owner: u64,
    workspace_root: Option<&Path>,
    session: &str,
    subagent_cwd: Option<&Path>,
    params: &Value,
) -> Result<Value, AcpError> {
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
    let cwd = terminal_cwd(workspace_root, subagent_cwd, params)?;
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
        session_id: session.to_owned(),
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

pub(super) fn acp_terminal_output(owner: u64, params: &Value) -> Result<Value, AcpError> {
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

pub(super) fn acp_terminal_kill(owner: u64, params: &Value) -> Result<Value, AcpError> {
    let entry = terminal_lookup(params, owner)?;
    entry.kill();
    Ok(json!({}))
}

pub(super) fn acp_terminal_release(owner: u64, params: &Value) -> Result<Value, AcpError> {
    let id = params
        .get("terminalId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let session = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut map = terminals().lock().unwrap_or_else(PoisonError::into_inner);
    let owned = map.get(id).is_some_and(|entry| {
        entry.owner == owner && terminal_session_matches(&entry.session_id, session)
    });
    let entry = map
        .remove(id)
        .filter(|_| owned)
        .ok_or_else(|| AcpError::new(INVALID_PARAMS, "Unknown terminal."))?;
    drop(map);
    entry.kill();
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_session_matching_keeps_empty_compatible() {
        assert!(terminal_session_matches("main", ""));
        assert!(terminal_session_matches("main", "main"));
        assert!(terminal_session_matches("", ""));
        assert!(!terminal_session_matches("main", "child-1"));
        assert!(!terminal_session_matches("", "main"));
    }

    #[test]
    fn terminal_cwd_prefers_subagent_cwd_then_workspace_root() {
        let workspace = Path::new("workspace-root");
        let child = Path::new("child-root");
        assert_eq!(
            terminal_cwd(Some(workspace), Some(child), &json!({})).unwrap(),
            child.to_path_buf()
        );
        assert_eq!(
            terminal_cwd(Some(workspace), None, &json!({})).unwrap(),
            workspace.to_path_buf()
        );
        assert_eq!(
            terminal_cwd(Some(workspace), Some(Path::new("")), &json!({})).unwrap(),
            workspace.to_path_buf()
        );
    }
}
