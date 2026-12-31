//! Model Context Protocol (MCP) client for the built-in Agent: loads workspace server
//! configs (stdio commands and Streamable HTTP URLs), performs the initialize/tools/list
//! handshake and exposes/calls MCP tools.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::acp::{launch_for_program, Launch};

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STDERR_TAIL: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Streamable HTTP endpoint; when set, `command`/`args`/`env` are unused.
    pub url: Option<String>,
    pub headers: Vec<(String, String)>,
}

impl McpServerConfig {
    pub fn is_http(&self) -> bool {
        self.url.is_some()
    }

    pub fn endpoint_label(&self) -> &str {
        self.url.as_deref().unwrap_or(&self.command)
    }
}

#[derive(Debug, Clone)]
pub struct McpTool {
    /// OpenAI function name (`mcp__<server>__<tool>`, sanitized, max 64 chars).
    pub exposed_name: String,
    pub server: String,
    pub original_name: String,
    pub description: String,
    pub schema: Value,
}

type Pending = Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>;
pub type McpConnections = Vec<(String, Arc<McpConnection>)>;
type RawTool = (String, String, Value);

pub struct StdioConnection {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    pending: Pending,
    stopped: AtomicBool,
    errors: Mutex<String>,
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
                // Server-to-client request: only ping is supported.
                let reply = if method == "ping" {
                    json!({"jsonrpc": "2.0", "id": id, "result": {}})
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": format!("method not supported: {method}")}
                    })
                };
                let _ = self.write(&reply);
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

/// A live MCP server connection: either a spawned stdio process or a Streamable HTTP
/// endpoint handled by a dedicated worker thread.
pub enum McpConnection {
    Stdio(Arc<StdioConnection>),
    Http(Arc<HttpConnection>),
}

impl std::fmt::Debug for McpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio(conn) => conn.fmt(f),
            Self::Http(conn) => conn.fmt(f),
        }
    }
}

impl McpConnection {
    fn spawn(launch: &Launch, cwd: &str) -> Result<Arc<Self>, String> {
        StdioConnection::spawn(launch, cwd).map(|conn| Arc::new(Self::Stdio(conn)))
    }

    fn connect_http(url: &str, headers: &[(String, String)]) -> Result<Arc<Self>, String> {
        HttpConnection::connect(url, headers).map(|conn| Arc::new(Self::Http(conn)))
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        match self {
            Self::Stdio(conn) => conn.notify(method, params),
            Self::Http(conn) => conn.notify(method, params),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        match self {
            Self::Stdio(conn) => conn.request(method, params, timeout),
            Self::Http(conn) => conn.request(method, params, timeout),
        }
    }

    pub fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            CALL_TIMEOUT,
        )
    }

    pub fn stop(&self) {
        match self {
            Self::Stdio(conn) => conn.stop(),
            Self::Http(conn) => conn.stop(),
        }
    }

    pub fn error_output(&self) -> String {
        match self {
            Self::Stdio(conn) => conn.error_output(),
            Self::Http(conn) => conn.error_output(),
        }
    }
}

#[derive(Default)]
struct HttpState {
    session_id: Option<String>,
    protocol_version: Option<String>,
}

