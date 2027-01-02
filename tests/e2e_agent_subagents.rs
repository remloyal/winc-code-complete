//! End-to-end tests for default-agent subagent cards: progress steps, named persistent
//! sessions, per-task cancel and Stop cancellation.

use std::fs;
use std::net::SocketAddr;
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
}

impl HostClient {
    async fn spawn(history_path: &PathBuf) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        let _ = fs::remove_file(&settings_path);
        let _ = fs::remove_file(&embeddings_path);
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
        let mut child = command.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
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
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        let result = Self::reply_for(method);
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

    fn reply_for(method: &str) -> Value {
        match method {
            "winc/getSecret" => json!({ "value": null }),
            "winc/lspServers" => json!({
                "servers": [{ "name": "rust-analyzer", "encoding": "utf-8" }]
            }),
            "winc/getSymbols" => json!({ "symbols": [] }),
            "winc/lspRequest" => json!({ "result": [] }),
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

#[derive(Default)]
struct MockState {
    bodies: Vec<Value>,
    parent_calls: usize,
    subagent_calls: usize,
}

fn is_subagent_body(body: &Value) -> bool {
    let Some(tools) = body.get("tools").and_then(Value::as_array) else {
        return false;
    };
    !tools.is_empty()
        && tools.iter().all(|tool| {
            matches!(
                tool.pointer("/function/name").and_then(Value::as_str),
                Some("read_file" | "list_dir" | "grep_search" | "file_glob")
            )
        })
}

enum Reply {
    Sse(String),
    Slow(String, Duration),
}

async fn spawn_mock_server(
    reply: impl Fn(bool, usize) -> Reply + Send + Sync + 'static,
) -> (
    SocketAddr,
    Arc<Mutex<MockState>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(MockState::default()));
    let state_srv = state.clone();
    let reply = Arc::new(reply);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let state = state_srv.clone();
            let reply = reply.clone();
            tokio::spawn(async move {
                let Some(body) = read_http_request(&mut socket).await else {
                    return;
                };
                let subagent = is_subagent_body(&body);
                let index = {
                    let mut guard = state.lock().await;
                    guard.bodies.push(body);
                    if subagent {
                        guard.subagent_calls += 1;
                        guard.subagent_calls - 1
                    } else {
                        guard.parent_calls += 1;
                        guard.parent_calls - 1
                    }
                };
                let sse = match reply(subagent, index) {
                    Reply::Sse(sse) => sse,
                    Reply::Slow(sse, delay) => {
                        tokio::time::sleep(delay).await;
                        sse
                    }
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (addr, state, server)
}

async fn start_agent_host(addr: SocketAddr, root: &Path) -> HostClient {
    let history_path = root.join("chat-history.json");
    let mut host = HostClient::spawn(&history_path).await;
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
    host
}

async fn finish_host(mut host: HostClient, server: tokio::task::JoinHandle<()>, root: &Path) {
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = fs::remove_dir_all(root);
}

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_agent_subagents_{tag}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    root
}

#[tokio::test]
async fn e2e_agent_subagent_cards_progress_and_named_sessions() {
    let root = temp_root("flow");
    let history_path = root.join("chat-history.json");
    let (addr, state, server) = spawn_mock_server(|subagent, index| {
        let sse = if subagent {
            match index {
                0 => sse_tool_call("sub_read_1", "read_file", r#"{"path":"src/main.rs"}"#),
                1 => sse_text("subagent result"),
                _ => sse_text("second subagent result"),
            }
        } else {
            match index {
                0 => sse_tool_call(
                    "call_1",
                    "spawn_subagent",
                    r#"{"task":"Inspect main","session":"worker"}"#,
                ),
                1 => sse_tool_call(
                    "call_2",
                    "spawn_subagent",
                    r#"{"task":"Continue worker","session":"worker"}"#,
                ),
                _ => sse_text("parent done"),
            }
        };
        Reply::Sse(sse)
    })
    .await;

    let mut host = start_agent_host(addr, &root).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Research the codebase" }
    }))
    .await;

    let done = host
        .wait_for(|msg| {
            if msg.get("method").and_then(Value::as_str) != Some("winc/render")
                || msg["params"]["page"] != "chat"
            {
                return false;
            }
            let text = msg.to_string();
            text.contains("parent done")
                && text.contains("Subagents (2)")
                && text.contains("subagent_detail:1")
                && text.contains("subagent_detail:2")
        })
        .await;
    let done_text = done.to_string();
    assert!(
        done_text.contains("Done · session worker · Inspect main"),
        "{done_text}"
    );
    assert!(
        done_text.contains("Done · session worker · Continue worker"),
        "{done_text}"
    );
    assert!(!done_text.contains("subagent_cancel:"), "{done_text}");

    // Expand the first task card: steps and output are visible and bounded.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "subagent_detail:1" }
    }))
    .await;
    let expanded = host
        .wait_for(|msg| {
            if msg.get("method").and_then(Value::as_str) != Some("winc/render")
                || msg["params"]["page"] != "chat"
            {
                return false;
            }
            let text = msg.to_string();
            text.contains("\"id\":\"subagent_answer:1\"")
                && text.contains("step 1: model call")
                && text.contains("step 2: read_file src/main.rs")
                && text.contains("subagent result")
                && text.contains("Hide")
        })
        .await;
    let expanded_text = expanded.to_string();
    assert!(expanded_text.contains("Steps"), "{expanded_text}");
    assert!(expanded_text.contains("Output"), "{expanded_text}");

    // Persisted conversation history contains cards and the named session messages.
    let history: Value = serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let history_text = history.to_string();
    assert!(
        history_text.contains("\"subagent_tasks\""),
        "{history_text}"
    );
    assert!(
        history_text.contains("\"subagent_sessions\""),
        "{history_text}"
    );
    let conv = history["conversations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|conv| conv["messages"].to_string().contains("parent done"))
        .expect("conversation with parent done");
    let tasks = conv["subagent_tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2, "{tasks:?}");
    assert_eq!(tasks[0]["session"], "worker");
    assert_eq!(tasks[0]["status"], "done");
    assert_eq!(tasks[0]["text"], "subagent result");
    assert_eq!(tasks[1]["session"], "worker");
    assert_eq!(tasks[1]["status"], "done");
    assert_eq!(tasks[1]["text"], "second subagent result");
    assert!(tasks[0]["steps"].as_array().unwrap().iter().any(|step| step
        .as_str()
        .is_some_and(|s| s.contains("read_file src/main.rs"))));
    let sessions = conv["subagent_sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    assert_eq!(sessions[0]["name"], "worker");
    let session_dump = sessions[0]["messages"].to_string();
    assert!(session_dump.contains("Inspect main"), "{session_dump}");
    assert!(session_dump.contains("subagent result"), "{session_dump}");
    assert!(session_dump.contains("Continue worker"), "{session_dump}");
    assert!(
        session_dump.contains("second subagent result"),
        "{session_dump}"
    );

    // Verify model requests: 21 parent tools, subagent result returned to parent, and the
    // second named-session invocation received the earlier subagent conversation.
    let bodies = {
        let guard = state.lock().await;
        guard.bodies.clone()
    };
    let parent_bodies: Vec<&Value> = bodies.iter().filter(|b| !is_subagent_body(b)).collect();
    assert_eq!(parent_bodies.len(), 3, "expected 3 parent model calls");
    for body in &parent_bodies {
        assert_eq!(body["tools"].as_array().unwrap().len(), 21);
        assert!(body["tools"].to_string().contains("spawn_subagent"));
    }
    let second_parent = serde_json::to_string(&parent_bodies[1]["messages"]).unwrap();
    assert!(
        second_parent.contains("subagent result"),
        "parent did not receive subagent result: {second_parent}"
    );
    let subagent_bodies: Vec<&Value> = bodies.iter().filter(|b| is_subagent_body(b)).collect();
    assert_eq!(
        subagent_bodies.len(),
        3,
        "expected 3 subagent model calls (read_file round, first answer, second session)"
    );
    let first_subagent = serde_json::to_string(&subagent_bodies[1]["messages"]).unwrap();
    assert!(!first_subagent.contains("Continue worker"));
    let second_subagent = serde_json::to_string(&subagent_bodies[2]["messages"]).unwrap();
    assert!(
        second_subagent.contains("Inspect main"),
        "named session missing earlier task: {second_subagent}"
    );
    assert!(
        second_subagent.contains("subagent result"),
        "named session missing earlier result: {second_subagent}"
    );
    assert!(second_subagent.contains("Continue worker"));

    finish_host(host, server, &root).await;
}

#[tokio::test]
async fn e2e_agent_subagent_cancel_action_returns_tool_error() {
    let root = temp_root("cancel");
    let history_path = root.join("chat-history.json");
    let (addr, state, server) = spawn_mock_server(|subagent, index| {
        if subagent {
            return Reply::Slow(sse_text("late subagent result"), Duration::from_secs(30));
        }
        let sse = if index == 0 {
            sse_tool_call(
                "call_1",
                "spawn_subagent",
                r#"{"task":"Slow task","session":"slow"}"#,
            )
        } else {
            sse_text("parent handled cancel")
        };
        Reply::Sse(sse)
    })
    .await;

    let mut host = start_agent_host(addr, &root).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Run slow subagent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("subagent_cancel:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "subagent_detail:1" }
    }))
    .await;
    // Wait until the subagent is actually waiting on the slow model response.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("step 1: model call")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "subagent_cancel:1" }
    }))
    .await;
    let done = host
        .wait_for(|msg| {
            if msg.get("method").and_then(Value::as_str) != Some("winc/render")
                || msg["params"]["page"] != "chat"
            {
                return false;
            }
            let text = msg.to_string();
            text.contains("parent handled cancel") && text.contains("Cancelled")
        })
        .await;
    let done_text = done.to_string();
    assert!(
        done_text.contains("Cancelled · session slow · Slow task"),
        "{done_text}"
    );
    assert!(!done_text.contains("subagent_cancel:1"), "{done_text}");
    assert!(done_text.contains("cancelled by user"), "{done_text}");

    let bodies = {
        let guard = state.lock().await;
        guard.bodies.clone()
    };
    let parent_bodies: Vec<&Value> = bodies.iter().filter(|b| !is_subagent_body(b)).collect();
    assert_eq!(parent_bodies.len(), 2, "parent should resume after cancel");
    let second_parent = serde_json::to_string(&parent_bodies[1]["messages"]).unwrap();
    assert!(
        second_parent.contains("Error: subagent cancelled by user."),
        "cancel tool result missing: {second_parent}"
    );

    let history: Value = serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let tasks = history["conversations"][0]["subagent_tasks"]
        .as_array()
        .expect("persisted subagent_tasks");
    assert_eq!(tasks[0]["status"], "cancelled", "{tasks:?}");
    assert_eq!(tasks[0]["session"], "slow");

    finish_host(host, server, &root).await;
}

