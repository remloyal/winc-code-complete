//! Model Context Protocol (MCP) client for the built-in Agent: loads workspace server
//! configs (stdio commands, Streamable HTTP URLs and legacy HTTP+SSE URLs), performs the
//! initialize/tools/list handshake and exposes/calls MCP tools (including synthetic resource
//! and prompt tools when the server advertises those capabilities).

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::acp::{launch_for_program, Launch};
pub use crate::mcp_oauth::McpOAuthConfig;
use crate::mcp_oauth::{oauth_config_from_entry, OAuthSession};

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const OAUTH_WAIT_GRACE: Duration = Duration::from_secs(185);
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STDERR_TAIL: usize = 8 * 1024;

/// Transport used to reach an MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpTransport {
    /// Spawn a local server process and speak JSON-RPC over stdio.
    #[default]
    Stdio,
    /// Streamable HTTP (POST JSON-RPC to the configured URL).
    Http,
    /// Legacy HTTP+SSE (GET an SSE stream, POST requests to the advertised endpoint).
    Sse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// HTTP/SSE endpoint; when set, `command`/`args`/`env` are unused.
    pub url: Option<String>,
    pub headers: Vec<(String, String)>,
    /// Selected transport; parsed from `type`/`transport` in config JSON (`"sse"` selects
    /// legacy HTTP+SSE, `"http"` or a bare `url` selects Streamable HTTP).
    pub transport: McpTransport,
    /// Optional OAuth 2.1 settings for HTTP/SSE servers (`auth`/`oauth` in config JSON).
    pub oauth: Option<McpOAuthConfig>,
}

impl McpServerConfig {
    /// True when a URL transport (Streamable HTTP or legacy SSE) is configured.
    pub fn is_http(&self) -> bool {
        self.url.is_some()
    }

    /// True when the legacy HTTP+SSE transport is configured.
    pub fn is_sse(&self) -> bool {
        self.transport == McpTransport::Sse && self.url.is_some()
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

/// Argument accepted by an MCP prompt template (`prompts/list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPromptArg {
    pub name: String,
    pub description: String,
    pub required: bool,
}

/// Prompt template advertised by an MCP server (`prompts/list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPrompt {
    pub name: String,
    pub description: String,
    pub arguments: Vec<McpPromptArg>,
}

type Pending = Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>;
pub type McpConnections = Vec<(String, Arc<McpConnection>)>;
type RawTool = (String, String, Value);

/// Per-connection flags set by server notifications for hot refresh polling.
#[derive(Clone, Default)]
struct ChangeFlags {
    tools: Arc<AtomicBool>,
    resources: Arc<AtomicBool>,
}

impl ChangeFlags {
    fn note(&self, method: &str) {
        match method {
            "notifications/tools/list_changed" => self.tools.store(true, Ordering::Release),
            "notifications/resources/list_changed" => {
                self.resources.store(true, Ordering::Release);
                // Resource changes affect the exposed synthetic tools too.
                self.tools.store(true, Ordering::Release);
            }
            _ => {}
        }
    }

    #[allow(dead_code)]
    fn take_tools(&self) -> bool {
        self.tools.swap(false, Ordering::AcqRel)
    }

    #[allow(dead_code)]
    fn take_resources(&self) -> bool {
        self.resources.swap(false, Ordering::AcqRel)
    }
}

/// Builds the JSON-RPC response to a server-initiated request.
fn server_request_reply(method: &str, id: &Value) -> Value {
    match method {
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "roots/list" => json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": [] } }),
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not supported: {method}") }
        }),
    }
}

pub struct StdioConnection {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    pending: Pending,
    stopped: AtomicBool,
    errors: Mutex<String>,
    changes: ChangeFlags,
    capabilities: Mutex<Value>,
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
                self.changes.note(method);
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

/// A live MCP server connection: either a spawned stdio process, a Streamable HTTP
/// endpoint, or a legacy HTTP+SSE endpoint, the latter two handled by dedicated worker threads.
pub enum McpConnection {
    Stdio(Arc<StdioConnection>),
    Http(Arc<HttpConnection>),
    Sse(Arc<SseConnection>),
}

impl std::fmt::Debug for McpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio(conn) => conn.fmt(f),
            Self::Http(conn) => conn.fmt(f),
            Self::Sse(conn) => conn.fmt(f),
        }
    }
}

impl McpConnection {
    fn spawn(launch: &Launch, cwd: &str) -> Result<Arc<Self>, String> {
        StdioConnection::spawn(launch, cwd).map(|conn| Arc::new(Self::Stdio(conn)))
    }

    fn connect_http(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
        HttpConnection::connect(url, headers, server_name, oauth)
            .map(|conn| Arc::new(Self::Http(conn)))
    }