enum HttpCommand {
    Request {
        id: u64,
        method: String,
        params: Value,
        timeout: Duration,
        reply: mpsc::Sender<Result<Value, String>>,
    },
    Notify {
        method: String,
        params: Value,
        timeout: Duration,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Stop,
}

pub struct HttpConnection {
    tx: Mutex<Option<mpsc::Sender<HttpCommand>>>,
    next: AtomicU64,
    stopped: AtomicBool,
    errors: Arc<Mutex<String>>,
}

impl std::fmt::Debug for HttpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl HttpConnection {
    fn connect(url: &str, headers: &[(String, String)]) -> Result<Arc<Self>, String> {
        let parsed =
            reqwest::Url::parse(url).map_err(|e| format!("invalid MCP URL `{url}`: {e}"))?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(format!(
                    "unsupported MCP URL scheme `{other}` (expected http or https)"
                ))
            }
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<HttpCommand>();
        let url = url.to_owned();
        let headers = headers.to_vec();
        let errors = Arc::new(Mutex::new(String::new()));
        let worker_errors = errors.clone();
        thread::Builder::new()
            .name("mcp-http".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("runtime: {err}")));
                        return;
                    }
                };
                let client = match rt.block_on(async {
                    reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .build()
                }) {
                    Ok(client) => client,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("http client: {err}")));
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(()));
                let endpoint = HttpEndpoint {
                    client: &client,
                    url: &url,
                    headers: &headers,
                };
                let mut state = HttpState::default();
                while let Ok(command) = cmd_rx.recv() {
                    match command {
                        HttpCommand::Stop => break,
                        HttpCommand::Request {
                            id,
                            method,
                            params,
                            timeout,
                            reply,
                        } => {
                            let result = rt.block_on(http_rpc(
                                &endpoint,
                                &mut state,
                                Some(id),
                                &method,
                                params,
                                timeout,
                            ));
                            if let Err(err) = &result {
                                record_http_error(&worker_errors, err);
                            }
                            let _ = reply.send(result);
                        }
                        HttpCommand::Notify {
                            method,
                            params,
                            timeout,
                            reply,
                        } => {
                            let result = rt
                                .block_on(http_rpc(
                                    &endpoint, &mut state, None, &method, params, timeout,
                                ))
                                .map(|_| ());
                            if let Err(err) = &result {
                                record_http_error(&worker_errors, err);
                            }
                            let _ = reply.send(result);
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn MCP HTTP worker: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => return Err("MCP HTTP worker failed to start".to_owned()),
        }
        Ok(Arc::new(Self {
            tx: Mutex::new(Some(cmd_tx)),
            next: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            errors,
        }))
    }

    fn send_command(&self, command: HttpCommand) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MCP server stopped".to_owned());
        }
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(command)
                .map_err(|_| "MCP HTTP worker stopped".to_owned()),
            None => Err("MCP server stopped".to_owned()),
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.send_command(HttpCommand::Notify {
            method: method.to_owned(),
            params,
            timeout: HANDSHAKE_TIMEOUT,
            reply,
        })?;
        match rx.recv_timeout(HANDSHAKE_TIMEOUT + Duration::from_secs(2)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                HANDSHAKE_TIMEOUT.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP HTTP worker stopped".to_owned()),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, rx) = mpsc::channel();
        self.send_command(HttpCommand::Request {
            id,
            method: method.to_owned(),
            params,
            timeout,
            reply,
        })?;
        match rx.recv_timeout(timeout + Duration::from_secs(2)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP HTTP worker stopped".to_owned()),
        }
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = tx {
            let _ = tx.send(HttpCommand::Stop);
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

fn record_http_error(errors: &Mutex<String>, message: &str) {
    let mut tail = errors.lock().unwrap_or_else(|e| e.into_inner());
    if !tail.is_empty() {
        tail.push('\n');
    }
    tail.push_str(message);
    if tail.len() > MAX_STDERR_TAIL {
        let mut cut = tail.len() - MAX_STDERR_TAIL;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

struct HttpEndpoint<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    headers: &'a [(String, String)],
}

async fn http_rpc(
    endpoint: &HttpEndpoint<'_>,
    state: &mut HttpState,
    id: Option<u64>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let mut message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    if let Some(id) = id {
        message["id"] = json!(id);
    }
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    let mut builder = endpoint
        .client
        .post(endpoint.url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::ACCEPT,
            "application/json, text/event-stream",
        )
        .timeout(timeout)
        .body(body);
    if let Some(session) = &state.session_id {
        builder = builder.header("Mcp-Session-Id", session);
    }
    if let Some(version) = &state.protocol_version {
        builder = builder.header("MCP-Protocol-Version", version);
    }
    for (key, value) in endpoint.headers {
        if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept") {
            builder = builder.header(key, value);
        }
    }
    let response = builder
        .send()
        .await
        .map_err(|e| format!("MCP HTTP request `{method}` failed: {e}"))?;
    let status = response.status();
    if let Some(session) = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|session| !session.is_empty())
    {
        state.session_id = Some(session.to_owned());
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "MCP HTTP {status}: {}",
            clip_text(body.trim(), 500)
        ));
    }
    let Some(id) = id else {
        return Ok(Value::Null);
    };
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let value = if content_type.contains("text/event-stream") {
        read_sse_response(response, id, method, timeout).await?
    } else {
        let text = response
            .text()
            .await
            .map_err(|e| format!("MCP HTTP read `{method}` failed: {e}"))?;
        parse_jsonrpc_response(&text, id, method)?
    };
    if method == "initialize" {
        state.protocol_version = Some(
            value
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05")
                .to_owned(),
        );
    }
    Ok(value)
}

