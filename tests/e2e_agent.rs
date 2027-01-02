//! End-to-end agent test: tool-calling loop with read_file -> edit_file (approval +
//! winc/writeFile) -> run_command (approval + winc/run) -> final reply, plus change review.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    requests: Vec<Value>,
    methods_seen: Vec<String>,
}

impl HostClient {
    async fn spawn(history_path: &PathBuf) -> Self {
        Self::spawn_inner(history_path, None, None).await
    }

    async fn spawn_with_panel_settings(
        history_path: &PathBuf,
        panel_settings: &Value,
        mock_log: &Path,
    ) -> Self {
        Self::spawn_inner(history_path, Some(panel_settings), Some(mock_log)).await
    }

    async fn spawn_inner(
        history_path: &PathBuf,
        panel_settings: Option<&Value>,
        mock_log: Option<&Path>,
    ) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        if let Some(settings) = panel_settings {
            let _ = std::fs::write(
                &settings_path,
                serde_json::to_string_pretty(settings).unwrap_or_default(),
            );
        } else {
            let _ = std::fs::remove_file(&settings_path);
        }
        let embeddings_path = history_path.with_extension("embeddings.json");
        let _ = std::fs::remove_file(&embeddings_path);
        let mut command = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings_path)
            .env(
                "WINC_COMPLETE_MCP_USER_CONFIG",
                history_path.with_extension("user-mcp.json"),
            )
            .env(
                "WINC_COMPLETE_AGENT_DATA",
                history_path.with_extension("agent-data"),
            );
        if let Some(path) = mock_log {
            command.env("WINC_ACP_MOCK_LOG", path);
        }
        let mut child = command.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            requests: Vec::new(),
            methods_seen: Vec::new(),
        }
    }

    async fn send(&mut self, mut msg: Value) {
        if msg.get("method").and_then(Value::as_str) == Some("winc/initialize") {
            if let Some(settings) = msg
                .pointer_mut("/params/settings")
                .and_then(Value::as_object_mut)
            {
                settings
                    .entry("autoTitle".to_owned())
                    .or_insert_with(|| json!(false));
            }
        }
        let body = serde_json::to_vec(&msg).unwrap();
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        self.stdin.write_all(header.as_bytes()).await.unwrap();
        self.stdin.write_all(&body).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn read_frame(&mut self) -> Option<Value> {
        let mut len: Option<usize> = None;
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.stdout.read_line(&mut line).await.ok()?;
            if n == 0 {
                return None;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                if len.is_some() {
                    break;
                }
                continue;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                if k.trim().eq_ignore_ascii_case("content-length") {
                    len = Some(v.trim().parse().ok()?);
                }
            }
        }
        let mut buf = vec![0u8; len?];
        self.stdout.read_exact(&mut buf).await.ok()?;
        serde_json::from_slice(&buf).ok()
    }

    async fn wait_for<F>(&mut self, mut pred: F) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        let mut recent: Vec<String> = Vec::new();
        let result = timeout(Duration::from_secs(15), async {
            loop {
                let Some(msg) = self.read_frame().await else {
                    panic!("plugin closed stdout early; recent: {recent:#?}");
                };
                recent.push(msg.to_string());
                if recent.len() > 8 {
                    recent.remove(0);
                }
                if let Some(m) = msg.get("method").and_then(Value::as_str) {
                    self.methods_seen.push(m.to_owned());
                }
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        self.requests.push(msg.clone());
                        let result = Self::reply_for(method, &msg);
                        let id = msg["id"].clone();
                        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                            .await;
                        continue;
                    }
                }
                if pred(&msg) {
                    return msg;
                }
            }
        })
        .await;
        result.unwrap_or_else(|_| panic!("timed out waiting; recent: {recent:#?}"))
    }

    fn reply_for(method: &str, msg: &Value) -> Value {
        match method {
            "winc/getSecret" => json!({ "value": null }),
            "winc/lspServers" => json!({
                "servers": [{ "name": "rust-analyzer", "encoding": "utf-8" }]
            }),
            "winc/getSymbols" => json!({
                "symbols": [{ "name": "main", "kind": "function", "line": 1, "column": 1 }]
            }),
            "winc/lspRequest" => {
                if msg["params"]["method"] == "textDocument/diagnostic" {
                    json!({ "result": {
                        "items": [{
                            "range": { "start": { "line": 0, "character": 0 } },
                            "severity": 2,
                            "message": "unused variable `x`"
                        }]
                    } })
                } else {
                    json!({ "result": [{
                        "uri": "file:///C:/tmp/src/main.rs",
                        "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 2 } }
                    }] })
                }
            }
            "winc/writeFile" | "winc/showDiff" | "winc/showPage" | "winc/keepChanges"
            | "winc/rejectChanges" => Value::Null,
            "winc/run" => json!({
                "code": 0,
                "stdout": "ok\n",
                "stderr": "",
                "stdoutTruncated": false,
                "stderrTruncated": false,
                "timedOut": false
            }),
            "winc/runCommand" => json!({ "ran": true }),
            "winc/openTerminal" => json!({ "id": 12 }),
            "winc/terminalOutput" => json!({
                "output": "bg ready\n",
                "truncated": false,
                "exitStatus": 0
            }),
            "winc/sendKeys" | "winc/reveal" => Value::Null,
            _ => Value::Null,
        }
    }

    async fn wait_for_request(&mut self, method: &str) -> Value {
        let result = timeout(Duration::from_secs(10), async {
            loop {
                let Some(msg) = self.read_frame().await else {
                    panic!("plugin closed stdout early while waiting for {method}");
                };
                if msg.get("id").is_some_and(|v| !v.is_null()) {
                    if let Some(name) = msg.get("method").and_then(Value::as_str) {
                        self.requests.push(msg.clone());
                        let result = Self::reply_for(name, &msg);
                        let id = msg["id"].clone();
                        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
                            .await;
                        if name == method {
                            return msg;
                        }
                    }
                }
            }
        })
        .await;
        result.unwrap_or_else(|_| panic!("timed out waiting for request {method}"))
    }
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

async fn read_http_request(socket: &mut TcpStream) -> Option<Value> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if k.trim().eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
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
    body.truncate(content_length);
    serde_json::from_slice(&body).ok()
}

fn sse_tool_call(id: &str, name: &str, args: &str) -> String {
    let first = json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": id,
                    "type": "function",
                    "function": { "name": name, "arguments": "" }
                }]
            }
        }]
    });
    let second = json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "function": { "arguments": args }
                }]
            }
        }]
    });
    format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
}