    fn connect_sse(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
        SseConnection::connect(url, headers, server_name, oauth)
            .map(|conn| Arc::new(Self::Sse(conn)))
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        match self {
            Self::Stdio(conn) => conn.notify(method, params),
            Self::Http(conn) => conn.notify(method, params),
            Self::Sse(conn) => conn.notify(method, params),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        match self {
            Self::Stdio(conn) => conn.request(method, params, timeout),
            Self::Http(conn) => conn.request(method, params, timeout),
            Self::Sse(conn) => conn.request(method, params, timeout),
        }
    }

    /// Calls a server tool. Names starting with `@` select synthetic resource/prompt tools
    /// (for example `@list_resources` -> `resources/list`, `@read_resource` -> `resources/read`,
    /// `@list_prompts` -> `prompts/list`, `@get_prompt` -> `prompts/get`).
    pub fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        if let Some(synthetic) = name.strip_prefix('@') {
            return self.call_synthetic_tool(synthetic, arguments);
        }
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            CALL_TIMEOUT,
        )
    }

    fn call_synthetic_tool(&self, kind: &str, arguments: Value) -> Result<Value, String> {
        match kind {
            "list_resources" => {
                let result =
                    self.request("resources/list", cursor_params(&arguments), CALL_TIMEOUT)?;
                Ok(text_tool_result(pretty_json(&result)))
            }
            "read_resource" => {
                let uri = arguments
                    .get("uri")
                    .and_then(Value::as_str)
                    .or_else(|| arguments.as_str())
                    .map(str::trim)
                    .filter(|uri| !uri.is_empty())
                    .ok_or_else(|| "`uri` argument is required".to_owned())?;
                let result = self.request("resources/read", json!({ "uri": uri }), CALL_TIMEOUT)?;
                Ok(text_tool_result(format_resource_read(&result)))
            }
            "list_prompts" => {
                let result =
                    self.request("prompts/list", cursor_params(&arguments), CALL_TIMEOUT)?;
                Ok(text_tool_result(pretty_json(&result)))
            }
            "get_prompt" => {
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| "`name` argument is required".to_owned())?;
                let mut params = json!({ "name": name });
                if let Some(values) = arguments.get("arguments").filter(|value| !value.is_null()) {
                    params["arguments"] = values.clone();
                }
                let result = self.request("prompts/get", params, CALL_TIMEOUT)?;
                Ok(text_tool_result(format_prompt_result(&result)))
            }
            other => Err(format!("unknown MCP synthetic tool `@{other}`")),
        }
    }

    /// Fetches the prompt templates advertised by this server (`prompts/list`), following
    /// `nextCursor` pagination for at most 5 pages.
    pub fn list_prompts(&self) -> Result<Vec<McpPrompt>, String> {
        let mut prompts = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..5 {
            let params = cursor
                .as_ref()
                .map(|cursor| json!({ "cursor": cursor }))
                .unwrap_or_else(|| json!({}));
            let result = self.request("prompts/list", params, CALL_TIMEOUT)?;
            if let Some(items) = result.get("prompts").and_then(Value::as_array) {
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
                    let mut arguments = Vec::new();
                    if let Some(args) = item.get("arguments").and_then(Value::as_array) {
                        for arg in args {
                            let Some(arg_name) = arg
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                            else {
                                continue;
                            };
                            arguments.push(McpPromptArg {
                                name: arg_name.to_owned(),
                                description: arg
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                                required: arg
                                    .get("required")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            });
                        }
                    }
                    prompts.push(McpPrompt {
                        name: name.to_owned(),
                        description,
                        arguments,
                    });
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
        Ok(prompts)
    }

    /// Renders an MCP prompt (`prompts/get`) and returns readable text including the prompt
    /// description (when present) and its messages.
    pub fn get_prompt(&self, name: &str, arguments: Value) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("prompt name is required".to_owned());
        }
        let mut params = json!({ "name": name });
        if !arguments.is_null() {
            params["arguments"] = arguments;
        }
        let result = self.request("prompts/get", params, CALL_TIMEOUT)?;
        Ok(format_prompt_output(&result))
    }

    pub fn stop(&self) {
        match self {
            Self::Stdio(conn) => conn.stop(),
            Self::Http(conn) => conn.stop(),
            Self::Sse(conn) => conn.stop(),
        }
    }

    pub fn error_output(&self) -> String {
        match self {
            Self::Stdio(conn) => conn.error_output(),
            Self::Http(conn) => conn.error_output(),
            Self::Sse(conn) => conn.error_output(),
        }
    }

    /// Returns true (and resets the flag) when the server sent
    /// `notifications/tools/list_changed` since the last check.
    #[allow(dead_code)]
    pub fn take_tools_changed(&self) -> bool {
        match self {
            Self::Stdio(conn) => conn.changes.take_tools(),
            Self::Http(conn) => conn.changes.take_tools(),
            Self::Sse(conn) => conn.changes.take_tools(),
        }
    }

    /// Returns true (and resets the flag) when the server sent
    /// `notifications/resources/list_changed` since the last check.
    #[allow(dead_code)]
    pub fn take_resources_changed(&self) -> bool {
        match self {
            Self::Stdio(conn) => conn.changes.take_resources(),
            Self::Http(conn) => conn.changes.take_resources(),
            Self::Sse(conn) => conn.changes.take_resources(),
        }
    }

    /// Requests all pages of `tools/list` and clears the pending `list_changed` flag on
    /// success. Use [`refresh_server_tools`] to obtain a rebuilt [`McpTool`] list.
    #[allow(dead_code)]
    pub fn refresh_tools(&self) -> Result<(), String> {
        let _ = self.take_tools_changed();
        match fetch_server_tools(self, HANDSHAKE_TIMEOUT) {
            Ok(_) => Ok(()),
            Err(error) => {
                self.mark_tools_changed();
                Err(error)
            }
        }
    }

    #[allow(dead_code)]
    fn mark_tools_changed(&self) {
        match self {
            Self::Stdio(conn) => conn.changes.tools.store(true, Ordering::Release),
            Self::Http(conn) => conn.changes.tools.store(true, Ordering::Release),
            Self::Sse(conn) => conn.changes.tools.store(true, Ordering::Release),
        }
    }

    #[allow(dead_code)]
    fn capabilities(&self) -> Value {
        match self {
            Self::Stdio(conn) => conn
                .capabilities
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            Self::Http(conn) => conn
                .capabilities
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            Self::Sse(conn) => conn
                .capabilities
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    fn set_capabilities(&self, capabilities: Value) {
        let mut guard = match self {
            Self::Stdio(conn) => conn.capabilities.lock().unwrap_or_else(|e| e.into_inner()),
            Self::Http(conn) => conn.capabilities.lock().unwrap_or_else(|e| e.into_inner()),
            Self::Sse(conn) => conn.capabilities.lock().unwrap_or_else(|e| e.into_inner()),
        };
        *guard = capabilities;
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
    tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<HttpCommand>>>,
    next: AtomicU64,
    stopped: AtomicBool,
    errors: Arc<Mutex<String>>,
    #[allow(dead_code)]
    changes: ChangeFlags,
    capabilities: Mutex<Value>,
    oauth_enabled: bool,
}

impl std::fmt::Debug for HttpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl HttpConnection {
    fn connect(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth_config: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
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
        let oauth_config = oauth_config
            .filter(|_| {
                !headers
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("authorization"))
            })
            .cloned();
        let oauth_enabled = oauth_config.is_some();
        let server_name = server_name.to_owned();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<HttpCommand>();
        let url = url.to_owned();
        let headers = headers.to_vec();
        let errors = Arc::new(Mutex::new(String::new()));
        let worker_errors = errors.clone();
        let changes = ChangeFlags::default();
        let worker_changes = changes.clone();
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
                rt.block_on(async move {
                    let client = match reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .build()
                    {
                        Ok(client) => client,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!("http client: {err}")));
                            return;
                        }
                    };
                    let oauth = oauth_config
                        .as_ref()
                        .map(|config| OAuthSession::new(&server_name, &url, config));
                    let _ = ready_tx.send(Ok(()));
                    let endpoint = HttpEndpoint {
                        client: &client,
                        url: &url,
                        headers: &headers,
                        oauth,
                    };
                    let mut state = HttpState::default();
                    while let Some(command) = cmd_rx.recv().await {
                        match command {
                            HttpCommand::Stop => break,
                            HttpCommand::Request {
                                id,
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = http_rpc(
                                    &endpoint,
                                    &mut state,
                                    Some(id),
                                    &method,
                                    params,
                                    timeout,
                                    &worker_changes,
                                )
                                .await;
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
                                let result = http_rpc(
                                    &endpoint,
                                    &mut state,
                                    None,
                                    &method,
                                    params,
                                    timeout,
                                    &worker_changes,
                                )
                                .await
                                .map(|_| ());
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                        }
                    }
                });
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
            changes,
            capabilities: Mutex::new(Value::Null),
            oauth_enabled,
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
        let wait = HANDSHAKE_TIMEOUT
            + Duration::from_secs(2)
            + if self.oauth_enabled {
                OAUTH_WAIT_GRACE
            } else {
                Duration::ZERO
            };
        match rx.recv_timeout(wait) {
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
        let wait = timeout
            + Duration::from_secs(2)
            + if self.oauth_enabled {
                OAUTH_WAIT_GRACE
            } else {
                Duration::ZERO
            };
        match rx.recv_timeout(wait) {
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

enum SseCommand {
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

type SsePending = Arc<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Result<Value, String>>>>>;

/// A live legacy HTTP+SSE connection: a worker thread maintains the GET SSE stream and
/// POSTs JSON-RPC requests to the endpoint advertised by the first `endpoint` event.
pub struct SseConnection {
    tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<SseCommand>>>,
    next: AtomicU64,
    stopped: AtomicBool,
    errors: Arc<Mutex<String>>,
    changes: ChangeFlags,
    capabilities: Mutex<Value>,
    shutdown: tokio::sync::watch::Sender<bool>,
    oauth_enabled: bool,
}

impl std::fmt::Debug for SseConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SseConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl SseConnection {
    fn connect(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth_config: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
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
        let oauth_config = oauth_config
            .filter(|_| {
                !headers
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("authorization"))
            })
            .cloned();
        let oauth_enabled = oauth_config.is_some();
        let handshake_timeout = if oauth_enabled {
            HANDSHAKE_TIMEOUT + OAUTH_WAIT_GRACE
        } else {
            HANDSHAKE_TIMEOUT
        };
        let ready_timeout = handshake_timeout + Duration::from_secs(5);
        let server_name = server_name.to_owned();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<SseCommand>();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let url = url.to_owned();
        let headers = headers.to_vec();
        let errors = Arc::new(Mutex::new(String::new()));
        let worker_errors = errors.clone();
        let changes = ChangeFlags::default();
        let worker_changes = changes.clone();
        thread::Builder::new()
            .name("mcp-sse".to_owned())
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
                let runtime_handle = rt.handle().clone();
                rt.block_on(async move {
                    let mut shutdown_rx = shutdown_rx;
                    let client = match reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .build()
                    {
                        Ok(client) => client,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!("http client: {err}")));
                            return;
                        }
                    };
                    let base_url = match reqwest::Url::parse(&url) {
                        Ok(url) => url,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!("invalid MCP SSE URL: {err}")));
                            return;
                        }
                    };
                    let oauth = oauth_config
                        .as_ref()
                        .map(|config| OAuthSession::new(&server_name, &url, config));
                    let pending: SsePending = Arc::new(Mutex::new(HashMap::new()));
                    let (endpoint_tx, endpoint_rx) = tokio::sync::oneshot::channel();
                    let reader_pending = pending.clone();
                    let reader_changes = worker_changes.clone();
                    let reader_client = client.clone();
                    let reader_url = base_url.clone();
                    let reader_headers = headers.clone();
                    let reader_oauth = oauth.clone();
                    let reader_handle = runtime_handle.spawn(async move {
                        let result = run_sse_stream(
                            reader_client,
                            reader_url,
                            reader_headers,
                            reader_oauth,
                            reader_pending.clone(),
                            reader_changes,
                            endpoint_tx,
                        )
                        .await;
                        let reason = result
                            .err()
                            .unwrap_or_else(|| "MCP SSE stream closed".to_owned());
                        let mut guard =
                            reader_pending.lock().unwrap_or_else(|e| e.into_inner());
                        for (_, tx) in guard.drain() {
                            let _ = tx.send(Err(reason.clone()));
                        }
                    });
                    let endpoint = tokio::select! {
                        _ = shutdown_rx.changed() => Err("MCP server stopped".to_owned()),
                        res = tokio::time::timeout(handshake_timeout, endpoint_rx) => match res {
                            Ok(Ok(result)) => result,
                            Ok(Err(_)) => Err("MCP SSE stream closed before endpoint event".to_owned()),
                            Err(_) => Err(format!(
                                "MCP SSE handshake timed out after {}s",
                                handshake_timeout.as_secs()
                            )),
                        },
                    };
                    let endpoint = match endpoint {
                        Ok(endpoint) => endpoint,
                        Err(error) => {
                            reader_handle.abort();
                            let _ = ready_tx.send(Err(error));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    loop {
                        let command = tokio::select! {
                            _ = shutdown_rx.changed() => break,
                            command = cmd_rx.recv() => match command {
                                Some(command) => command,
                                None => break,
                            },
                        };
                        match command {
                            SseCommand::Stop => break,
                            SseCommand::Request {
                                id,
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = sse_request(
                                    &client,
                                    &endpoint,
                                    &headers,
                                    oauth.as_deref(),
                                    &pending,
                                    &mut shutdown_rx,
                                    id,
                                    &method,
                                    params,
                                    timeout,
                                )
                                .await;
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                            SseCommand::Notify {
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = sse_notify(
                                    &client,
                                    &endpoint,
                                    &headers,
                                    oauth.as_deref(),
                                    &mut shutdown_rx,
                                    &method,
                                    params,
                                    timeout,
                                )
                                .await;
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                        }
                    }
                    reader_handle.abort();
                    let mut guard = pending.lock().unwrap_or_else(|e| e.into_inner());
                    for (_, tx) in guard.drain() {
                        let _ = tx.send(Err("MCP server stopped".to_owned()));
                    }
                });
            })
            .map_err(|e| format!("spawn MCP SSE worker: {e}"))?;
        match ready_rx.recv_timeout(ready_timeout) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => {
                let _ = shutdown_tx.send(true);
                return Err("MCP SSE worker failed to start".to_owned());
            }
        }
        Ok(Arc::new(Self {
            tx: Mutex::new(Some(cmd_tx)),
            next: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            errors,
            changes,
            capabilities: Mutex::new(Value::Null),
            shutdown: shutdown_tx,
            oauth_enabled,
        }))
    }

    fn send_command(&self, command: SseCommand) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MCP server stopped".to_owned());
        }
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(command)
                .map_err(|_| "MCP SSE worker stopped".to_owned()),
            None => Err("MCP server stopped".to_owned()),
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.send_command(SseCommand::Notify {
            method: method.to_owned(),
            params,
            timeout: HANDSHAKE_TIMEOUT,
            reply,
        })?;
        let wait = HANDSHAKE_TIMEOUT
            + Duration::from_secs(2)
            + if self.oauth_enabled {
                OAUTH_WAIT_GRACE
            } else {
                Duration::ZERO
            };
        match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                HANDSHAKE_TIMEOUT.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP SSE worker stopped".to_owned()),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, rx) = mpsc::channel();
        self.send_command(SseCommand::Request {
            id,
            method: method.to_owned(),
            params,
            timeout,
            reply,
        })?;
        let wait = timeout
            + Duration::from_secs(2)
            + if self.oauth_enabled {
                OAUTH_WAIT_GRACE
            } else {
                Duration::ZERO
            };
        match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP SSE worker stopped".to_owned()),
        }
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        let _ = self.shutdown.send(true);
        if let Some(tx) = tx {
            let _ = tx.send(SseCommand::Stop);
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

#[allow(clippy::too_many_arguments)]
async fn sse_request(
    client: &reqwest::Client,
    endpoint: &reqwest::Url,
    headers: &[(String, String)],
    oauth: Option<&OAuthSession>,
    pending: &SsePending,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    id: u64,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);
    if let Err(error) = sse_post(
        client,
        endpoint,
        headers,
        oauth,
        body,
        method,
        timeout,
        shutdown_rx,
    )
    .await
    {
        pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        return Err(error);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let result = tokio::select! {
        _ = shutdown_rx.changed() => Err("MCP server stopped".to_owned()),
        res = tokio::time::timeout_at(deadline, rx) => match res {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("MCP SSE stream closed".to_owned()),
            Err(_) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                timeout.as_secs()
            )),
        },
    };
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    result
}