async fn read_sse_response(
    response: reqwest::Response,
    target_id: u64,
    method: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut total = 0usize;
    let fut = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("MCP HTTP stream `{method}` failed: {e}"))?;
            total += chunk.len();
            if total > MAX_HTTP_RESPONSE_BYTES {
                return Err(format!("MCP HTTP `{method}` response is too large"));
            }
            buffer.extend_from_slice(&chunk);
            while let Some(pos) = buffer.iter().position(|&byte| byte == b'\n') {
                let line_bytes: Vec<u8> = buffer.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    if let Some(result) = take_sse_event(&mut data_lines, target_id) {
                        return result;
                    }
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_owned());
                }
            }
        }
        if !buffer.is_empty() {
            let line = String::from_utf8_lossy(&buffer);
            if let Some(rest) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") {
                data_lines.push(rest.trim_start().to_owned());
            }
        }
        if let Some(result) = take_sse_event(&mut data_lines, target_id) {
            return result;
        }
        Err(format!(
            "MCP HTTP `{method}` SSE stream ended without a response"
        ))
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        format!(
            "MCP request `{method}` timed out after {}s",
            timeout.as_secs()
        )
    })?
}

fn take_sse_event(data_lines: &mut Vec<String>, target_id: u64) -> Option<Result<Value, String>> {
    if data_lines.is_empty() {
        return None;
    }
    let data = data_lines.join("\n");
    data_lines.clear();
    let Ok(value) = serde_json::from_str::<Value>(&data) else {
        return None;
    };
    find_response(&value, target_id)
}

fn parse_jsonrpc_response(text: &str, id: u64, method: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Err(format!("MCP HTTP `{method}` returned an empty response"));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|e| format!("MCP HTTP `{method}` returned invalid JSON: {e}"))?;
    find_response(&value, id).ok_or_else(|| {
        format!(
            "MCP HTTP `{method}` response missing id {id}: {}",
            clip_text(text.trim(), 300)
        )
    })?
}

fn find_response(value: &Value, id: u64) -> Option<Result<Value, String>> {
    if let Some(items) = value.as_array() {
        for item in items {
            if let Some(result) = find_response(item, id) {
                return Some(result);
            }
        }
        return None;
    }
    let message_id = value.get("id").and_then(Value::as_u64)?;
    if message_id != id || value.get("method").is_some() {
        return None;
    }
    Some(if let Some(error) = value.get("error") {
        Err(error_message(error))
    } else {
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    })
}

fn clip_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn error_message(error: &Value) -> String {
    if let Some(message) = error.get("message").and_then(Value::as_str) {
        if let Some(code) = error.get("code").and_then(Value::as_i64) {
            return format!("MCP error {code}: {message}");
        }
        return message.to_owned();
    }
    error.to_string()
}

