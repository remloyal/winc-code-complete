use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::acp::Launch;

use super::common::{
    error_message, server_request_reply, ChangeFlags, MAX_LINE_BYTES, MAX_STDERR_TAIL,
};

type Pending = Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>;

pub struct StdioConnection {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    pending: Pending,
    stopped: AtomicBool,
    errors: Mutex<String>,
    pub(super) changes: ChangeFlags,
    pub(super) capabilities: Mutex<Value>,
}

impl std::fmt::Debug for StdioConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl StdioConnection {
    pub fn spawn(launch: &Launch, cwd: &str) -> Result<Arc<Self>, String> {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let stdin = child.stdin.take();
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
            let _ = child.kill();
            return Err("MCP server process has no stdio pipes".to_owned());
        };
        let conn = Arc::new(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            next: AtomicU64::new(0),
            pending: Mutex::new(HashMap::new()),
            stopped: AtomicBool::new(false),
            errors: Mutex::new(String::new()),
            changes: ChangeFlags::default(),
            capabilities: Mutex::new(Value::Null),
        });
        let reader_conn = conn.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if line.len() > MAX_LINE_BYTES {
                    continue;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                    reader_conn.route(value);
                }
            }
            reader_conn.finish();
        });
        let tail_conn = conn.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut buf = [0u8; 1024];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut errors = tail_conn.errors.lock().unwrap_or_else(|e| e.into_inner());
                errors.push_str(&String::from_utf8_lossy(&buf[..n]));
                if errors.len() > MAX_STDERR_TAIL {
                    let mut cut = errors.len() - MAX_STDERR_TAIL;
                    while !errors.is_char_boundary(cut) {
                        cut += 1;
                    }
                    errors.drain(..cut);
                }
            }
        });
        Ok(conn)
    }

    fn route(self: &Arc<Self>, value: Value) {
        let method = value.get("method").and_then(Value::as_str);
        if let Some(method) = method {
            if let Some(id) = value.get("id").filter(|id| !id.is_null()) {
                let _ = self.write(&server_request_reply(method, id));
            } else {
                self.changes
                    .note(method, value.get("params").unwrap_or(&Value::Null));
            }
            return;
        }
        let Some(id) = value.get("id").and_then(Value::as_u64) else {
            return;
        };
        let Some(tx) = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
        else {
            return;
        };
        let result = if let Some(error) = value.get("error") {
            Err(error_message(error))
        } else {
            Ok(value.get("result").cloned().unwrap_or(Value::Null))
        };
        let _ = tx.send(result);
    }

    fn finish(&self) {
        self.stopped.store(true, Ordering::Release);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err("MCP server closed the connection".to_owned()));
        }
    }

    fn write(&self, value: &Value) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MCP server process has ended".to_owned());
        }
        let mut guard = self.stdin.lock().unwrap_or_else(|e| e.into_inner());
        let Some(stdin) = guard.as_mut() else {
            return Err("MCP server stdin is closed".to_owned());
        };
        let mut line = serde_json::to_string(value).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut writer = BufWriter::new(stdin);
        writer
            .write_all(line.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|e| e.to_string())
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MCP server process has ended".to_owned());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.write(&message) {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(error);
        }
        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                Err(format!(
                    "MCP request `{method}` timed out after {}s",
                    timeout.as_secs()
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP server disconnected".to_owned()),
        }
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stdin.lock().unwrap_or_else(|e| e.into_inner()).take();
        {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = child.kill();
            let _ = child.wait();
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err("MCP server stopped".to_owned()));
        }
    }

    pub fn error_output(&self) -> String {
        self.errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim()
            .to_owned()
    }
}