#[allow(clippy::too_many_arguments)]
async fn sse_notify(
    client: &reqwest::Client,
    endpoint: &reqwest::Url,
    headers: &[(String, String)],
    oauth: Option<&OAuthSession>,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<(), String> {
    let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    sse_post(
        client,
        endpoint,
        headers,
        oauth,
        body,
        method,
        timeout,
        shutdown_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn sse_post(
    client: &reqwest::Client,
    endpoint: &reqwest::Url,
    headers: &[(String, String)],
    oauth: Option<&OAuthSession>,
    body: String,
    method: &str,
    timeout: Duration,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let has_config_auth = headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
    let mut auth_header = oauth.and_then(|oauth| oauth.authorization_header());
    let mut attempts = 0;
    loop {
        let mut builder = client
            .post(endpoint.as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body.clone());
        for (key, value) in headers {
            if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept") {
                builder = builder.header(key, value);
            }
        }
        if let Some(auth) = auth_header.as_deref() {
            if !has_config_auth {
                builder = builder.header(reqwest::header::AUTHORIZATION, auth);
            }
        }
        let response = tokio::select! {
            _ = shutdown_rx.changed() => return Err("MCP server stopped".to_owned()),
            res = tokio::time::timeout(timeout, builder.send()) => match res {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    return Err(format!("MCP SSE request `{method}` failed: {error}"))
                }
                Err(_) => return Err(format!("MCP SSE request `{method}` timed out")),
            },
        };
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
            if let Some(oauth) = oauth {
                let www_authenticate = response
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                auth_header = Some(
                    oauth
                        .handle_unauthorized(
                            client,
                            www_authenticate.as_deref(),
                            auth_header.as_deref(),
                        )
                        .await
                        .map_err(|error| format!("MCP SSE `{method}` OAuth failed: {error}"))?,
                );
                attempts += 1;
                continue;
            }
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(format!("MCP SSE {status}: {}", clip_text(body.trim(), 500)));
        }
        return Ok(());
    }
}

#[derive(Default)]
struct SseEventState {
    event: String,
    data: Vec<String>,
}

impl SseEventState {
    fn push_line(&mut self, line: &str) -> Option<(String, String)> {
        if line.is_empty() {
            return self.flush();
        }
        if let Some(rest) = line.strip_prefix("event:") {
            self.event = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            self.data.push(rest.trim_start().to_owned());
        }
        None
    }

    fn flush(&mut self) -> Option<(String, String)> {
        if self.data.is_empty() && self.event.is_empty() {
            return None;
        }
        let event = std::mem::take(&mut self.event);
        let data = std::mem::take(&mut self.data).join("\n");
        Some((event, data))
    }
}

async fn run_sse_stream(
    client: reqwest::Client,
    base_url: reqwest::Url,
    headers: Vec<(String, String)>,
    oauth: Option<Arc<OAuthSession>>,
    pending: SsePending,
    changes: ChangeFlags,
    endpoint_tx: tokio::sync::oneshot::Sender<Result<reqwest::Url, String>>,
) -> Result<(), String> {
    let mut endpoint_tx = Some(endpoint_tx);
    let result = sse_stream_inner(
        &client,
        &base_url,
        &headers,
        oauth.as_deref(),
        &oauth,
        &pending,
        &changes,
        &mut endpoint_tx,
    )
    .await;
    if let Err(error) = &result {
        if let Some(tx) = endpoint_tx.take() {
            let _ = tx.send(Err(error.clone()));
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn sse_stream_inner(
    client: &reqwest::Client,
    base_url: &reqwest::Url,
    headers: &[(String, String)],
    oauth_session: Option<&OAuthSession>,
    oauth: &Option<Arc<OAuthSession>>,
    pending: &SsePending,
    changes: &ChangeFlags,
    endpoint_tx: &mut Option<tokio::sync::oneshot::Sender<Result<reqwest::Url, String>>>,
) -> Result<(), String> {
    let has_config_auth = headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
    let mut auth_header = oauth_session.and_then(|oauth| oauth.authorization_header());
    let mut attempts = 0;
    let response = loop {
        let mut builder = client
            .get(base_url.as_str())
            .header(reqwest::header::ACCEPT, "text/event-stream");
        for (key, value) in headers {
            if !key.eq_ignore_ascii_case("accept") {
                builder = builder.header(key, value);
            }
        }
        if let Some(auth) = auth_header.as_deref() {
            if !has_config_auth {
                builder = builder.header(reqwest::header::AUTHORIZATION, auth);
            }
        }
        let response = builder
            .send()
            .await
            .map_err(|error| format!("MCP SSE connect failed: {error}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
            if let Some(session) = oauth_session {
                let www_authenticate = response
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                auth_header = Some(
                    session
                        .handle_unauthorized(
                            client,
                            www_authenticate.as_deref(),
                            auth_header.as_deref(),
                        )
                        .await
                        .map_err(|error| format!("MCP SSE OAuth failed: {error}"))?,
                );
                attempts += 1;
                continue;
            }
        }
        break response;
    };
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "MCP SSE GET {status}: {}",
            clip_text(body.trim(), 500)
        ));
    }
    let mut stream = response.bytes_stream();
    let mut line_buf: Vec<u8> = Vec::new();
    let mut event_state = SseEventState::default();
    let mut endpoint: Option<reqwest::Url> = None;
    let mut reply_target: Option<ReplyTarget> = None;
    loop {
        let chunk = match stream.next().await {
            Some(Ok(chunk)) => chunk,
            Some(Err(error)) => return Err(format!("MCP SSE stream failed: {error}")),
            None => {
                if !line_buf.is_empty() {
                    let line = String::from_utf8_lossy(&line_buf);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if let Some((event, data)) = event_state.push_line(line) {
                        handle_sse_event(
                            &event,
                            &data,
                            base_url,
                            &mut endpoint,
                            endpoint_tx,
                            &mut reply_target,
                            client,
                            headers,
                            oauth,
                            pending,
                            changes,
                        )?;
                    }
                    line_buf.clear();
                }
                if let Some((event, data)) = event_state.flush() {
                    handle_sse_event(
                        &event,
                        &data,
                        base_url,
                        &mut endpoint,
                        endpoint_tx,
                        &mut reply_target,
                        client,
                        headers,
                        oauth,
                        pending,
                        changes,
                    )?;
                }
                return Err("MCP SSE stream ended".to_owned());
            }
        };
        line_buf.extend_from_slice(&chunk);
        if line_buf.len() > MAX_LINE_BYTES {
            line_buf.clear();
        }
        while let Some(pos) = line_buf.iter().position(|&byte| byte == b'\n') {
            let line_bytes: Vec<u8> = line_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some((event, data)) = event_state.push_line(line) {
                handle_sse_event(
                    &event,
                    &data,
                    base_url,
                    &mut endpoint,
                    endpoint_tx,
                    &mut reply_target,
                    client,
                    headers,
                    oauth,
                    pending,
                    changes,
                )?;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_sse_event(
    event: &str,
    data: &str,
    base_url: &reqwest::Url,
    endpoint: &mut Option<reqwest::Url>,
    endpoint_tx: &mut Option<tokio::sync::oneshot::Sender<Result<reqwest::Url, String>>>,
    reply_target: &mut Option<ReplyTarget>,
    client: &reqwest::Client,
    headers: &[(String, String)],
    oauth: &Option<Arc<OAuthSession>>,
    pending: &SsePending,
    changes: &ChangeFlags,
) -> Result<(), String> {
    let trimmed = data.trim();
    let is_endpoint = event.eq_ignore_ascii_case("endpoint")
        || (event.is_empty() && endpoint.is_none() && looks_like_endpoint_payload(trimmed));
    if is_endpoint {
        let url = resolve_sse_endpoint(base_url, trimmed)?;
        if let Some(tx) = endpoint_tx.take() {
            let _ = tx.send(Ok(url.clone()));
        }
        *reply_target = Some(ReplyTarget {
            client: client.clone(),
            url: url.as_str().to_owned(),
            headers: headers.to_vec(),
            session_id: None,
            protocol_version: None,
            oauth: oauth.clone(),
        });
        *endpoint = Some(url);
        return Ok(());
    }
    if endpoint.is_none() || trimmed.is_empty() {
        return Ok(());
    }
    let Some(target) = reply_target.as_ref() else {
        return Ok(());
    };
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(());
    };
    route_sse_message(&value, pending, target, changes);
    Ok(())
}

fn looks_like_endpoint_payload(data: &str) -> bool {
    if data.is_empty() || serde_json::from_str::<Value>(data).is_ok() {
        return false;
    }
    data.starts_with('/')
        || data.starts_with("http://")
        || data.starts_with("https://")
        || !data.chars().any(char::is_whitespace)
}

fn resolve_sse_endpoint(base: &reqwest::Url, endpoint: &str) -> Result<reqwest::Url, String> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return Err("MCP SSE endpoint event was empty".to_owned());
    }
    let url = base
        .join(endpoint)
        .map_err(|error| format!("invalid MCP SSE endpoint: {error}"))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(format!(
            "unsupported MCP SSE endpoint scheme `{other}` (expected http or https)"
        )),
    }
}

fn route_sse_message(
    value: &Value,
    pending: &SsePending,
    target: &ReplyTarget,
    changes: &ChangeFlags,
) {
    if let Some(items) = value.as_array() {
        for item in items {
            route_sse_message(item, pending, target, changes);
        }
        return;
    }
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        if let Some(id) = value.get("id").filter(|id| !id.is_null()) {
            target.spawn_reply(server_request_reply(method, id));
        } else {
            changes.note(method);
        }
        return;
    }
    let Some(id) = value.get("id").and_then(Value::as_u64) else {
        return;
    };
    let Some(tx) = pending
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
    oauth: Option<Arc<OAuthSession>>,
}