/// Loads MCP server configs from `<workspace>/.winc-complete/mcp.json` or `<workspace>/.mcp.json`.
pub fn load_configs(workspace_root: &Path) -> Result<Vec<McpServerConfig>, String> {
    let preferred = workspace_root.join(".winc-complete").join("mcp.json");
    let fallback = workspace_root.join(".mcp.json");
    let path = if preferred.is_file() {
        preferred
    } else if fallback.is_file() {
        fallback
    } else {
        return Ok(Vec::new());
    };
    parse_config_file(&path)
}

pub fn parse_config_file(path: &Path) -> Result<Vec<McpServerConfig>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    let servers = value
        .get("mcpServers")
        .or_else(|| value.get("servers"))
        .and_then(Value::as_object)
        .ok_or_else(|| "missing `mcpServers` object".to_owned())?;
    let mut out = Vec::new();
    for (name, entry) in servers {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let kind = obj
            .get("type")
            .or_else(|| obj.get("transport"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(str::to_owned);
        let url = obj
            .get("url")
            .or_else(|| obj.get("serverUrl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
        let headers = obj
            .get("headers")
            .and_then(Value::as_object)
            .map(|map| {
                let mut headers: Vec<(String, String)> = map
                    .iter()
                    .map(|(key, value)| (key.clone(), value_text(value)))
                    .filter(|(_, value)| !value.is_empty())
                    .collect();
                headers.sort_by(|a, b| a.0.cmp(&b.0));
                headers
            })
            .unwrap_or_default();
        let explicit_http = kind.contains("http") || kind == "sse";
        if let Some(url) = url.filter(|_| command.is_none() || explicit_http) {
            if url.starts_with("http://") || url.starts_with("https://") {
                out.push(McpServerConfig {
                    name: name.clone(),
                    command: String::new(),
                    args: Vec::new(),
                    env: Vec::new(),
                    url: Some(url),
                    headers,
                });
            }
            continue;
        }
        let Some(command) = command else {
            continue;
        };
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(value_text)
                    .filter(|item| !item.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let env = obj
            .get("env")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(key, value)| (key.clone(), value_text(value)))
                    .collect()
            })
            .unwrap_or_default();
        out.push(McpServerConfig {
            name: name.clone(),
            command,
            args,
            env,
            url: None,
            headers: Vec::new(),
        });
    }
    Ok(out)
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

pub fn exposed_tool_name(server: &str, tool: &str) -> String {
    let server = sanitize_component(server);
    let tool = sanitize_component(tool);
    let mut name = format!("mcp__{server}__{tool}");
    if name.len() > 64 {
        name.truncate(64);
    }
    name
}

fn sanitize_component(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "server".to_owned()
    } else {
        out
    }
}

pub fn tool_schema(tool: &McpTool) -> Value {
    let mut schema = if tool.schema.is_object() {
        tool.schema.clone()
    } else {
        json!({ "type": "object", "properties": {} })
    };
    if schema.get("type").is_none() {
        schema["type"] = json!("object");
    }
    let description = if tool.description.trim().is_empty() {
        format!(
            "MCP tool `{}` from server `{}`.",
            tool.original_name, tool.server
        )
    } else {
        format!(
            "MCP tool `{}` from server `{}`: {}",
            tool.original_name,
            tool.server,
            tool.description.trim()
        )
    };
    json!({
        "type": "function",
        "function": {
            "name": tool.exposed_name,
            "description": description,
            "parameters": schema
        }
    })
}

/// Formats a `tools/call` result into plain text for the model.
pub fn format_tool_result(value: &Value) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        for item in content {
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("text");
            match kind {
                "text" => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    }
                }
                "resource" => {
                    if let Some(text) = item.pointer("/resource/text").and_then(Value::as_str) {
                        parts.push(text.to_owned());
                    } else {
                        parts.push("[resource]".to_owned());
                    }
                }
                other => parts.push(format!("[{other}]")),
            }
        }
    }
    if parts.is_empty() {
        if let Some(structured) = value.get("structuredContent") {
            parts.push(
                serde_json::to_string_pretty(structured).unwrap_or_else(|_| structured.to_string()),
            );
        }
    }
    let text = parts.join("\n");
    if value
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        Err(if text.trim().is_empty() {
            "MCP tool returned an error".to_owned()
        } else {
            text
        })
    } else {
        Ok(if text.trim().is_empty() {
            "(empty result)".to_owned()
        } else {
            text
        })
    }
}