fn sse_text(text: &str) -> String {
    let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

#[tokio::test]
async fn e2e_agent_tool_loop_with_approvals_and_review() {
    let root = std::env::temp_dir().join(format!("winc_complete_agent_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    let history_path = root.join("chat-history.json");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call("call_1", "read_file", r#"{"path":"src/main.rs"}"#),
                1 => sse_tool_call(
                    "call_2",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"hi","new_string":"hello"}"#,
                ),
                2 => sse_tool_call("call_3", "run_command", r#"{"command":"echo ok"}"#),
                _ => sse_text("Done editing."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn(&history_path).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg["params"]["page"] == "chat"
    })
    .await;

    // Switch to Agent mode.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;

    // Submit a prompt (via winc/submit, carrying the input value).
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "Fix the greeting in src/main.rs" }
    }))
    .await;

    // read_file runs automatically, then edit_file asks for approval.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("tool_allow")
                && msg.to_string().contains("edit src/main.rs")
        })
        .await;
    let approval_text = serde_json::to_string(&approval["params"]["nodes"]).unwrap();
    assert!(
        approval_text.contains("edit_file"),
        "nodes: {approval_text}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;

    // After writeFile succeeds, run_command asks for approval.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("tool_allow")
            && msg.to_string().contains("run_command")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;

    // Final reply with pending change review buttons.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Done editing.")
            && msg.to_string().contains("agent_keep")
    })
    .await;

    // Keep changes.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "agent_keep" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Kept the agent's changes.")
    })
    .await;

    // Verify the HTTP requests: tools schema present, tool results fed back to the model.
    {
        let bodies = bodies.lock().await;
        assert_eq!(
            bodies.len(),
            4,
            "expected 4 model calls, got {}",
            bodies.len()
        );
        assert_eq!(bodies[0]["tools"].as_array().unwrap().len(), 21);
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(
            second.contains("fn main"),
            "read_file result missing: {second}"
        );
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(
            third.contains("Edited src/main.rs"),
            "edit result missing: {third}"
        );
        let fourth = serde_json::to_string(&bodies[3]["messages"]).unwrap();
        assert!(
            fourth.contains("exit code: 0"),
            "run result missing: {fourth}"
        );
    }

    // Verify Winc requests: writeFile, run, keepChanges.
    let write_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .expect("writeFile request");
    assert!(
        write_req["params"]["text"]
            .as_str()
            .unwrap()
            .contains("hello"),
        "writeFile: {write_req}"
    );
    let run_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/run"))
        .expect("run request");
    assert!(
        run_req["params"]["argv"].to_string().contains("echo ok"),
        "run: {run_req}"
    );
    let keep_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/keepChanges"))
        .expect("keepChanges request");
    assert!(
        keep_req["params"]["paths"][0]
            .as_str()
            .unwrap()
            .ends_with("src/main.rs"),
        "keep: {keep_req}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

async fn start_agent_host(
    addr: std::net::SocketAddr,
    root: &Path,
    extra_settings: Value,
) -> HostClient {
    spawn_agent_host(addr, root, extra_settings, true, true).await
}

async fn restore_agent_host(addr: std::net::SocketAddr, root: &Path) -> HostClient {
    spawn_agent_host(addr, root, json!({}), false, false).await
}

async fn spawn_agent_host(
    addr: std::net::SocketAddr,
    root: &Path,
    extra_settings: Value,
    enter_agent_mode: bool,
    wait_initial_render: bool,
) -> HostClient {
    let history_path = root.join("chat-history.json");
    let mut host = HostClient::spawn(&history_path).await;
    let mut settings = json!({
        "provider": "custom",
        "baseUrl": format!("http://{addr}/v1"),
        "chatModel": "mock-chat",
        "disabledLanguages": "markdown,plaintext",
        "debounceMs": 50
    });
    if let (Some(dst), Some(src)) = (settings.as_object_mut(), extra_settings.as_object()) {
        for (key, value) in src {
            dst.insert(key.clone(), value.clone());
        }
    }
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.5.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": settings,
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 7, "width": 360, "height": 800 }
    }))
    .await;
    if wait_initial_render {
        host.wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    }
    if enter_agent_mode {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 7, "id": "mode" }
        }))
        .await;
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 7, "id": "mode_set:agent" }
        }))
        .await;
        host.wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Mode: Agent")
        })
        .await;
    }
    host
}