/// Destination for JSON-RPC responses to server-initiated requests.
#[derive(Clone)]
struct ReplyTarget {
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    session_id: Option<String>,
    protocol_version: Option<String>,
    oauth: Option<Arc<OAuthSession>>,
}

impl ReplyTarget {
    fn spawn_reply(&self, message: Value) {
        let target = self.clone();
        tokio::spawn(async move {
            let _ = target.post(message).await;
        });
    }

    async fn post(&self, message: Value) -> Result<(), String> {
        let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
        let has_config_auth = self
            .headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
        let mut auth_header = self
            .oauth
            .as_ref()
            .and_then(|oauth| oauth.authorization_header());
        let mut attempts = 0;
        loop {
            let mut builder = self
                .client
                .post(&self.url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(10))
                .body(body.clone());
            if let Some(session) = &self.session_id {
                builder = builder.header("Mcp-Session-Id", session);
            }
            if let Some(version) = &self.protocol_version {
                builder = builder.header("MCP-Protocol-Version", version);
            }
            for (key, value) in &self.headers {
                if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept")
                {
                    builder = builder.header(key, value);
                }
            }
            if let Some(auth) = auth_header.as_deref() {
                if !has_config_auth {
                    builder = builder.header(reqwest::header::AUTHORIZATION, auth);
                }
            }
            let response = builder.send().await.map_err(|e| e.to_string())?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
                if let Some(oauth) = self.oauth.as_deref() {
                    let www_authenticate = response
                        .headers()
                        .get(reqwest::header::WWW_AUTHENTICATE)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    auth_header = Some(
                        oauth
                            .handle_unauthorized(
                                &self.client,
                                www_authenticate.as_deref(),
                                auth_header.as_deref(),
                            )
                            .await?,
                    );
                    attempts += 1;
                    continue;
                }
            }
            return Ok(());
        }
    }
}

fn handle_incoming_message(
    value: &Value,
    target_id: Option<u64>,
    reply_target: &ReplyTarget,
    changes: &ChangeFlags,
) -> Option<Result<Value, String>> {
    if let Some(items) = value.as_array() {
        let mut found = None;
        for item in items {
            if let Some(result) = handle_incoming_message(item, target_id, reply_target, changes) {
                found = Some(result);
            }
        }
        return found;
    }
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        if let Some(id) = value.get("id").filter(|id| !id.is_null()) {
            reply_target.spawn_reply(server_request_reply(method, id));
        } else {
            changes.note(method);
        }
        return None;
    }
    target_id.and_then(|id| find_response(value, id))
}

async fn http_rpc(
    endpoint: &HttpEndpoint<'_>,
    state: &mut HttpState,
    id: Option<u64>,
    method: &str,
    params: Value,
    timeout: Duration,
    changes: &ChangeFlags,
) -> Result<Value, String> {
    let mut message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    if let Some(id) = id {
        message["id"] = json!(id);
    }
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    let session_id = state.session_id.clone();
    let protocol_version = state.protocol_version.clone();
    let has_config_auth = endpoint
        .headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
    let mut auth_header = endpoint
        .oauth
        .as_ref()
        .and_then(|oauth| oauth.authorization_header());
    let mut attempts = 0;
    let response = loop {
        let mut builder = endpoint
            .client
            .post(endpoint.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .timeout(timeout)
            .body(body.clone());
        if let Some(session) = &session_id {
            builder = builder.header("Mcp-Session-Id", session);
        }
        if let Some(version) = &protocol_version {
            builder = builder.header("MCP-Protocol-Version", version);
        }
        for (key, value) in endpoint.headers {
            if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept") {
                builder = builder.header(key, value);
            }
        }
        if let Some(auth) = auth_header.as_deref() {
            if !has_config_auth {
                builder = builder.header(reqwest::header::AUTHORIZATION, auth);
            }
        }
        let response = builder
            .send()
            .await
            .map_err(|e| format!("MCP HTTP request `{method}` failed: {e}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
            if let Some(oauth) = endpoint.oauth.as_deref() {
                let www_authenticate = response
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                auth_header = Some(
                    oauth
                        .handle_unauthorized(
                            endpoint.client,
                            www_authenticate.as_deref(),
                            auth_header.as_deref(),
                        )
                        .await
                        .map_err(|error| format!("MCP HTTP `{method}` OAuth failed: {error}"))?,
                );
                attempts += 1;
                continue;
            }
        }
        break response;
    };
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
        let reply_target = ReplyTarget {
            client: endpoint.client.clone(),
            url: endpoint.url.to_owned(),
            headers: endpoint.headers.to_vec(),
            session_id: state.session_id.clone(),
            protocol_version: state.protocol_version.clone(),
            oauth: endpoint.oauth.clone(),
        };
        read_sse_response(response, id, method, timeout, &reply_target, changes).await?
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
    reply_target: &ReplyTarget,
    changes: &ChangeFlags,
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
                    if let Some(result) =
                        take_sse_event(&mut data_lines, target_id, reply_target, changes)
                    {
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
        if let Some(result) = take_sse_event(&mut data_lines, target_id, reply_target, changes) {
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

fn take_sse_event(
    data_lines: &mut Vec<String>,
    target_id: u64,
    reply_target: &ReplyTarget,
    changes: &ChangeFlags,
) -> Option<Result<Value, String>> {
    if data_lines.is_empty() {
        return None;
    }
    let data = data_lines.join("\n");
    data_lines.clear();
    let Ok(value) = serde_json::from_str::<Value>(&data) else {
        return None;
    };
    handle_incoming_message(&value, Some(target_id), reply_target, changes)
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
            .and_then(Value::as_str)
            .or_else(|| obj.get("transport").and_then(Value::as_str))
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
        let oauth = oauth_config_from_entry(obj);
        let is_sse_kind = kind.contains("sse");
        let explicit_http = kind.contains("http") || is_sse_kind;
        if let Some(url) = url.filter(|_| command.is_none() || explicit_http) {
            if url.starts_with("http://") || url.starts_with("https://") {
                let transport = if is_sse_kind {
                    McpTransport::Sse
                } else {
                    McpTransport::Http
                };
                out.push(McpServerConfig {
                    name: name.clone(),
                    command: String::new(),
                    args: Vec::new(),
                    env: Vec::new(),
                    url: Some(url),
                    headers,
                    transport,
                    oauth,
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
            transport: McpTransport::Stdio,
            oauth: None,
        });
    }
    Ok(out)
}

/// Converts the workspace MCP config (`.winc-complete/mcp.json`, falling back to `.mcp.json`)
/// into ACP `mcpServers` entries for `session/new`, `session/load` and `session/resume`.
/// Missing or malformed config files yield an empty list.
pub fn workspace_mcp_servers(workspace_root: &Path) -> Vec<Value> {
    let Ok(configs) = load_configs(workspace_root) else {
        return Vec::new();
    };
    configs
        .into_iter()
        .map(|config| {
            if let Some(url) = config.url {
                let transport = if config.transport == McpTransport::Sse {
                    "sse"
                } else {
                    "http"
                };
                let mut entry = json!({
                    "name": config.name,
                    "type": transport,
                    "url": url,
                });
                if !config.headers.is_empty() {
                    entry["headers"] = json!(string_map(&config.headers));
                }
                entry
            } else {
                let mut entry = json!({
                    "name": config.name,
                    "command": config.command,
                    "args": config.args,
                });
                if !config.env.is_empty() {
                    entry["env"] = json!(string_map(&config.env));
                }
                entry
            }
        })
        .collect()
}

/// Keeps only the workspace MCP servers whose transport the ACP agent advertises support for.
/// Stdio servers are always kept; HTTP/SSE entries require the corresponding capability.
pub fn workspace_mcp_servers_for_capabilities(
    workspace_root: &Path,
    allow_http: bool,
    allow_sse: bool,
) -> Vec<Value> {
    workspace_mcp_servers(workspace_root)
        .into_iter()
        .filter(|server| match server.get("type").and_then(Value::as_str) {
            Some("http") => allow_http,
            Some("sse") => allow_sse,
            _ => true,
        })
        .collect()
}

/// Builds the stdio config for the plugin's built-in read-only workspace MCP server.
pub fn builtin_winc_server_config(
    workspace_root: &Path,
    extra_dirs: &[PathBuf],
) -> Option<McpServerConfig> {
    let exe = std::env::current_exe().ok()?;
    let mut args = vec![
        "--mcp-workspace".to_owned(),
        workspace_root.to_string_lossy().into_owned(),
    ];
    for dir in extra_dirs {
        if dir.is_dir() {
            args.push("--allow-dir".to_owned());
            args.push(dir.to_string_lossy().into_owned());
        }
    }
    Some(McpServerConfig {
        name: crate::workspace_mcp::SERVER_NAME.to_owned(),
        command: exe.to_string_lossy().into_owned(),
        args,
        env: Vec::new(),
        url: None,
        headers: Vec::new(),
        transport: McpTransport::Stdio,
        oauth: None,
    })
}

/// ACP `mcpServers` entry for the built-in read-only workspace server.
pub fn builtin_winc_server_entry(workspace_root: &Path, extra_dirs: &[PathBuf]) -> Option<Value> {
    let config = builtin_winc_server_config(workspace_root, extra_dirs)?;
    Some(json!({
        "name": config.name,
        "command": config.command,
        "args": config.args,
    }))
}

/// Connects configured servers, skipping disabled ones and collecting per-server errors.
pub fn connect_servers_report(
    configs: &[McpServerConfig],
    cwd: &Path,
    disabled: &[String],
) -> (McpConnections, Vec<McpTool>, Vec<(String, String)>) {
    let cwd = cwd.to_string_lossy().to_string();
    let mut connections = Vec::new();
    let mut tools = Vec::new();
    let mut failures = Vec::new();
    for config in configs {
        if disabled.iter().any(|name| name == &config.name) {
            continue;
        }
        match connect_one(config, &cwd) {
            Ok((connection, server_tools)) => {
                for raw in server_tools {
                    tools.push(build_mcp_tool(&config.name, raw));
                }
                connections.push((config.name.clone(), connection));
            }
            Err(error) => {
                crate::log_warn!(
                    "mcp server `{}` failed: {} ({})",
                    config.name,
                    error,
                    config.endpoint_label()
                );
                failures.push((config.name.clone(), error));
            }
        }
    }
    (connections, tools, failures)
}

/// Connects one server fresh to check whether it works and return its tool names.
pub fn check_server(config: &McpServerConfig, cwd: &Path) -> Result<Vec<String>, String> {
    let (connection, tools) = reconnect(config, cwd)?;
    let names: Vec<String> = tools.into_iter().map(|tool| tool.original_name).collect();
    connection.stop();
    Ok(names)
}

fn string_map(pairs: &[(String, String)]) -> serde_json::Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| (key.clone(), Value::String(value.clone())))
        .collect()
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

fn pretty_json(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

fn text_tool_result(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn cursor_params(arguments: &Value) -> Value {
    match arguments
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cursor| !cursor.is_empty())
    {
        Some(cursor) => json!({ "cursor": cursor }),
        None => json!({}),
    }
}

fn format_resource_read(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(contents) = result.get("contents").and_then(Value::as_array) {
        for item in contents {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            } else if let Some(blob) = item.get("blob").and_then(Value::as_str) {
                let mime = item
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream");
                parts.push(format!("[blob {mime}, {} bytes]", blob.len()));
            } else {
                parts.push(pretty_json(item));
            }
        }
    }
    if parts.is_empty() {
        pretty_json(result)
    } else {
        parts.join("\n")
    }
}

fn content_text(content: &serde_json::Map<String, Value>) -> Option<String> {
    if content
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "text")
    {
        content
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else {
        None
    }
}

fn format_prompt_result(result: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(messages) = result.get("messages").and_then(Value::as_array) {
        for message in messages {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let text = match message.get("content") {
                Some(Value::String(text)) => text.clone(),
                Some(Value::Object(object)) => content_text(object).unwrap_or_default(),
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|item| item.as_object().and_then(content_text))
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if text.trim().is_empty() {
                parts.push(format!("{role}: {}", pretty_json(message)));
            } else {
                parts.push(format!("{role}: {text}"));
            }
        }
    }
    if parts.is_empty() {
        pretty_json(result)
    } else {
        parts.join("\n")
    }
}

fn format_prompt_output(result: &Value) -> String {
    let text = format_prompt_result(result);
    let has_messages = result
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| !messages.is_empty());
    let description = result
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty());
    match (description, has_messages) {
        (Some(description), true) => format!("{description}\n{text}"),
        _ => text,
    }
}

/// Formats a `tools/call` result (or a raw resource/prompt result) into plain text.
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
    if parts.is_empty() {
        if value.get("contents").is_some() {
            parts.push(format_resource_read(value));
        } else if value.get("messages").is_some() {
            parts.push(format_prompt_result(value));
        } else if value.get("resources").is_some() || value.get("prompts").is_some() {
            parts.push(pretty_json(value));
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
#[cfg(test)]
pub fn connect_servers(configs: &[McpServerConfig], cwd: &Path) -> (McpConnections, Vec<McpTool>) {
    let (connections, tools, _) = connect_servers_report(configs, cwd, &[]);
    (connections, tools)
}

/// Opens a fresh connection to `config` (initialize, notifications/initialized, tools/list
/// and synthetic resource/prompt tools when advertised) and returns the connection plus its
/// exposed [`McpTool`] list. Callers should stop any previous connection for the same server.
pub fn reconnect(
    config: &McpServerConfig,
    cwd: &Path,
) -> Result<(Arc<McpConnection>, Vec<McpTool>), String> {
    let cwd = cwd.to_string_lossy();
    let (connection, raw) = connect_inner(config, &cwd)?;
    let tools = raw
        .into_iter()
        .map(|raw| build_mcp_tool(&config.name, raw))
        .collect();
    Ok((connection, tools))
}

/// Re-queries `tools/list` on an existing connection and rebuilds the exposed [`McpTool`]
/// list, including synthetic resource/prompt tools when the server advertised them. The
/// pending `tools/list_changed` flag is consumed on success; poll
/// [`McpConnection::take_tools_changed`] and call this to hot-refresh tools.
#[allow(dead_code)]
pub fn refresh_server_tools(
    config: &McpServerConfig,
    connection: &McpConnection,
) -> Result<Vec<McpTool>, String> {
    let pending = connection.take_tools_changed();
    let mut raw = match fetch_server_tools(connection, HANDSHAKE_TIMEOUT) {
        Ok(raw) => raw,
        Err(error) => {
            if pending {
                connection.mark_tools_changed();
            }
            return Err(error);
        }
    };
    raw.extend(synthetic_tools(&connection.capabilities()));
    Ok(raw
        .into_iter()
        .map(|raw| build_mcp_tool(&config.name, raw))
        .collect())
}

fn connect_one(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Vec<RawTool>), String> {
    let (connection, tools) = reconnect(config, Path::new(cwd))?;
    let raw = tools
        .into_iter()
        .map(|tool| (tool.original_name, tool.description, tool.schema))
        .collect();
    Ok((connection, raw))
}

fn connect_inner(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Vec<RawTool>), String> {
    let connection = if let Some(url) = &config.url {
        if config.transport == McpTransport::Sse {
            McpConnection::connect_sse(url, &config.headers, &config.name, config.oauth.as_ref())?
        } else {
            McpConnection::connect_http(url, &config.headers, &config.name, config.oauth.as_ref())?
        }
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
        if config.is_sse() {
            "sse"
        } else if config.is_http() {
            "http"
        } else {
            "stdio"
        },
        init.get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("?")
    );
    if let Err(error) = connection.notify("notifications/initialized", json!({})) {
        connection.stop();
        return Err(error);
    }
    let capabilities = init.get("capabilities").cloned().unwrap_or(Value::Null);
    connection.set_capabilities(capabilities.clone());
    let mut tools = match fetch_server_tools(&connection, HANDSHAKE_TIMEOUT) {
        Ok(tools) => tools,
        Err(error) => {
            connection.stop();
            return Err(error);
        }
    };
    tools.extend(synthetic_tools(&capabilities));
    Ok((connection, tools))
}

fn fetch_server_tools(
    connection: &McpConnection,
    timeout: Duration,
) -> Result<Vec<RawTool>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({ "cursor": cursor }))
            .unwrap_or_else(|| json!({}));
        let result = connection.request("tools/list", params, timeout)?;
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
    Ok(tools)
}

fn capability_present(capabilities: &Value, key: &str) -> bool {
    match capabilities.get(key) {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(_) => true,
    }
}

fn synthetic_tools(capabilities: &Value) -> Vec<RawTool> {
    let mut tools = Vec::new();
    if capability_present(capabilities, "resources") {
        tools.push((
            "@list_resources".to_owned(),
            "List resources available on this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "cursor": { "type": "string", "description": "Opaque pagination cursor from a previous call." }
                }
            }),
        ));
        tools.push((
            "@read_resource".to_owned(),
            "Read a resource by URI from this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "uri": { "type": "string", "description": "Resource URI to read." }
                },
                "required": ["uri"]
            }),
        ));
    }
    if capability_present(capabilities, "prompts") {
        tools.push((
            "@list_prompts".to_owned(),
            "List prompt templates available on this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "cursor": { "type": "string", "description": "Opaque pagination cursor from a previous call." }
                }
            }),
        ));
        tools.push((
            "@get_prompt".to_owned(),
            "Render a prompt template from this MCP server.".to_owned(),
            json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Prompt name." },
                    "arguments": {
                        "type": "object",
                        "description": "Optional prompt arguments.",
                        "additionalProperties": { "type": "string" }
                    }
                },
                "required": ["name"]
            }),
        ));
    }
    tools
}