/// Connects to each configured server, runs initialize + tools/list, and returns live
/// connections plus the flattened MCP tool list. Failed servers are skipped with a warning.
pub fn connect_servers(configs: &[McpServerConfig], cwd: &Path) -> (McpConnections, Vec<McpTool>) {
    let cwd = cwd.to_string_lossy().to_string();
    let mut connections = Vec::new();
    let mut tools = Vec::new();
    for config in configs {
        match connect_one(config, &cwd) {
            Ok((connection, server_tools)) => {
                for (name, description, schema) in server_tools {
                    let exposed_name = exposed_tool_name(&config.name, &name);
                    tools.push(McpTool {
                        exposed_name,
                        server: config.name.clone(),
                        original_name: name,
                        description,
                        schema,
                    });
                }
                connections.push((config.name.clone(), connection));
            }
            Err(error) => crate::log_warn!(
                "mcp server `{}` failed: {} ({})",
                config.name,
                error,
                config.endpoint_label()
            ),
        }
    }
    (connections, tools)
}

fn connect_one(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Vec<RawTool>), String> {
    let connection = if let Some(url) = &config.url {
        McpConnection::connect_http(url, &config.headers)?
    } else {
        let launch = launch_for_program(&config.command, &config.args, config.env.clone())?;
        McpConnection::spawn(&launch, cwd).map_err(|e| format!("spawn failed: {e}"))?
    };
    let init = match connection.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {
                "name": "winc-complete",
                "version": env!("CARGO_PKG_VERSION")
            }
        }),
        HANDSHAKE_TIMEOUT,
    ) {
        Ok(init) => init,
        Err(error) => {
            let tail = connection.error_output();
            connection.stop();
            return Err(if tail.is_empty() {
                error
            } else {
                format!("{error} (stderr: {tail})")
            });
        }
    };
    crate::log_debug!(
        "mcp server `{}` initialized ({}): protocol={}",
        config.name,
        if config.is_http() { "http" } else { "stdio" },
        init.get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("?")
    );
    if let Err(error) = connection.notify("notifications/initialized", json!({})) {
        connection.stop();
        return Err(error);
    }
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({ "cursor": cursor }))
            .unwrap_or_else(|| json!({}));
        let result = match connection.request("tools/list", params, HANDSHAKE_TIMEOUT) {
            Ok(result) => result,
            Err(error) => {
                connection.stop();
                return Err(error);
            }
        };
        if let Some(items) = result.get("tools").and_then(Value::as_array) {
            for item in items {
                let Some(name) = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let schema = item
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                tools.push((name.to_owned(), description, schema));
            }
        }
        cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok((connection, tools))
}