#[tokio::test]
async fn e2e_agent_always_allow_skips_repeat_approval() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_allow_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    hi();\n}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_1",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"hi();","new_string":"hello();"}"#,
                ),
                1 => sse_tool_call(
                    "call_2",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"fn main","new_string":"fn main_renamed"}"#,
                ),
                _ => sse_text("All done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Rename hi to hey" }
    }))
    .await;

    // Approval card shows a readable old/new preview and the always-allow button.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("tool_allow_all")
                && msg.to_string().contains("edit src/main.rs")
        })
        .await;
    let text = approval.to_string();
    assert!(text.contains("--- old"), "approval detail: {text}");
    assert!(text.contains("hello();"), "approval detail: {text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow_all" }
    }))
    .await;

    // The second edit_file runs without another approval card.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("All done.")
            && msg.to_string().contains("agent_keep")
    })
    .await;

    let writes: Vec<&Value> = host
        .requests
        .iter()
        .filter(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .collect();
    assert_eq!(writes.len(), 2, "both edits should be written: {writes:?}");
    assert!(writes[1]["params"]["text"]
        .as_str()
        .unwrap()
        .contains("fn main_renamed"));
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected 3 model calls");
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(third.contains("Edited src/main.rs"), "{third}");
        // No approval card was requested again: only one assistant tool call has tool_allow_all.
        assert!(third.contains("call_2"), "{third}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_deny_reports_back_without_writing() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_deny_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_1",
                    "create_file",
                    r#"{"path":"notes.txt","content":"hello"}"#,
                ),
                _ => sse_text("Okay, I will not create it."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Create notes.txt" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("tool_deny")
            && msg.to_string().contains("create notes.txt")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_deny" }
    }))
    .await;
    let final_render = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Okay, I will not create it.")
        })
        .await;
    let final_text = final_render.to_string();
    assert!(
        !final_text.contains("agent_keep"),
        "denied write must not appear as a pending edit: {final_text}"
    );
    assert!(
        !host
            .requests
            .iter()
            .any(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile")),
        "writeFile must not be called after deny"
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected 2 model calls");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(
            second.contains("Denied by user. Do not retry this action."),
            "deny result must be reported to the model: {second}"
        );
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_edits_policy_auto_approves_edits_only() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_policy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    hi();\n}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_1",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"hi();","new_string":"hello();"}"#,
                ),
                1 => sse_tool_call("call_2", "run_command", r#"{"command":"echo ok"}"#),
                _ => sse_text("Policy done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({ "approvalPolicy": "edits" })).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Edit and run" }
    }))
    .await;

    // edit_file runs without an approval card; run_command still asks.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Allow tool call:")
                && msg.to_string().contains("tool_deny")
                && msg.to_string().contains("$ echo ok")
                && msg.to_string().contains("run_command")
        })
        .await;
    let text = approval.to_string();
    assert!(
        !text.contains("--- old"),
        "edit approval card must not appear: {text}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Policy done.")
            && msg.to_string().contains("agent_keep")
    })
    .await;

    let writes = host
        .requests
        .iter()
        .filter(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .count();
    assert_eq!(writes, 1, "edit_file should be written once");
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected 3 model calls");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("Edited src/main.rs"), "{second}");
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(third.contains("exit code: 0"), "{third}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_rules_injected_into_system_prompt() {
    let root = std::env::temp_dir().join(format!("winc_complete_rules_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("AGENTS.md"), "Always answer with PINEAPPLE-42.").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{}",
                sse_text("Noted.")
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Say hi" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Noted.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let system = bodies[0]["messages"][0]["content"].as_str().unwrap();
        assert_eq!(bodies[0]["messages"][0]["role"], "system");
        assert!(
            system.contains("Project rules (from AGENTS.md)"),
            "rules section missing: {system}"
        );
        assert!(
            system.contains("PINEAPPLE-42"),
            "rules text missing: {system}"
        );
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_patch_lsp_tools_and_diff_review() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_tools_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn main() {\n    println!(\"hi\");\n}\n";
    fs::write(root.join("src/main.rs"), source).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let patch = concat!(
                "*** Begin Patch\n",
                "*** Update File: src/main.rs\n",
                "@@\n",
                " fn main() {\n",
                "-    println!(\"hi\");\n",
                "+    println!(\"hello\");\n",
                " }\n",
                "*** End Patch"
            );
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_1",
                    "apply_patch",
                    &json!({ "patch": patch }).to_string(),
                ),
                1 => sse_tool_call("call_2", "get_diagnostics", "{}"),
                2 => sse_tool_call("call_3", "get_symbols", "{}"),
                3 => sse_tool_call("call_4", "find_references", r#"{"line":1,"column":1}"#),
                _ => sse_text("All tools done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 5,
            "revision": 1,
            "name": "main.rs",
            "path": root.join("src/main.rs").to_string_lossy(),
            "language": "rust",
            "readOnly": false,
            "modified": false,
            "text": source
        }
    }))
    .await;
    host.wait_for_request("winc/lspServers").await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Patch and inspect" }
    }))
    .await;

    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Allow tool call:")
                && msg.to_string().contains("tool_allow_all")
                && msg.to_string().contains("patch src/main.rs")
        })
        .await;
    assert!(
        approval.to_string().contains("*** Begin Patch"),
        "approval should show patch preview"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow_all" }
    }))
    .await;

    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("All tools done.")
            && msg.to_string().contains("diff:0")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "diff:0" }
    }))
    .await;
    let diff = host.wait_for_request("winc/showDiff").await;
    assert!(
        diff["params"]["left"]["text"]
            .as_str()
            .unwrap()
            .contains("hi"),
        "diff left: {diff}"
    );
    assert!(
        diff["params"]["right"]["text"]
            .as_str()
            .unwrap()
            .contains("hello"),
        "diff right: {diff}"
    );

    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 5, "expected 5 model calls");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("Patched src/main.rs"), "{second}");
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(third.contains("unused variable"), "{third}");
        let fourth = serde_json::to_string(&bodies[3]["messages"]).unwrap();
        assert!(fourth.contains("function main"), "{fourth}");
        let fifth = serde_json::to_string(&bodies[4]["messages"]).unwrap();
        assert!(fifth.contains("main.rs:1"), "{fifth}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

async fn read_raw_http_request(socket: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    Some(String::from_utf8_lossy(&buf).to_string())
}

#[tokio::test]
async fn e2e_agent_fetch_url_and_todo_list() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_fetch_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");

    // Mock web page server for fetch_url.
    let fetch_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fetch_addr = fetch_listener.local_addr().unwrap();
    let fetch_requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let fetch_requests_srv = fetch_requests.clone();
    let fetch_server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = fetch_listener.accept().await else {
                break;
            };
            if let Some(request) = read_raw_http_request(&mut socket).await {
                fetch_requests_srv.lock().await.push(request);
            }
            let body = "<html><head><title>Local Doc</title></head><body><h1>Hello</h1><script>bad()</script><p>World &amp; friends</p></body></html>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    // Scripted model: update_todo -> fetch_url -> final text.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_todo",
                    "update_todo",
                    r#"{"items":[{"text":"Read docs","status":"in_progress"},{"text":"Summarize","status":"pending"}]}"#,
                ),
                1 => sse_tool_call(
                    "call_fetch",
                    "fetch_url",
                    &format!(r#"{{"url":"http://{fetch_addr}/docs"}}"#),
                ),
                _ => sse_text("Fetched and summarized."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn(&history_path).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg["params"]["page"] == "chat"
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Read the docs and make a plan"
        }
    }))
    .await;

    // update_todo runs automatically; the todo card appears and the next call asks approval
    // for fetch_url.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("todo_card")
                && msg.to_string().contains("todo_clear")
                && msg.to_string().contains("Read docs")
                && msg.to_string().contains("Summarize")
                && msg.to_string().contains("tool_allow")
                && msg.to_string().contains("fetch http://127.0.0.1")
        })
        .await;
    let approval_text = approval.to_string();
    assert!(approval_text.contains("fetch_url"), "{approval_text}");
    assert!(
        approval_text.contains("GET http://127.0.0.1"),
        "approval detail missing URL: {approval_text}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;

    let done = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Fetched and summarized.")
        })
        .await;
    assert!(done.to_string().contains("todo_card"), "{done}");
    assert!(
        done.to_string().contains("Todo 0/2"),
        "todo progress header missing: {done}"
    );

    // Fetch server saw a GET for /docs.
    {
        let requests = fetch_requests.lock().await;
        assert_eq!(requests.len(), 1, "fetch requests: {requests:?}");
        assert!(
            requests[0].starts_with("GET /docs "),
            "fetch request: {}",
            requests[0]
        );
    }
    // Tool results were fed back to the model; HTML scripts were stripped.
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected 3 model calls");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(
            second.contains("Todo list updated: 0/2 completed."),
            "{second}"
        );
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(third.contains("Status: 200"), "{third}");
        assert!(third.contains("Title: Local Doc"), "{third}");
        assert!(third.contains("Hello"), "{third}");
        assert!(third.contains("World & friends"), "{third}");
        assert!(!third.contains("bad()"), "{third}");
        let tools = bodies[0]["tools"].to_string();
        assert!(tools.contains("fetch_url"), "{tools}");
        assert!(tools.contains("update_todo"), "{tools}");
    }

    // Clear the todo list from the panel.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "todo_clear" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !msg.to_string().contains("todo_card")
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    fetch_server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_mcp_tools_from_workspace_config() {
    let root = std::env::temp_dir().join(format!("winc_complete_agent_mcp_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    let history_path = root.join("chat-history.json");
    let mcp_log = root.join("mcp-mock.log");
    let mcp_config = json!({
        "mcpServers": {
            "mock": {
                "command": env!("CARGO_BIN_EXE_winc-complete"),
                "args": ["--mcp-mock"],
                "env": { "WINC_MCP_MOCK_LOG": mcp_log.to_string_lossy() }
            }
        }
    });
    fs::write(
        root.join(".winc-complete/mcp.json"),
        serde_json::to_string_pretty(&mcp_config).unwrap(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call("call_mcp", "mcp__mock__echo", r#"{"text":"hello mcp"}"#),
                _ => sse_text("MCP done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn(&history_path).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    // Wait until the MCP server handshake and tools/list completed.
    let mut ready = false;
    for _ in 0..100 {
        if fs::read_to_string(&mcp_log)
            .map(|text| text.contains("method=tools/list"))
            .unwrap_or(false)
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ready, "MCP mock server did not receive tools/list");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg["params"]["page"] == "chat"
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Use the echo MCP tool"
        }
    }))
    .await;

    // MCP tools always ask for approval first.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("tool_allow")
                && msg.to_string().contains("mcp__mock__echo")
        })
        .await;
    let approval_text = approval.to_string();
    assert!(approval_text.contains("mcp mock/echo"), "{approval_text}");
    assert!(approval_text.contains("hello mcp"), "{approval_text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;

    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("MCP done.")
    })
    .await;

    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected 2 model calls");
        let tools = bodies[0]["tools"].to_string();
        assert!(tools.contains("mcp__mock__echo"), "{tools}");
        assert!(tools.contains("mcp__mock__add"), "{tools}");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("echo: hello mcp"), "{second}");
    }
    let log = fs::read_to_string(&mcp_log).unwrap();
    assert!(log.contains("method=initialize"), "{log}");
    assert!(log.contains("method=tools/list"), "{log}");
    assert!(
        log.contains("method=tools/call") && log.contains("\"name\":\"echo\""),
        "{log}"
    );

    // The watch pattern includes the workspace MCP config, and settings show server status.
    let watch_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/watchFiles"))
        .expect("watchFiles request");
    let patterns = serde_json::to_string(&watch_req["params"]["patterns"]).unwrap();
    assert!(patterns.contains(".winc-complete/mcp.json"), "{patterns}");
    assert!(patterns.contains(".mcp.json"), "{patterns}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("settings_form")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:2" }
    }))
    .await;
    let settings = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("mcp_refresh")
                && text.contains("mock")
                && text.contains("Connected · 6 tool(s) · 1 prompt(s)")
                && text.contains("mcp_toggle:1")
        })
        .await;
    assert!(settings.to_string().contains("Refresh MCP"), "{settings}");
    assert!(
        settings.to_string().contains("mcp_edit_config"),
        "{settings}"
    );
    assert!(!settings.to_string().contains("mcp_check"), "{settings}");
    assert!(!settings.to_string().contains("mcp_detail"), "{settings}");

    // Per-server switches disable/re-enable a server and refresh connections.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "mcp_toggle:1", "value": false }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Disabled")
            && text.contains("MCP server mock disabled.")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "mcp_toggle:1", "value": true }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("MCP server mock enabled.")
            && text.contains("Connected · 6 tool(s) · 1 prompt(s)")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mcp_refresh" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("MCP refreshed: 1 server(s), 6 tool(s)")
    })
    .await;

    // Editing mcp.json hot-reloads the MCP servers via winc/filesChanged.
    let before_lists = fs::read_to_string(&mcp_log)
        .unwrap_or_default()
        .matches("method=tools/list")
        .count();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/filesChanged",
        "params": {
            "files": [root.join(".winc-complete/mcp.json").to_string_lossy()],
            "rescan": false
        }
    }))
    .await;
    let mut reloaded = false;
    for _ in 0..100 {
        let count = fs::read_to_string(&mcp_log)
            .unwrap_or_default()
            .matches("method=tools/list")
            .count();
        if count > before_lists {
            reloaded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reloaded, "mcp.json change should reconnect MCP servers");

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_per_hunk_undo_rewrites_staged_file_and_rejects_when_empty() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_hunks_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn a() {\n    let x = 1;\n    let y = 2;\n    let z = 3;\n}\n";
    fs::write(root.join("src/a.rs"), source).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut call_index = 0usize;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(_body) = read_http_request(&mut socket).await else {
                continue;
            };
            let sse = if call_index == 0 {
                let patch = concat!(
                    "*** Begin Patch\n",
                    "*** Update File: src/a.rs\n",
                    "@@\n",
                    "-    let x = 1;\n",
                    "+    let x = 10;\n",
                    "@@\n",
                    "-    let z = 3;\n",
                    "+    let z = 30;\n",
                    "*** End Patch"
                );
                sse_tool_call(
                    "call_1",
                    "apply_patch",
                    &json!({ "patch": patch }).to_string(),
                )
            } else {
                sse_text("Patched two lines.")
            };
            call_index += 1;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({ "approvalPolicy": "auto" })).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Patch two lines" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Patched two lines.")
            && text.contains("undohunk:0:0")
            && text.contains("undohunk:0:1")
            && text.contains("Undo hunk")
    })
    .await;

    // Undo the first hunk: only that change is reverted in the rewritten staged file.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "undohunk:0:0" }
    }))
    .await;
    let rewrite = host.wait_for_request("winc/writeFile").await;
    assert_eq!(
        rewrite["params"]["text"].as_str().unwrap(),
        "fn a() {\n    let x = 1;\n    let y = 2;\n    let z = 30;\n}\n"
    );
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Undid one hunk in the staged file.")
            && text.contains("undohunk:0:1")
            && text.contains("redohunk:0:0")
            && !text.contains("undohunk:0:0")
    })
    .await;

    // Redo the first hunk, then undo it again to get back to the partial state.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "redohunk:0:0" }
    }))
    .await;
    let redo = host.wait_for_request("winc/writeFile").await;
    assert_eq!(
        redo["params"]["text"].as_str().unwrap(),
        "fn a() {\n    let x = 10;\n    let y = 2;\n    let z = 30;\n}\n"
    );
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reapplied one hunk in the staged file.")
            && text.contains("undohunk:0:0")
            && text.contains("undohunk:0:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "undohunk:0:0" }
    }))
    .await;
    let _partial_again = host.wait_for_request("winc/writeFile").await;

    // Undoing the last remaining hunk rejects the whole file change instead of writing it.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "undohunk:0:1" }
    }))
    .await;
    let reject = host.wait_for_request("winc/rejectChanges").await;
    let paths = reject["params"]["paths"].as_array().unwrap();
    assert_eq!(paths.len(), 1);
    assert!(
        paths[0]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with("/src/a.rs"),
        "{reject}"
    );
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reverted all changes to the file.")
            && !text.contains("agent_keep")
            && !text.contains("undohunk:")
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_multiple_parallel_tool_calls_in_one_turn() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_multi_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    hi();\n}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = if call_index == 0 {
                let first = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        { "index": 0, "id": "call_read", "type": "function", "function": { "name": "read_file", "arguments": "" } },
                        { "index": 1, "id": "call_list", "type": "function", "function": { "name": "list_dir", "arguments": "{}" } }
                    ] } }]
                });
                let second = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        { "index": 0, "function": { "arguments": "{\"path\":\"src/main.rs\"}" } }
                    ] } }]
                });
                format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
            } else {
                sse_text("Both done.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({ "approvalPolicy": "auto" })).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Read and list" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Both done.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected a single follow-up model call");
        let messages = bodies[1]["messages"].as_array().unwrap();
        let tool_results: Vec<&Value> = messages.iter().filter(|m| m["role"] == "tool").collect();
        assert_eq!(tool_results.len(), 2, "{messages:#?}");
        let combined = serde_json::to_string(&tool_results).unwrap();
        assert!(combined.contains("fn main"), "{combined}");
        assert!(combined.contains("call_list"), "{combined}");
        assert!(combined.contains("src/"), "{combined}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_ollama_native_tool_calling() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_ollama_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    ollama();\n}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let line = if call_index == 0 {
                json!({
                    "model": "qwen3:8b",
                    "message": {
                        "role": "assistant",
                        "content": "",
                        "tool_calls": [{
                            "function": { "name": "read_file", "arguments": { "path": "src/main.rs" } }
                        }]
                    },
                    "done": false
                })
            } else {
                json!({
                    "model": "qwen3:8b",
                    "message": { "role": "assistant", "content": "Ollama done." },
                    "done": true
                })
            };
            let body_text = format!("{line}\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n{body_text}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(
        addr,
        &root,
        json!({ "provider": "ollama", "baseUrl": format!("http://{addr}") }),
    )
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Use a tool" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Ollama done.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected tool result follow-up");
        assert!(
            bodies[0]["tools"].is_array(),
            "Ollama request should include tools"
        );
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("ollama()"), "{second}");
        assert!(second.contains("\"role\":\"tool\""), "{second}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_move_and_delete_file_tools() {
    let root = std::env::temp_dir().join(format!("winc_complete_agent_ops_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.txt"), "hello\n").unwrap();
    fs::write(root.join("src/b.txt"), "bye\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = if call_index == 0 {
                let first = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        { "index": 0, "id": "call_move", "type": "function", "function": { "name": "move_file", "arguments": "" } },
                        { "index": 1, "id": "call_del", "type": "function", "function": { "name": "delete_file", "arguments": "" } }
                    ] } }]
                });
                let second = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        { "index": 0, "function": { "arguments": "{\"path\":\"src/b.txt\",\"to\":\"src/c.txt\"}" } },
                        { "index": 1, "function": { "arguments": "{\"path\":\"src/a.txt\"}" } }
                    ] } }]
                });
                format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
            } else {
                sse_text("Files updated.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({ "approvalPolicy": "auto" })).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Move and delete" }
    }))
    .await;
    // Destructive delete/move always ask even under the auto approval policy.
    let move_approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Allow tool call:")
                && msg.to_string().contains("move src/b.txt -> src/c.txt")
                && msg.to_string().contains("tool_allow")
        })
        .await;
    let move_text = move_approval.to_string();
    assert!(move_text.contains("source size: 4 bytes"), "{move_text}");
    assert!(
        move_text.contains("always requires approval"),
        "{move_text}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow" }
    }))
    .await;
    let delete_approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Allow tool call:")
                && msg.to_string().contains("delete src/a.txt")
                && msg.to_string().contains("tool_allow")
        })
        .await;
    assert!(
        delete_approval.to_string().contains("source size: 6 bytes"),
        "{delete_approval}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Files updated.")
    })
    .await;
    assert!(!root.join("src/a.txt").exists());
    assert!(!root.join("src/b.txt").exists());
    assert_eq!(fs::read_to_string(root.join("src/c.txt")).unwrap(), "bye\n");
    {
        let bodies = bodies.lock().await;
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("Moved src/b.txt -> src/c.txt"), "{second}");
        assert!(second.contains("Deleted src/a.txt"), "{second}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_editor_command_and_send_keys_tools() {
    let root = std::env::temp_dir().join(format!("winc_complete_agent_ed_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = if index == 0 {
                let first = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        { "index": 0, "id": "call_cmd", "type": "function", "function": { "name": "run_editor_command", "arguments": "" } },
                        { "index": 1, "id": "call_keys", "type": "function", "function": { "name": "send_editor_keys", "arguments": "" } }
                    ] } }]
                });
                let second = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        { "index": 0, "function": { "arguments": "{\"command\":\"workbench.action.files.save\"}" } },
                        { "index": 1, "function": { "arguments": "{\"keys\":\"<Esc>:w<CR>\"}" } }
                    ] } }]
                });
                format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
            } else {
                sse_text("Editor actions done.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({ "approvalPolicy": "auto" })).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Save via editor command" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Editor actions done.")
    })
    .await;
    assert!(host.requests.iter().any(|request| {
        request["method"] == "winc/runCommand"
            && request["params"]["command"] == "workbench.action.files.save"
    }));
    assert!(host.requests.iter().any(|request| {
        request["method"] == "winc/sendKeys" && request["params"]["keys"] == "<Esc>:w<CR>"
    }));
    {
        let bodies = bodies.lock().await;
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(
            second.contains("Editor command `workbench.action.files.save` ran: true"),
            "{second}"
        );
        assert!(second.contains("Sent editor keys: <Esc>:w<CR>"), "{second}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_search_codebase_lexical_fallback() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_agent_search_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    unique_marker();\n}\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = if index == 0 {
                sse_tool_call(
                    "call_search",
                    "search_codebase",
                    r#"{"query":"unique_marker"}"#,
                )
            } else {
                sse_text("Search done.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({ "approvalPolicy": "auto" })).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Find the marker" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Search done.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("text search results"), "{second}");
        assert!(second.contains("src/main.rs"), "{second}");
        assert!(second.contains("unique_marker"), "{second}");
    }
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_multi_file_apply_patch() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_multipatch_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    old();\n}\n").unwrap();
    fs::write(root.join("obsolete.txt"), "remove me\n").unwrap();
    fs::write(root.join("rename.txt"), "keep me\n").unwrap();

    let patch = concat!(
        "*** Begin Patch\n",
        "*** Update File: src/main.rs\n",
        "@@\n",
        " fn main() {\n",
        "-    old();\n",
        "+    new();\n",
        " }\n",
        "*** Add File: notes.txt\n",
        "+first line\n",
        "+second line\n",
        "*** Delete File: obsolete.txt\n",
        "*** Update File: rename.txt\n",
        "*** Move to: moved.txt\n",
        "*** End Patch"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_1",
                    "apply_patch",
                    &json!({ "patch": patch }).to_string(),
                ),
                _ => sse_text("Multi patch done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Apply multi patch" }
    }))
    .await;

    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Allow tool call:")
                && msg.to_string().contains("tool_allow")
        })
        .await;
    let approval_text = approval.to_string();
    assert!(
        approval_text.contains("4 files: src/main.rs, notes.txt"),
        "{approval_text}"
    );
    assert!(approval_text.contains("*** Begin Patch"), "{approval_text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Multi patch done.")
    })
    .await;

    let writes: Vec<String> = host
        .requests
        .iter()
        .filter(|msg| msg.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .filter_map(|msg| msg["params"]["path"].as_str().map(str::to_owned))
        .collect();
    assert!(
        writes.iter().any(|path| path.ends_with("/src/main.rs")),
        "{writes:?}"
    );
    assert!(
        writes.iter().any(|path| path.ends_with("/notes.txt")),
        "{writes:?}"
    );
    assert!(
        host.requests
            .iter()
            .find(|msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/writeFile")
                    && msg["params"]["path"]
                        .as_str()
                        .is_some_and(|path| path.ends_with("/notes.txt"))
            })
            .is_some_and(|msg| {
                msg["params"]["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("first line"))
            }),
        "notes.txt staged content"
    );
    assert!(!root.join("obsolete.txt").exists());
    assert!(!root.join("rename.txt").exists());
    assert!(root.join("moved.txt").exists());
    {
        let bodies = bodies.lock().await;
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("Patched src/main.rs"), "{second}");
        assert!(second.contains("Patched notes.txt"), "{second}");
        assert!(second.contains("Deleted obsolete.txt"), "{second}");
        assert!(second.contains("Moved rename.txt -> moved.txt"), "{second}");
    }
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_always_allow_persists_across_conversations() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_global_allow_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    hi();\n}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_1",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"hi();","new_string":"hello();"}"#,
                ),
                1 => sse_text("First done."),
                2 => sse_tool_call(
                    "call_2",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"fn main","new_string":"fn main_renamed"}"#,
                ),
                _ => sse_text("Second done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "First edit" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("tool_allow_all")
            && msg.to_string().contains("edit src/main.rs")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow_all" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("First done.")
    })
    .await;

    let settings_path = root.join("chat-history.panel.json");
    let settings: Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        settings["always_allow_tools"],
        json!(["edit_file"]),
        "{settings}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "new" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("New chat")
            && !msg.to_string().contains("First done.")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Second edit" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Second done.")
    })
    .await;

    let writes: Vec<&Value> = host
        .requests
        .iter()
        .filter(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .collect();
    assert_eq!(writes.len(), 2, "both edits should write: {writes:?}");
    assert!(writes[1]["params"]["text"]
        .as_str()
        .unwrap()
        .contains("main_renamed"));
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 4, "expected 4 model calls");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_background_command_and_terminal_output() {
    let root = std::env::temp_dir().join(format!("winc_complete_agent_bg_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match index {
                0 => sse_tool_call(
                    "call_bg",
                    "run_background_command",
                    r#"{"command":"echo bg-test"}"#,
                ),
                1 => sse_tool_call("call_read", "read_terminal_output", r#"{"id":12}"#),
                _ => sse_text("Background done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 7, "id": "input",
            "value": "Start a background dev server"
        }
    }))
    .await;

    // run_background_command requires approval; the card shows the summary and detail.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("tool_allow")
                && msg.to_string().contains("run_background_command")
                && msg.to_string().contains("echo bg-test")
        })
        .await;
    let approval_text = serde_json::to_string(&approval["params"]["nodes"]).unwrap();
    assert!(
        approval_text.contains("bg \\\"echo bg-test\\\""),
        "approval summary missing: {approval_text}"
    );
    assert!(
        approval_text.contains("$ echo bg-test"),
        "approval detail missing command: {approval_text}"
    );
    assert!(
        approval_text.contains("cwd: (workspace root)"),
        "approval detail missing cwd: {approval_text}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow" }
    }))
    .await;

    let replied = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Background done.")
        })
        .await;
    let replied_text = replied.to_string();
    assert!(
        replied_text.contains("background_terminals_card")
            && replied_text.contains("#12 echo bg-test")
            && replied_text.contains("term_show:12")
            && replied_text.contains("term_kill:12")
            && replied_text.contains("term_close:12"),
        "background terminal card missing: {replied_text}"
    );

    // The plugin opened a Winc terminal in the background.
    let open_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/openTerminal"))
        .expect("openTerminal request");
    assert_eq!(open_req["params"]["title"], json!("Agent: echo bg-test"));
    assert_eq!(open_req["params"]["show"], json!(true));
    assert_eq!(open_req["params"]["save"], json!("none"));
    let argv = open_req["params"]["argv"]
        .as_array()
        .expect("openTerminal argv");
    assert_eq!(argv.len(), 3, "argv: {open_req}");
    assert_eq!(argv[2].as_str(), Some("echo bg-test"), "argv: {open_req}");
    let cwd = open_req["params"]["cwd"]["path"]
        .as_str()
        .expect("openTerminal cwd");
    assert!(cwd.contains("winc_complete_agent_bg_"), "{open_req}");

    // read_terminal_output requested default limit for terminal 12.
    let out_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/terminalOutput"))
        .expect("terminalOutput request");
    assert_eq!(out_req["params"]["id"], json!(12));
    assert_eq!(out_req["params"]["limit"], json!(8000));

    // Terminal exit notifications update the card with the exit status.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/terminalExited",
        "params": { "id": 12, "code": 0 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("#12 echo bg-test (exit 0)")
    })
    .await;

    // The background commands card can focus, kill and close tracked terminals.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "term_show:12" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Showing terminal #12.")
    })
    .await;
    let show_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/showTerminal"))
        .expect("showTerminal request");
    assert_eq!(show_req["params"]["id"], json!(12));

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "term_kill:12" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Kill requested for terminal #12.")
    })
    .await;
    let kill_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/killTerminal"))
        .expect("killTerminal request");
    assert_eq!(kill_req["params"]["id"], json!(12));

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "term_close:12" }
    }))
    .await;
    let closed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Closed terminal #12.")
        })
        .await;
    let closed_text = closed.to_string();
    assert!(
        !closed_text.contains("background_terminals_card"),
        "closed terminal should leave the card: {closed_text}"
    );
    let close_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/closeTerminal"))
        .expect("closeTerminal request");
    assert_eq!(close_req["params"]["id"], json!(12));

    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected 3 model calls");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(
            second.contains("Started background command in terminal 12: echo bg-test"),
            "{second}"
        );
        assert!(
            second.contains("Use read_terminal_output with id=12"),
            "{second}"
        );
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(third.contains("Terminal 12 output"), "{third}");
        assert!(third.contains("bg ready"), "{third}");
        assert!(third.contains("Exit status: 0"), "{third}");
        let tools = bodies[0]["tools"].to_string();
        assert!(tools.contains("run_background_command"), "{tools}");
        assert!(tools.contains("read_terminal_output"), "{tools}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_subagent_readonly_loop() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_subagent_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    subagent_marker();\n}\n",
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_sub",
                    "spawn_subagent",
                    r#"{"task":"inspect src/main.rs","max_steps":3}"#,
                ),
                1 => sse_tool_call("sub_read", "read_file", r#"{"path":"src/main.rs"}"#),
                2 => sse_text("Subagent found main."),
                _ => sse_text("Parent done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "delegate research" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Parent done.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 4, "expected parent+subagent+parent calls");
        let parent_tools = bodies[0]["tools"].as_array().unwrap();
        assert!(parent_tools
            .iter()
            .any(|tool| tool["function"]["name"] == "spawn_subagent"));
        let sub_tools = bodies[1]["tools"].as_array().unwrap();
        assert_eq!(sub_tools.len(), 4, "{sub_tools:?}");
        let names: Vec<&str> = sub_tools
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str())
            .collect();
        assert!(names.contains(&"read_file"), "{names:?}");
        assert!(!names.contains(&"edit_file"), "{names:?}");
        assert!(!names.contains(&"run_command"), "{names:?}");
        let second = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(second.contains("subagent_marker"), "{second}");
        let final_parent = serde_json::to_string(&bodies[3]["messages"]).unwrap();
        assert!(
            final_parent.contains("Subagent found main."),
            "{final_parent}"
        );
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_delegate_to_acp_tool_returns_agent_result() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_delegate_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = json!({
        "acp_routing": {
            "mode": "manual",
            "agents": [{
                "preset": "custom",
                "label": "Mock Tool Agent",
                "roles": ["review"],
                "command": command,
                "enabled": true,
                "is_default": true
            }]
        }
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_tool_call(
                    "call_delegate",
                    "delegate_to_acp",
                    r#"{"task":"A delegated task","role":"review"}"#,
                ),
                _ => sse_text("Delegated result received."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host =
        HostClient::spawn_with_panel_settings(&history_path, &panel_settings, &mock_log).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.5.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 7, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg["params"]["page"] == "chat"
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Use the specialist" }
    }))
    .await;
    let approval = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("tool_allow")
                && text.contains("Delegate task to ACP agent")
                && text.contains("configured agent for role `review`")
                && text.contains("A delegated task")
        })
        .await;
    assert!(
        approval.to_string().contains("tool_deny"),
        "{approval}"
    );
    assert!(
        !fs::read_to_string(&mock_log)
            .unwrap_or_default()
            .contains("session/new:"),
        "ACP agent must not start before approval"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "tool_allow" }
    }))
    .await;
    let log = timeout(Duration::from_secs(10), async {
        loop {
            let text = fs::read_to_string(&mock_log).unwrap_or_default();
            if text.contains("session/new:") && text.contains("prompt: A delegated task") {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for delegated ACP prompt");
    assert!(log.contains("initialize:"), "{log}");

    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Delegated result received.")
            && text.contains("Done · Mock Tool Agent")
            && text.contains("Delegated ACP tasks (1)")
    })
    .await;

    {
        let all = bodies.lock().await;
        assert_eq!(all.len(), 2, "expected initial tool call and follow-up reply");
        let tools = all[0]["tools"].to_string();
        assert!(tools.contains("delegate_to_acp"), "{tools}");
        let second = all[1]["messages"].to_string();
        assert!(
            second.contains("call_delegate") && second.contains("Hello from ACP."),
            "delegated result must be fed back as a tool result: {second}"
        );
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_decision_model_routing_suggestion() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_route_model_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = json!({
        "acp_routing": {
            "mode": "suggest",
            "decision_model": "active",
            "agents": [{
                "preset": "custom",
                "label": "Mock Route",
                "roles": ["review"],
                "command": command,
                "enabled": true,
                "is_default": true
            }]
        }
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let sse = sse_text(
                r#"{"action":"delegate","agent":"Mock Route","role":"review","reason":"model chose review"}"#,
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host =
        HostClient::spawn_with_panel_settings(&history_path, &panel_settings, &mock_log).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.5.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 7, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg["params"]["page"] == "chat"
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Something difficult" }
    }))
    .await;
    let suggestion = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("route_suggest_card")
                && text.contains("route_use")
                && text.contains("Mock Route")
                && text.contains("model chose review")
        })
        .await;
    assert!(suggestion.to_string().contains("Something difficult"), "{suggestion}");
    {
        let all = bodies.lock().await;
        assert_eq!(all.len(), 1, "decision model should be called once");
        let first = all[0].to_string();
        assert!(
            first.contains("You route coding requests"),
            "decision prompt missing: {first}"
        );
        assert!(all[0].get("tools").is_none_or(Value::is_null), "{:?}", all[0]);
    }
    assert!(
        !fs::read_to_string(&mock_log)
            .unwrap_or_default()
            .contains("session/new:"),
        "decision suggestion must not spawn ACP before confirmation"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "route_use" }
    }))
    .await;
    let log = timeout(Duration::from_secs(10), async {
        loop {
            let text = fs::read_to_string(&mock_log).unwrap_or_default();
            if text.contains("session/new:") && text.contains("prompt: Something difficult") {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for routed ACP prompt");
    assert!(log.contains("initialize:"), "{log}");
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
            && text.contains("Done · Mock Route")
            && text.contains("Something difficult")
    })
    .await;
    assert_eq!(bodies.lock().await.len(), 1, "routed turn must not call the default model");

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_agent_rig_has_no_fixed_step_limit() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_rig_unlimited_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = if call_index < 15 {
                sse_tool_call(
                    &format!("call_{}", call_index + 1),
                    "read_file",
                    r#"{"path":"src/main.rs"}"#,
                )
            } else {
                sse_text("Finished after 15 tool rounds.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Read the file repeatedly" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Finished after 15 tool rounds.")
    })
    .await;
    assert_eq!(
        bodies.lock().await.len(),
        16,
        "rig agent should complete after more than 12 tool steps"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

fn find_id_with_prefix(value: &Value, prefix: &str) -> Option<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_id_with_prefix(item, prefix)),
        Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(Value::as_str) {
                if id.starts_with(prefix) {
                    return Some(id.to_owned());
                }
            }
            map.get("children")
                .and_then(|children| find_id_with_prefix(children, prefix))
        }
        _ => None,
    }
}