fn build_mcp_tool(server: &str, (name, description, schema): RawTool) -> McpTool {
    let exposed_suffix = name.strip_prefix('@').unwrap_or(&name);
    McpTool {
        exposed_name: exposed_tool_name(server, exposed_suffix),
        server: server.to_owned(),
        original_name: name,
        description,
        schema,
    }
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
                    "capabilities": { "tools": {}, "prompts": {} },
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
            "prompts/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "prompts": [
                        {
                            "name": "greet",
                            "description": "Greeting prompt",
                            "arguments": [
                                {
                                    "name": "who",
                                    "description": "Who to greet",
                                    "required": true
                                }
                            ]
                        }
                    ]
                }
            }),
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                if name != "greet" {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": format!("unknown prompt: {name}") }
                    })
                } else {
                    let who = params
                        .pointer("/arguments/who")
                        .and_then(Value::as_str)
                        .filter(|who| !who.is_empty())
                        .unwrap_or("world");
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "description": "Greeting prompt",
                            "messages": [{
                                "role": "user",
                                "content": {
                                    "type": "text",
                                    "text": format!("Hello, {who}!")
                                }
                            }]
                        }
                    })
                }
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

    #[test]
    fn builds_acp_mcp_servers_from_workspace_config() {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_mcp_acp_export_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(
            root.join(".winc-complete/mcp.json"),
            r#"{
              "mcpServers": {
                "local": { "command": "node", "args": ["server.js"], "env": { "TOKEN": "abc" } },
                "plain": { "command": "npx" },
                "http": { "type": "http", "url": "https://example.com/mcp", "headers": { "X-Key": "k" } },
                "sse": { "type": "sse", "url": "https://example.com/sse" }
              }
            }"#,
        )
        .unwrap();
        let servers = workspace_mcp_servers(&root);
        assert_eq!(servers.len(), 4);
        let by_name = |name: &str| servers.iter().find(|item| item["name"] == name).unwrap();
        let local = by_name("local");
        assert_eq!(local["command"], "node");
        assert_eq!(local["args"], json!(["server.js"]));
        assert_eq!(local["env"], json!({ "TOKEN": "abc" }));
        assert!(local.get("type").is_none());
        let plain = by_name("plain");
        assert_eq!(plain["args"], json!([]));
        assert!(plain.get("env").is_none());
        let http = by_name("http");
        assert_eq!(http["type"], "http");
        assert_eq!(http["url"], "https://example.com/mcp");
        assert_eq!(http["headers"], json!({ "X-Key": "k" }));
        let sse = by_name("sse");
        assert_eq!(sse["type"], "sse");
        assert_eq!(sse["url"], "https://example.com/sse");
        assert!(sse.get("headers").is_none());

        let stdio_only = workspace_mcp_servers_for_capabilities(&root, false, false);
        assert_eq!(stdio_only.len(), 2);
        assert!(stdio_only.iter().all(|item| item.get("type").is_none()));
        let http_only = workspace_mcp_servers_for_capabilities(&root, true, false);
        assert_eq!(http_only.len(), 3);
        assert!(http_only.iter().all(|item| item["type"] != "sse"));
        assert_eq!(
            workspace_mcp_servers_for_capabilities(&root, false, true).len(),
            3
        );

        fs::remove_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(
            root.join(".mcp.json"),
            r#"{ "mcpServers": { "fallback": { "command": "echo" } } }"#,
        )
        .unwrap();
        assert_eq!(workspace_mcp_servers(&root).len(), 1);
        assert_eq!(workspace_mcp_servers(&root)[0]["name"], "fallback");

        fs::write(root.join(".mcp.json"), "{ not json").unwrap();
        assert!(workspace_mcp_servers(&root).is_empty());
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
            transport: McpTransport::Http,
            oauth: None,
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

    fn form_params(body: &str) -> HashMap<String, String> {
        body.split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                (
                    crate::mcp_oauth::percent_decode(key),
                    crate::mcp_oauth::percent_decode(value),
                )
            })
            .collect()
    }

    #[test]
    fn parses_oauth_server_config_variants() {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_mcp_oauth_cfg_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("mcp.json");
        fs::write(
            &path,
            r#"{
              "mcpServers": {
                "auth-string": { "url": "https://example.com/mcp", "auth": "oauth" },
                "oauth-bool": { "url": "https://example.com/mcp", "oauth": true },
                "oauth-object": {
                  "type": "sse",
                  "url": "https://example.com/sse",
                  "oauth": {
                    "clientId": "cid",
                    "clientSecret": "sec",
                    "authorizationUrl": "https://auth.example/authorize",
                    "tokenUrl": "https://auth.example/token",
                    "registrationUrl": "https://auth.example/register",
                    "scopes": "read write",
                    "redirectPort": 43123
                  }
                },
                "oauth-scopes-array": { "url": "https://example.com/mcp", "oauth": { "scopes": ["a", "b"] } },
                "plain": { "url": "https://example.com/mcp" },
                "local": { "command": "node", "oauth": true }
              }
            }"#,
        )
        .unwrap();
        let configs = parse_config_file(&path).unwrap();
        let by_name = |name: &str| configs.iter().find(|config| config.name == name).unwrap();
        assert_eq!(
            by_name("auth-string").oauth,
            Some(McpOAuthConfig::default())
        );
        assert_eq!(by_name("oauth-bool").oauth, Some(McpOAuthConfig::default()));
        let object = by_name("oauth-object");
        assert_eq!(object.transport, McpTransport::Sse);
        let oauth = object.oauth.as_ref().unwrap();
        assert_eq!(oauth.client_id.as_deref(), Some("cid"));
        assert_eq!(oauth.client_secret.as_deref(), Some("sec"));
        assert_eq!(
            oauth.authorization_url.as_deref(),
            Some("https://auth.example/authorize")
        );
        assert_eq!(
            oauth.token_url.as_deref(),
            Some("https://auth.example/token")
        );
        assert_eq!(
            oauth.registration_url.as_deref(),
            Some("https://auth.example/register")
        );
        assert_eq!(oauth.scopes, vec!["read".to_owned(), "write".to_owned()]);
        assert_eq!(oauth.redirect_port, Some(43123));
        assert_eq!(
            by_name("oauth-scopes-array").oauth.as_ref().unwrap().scopes,
            vec!["a".to_owned(), "b".to_owned()]
        );
        assert_eq!(by_name("plain").oauth, None);
        assert_eq!(by_name("local").oauth, None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_sse_config_and_transport_types() {
        let root =
            std::env::temp_dir().join(format!("winc_complete_mcp_sse_cfg_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("mcp.json");
        fs::write(
            &path,
            r#"{
              "mcpServers": {
                "legacy": { "type": "sse", "url": "https://example.com/sse", "headers": { "X-Api-Key": "k" } },
                "legacy2": { "transport": "sse", "serverUrl": "http://localhost:7000/sse" },
                "stream": { "url": "http://localhost:7000/mcp" },
                "stream2": { "type": "http", "url": "http://localhost:7000/mcp" },
                "local": { "command": "node", "args": ["server.js"] }
              }
            }"#,
        )
        .unwrap();
        let configs = parse_config_file(&path).unwrap();
        let by_name = |name: &str| configs.iter().find(|config| config.name == name).unwrap();
        assert_eq!(by_name("legacy").transport, McpTransport::Sse);
        assert!(by_name("legacy").is_sse());
        assert!(by_name("legacy").is_http());
        assert_eq!(
            by_name("legacy").headers,
            vec![("X-Api-Key".to_owned(), "k".to_owned())]
        );
        assert_eq!(by_name("legacy2").transport, McpTransport::Sse);
        assert_eq!(by_name("stream").transport, McpTransport::Http);
        assert!(!by_name("stream").is_sse());
        assert_eq!(by_name("stream2").transport, McpTransport::Http);
        assert_eq!(by_name("local").transport, McpTransport::Stdio);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn server_request_reply_handles_ping_roots_and_unknown() {
        assert_eq!(server_request_reply("ping", &json!(7))["result"], json!({}));
        assert_eq!(
            server_request_reply("roots/list", &json!(8))["result"]["roots"],
            json!([])
        );
        let unknown = server_request_reply("sampling/createMessage", &json!("a"));
        assert_eq!(unknown["error"]["code"], -32601);
        assert_eq!(unknown["id"], "a");
    }

    async fn write_sse_socket(
        socket: &tokio::sync::Mutex<Option<tokio::net::TcpStream>>,
        payload: &str,
    ) -> bool {
        use tokio::io::AsyncWriteExt;
        let mut guard = socket.lock().await;
        let Some(stream) = guard.as_mut() else {
            return false;
        };
        if stream.write_all(payload.as_bytes()).await.is_err() {
            return false;
        }
        stream.flush().await.is_ok()
    }

    fn sse_message_events(messages: &[Value]) -> String {
        let mut out = String::new();
        for message in messages {
            out.push_str("event: message\ndata: ");
            out.push_str(&message.to_string());
            out.push_str("\n\n");
        }
        out
    }

    #[tokio::test]
    async fn legacy_sse_handshake_tools_resources_prompts_and_server_requests() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sse_socket: Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
            Arc::new(tokio::sync::Mutex::new(None));
        let seen_get = Arc::new(Mutex::new(String::new()));
        let seen_posts = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
        let tools_list_calls = Arc::new(Mutex::new(0usize));
        let server = tokio::spawn({
            let sse_socket = sse_socket.clone();
            let seen_get = seen_get.clone();
            let seen_posts = seen_posts.clone();
            let replies = replies.clone();
            let tools_list_calls = tools_list_calls.clone();
            async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let sse_socket = sse_socket.clone();
                    let seen_get = seen_get.clone();
                    let seen_posts = seen_posts.clone();
                    let replies = replies.clone();
                    let tools_list_calls = tools_list_calls.clone();
                    tokio::spawn(async move {
                        let Some((headers, body)) = read_http_request(&mut socket).await else {
                            return;
                        };
                        let request_line = headers.lines().next().unwrap_or("").to_owned();
                        if request_line.starts_with("GET ") {
                            *seen_get.lock().unwrap() = headers;
                            let mut guard = sse_socket.lock().await;
                            let response = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\nevent: endpoint\ndata: /messages?sessionId=abc\n\n";
                            if socket.write_all(response.as_bytes()).await.is_ok() {
                                let _ = socket.flush().await;
                                *guard = Some(socket);
                            }
                            return;
                        }
                        let Ok(message) = serde_json::from_str::<Value>(&body) else {
                            return;
                        };
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        let _ = socket.shutdown().await;
                        let path = request_line
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("")
                            .to_owned();
                        seen_posts
                            .lock()
                            .unwrap()
                            .push((path, headers, message.clone()));
                        if message.get("method").is_none() {
                            replies.lock().unwrap().push(message);
                            return;
                        }
                        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
                            return;
                        };
                        let result = match method {
                            "initialize" => json!({
                                "protocolVersion": "2024-11-05",
                                "capabilities": {
                                    "tools": {},
                                    "resources": { "subscribe": true, "listChanged": true },
                                    "prompts": {}
                                },
                                "serverInfo": { "name": "sse-mock", "version": "1.0.0" }
                            }),
                            "tools/list" => json!({
                                "tools": [{
                                    "name": "echo",
                                    "description": "Echo supplied text.",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "text": { "type": "string" } }
                                    }
                                }]
                            }),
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
                                json!({ "content": [{ "type": "text", "text": text }] })
                            }
                            "resources/list" => json!({
                                "resources": [{
                                    "uri": "file:///tmp/a.txt",
                                    "name": "a",
                                    "mimeType": "text/plain"
                                }]
                            }),
                            "resources/read" => json!({
                                "contents": [{
                                    "uri": "file:///tmp/a.txt",
                                    "mimeType": "text/plain",
                                    "text": "file contents"
                                }]
                            }),
                            "prompts/list" => json!({
                                "prompts": [{ "name": "greet", "description": "Greeting prompt" }]
                            }),
                            "prompts/get" => json!({
                                "description": "Greeting prompt",
                                "messages": [{
                                    "role": "user",
                                    "content": {
                                        "type": "text",
                                        "text": format!(
                                            "hello {}",
                                            message
                                                .pointer("/params/arguments/name")
                                                .and_then(Value::as_str)
                                                .unwrap_or("world")
                                        )
                                    }
                                }]
                            }),
                            _ => {
                                let payload = sse_message_events(&[json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32601, "message": format!("unknown: {method}") }
                                })]);
                                write_sse_socket(&sse_socket, &payload).await;
                                return;
                            }
                        };
                        let target = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                        let first_list = if method == "tools/list" {
                            let mut count = tools_list_calls.lock().unwrap();
                            *count += 1;
                            *count == 1
                        } else {
                            false
                        };
                        let mut messages = Vec::new();
                        if first_list {
                            messages.push(
                                json!({"jsonrpc":"2.0","id":101,"method":"ping","params":{}}),
                            );
                            messages.push(
                                json!({"jsonrpc":"2.0","id":102,"method":"roots/list","params":{}}),
                            );
                            messages.push(json!({"jsonrpc":"2.0","id":103,"method":"custom/unknown","params":{}}));
                            messages.push(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}));
                            messages.push(json!({"jsonrpc":"2.0","method":"notifications/resources/list_changed","params":{}}));
                        }
                        messages.push(target);
                        write_sse_socket(&sse_socket, &sse_message_events(&messages)).await;
                    });
                }
            }
        });

        let config = McpServerConfig {
            name: "legacy".into(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: Some(format!("http://{addr}/sse")),
            headers: vec![("Authorization".into(), "Bearer sse-secret".into())],
            transport: McpTransport::Sse,
            oauth: None,
        };
        let connect_config = config.clone();
        let (connections, tools) = tokio::task::spawn_blocking(move || {
            connect_servers(&[connect_config], &std::env::temp_dir())
        })
        .await
        .unwrap();
        assert_eq!(connections.len(), 1);
        assert_eq!(tools.len(), 5);
        for expected in [
            "mcp__legacy__echo",
            "mcp__legacy__list_resources",
            "mcp__legacy__read_resource",
            "mcp__legacy__list_prompts",
            "mcp__legacy__get_prompt",
        ] {
            assert!(
                tools.iter().any(|tool| tool.exposed_name == expected),
                "missing {expected}"
            );
        }
        let list_resources = tools
            .iter()
            .find(|tool| tool.exposed_name == "mcp__legacy__list_resources")
            .unwrap();
        assert_eq!(list_resources.original_name, "@list_resources");
        assert_eq!(list_resources.server, "legacy");

        let connection = connections[0].1.clone();
        assert!(connection.take_tools_changed());
        assert!(!connection.take_tools_changed());
        assert!(connection.take_resources_changed());
        assert!(!connection.take_resources_changed());

        let call_connection = connection.clone();
        let (echo, list, read, prompts, prompt) = tokio::task::spawn_blocking(move || {
            let echo = call_connection
                .call_tool("echo", json!({ "text": "hi" }))
                .and_then(|value| format_tool_result(&value));
            let list = call_connection
                .call_tool("@list_resources", json!({}))
                .and_then(|value| format_tool_result(&value));
            let read = call_connection
                .call_tool("@read_resource", json!({ "uri": "file:///tmp/a.txt" }))
                .and_then(|value| format_tool_result(&value));
            let prompts = call_connection
                .call_tool("@list_prompts", json!({}))
                .and_then(|value| format_tool_result(&value));
            let prompt = call_connection
                .call_tool(
                    "@get_prompt",
                    json!({ "name": "greet", "arguments": { "name": "Bob" } }),
                )
                .and_then(|value| format_tool_result(&value));
            (echo, list, read, prompts, prompt)
        })
        .await
        .unwrap();
        assert_eq!(echo.unwrap(), "echo: hi");
        assert!(list.unwrap().contains("file:///tmp/a.txt"));
        assert_eq!(read.unwrap(), "file contents");
        assert!(prompts.unwrap().contains("greet"));
        assert_eq!(prompt.unwrap(), "user: hello Bob");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if replies.lock().unwrap().len() >= 3 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server requests were not answered: {:?}",
                replies.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let replies = replies.lock().unwrap().clone();
        let reply_for = |id: i64| {
            replies
                .iter()
                .find(|message| message.get("id").and_then(Value::as_i64) == Some(id))
                .unwrap()
        };
        assert_eq!(reply_for(101).get("result"), Some(&json!({})));
        assert_eq!(reply_for(102).get("result"), Some(&json!({ "roots": [] })));
        assert_eq!(reply_for(103).pointer("/error/code"), Some(&json!(-32601)));

        let get_headers = seen_get.lock().unwrap().to_ascii_lowercase();
        assert!(get_headers.contains("accept: text/event-stream"));
        assert!(get_headers.contains(&format!("authorization: bearer {}", "sse-secret")));
        let posts = seen_posts.lock().unwrap().clone();
        assert!(!posts.is_empty());
        for (path, headers, _) in &posts {
            assert_eq!(path, "/messages?sessionId=abc");
            assert!(headers
                .to_ascii_lowercase()
                .contains(&format!("authorization: bearer {}", "sse-secret")));
        }
        let methods: Vec<String> = posts
            .iter()
            .filter_map(|(_, _, message)| {
                message
                    .get("method")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        for expected in [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call",
            "resources/list",
            "resources/read",
            "prompts/list",
            "prompts/get",
        ] {
            assert!(
                methods.iter().any(|method| method == expected),
                "missing {expected} in {methods:?}"
            );
        }

        let refresh_config = config.clone();
        let refresh_connection = connection.clone();
        let refreshed = tokio::task::spawn_blocking(move || {
            refresh_server_tools(&refresh_config, &refresh_connection)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(refreshed.len(), 5);
        assert!(refreshed.iter().any(|tool| {
            tool.exposed_name == "mcp__legacy__read_resource"
                && tool.original_name == "@read_resource"
        }));
        assert!(!connection.take_tools_changed());
        let refresh_connection = connection.clone();
        assert!(
            tokio::task::spawn_blocking(move || refresh_connection.refresh_tools())
                .await
                .unwrap()
                .is_ok()
        );

        connection.stop();
        let stopped_connection = connection.clone();
        let stopped = tokio::task::spawn_blocking(move || {
            stopped_connection.call_tool("echo", json!({ "text": "bye" }))
        })
        .await
        .unwrap();
        assert!(stopped.is_err());

        let reconnect_config = config.clone();
        let (new_connection, new_tools) = tokio::task::spawn_blocking(move || {
            reconnect(&reconnect_config, &std::env::temp_dir())
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(new_tools.len(), 5);
        new_connection.stop();
        server.abort();
    }

    #[tokio::test]
    async fn streamable_http_handles_server_requests_and_list_changed() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
        let server = tokio::spawn({
            let replies = replies.clone();
            async move {
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else {
                        break;
                    };
                    let replies = replies.clone();
                    tokio::spawn(async move {
                        let Some((_headers, body)) = read_http_request(&mut socket).await else {
                            return;
                        };
                        let Ok(message) = serde_json::from_str::<Value>(&body) else {
                            return;
                        };
                        if message.get("method").is_none() {
                            replies.lock().unwrap().push(message);
                            let _ = socket
                                .write_all(
                                    b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                )
                                .await;
                            let _ = socket.shutdown().await;
                            return;
                        }
                        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                        let id = message.get("id").cloned().unwrap_or(Value::Null);
                        let response = match method {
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
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                )
                            }
                            "notifications/initialized" => {
                                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                    .to_owned()
                            }
                            "tools/list" => {
                                let target = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "tools": [{
                                            "name": "echo",
                                            "description": "Echo.",
                                            "inputSchema": { "type": "object", "properties": {} }
                                        }]
                                    }
                                });
                                let events = sse_message_events(&[
                                    json!({"jsonrpc":"2.0","id":71,"method":"ping","params":{}}),
                                    json!({"jsonrpc":"2.0","id":72,"method":"roots/list","params":{}}),
                                    json!({"jsonrpc":"2.0","id":73,"method":"custom/unknown","params":{}}),
                                    json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}),
                                    json!({"jsonrpc":"2.0","method":"notifications/resources/list_changed","params":{}}),
                                    target,
                                ]);
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",
                                    events.len()
                                )
                            }
                            _ => {
                                "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                    .to_owned()
                            }
                        };
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            }
        });
        let config = McpServerConfig {
            name: "remote".into(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: Some(format!("http://{addr}/mcp")),
            headers: vec![("Authorization".into(), "Bearer test".into())],
            transport: McpTransport::Http,
            oauth: None,
        };
        let (connections, tools) =
            tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
                .await
                .unwrap();
        assert_eq!(connections.len(), 1);
        assert_eq!(tools.len(), 1);
        let connection = connections[0].1.clone();
        assert!(connection.take_tools_changed());
        assert!(!connection.take_tools_changed());
        assert!(connection.take_resources_changed());
        assert!(!connection.take_resources_changed());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if replies.lock().unwrap().len() >= 3 {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "server requests were not answered: {:?}",
                replies.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let replies = replies.lock().unwrap().clone();
        let reply_for = |id: i64| {
            replies
                .iter()
                .find(|message| message.get("id").and_then(Value::as_i64) == Some(id))
                .unwrap()
        };
        assert_eq!(reply_for(71).get("result"), Some(&json!({})));
        assert_eq!(reply_for(72).get("result"), Some(&json!({ "roots": [] })));
        assert_eq!(reply_for(73).pointer("/error/code"), Some(&json!(-32601)));
        connection.stop();
        server.abort();
    }

    #[tokio::test]
    async fn http_oauth_flow_discovers_registers_pkce_refreshes_and_persists_tokens() {
        use tokio::io::AsyncWriteExt;

        let root = std::env::temp_dir().join(format!(
            "winc_complete_mcp_oauth_flow_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let tokens_path = root.join("mcp-tokens.json");
        let auth_url_path = root.join("auth-url.txt");
        std::env::set_var("WINC_COMPLETE_MCP_OAUTH_NO_BROWSER", "1");
        std::env::set_var("WINC_COMPLETE_MCP_TOKENS", &tokens_path);
        std::env::set_var("WINC_COMPLETE_MCP_OAUTH_AUTH_URL_FILE", &auth_url_path);

        let auth_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let auth_addr = auth_listener.local_addr().unwrap();
        let mcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mcp_addr = mcp_listener.local_addr().unwrap();
        let register_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
        let token_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
        let expected_challenge: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let access1_valid = Arc::new(AtomicBool::new(true));

        let auth_task = tokio::spawn({
            let register_bodies = register_bodies.clone();
            let token_bodies = token_bodies.clone();
            let expected_challenge = expected_challenge.clone();
            async move {
                loop {
                    let Ok((mut socket, _)) = auth_listener.accept().await else {
                        break;
                    };
                    let register_bodies = register_bodies.clone();
                    let token_bodies = token_bodies.clone();
                    let expected_challenge = expected_challenge.clone();
                    tokio::spawn(async move {
                        let Some((headers, body)) = read_http_request(&mut socket).await else {
                            return;
                        };
                        let request_line = headers.lines().next().unwrap_or("").to_owned();
                        let mut parts = request_line.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("");
                        let respond = |value: &Value, status: &str| {
                            let body = value.to_string();
                            format!(
                                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        };
                        let response = match (method, path) {
                            ("GET", "/.well-known/oauth-protected-resource") => respond(
                                &json!({
                                    "authorization_servers": [format!("http://{auth_addr}")],
                                    "resource": format!("http://{mcp_addr}/mcp")
                                }),
                                "200 OK",
                            ),
                            ("GET", "/.well-known/oauth-authorization-server") => respond(
                                &json!({
                                    "authorization_endpoint": format!("http://{auth_addr}/authorize"),
                                    "token_endpoint": format!("http://{auth_addr}/token"),
                                    "registration_endpoint": format!("http://{auth_addr}/register"),
                                    "scopes_supported": ["mcp:tools"],
                                    "code_challenge_methods_supported": ["S256"]
                                }),
                                "200 OK",
                            ),
                            ("POST", "/register") => {
                                if let Ok(value) = serde_json::from_str::<Value>(&body) {
                                    register_bodies.lock().unwrap().push(value);
                                }
                                respond(&json!({ "client_id": "dyn-client" }), "200 OK")
                            }
                            ("POST", "/token") => {
                                token_bodies.lock().unwrap().push(body.clone());
                                let params = form_params(&body);
                                match params.get("grant_type").map(String::as_str) {
                                    Some("authorization_code") => {
                                        let challenge = expected_challenge.lock().unwrap().clone();
                                        let verifier = params
                                            .get("code_verifier")
                                            .cloned()
                                            .unwrap_or_default();
                                        let computed = crate::mcp_oauth::pkce_challenge(&verifier);
                                        let valid = params.get("code").map(String::as_str)
                                            == Some("auth-code-1")
                                            && params.get("client_id").map(String::as_str)
                                                == Some("dyn-client")
                                            && params.contains_key("redirect_uri")
                                            && verifier.len() >= 43
                                            && challenge.as_deref() == Some(computed.as_str());
                                        if valid {
                                            respond(
                                                &json!({
                                                    "access_token": "access-1",
                                                    "token_type": "Bearer",
                                                    "expires_in": 3600,
                                                    "refresh_token": "refresh-1"
                                                }),
                                                "200 OK",
                                            )
                                        } else {
                                            respond(
                                                &json!({
                                                    "error": "invalid_grant",
                                                    "error_description": "pkce or code mismatch"
                                                }),
                                                "400 Bad Request",
                                            )
                                        }
                                    }
                                    Some("refresh_token") => {
                                        let valid = params.get("refresh_token").map(String::as_str)
                                            == Some("refresh-1")
                                            && params.get("client_id").map(String::as_str)
                                                == Some("dyn-client");
                                        if valid {
                                            respond(
                                                &json!({
                                                    "access_token": "access-2",
                                                    "token_type": "Bearer",
                                                    "expires_in": 3600,
                                                    "refresh_token": "refresh-2"
                                                }),
                                                "200 OK",
                                            )
                                        } else {
                                            respond(
                                                &json!({ "error": "invalid_grant" }),
                                                "400 Bad Request",
                                            )
                                        }
                                    }
                                    _ => respond(
                                        &json!({ "error": "unsupported_grant_type" }),
                                        "400 Bad Request",
                                    ),
                                }
                            }
                            _ => respond(&json!({ "error": "not_found" }), "404 Not Found"),
                        };
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            }
        });

        let mcp_task = tokio::spawn({
            let access1_valid = access1_valid.clone();
            async move {
                loop {
                    let Ok((mut socket, _)) = mcp_listener.accept().await else {
                        break;
                    };
                    let access1_valid = access1_valid.clone();
                    tokio::spawn(async move {
                        let Some((headers, body)) = read_http_request(&mut socket).await else {
                            return;
                        };
                        let authorization = headers.lines().find_map(|line| {
                            let (key, value) = line.split_once(':')?;
                            if key.trim().eq_ignore_ascii_case("authorization") {
                                Some(value.trim().to_owned())
                            } else {
                                None
                            }
                        });
                        let authorized = match authorization.as_deref() {
                            Some("Bearer access-1") => access1_valid.load(Ordering::Acquire),
                            Some("Bearer access-2") => true,
                            _ => false,
                        };
                        if !authorized {
                            let body = json!({ "error": "unauthorized" }).to_string();
                            let response = format!(
                                "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"http://{auth_addr}/.well-known/oauth-protected-resource\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                            let _ = socket.shutdown().await;
                            return;
                        }
                        let Ok(message) = serde_json::from_str::<Value>(&body) else {
                            return;
                        };
                        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                        let id = message.get("id").cloned().unwrap_or(Value::Null);
                        let response = match method {
                            "initialize" => {
                                let body = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "protocolVersion": "2025-03-26",
                                        "capabilities": { "tools": {} },
                                        "serverInfo": { "name": "oauth-mock", "version": "1.0.0" }
                                    }
                                })
                                .to_string();
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                )
                            }
                            "notifications/initialized" => {
                                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                    .to_owned()
                            }
                            "tools/list" => {
                                let body = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "tools": [{
                                            "name": "echo",
                                            "description": "Echo supplied text.",
                                            "inputSchema": {
                                                "type": "object",
                                                "properties": { "text": { "type": "string" } }
                                            }
                                        }]
                                    }
                                })
                                .to_string();
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                    body.len()
                                )
                            }
                            "tools/call" => {
                                let text = format!(
                                    "echo: {}",
                                    message
                                        .pointer("/params/arguments/text")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                );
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
                    });
                }
            }
        });

        let config = McpServerConfig {
            name: "remote".into(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: Some(format!("http://{mcp_addr}/mcp")),
            headers: Vec::new(),
            transport: McpTransport::Http,
            oauth: Some(McpOAuthConfig::default()),
        };
        let connect_task = tokio::task::spawn_blocking({
            let config = config.clone();
            move || connect_servers(&[config], &std::env::temp_dir())
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let auth_url = loop {
            if let Ok(text) = fs::read_to_string(&auth_url_path) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    break trimmed.to_owned();
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "OAuth authorization URL was not produced"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let parsed = reqwest::Url::parse(&auth_url).unwrap();
        assert_eq!(parsed.path(), "/authorize");
        let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("response_type").map(String::as_str),
            Some("code")
        );
        assert_eq!(
            params.get("client_id").map(String::as_str),
            Some("dyn-client")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(params.get("scope").map(String::as_str), Some("mcp:tools"));
        let state = params.get("state").cloned().unwrap();
        let challenge = params.get("code_challenge").cloned().unwrap();
        assert_eq!(challenge.len(), 43);
        let redirect_uri = params.get("redirect_uri").cloned().unwrap();
        assert!(redirect_uri.starts_with("http://127.0.0.1:"));
        assert!(redirect_uri.ends_with("/callback"));
        *expected_challenge.lock().unwrap() = Some(challenge.clone());
        let redirect = reqwest::Url::parse(&redirect_uri).unwrap();
        let callback_addr = format!(
            "{}:{}",
            redirect.host_str().unwrap(),
            redirect.port_or_known_default().unwrap()
        );
        let callback_target = format!("/callback?code=auth-code-1&state={state}");
        let callback_response = tokio::task::spawn_blocking(move || {
            use std::io::{Read, Write};
            let mut stream = std::net::TcpStream::connect(callback_addr).unwrap();
            let request = format!(
                "GET {callback_target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            response
        })
        .await
        .unwrap();
        assert!(callback_response.contains("200 OK"));
        assert!(callback_response.contains("Authorization complete. You can close this window."));

        let (connections, tools) = connect_task.await.unwrap();
        assert_eq!(connections.len(), 1);
        assert_eq!(tools.len(), 1);

        let registrations = register_bodies.lock().unwrap().clone();
        assert_eq!(registrations.len(), 1);
        let registration = &registrations[0];
        assert_eq!(registration["client_name"], "winc-complete");
        assert_eq!(
            registration["grant_types"],
            json!(["authorization_code", "refresh_token"])
        );
        assert_eq!(registration["response_types"], json!(["code"]));
        assert_eq!(registration["token_endpoint_auth_method"], "none");
        assert!(registration["redirect_uris"][0]
            .as_str()
            .unwrap()
            .ends_with("/callback"));
        let requests = token_bodies.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        let first = form_params(&requests[0]);
        assert_eq!(
            first.get("grant_type").map(String::as_str),
            Some("authorization_code")
        );
        assert_eq!(first.get("code").map(String::as_str), Some("auth-code-1"));
        assert_eq!(
            first.get("client_id").map(String::as_str),
            Some("dyn-client")
        );
        assert_eq!(
            first.get("redirect_uri").map(String::as_str),
            Some(redirect_uri.as_str())
        );
        let verifier = first.get("code_verifier").cloned().unwrap();
        assert!(verifier.len() >= 43 && verifier.len() <= 128);
        assert_eq!(crate::mcp_oauth::pkce_challenge(&verifier), challenge);

        access1_valid.store(false, Ordering::Release);
        let connection = connections[0].1.clone();
        let result = tokio::task::spawn_blocking(move || {
            connection.call_tool("echo", json!({ "text": "hi" }))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(format_tool_result(&result).unwrap(), "echo: hi");
        let requests = token_bodies.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        let refresh = form_params(&requests[1]);
        assert_eq!(
            refresh.get("grant_type").map(String::as_str),
            Some("refresh_token")
        );
        assert_eq!(
            refresh.get("refresh_token").map(String::as_str),
            Some("refresh-1")
        );
        assert_eq!(
            refresh.get("client_id").map(String::as_str),
            Some("dyn-client")
        );

        let saved = fs::read_to_string(&tokens_path).unwrap();
        assert!(saved.contains("access-2"));
        assert!(saved.contains("refresh-2"));
        assert!(!saved.contains("client_secret"));
        let saved_json: Value = serde_json::from_str(&saved).unwrap();
        let entry = saved_json["tokens"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap();
        assert_eq!(entry["access_token"], json!("access-2"));
        assert_eq!(entry["client_id"], json!("dyn-client"));
        connections[0].1.stop();

        let second_config = config.clone();
        let (second_connections, second_tools) = tokio::task::spawn_blocking(move || {
            connect_servers(&[second_config], &std::env::temp_dir())
        })
        .await
        .unwrap();
        assert_eq!(second_connections.len(), 1);
        assert_eq!(second_tools.len(), 1);
        assert_eq!(register_bodies.lock().unwrap().len(), 1);
        assert_eq!(token_bodies.lock().unwrap().len(), 2);
        second_connections[0].1.stop();

        auth_task.abort();
        mcp_task.abort();
        std::env::remove_var("WINC_COMPLETE_MCP_OAUTH_NO_BROWSER");
        std::env::remove_var("WINC_COMPLETE_MCP_TOKENS");
        std::env::remove_var("WINC_COMPLETE_MCP_OAUTH_AUTH_URL_FILE");
        let _ = fs::remove_dir_all(&root);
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