/// Hidden mock MCP server used by tests (`winc-complete --mcp-mock`).
pub fn run_mock_server() {
    fn send(out: &mut impl Write, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap_or_default();
        line.push('\n');
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    fn log(line: &str) {
        if let Some(path) = std::env::var_os("WINC_MCP_MOCK_LOG") {
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        log(&format!(
            "method={method} id={} params={params}",
            id.as_ref().map(Value::to_string).unwrap_or_default()
        ));
        let Some(id) = id else {
            continue;
        };
        let reply = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": params
                        .get("protocolVersion")
                        .and_then(Value::as_str)
                        .unwrap_or("2024-11-05"),
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "winc-mcp-mock", "version": "1.0.0" }
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo supplied text back.",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "text": { "type": "string" } },
                                "required": ["text"]
                            }
                        },
                        {
                            "name": "add",
                            "description": "Add two numbers.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "a": { "type": "number" },
                                    "b": { "type": "number" }
                                },
                                "required": ["a", "b"]
                            }
                        }
                    ]
                }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let (text, is_error) = match name {
                    "echo" => (
                        format!(
                            "echo: {}",
                            args.get("text").and_then(Value::as_str).unwrap_or("")
                        ),
                        false,
                    ),
                    "add" => {
                        let a = args.get("a").and_then(Value::as_f64).unwrap_or(0.0);
                        let b = args.get("b").and_then(Value::as_f64).unwrap_or(0.0);
                        (format!("sum: {}", a + b), false)
                    }
                    other => (format!("unknown tool: {other}"), true),
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": is_error
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unknown method: {method}") }
            }),
        };
        send(&mut stdout, reply);
    }
}