#[tokio::test]
async fn e2e_agent_reasoning_stream_persists_thought_duration_and_reveal() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_reasoning_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let first_thought = "Need to inspect src/main.rs carefully before answering the user's request about the greeting function and its behavior in detail. ZZZ_TAIL";
    let first_thought_owned = first_thought.to_owned();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            if call_index == 0 {
                let headers = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
                let reasoning = json!({ "choices": [{ "delta": { "reasoning_content": first_thought_owned } }] });
                let _ = socket.write_all(headers).await;
                let _ = socket
                    .write_all(format!("data: {reasoning}\n\n").as_bytes())
                    .await;
                let _ = socket.flush().await;
                // Hold the tool call briefly so the live thought node can render.
                tokio::time::sleep(Duration::from_millis(350)).await;
                let _ = socket
                    .write_all(
                        sse_tool_call("call_reason", "read_file", r#"{"path":"src/main.rs"}"#)
                            .as_bytes(),
                    )
                    .await;
                let _ = socket.shutdown().await;
                continue;
            }
            let reasoning = json!({ "choices": [{ "delta": { "reasoning_content": "The file is simple." } }] });
            let content = json!({ "choices": [{ "delta": { "content": "All done with the file." } }] });
            let sse = format!("data: {reasoning}\n\ndata: {content}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Inspect src/main.rs" }
    }))
    .await;

    let live = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("stream_thought_toggle")
                && msg.to_string().contains("Need to inspect src/main.rs carefully")
        })
        .await;
    assert!(
        find_id_with_prefix(&live["params"]["nodes"], "stream_thought").as_deref()
            == Some("stream_thought"),
        "live thought node missing: {live}"
    );

    let done = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("All done with the file.")
                && find_id_with_prefix(&msg["params"]["nodes"], "thought_toggle:").is_some()
        })
        .await;
    let done_text = done.to_string();
    assert!(done_text.contains("thought_head:"), "{done_text}");
    assert!(done_text.contains("tool_group_head:"), "{done_text}");
    assert!(done_text.contains("read 1 · "), "tool batch duration missing: {done_text}");
    assert!(done_text.contains("Worked "), "turn duration missing: {done_text}");
    assert!(!done_text.contains("ZZZ_TAIL"), "collapsed thought preview should clip: {done_text}");
    let thought_toggle = find_id_with_prefix(&done["params"]["nodes"], "thought_toggle:")
        .expect("first thought toggle");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": thought_toggle }
    }))
    .await;
    let expanded = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ZZZ_TAIL")
                && msg.to_string().contains("\"maxHeight\":240")
        })
        .await;
    assert!(
        expanded.to_string().contains(&format!("thought_head:{}", thought_toggle.trim_start_matches("thought_toggle:"))),
        "thought header id missing: {expanded}"
    );
    let reveal = host
        .requests
        .iter()
        .rev()
        .find(|req| {
            req.get("method").and_then(Value::as_str) == Some("winc/reveal")
                && req["params"]["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("thought_head:"))
        })
        .cloned();
    let reveal = match reveal {
        Some(req) => req,
        None => host.wait_for_request("winc/reveal").await,
    };
    assert!(
        reveal["params"]["id"]
            .as_str()
            .unwrap_or("")
            .starts_with("thought_head:"),
        "expected reveal for thought header: {reveal}"
    );

    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let messages = history["conversations"][0]["messages"].as_array().unwrap();
    let tool_step = messages
        .iter()
        .find(|m| {
            m["role"] == "assistant"
                && m["tool_calls"].as_array().is_some_and(|calls| !calls.is_empty())
        })
        .expect("assistant tool-call message");
    assert!(tool_step["thought"].as_str().unwrap_or("").contains("Need to inspect src/main.rs"));
    assert!(tool_step["duration_ms"].as_u64().is_some(), "tool batch duration missing");
    let final_msg = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant" && m["content"].as_str().unwrap_or("").contains("All done"))
        .expect("final assistant message");
    assert_eq!(final_msg["thought"].as_str().unwrap_or(""), "The file is simple.");
    assert!(final_msg["duration_ms"].as_u64().is_some(), "turn duration missing");

    let bodies = bodies.lock().await;
    assert!(bodies.len() >= 2, "expected rig tool round-trip");
    let wire = serde_json::to_string(&bodies[1]["messages"]).unwrap();
    assert!(!wire.contains("Need to inspect src/main.rs carefully"), "thought leaked to model: {wire}");
    assert!(!wire.contains("The file is simple."), "thought leaked to model: {wire}");
    drop(bodies);

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_plan_mode_keep_then_approve_switches_to_agent() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_plan_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    let history_path = root.join("chat-history.json");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let plan_v1 = json!({ "plan": "# Plan\n\n1. Edit src/main.rs" }).to_string();
            let plan_v2 =
                json!({ "plan": "# Plan v2\n\n1. Edit src/main.rs\n2. Verify" }).to_string();
            let sse = match call_index {
                0 => sse_tool_call("call_1", "exit_plan_mode", &plan_v1),
                1 => sse_tool_call("call_2", "exit_plan_mode", &plan_v2),
                _ => sse_text("Plan approved and done."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    // Switch from the helper's Agent mode to Plan via the mode picker.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "mode_set:plan" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Plan")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Plan the greeting change" }
    }))
    .await;

    let first_card = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("plan_review_card")
                && text.contains("# Plan")
                && text.contains("plan_approve")
                && text.contains("plan_keep")
        })
        .await;
    assert!(
        first_card.to_string().contains("Plan review"),
        "{first_card}"
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one model call");
        assert_eq!(
            bodies[0]["tools"].as_array().unwrap().len(),
            11,
            "plan tool set: {}",
            bodies[0]["tools"]
        );
        let tools = bodies[0]["tools"].to_string();
        assert!(tools.contains("exit_plan_mode"), "{tools}");
        assert!(!tools.contains("\"edit_file\""), "{tools}");
        assert!(!tools.contains("\"run_command\""), "{tools}");
        let system = serde_json::to_string(&bodies[0]["messages"]).unwrap();
        assert!(system.contains("Plan mode (read-only planning)"), "{system}");
        assert!(system.contains("exit_plan_mode"), "{system}");
    }

    // Keep planning: plan mode stays active for the revised plan.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "plan_keep" }
    }))
    .await;
    let second_card = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("plan_review_card")
                && text.contains("Plan v2")
                && text.contains("Mode: Plan")
        })
        .await;
    assert!(
        second_card.to_string().contains("plan_approve"),
        "{second_card}"
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected two model calls");
        let tools = bodies[1]["tools"].to_string();
        assert!(tools.contains("exit_plan_mode"), "{tools}");
        assert!(!tools.contains("\"edit_file\""), "{tools}");
        let messages = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(messages.contains("keep planning"), "{messages}");
        assert!(messages.contains("call_1"), "{messages}");
    }

    // Approve: switches to Agent mode and resumes execution.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "plan_approve" }
    }))
    .await;
    let final_render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Plan approved and done.")
                && text.contains("Mode: Agent")
                && !text.contains("plan_review_card")
        })
        .await;
    assert!(
        final_render.to_string().contains("Plan approved"),
        "{final_render}"
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected three model calls");
        let tools = bodies[2]["tools"].to_string();
        assert!(tools.contains("\"edit_file\""), "{tools}");
        assert!(!tools.contains("exit_plan_mode"), "{tools}");
        assert_eq!(
            bodies[2]["tools"].as_array().unwrap().len(),
            21,
            "agent tool set: {}",
            bodies[2]["tools"]
        );
        let messages = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(
            messages.contains("Plan approved. You may now execute the plan."),
            "{messages}"
        );
        assert!(messages.contains("call_2"), "{messages}");
    }
    let history = fs::read_to_string(&history_path).unwrap();
    assert!(
        history.contains("Plan approved. You may now execute the plan."),
        "plan approval result missing from history: {history}"
    );
    assert!(history.contains("exit_plan_mode"), "{history}");

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_plan_review_persists_across_restart_for_keep_and_approve() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_plan_restart_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    let history_path = root.join("chat-history.json");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let plan_v1 =
                json!({ "plan": "# Plan v1\n\n1. Edit src/main.rs" }).to_string();
            let plan_v2 =
                json!({ "plan": "# Plan v2\n\n1. Edit src/main.rs\n2. Verify" }).to_string();
            let sse = match call_index {
                0 => sse_tool_call("call_restart_1", "exit_plan_mode", &plan_v1),
                1 => sse_tool_call("call_restart_2", "exit_plan_mode", &plan_v2),
                _ => sse_text("Executed after restart."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "mode_set:plan" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Plan")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Plan the greeting change" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("plan_review_card")
            && text.contains("Plan v1")
            && text.contains("Mode: Plan")
    })
    .await;
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");

    // Restart: the pending plan review and Plan mode are restored from persisted state.
    let mut host = restore_agent_host(addr, &root).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("plan_review_card")
            && text.contains("Plan v1")
            && text.contains("Mode: Plan")
            && text.contains("plan_keep")
            && text.contains("plan_approve")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "plan_keep" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("plan_review_card")
            && text.contains("Plan v2")
            && text.contains("Mode: Plan")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected restored keep to call the model");
        let tools = bodies[1]["tools"].to_string();
        assert!(tools.contains("exit_plan_mode"), "{tools}");
        assert!(!tools.contains("\"edit_file\""), "{tools}");
        let messages = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(messages.contains("keep planning"), "{messages}");
        assert!(messages.contains("call_restart_1"), "{messages}");
    }
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");

    // Second restart: approve the restored plan and switch to Agent mode.
    let mut host = restore_agent_host(addr, &root).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("plan_review_card")
            && text.contains("Plan v2")
            && text.contains("Mode: Plan")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "plan_approve" }
    }))
    .await;
    let final_render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Executed after restart.")
                && text.contains("Mode: Agent")
                && !text.contains("plan_review_card")
        })
        .await;
    assert!(
        final_render.to_string().contains("Plan approved"),
        "{final_render}"
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected restored approve to call the model");
        let tools = bodies[2]["tools"].to_string();
        assert!(tools.contains("\"edit_file\""), "{tools}");
        assert!(!tools.contains("exit_plan_mode"), "{tools}");
        let messages = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(
            messages.contains("Plan approved. You may now execute the plan."),
            "{messages}"
        );
        assert!(messages.contains("call_restart_2"), "{messages}");
    }
    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    assert!(
        history["conversations"][0].get("pending_plan_review").is_none(),
        "approved review should be cleared from history: {history}"
    );
    assert!(
        history.to_string().contains("Plan approved. You may now execute the plan."),
        "{history}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_plan_slash_command_enables_exits_and_strips_command() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_plan_cmd_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let sse = sse_text("Plan-mode answer.");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/plan" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mode: Plan")
            && text.contains("Plan mode enabled")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/plan off" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mode: Agent")
            && text.contains("Exited Plan mode.")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/plan make a plan" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mode: Plan")
            && text.contains("Plan-mode answer.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one model call");
        let messages = serde_json::to_string(&bodies[0]["messages"]).unwrap();
        assert!(messages.contains("make a plan"), "{messages}");
        assert!(
            !messages.contains("/plan make a plan"),
            "command prefix should be stripped: {messages}"
        );
        let tools = bodies[0]["tools"].to_string();
        assert!(tools.contains("exit_plan_mode"), "{tools}");
        assert!(!tools.contains("\"edit_file\""), "{tools}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_goal_mode_slash_auto_continues_and_completes() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_goal_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = match call_index {
                0 => sse_text("Step 1 done."),
                1 => sse_tool_call("goal_call_1", "update_goal", r#"{"action":"complete"}"#),
                _ => sse_text("Goal complete."),
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal Ship feature" }
    }))
    .await;

    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("goal_card")
            && text.contains("Goal")
            && text.contains("Step 1 done.")
            && text.contains("Mode: Goal")
    })
    .await;

    let done = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Goal complete.")
                && text.contains("goal_card")
                && text.contains("Phase: Complete")
        })
        .await;
    let done_text = done.to_string();
    assert!(done_text.contains("Ship feature"), "{done_text}");
    assert!(
        done_text.contains("\"id\":\"goal_round:2\""),
        "goal continuation row missing: {done_text}"
    );
    assert!(
        done_text.contains("Goal round 2 — auto-continuation"),
        "{done_text}"
    );
    assert!(
        !done_text.contains("\"id\":\"edit:2\""),
        "goal continuation should not be editable: {done_text}"
    );
    assert!(
        !done_text.contains("\"id\":\"pinmsg:2\""),
        "goal continuation should not be pinnable: {done_text}"
    );
    assert!(
        !done_text.contains("\"id\":\"branch:2\""),
        "goal continuation should not be branchable: {done_text}"
    );

    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 3, "expected 3 model calls");
        assert_eq!(
            bodies[0]["tools"].as_array().unwrap().len(),
            22,
            "goal tool set: {}",
            bodies[0]["tools"]
        );
        let tools = bodies[0]["tools"].to_string();
        assert!(tools.contains("update_goal"), "{tools}");
        assert!(tools.contains("read_file"), "{tools}");
        let first = serde_json::to_string(&bodies[0]["messages"]).unwrap();
        assert!(first.contains("Ship feature"), "{first}");
        assert!(first.contains("Goal mode"), "{first}");
        assert!(
            !first.contains("/goal Ship feature"),
            "slash command must be stripped: {first}"
        );
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("Step 1 done."), "{second}");
        assert!(second.contains("Goal round 2"), "{second}");
        assert!(second.contains("Ship feature"), "{second}");
        let third = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(third.contains("Goal marked complete."), "{third}");
    }

    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let goal = &history["conversations"][0]["goal"];
    assert_eq!(goal["phase"], "complete");
    assert_eq!(goal["objective"], "Ship feature");
    assert_eq!(goal["rounds"], 2);
    assert!(goal.get("max_rounds").is_none(), "default goal should be unlimited: {goal}");
    let messages = history["conversations"][0]["messages"].as_array().unwrap();
    let continuation = messages
        .iter()
        .find(|message| message["goal_round"] == 2)
        .expect("goal continuation user message should be marked with goal_round");
    assert_eq!(continuation["role"], "user");
    assert!(continuation["content"]
        .as_str()
        .unwrap_or("")
        .contains("Goal round 2"));

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        bodies.lock().await.len(),
        3,
        "goal completion must stop auto-continue"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_goal_pause_resume_stop_or_round_limit() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_goal_pause_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let release = Arc::new(tokio::sync::Notify::new());
    let release_srv = release.clone();
    let server = tokio::spawn(async move {
        let mut call_index = 0usize;
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                let idx = call_index;
                call_index += 1;
                idx
            };
            let sse = if index == 0 {
                release_srv.notified().await;
                sse_text("Never delivered.")
            } else if index == 1 {
                sse_tool_call("goal_call_1", "update_goal", r#"{"action":"complete"}"#)
            } else {
                sse_text("Goal complete after resume.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = start_agent_host(addr, &root, json!({})).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal Ship feature" }
    }))
    .await;
    // Reply to the API-key lookup so the first model request reaches the mock server.
    host.wait_for_request("winc/getSecret").await;
    timeout(Duration::from_secs(10), async {
        loop {
            if !bodies.lock().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("timed out waiting for first goal request");

    // Safe goal control commands are handled even while the turn is streaming.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal pause" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal paused.")
            && text.contains("goal_card")
            && text.contains("Phase: Paused")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal resume" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal resumed.")
            && text.contains("goal_card")
            && text.contains("Phase: Active")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal (active): Ship feature — round 1")
    })
    .await;
    assert_eq!(
        bodies.lock().await.len(),
        1,
        "goal control commands during streaming must not start another request"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "stop" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Stopped — goal paused.")
            && text.contains("goal_card")
            && text.contains("Phase: Paused")
    })
    .await;
    {
        let history: Value =
            serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
        assert_eq!(history["conversations"][0]["goal"]["phase"], "paused");
        assert_eq!(history["conversations"][0]["goal"]["rounds"], 1);
    }
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(bodies.lock().await.len(), 1, "paused goal must not continue");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal (paused): Ship feature")
            && text.contains("round 1")
            && !text.contains("round 1/")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal max 1024" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal round limit set to 1024.")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal (paused): Ship feature")
            && text.contains("round 1/1024")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal max off" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal round limit disabled (unlimited).")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal pause" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal paused.")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal edit Ship the feature" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal updated.")
            && text.contains("Ship the feature")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "/goal resume" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Goal resumed.")
    })
    .await;

    let final_render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Goal complete after resume.")
                && text.contains("goal_card")
                && text.contains("Phase: Complete")
        })
        .await;
    assert!(
        final_render.to_string().contains("Ship the feature"),
        "{final_render}"
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(
            bodies.len(),
            3,
            "expected 3 mock requests (aborted + 2 resumed)"
        );
        let resumed = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(resumed.contains("Goal round 2 —"), "{resumed}");
        assert!(resumed.contains("Ship the feature"), "{resumed}");
        let tools = bodies[1]["tools"].to_string();
        assert!(tools.contains("update_goal"), "{tools}");
        let final_step = serde_json::to_string(&bodies[2]["messages"]).unwrap();
        assert!(final_step.contains("Goal marked complete."), "{final_step}");
    }
    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    assert_eq!(history["conversations"][0]["goal"]["phase"], "complete");
    assert_eq!(
        history["conversations"][0]["goal"]["objective"],
        "Ship the feature"
    );
    assert_eq!(history["conversations"][0]["goal"]["rounds"], 2);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(bodies.lock().await.len(), 3);

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(&root);
}
