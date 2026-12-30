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
        let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", history_path)
            .spawn()
            .expect("spawn plugin");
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

    async fn send(&mut self, msg: Value) {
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
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/lspServers" => json!({ "servers": [] }),
                            "winc/writeFile" => Value::Null,
                            "winc/run" => json!({
                                "code": 0,
                                "stdout": "ok\n",
                                "stderr": "",
                                "stdoutTruncated": false,
                                "stderrTruncated": false,
                                "timedOut": false
                            }),
                            "winc/keepChanges" | "winc/rejectChanges" => Value::Null,
                            _ => Value::Null,
                        };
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
            "plugin": "dev.winc-complete",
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
        assert_eq!(bodies[0]["tools"].as_array().unwrap().len(), 7);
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
            "plugin": "dev.winc-complete",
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
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;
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