/// Formats MCP tool result for the panel when a tool call is shown as approved.
pub fn approval_summary(tool: &McpTool) -> String {
    format!("mcp {}/{}", tool.server, tool.original_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workspace_mcp_config() {
        let root = std::env::temp_dir().join(format!("winc_complete_mcp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(
            root.join(".winc-complete/mcp.json"),
            r#"{
              "mcpServers": {
                "fs server": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"], "env": { "TOKEN": "abc", "N": 3 } },
                "remote": { "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer abc" } },
                "typed": { "type": "http", "serverUrl": "http://localhost:9000/mcp" },
                "bad url": { "url": "ftp://example.com/mcp" },
                "broken": { "args": ["x"] }
              }
            }"#,
        )
        .unwrap();
        let configs = load_configs(&root).unwrap();
        assert_eq!(configs.len(), 3);
        let fs_server = configs
            .iter()
            .find(|config| config.name == "fs server")
            .unwrap();
        assert!(!fs_server.is_http());
        assert_eq!(fs_server.command, "npx");
        assert_eq!(fs_server.args.len(), 3);
        assert_eq!(
            fs_server.env,
            vec![
                ("N".to_owned(), "3".to_owned()),
                ("TOKEN".to_owned(), "abc".to_owned())
            ]
        );
        let remote = configs
            .iter()
            .find(|config| config.name == "remote")
            .unwrap();
        assert!(remote.is_http());
        assert_eq!(remote.url.as_deref(), Some("https://example.com/mcp"));
        assert_eq!(
            remote.headers,
            vec![("Authorization".to_owned(), "Bearer abc".to_owned())]
        );
        assert_eq!(remote.endpoint_label(), "https://example.com/mcp");
        let typed = configs
            .iter()
            .find(|config| config.name == "typed")
            .unwrap();
        assert_eq!(typed.url.as_deref(), Some("http://localhost:9000/mcp"));
        assert!(!configs.iter().any(|config| config.name == "bad url"));
        assert!(parse_config_file(&root.join("missing.json")).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end;
        loop {
            let n = socket.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                if key.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut body = buf[header_end..].to_vec();
        while body.len() < content_length {
            let n = socket.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&tmp[..n]);
        }
        Some((headers, String::from_utf8_lossy(&body).to_string()))
    }

    #[tokio::test]
    async fn streamable_http_handshake_and_tool_call() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let seen_server = seen.clone();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let Some((headers, body)) = read_http_request(&mut socket).await else {
                    continue;
                };
                let Ok(message) = serde_json::from_str::<Value>(&body) else {
                    continue;
                };
                let method = message
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                seen_server
                    .lock()
                    .unwrap()
                    .push((headers, method.clone(), message.clone()));
                let response = match method.as_str() {
                    "initialize" => {
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "http-mock", "version": "1.0.0" }
                            }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-123\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    "notifications/initialized" => {
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned()
                    }
                    "tools/list" => {
                        let event = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [
                                    {
                                        "name": "echo",
                                        "description": "Echo supplied text back.",
                                        "inputSchema": {
                                            "type": "object",
                                            "properties": { "text": { "type": "string" } }
                                        }
                                    },
                                    {
                                        "name": "add",
                                        "description": "Add two numbers.",
                                        "inputSchema": { "type": "object", "properties": {} }
                                    }
                                ]
                            }
                        });
                        let body = format!(
                            "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{}}}}\n\nevent: message\ndata: {event}\n\n"
                        );
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    "tools/call" => {
                        let name = message
                            .pointer("/params/name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let text = if name == "echo" {
                            format!(
                                "echo: {}",
                                message
                                    .pointer("/params/arguments/text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                            )
                        } else {
                            "ok".to_owned()
                        };
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": { "content": [{ "type": "text", "text": text }] }
                        })
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    _ => {
                        "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_owned()
                    }
                };
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        let config = McpServerConfig {
            name: "remote".into(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: Some(format!("http://{addr}/mcp")),
            headers: vec![("Authorization".into(), "Bearer test".into())],
        };
        let (connections, tools) =
            tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
                .await
                .unwrap();
        assert_eq!(connections.len(), 1);
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].exposed_name, "mcp__remote__echo");
        let connection = connections[0].1.clone();
        let result = tokio::task::spawn_blocking(move || {
            connection.call_tool("echo", json!({ "text": "hi" }))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(format_tool_result(&result).unwrap(), "echo: hi");
        connections[0].1.stop();
        server.abort();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 4);
        let request_headers = |method: &str| {
            seen.iter()
                .find(|(_, name, _)| name == method)
                .map(|(headers, _, _)| headers.to_ascii_lowercase())
                .unwrap_or_default()
        };
        let initialize = request_headers("initialize");
        assert!(initialize.contains("authorization: bearer test"));
        assert!(!initialize.contains("mcp-session-id"));
        assert!(!initialize.contains("mcp-protocol-version"));
        let notification = request_headers("notifications/initialized");
        assert!(notification.contains("mcp-session-id: sess-123"));
        assert!(notification.contains("mcp-protocol-version: 2025-03-26"));
        let list = request_headers("tools/list");
        assert!(list.contains("mcp-session-id: sess-123"));
        assert!(list.contains("mcp-protocol-version: 2025-03-26"));
        let call = seen
            .iter()
            .find(|(_, name, _)| name == "tools/call")
            .unwrap();
        assert_eq!(
            call.2.pointer("/params/name").and_then(Value::as_str),
            Some("echo")
        );
    }

    #[test]
    fn sanitizes_tool_names_and_formats_results() {
        assert_eq!(
            exposed_tool_name("fs server", "read.file"),
            "mcp__fs_server__read_file"
        );
        let long = exposed_tool_name("a-very-long-server-name", &"x".repeat(80));
        assert_eq!(long.len(), 64);
        assert!(long.starts_with("mcp__a-very-long-server-name__"));

        let schema = tool_schema(&McpTool {
            exposed_name: "mcp__s__t".into(),
            server: "s".into(),
            original_name: "t".into(),
            description: "do things".into(),
            schema: json!({"type": "object", "properties": {"x": {"type": "string"}}}),
        });
        assert_eq!(schema["function"]["name"], "mcp__s__t");
        assert!(schema["function"]["description"]
            .as_str()
            .unwrap()
            .contains("do things"));

        assert_eq!(
            format_tool_result(&json!({"content": [{"type": "text", "text": "hello"}]})).unwrap(),
            "hello"
        );
        let err = format_tool_result(
            &json!({"content": [{"type": "text", "text": "boom"}], "isError": true}),
        )
        .unwrap_err();
        assert_eq!(err, "boom");
        assert_eq!(
            format_tool_result(&json!({"structuredContent": {"ok": true}})).unwrap(),
            "{\n  \"ok\": true\n}"
        );
    }
}