#[tokio::test]
async fn e2e_agent_stop_cancels_running_subagents() {
    let root = temp_root("stop");
    let history_path = root.join("chat-history.json");
    let (addr, state, server) = spawn_mock_server(|subagent, index| {
        if subagent {
            return Reply::Slow(sse_text("late subagent result"), Duration::from_secs(30));
        }
        let sse = if index == 0 {
            sse_tool_call(
                "call_1",
                "spawn_subagent",
                r#"{"task":"Stoppable task","session":"stoppy"}"#,
            )
        } else {
            sse_text("should not be requested")
        };
        Reply::Sse(sse)
    })
    .await;

    let mut host = start_agent_host(addr, &root).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Start stoppable subagent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("subagent_cancel:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "subagent_detail:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("step 1: model call")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "stop" }
    }))
    .await;
    let stopped = host
        .wait_for(|msg| {
            if msg.get("method").and_then(Value::as_str) != Some("winc/render")
                || msg["params"]["page"] != "chat"
            {
                return false;
            }
            let text = msg.to_string();
            text.contains("Stopped.") && text.contains("Cancelled")
        })
        .await;
    let stopped_text = stopped.to_string();
    assert!(
        stopped_text.contains("Cancelled · session stoppy · Stoppable task"),
        "{stopped_text}"
    );

    tokio::time::sleep(Duration::from_millis(150)).await;
    {
        let guard = state.lock().await;
        assert_eq!(
            guard.parent_calls, 1,
            "Stop must not resume the parent turn"
        );
        assert!(
            guard.subagent_calls <= 1,
            "subagent should have been aborted"
        );
    }

    let history: Value = serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let tasks = history["conversations"][0]["subagent_tasks"]
        .as_array()
        .expect("persisted subagent_tasks");
    assert_eq!(tasks[0]["status"], "cancelled", "{tasks:?}");

    finish_host(host, server, &root).await;
}
