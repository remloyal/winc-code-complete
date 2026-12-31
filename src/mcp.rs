//! Minimal Model Context Protocol (MCP) stdio client for the built-in Agent:
//! loads workspace server configs, performs the initialize/tools/list handshake and
//! exposes/calls MCP tools.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use crate::acp::{launch_for_program, Launch};

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STDERR_TAIL: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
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

pub struct McpConnection {
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    next: AtomicU64,
    pending: Pending,
    stopped: AtomicBool,
    errors: Mutex<String>,
}

impl std::fmt::Debug for McpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl McpConnection {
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

    pub fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            CALL_TIMEOUT,
        )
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
        // Only stdio servers (command) are supported; HTTP/SSE entries are skipped.
        let Some(command) = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
        else {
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
            command: command.to_owned(),
            args,
            env,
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
                config.command
            ),
        }
    }
    (connections, tools)
}

fn connect_one(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Vec<RawTool>), String> {
    let launch = launch_for_program(&config.command, &config.args, config.env.clone())?;
    let connection =
        McpConnection::spawn(&launch, cwd).map_err(|e| format!("spawn failed: {e}"))?;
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
        "mcp server `{}` initialized: protocol={}",
        config.name,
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
                "remote": { "url": "https://example.com/mcp" },
                "broken": { "args": ["x"] }
              }
            }"#,
        )
        .unwrap();
        let configs = load_configs(&root).unwrap();
        assert_eq!(configs.len(), 1);
        let fs_server = &configs[0];
        assert_eq!(fs_server.name, "fs server");
        assert_eq!(fs_server.command, "npx");
        assert_eq!(fs_server.args.len(), 3);
        assert_eq!(
            fs_server.env,
            vec![
                ("N".to_owned(), "3".to_owned()),
                ("TOKEN".to_owned(), "abc".to_owned())
            ]
        );
        assert!(parse_config_file(&root.join("missing.json")).is_err());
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
