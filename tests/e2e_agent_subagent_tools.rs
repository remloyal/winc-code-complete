//! End-to-end tests for subagent tool capabilities: parallel spawning, workspace writes with
//! one parent approval, workspace delete/move review entries, MCP tools, and role/model overrides.

use std::fs;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Barrier, Mutex};
use tokio::time::timeout;

/// Converts plugin `abs` paths (`//?/C:/...` on Windows) into plain OS paths.
fn disk_path(raw: &str) -> PathBuf {
    let mut s = raw.to_owned();
    if let Some(rest) = s.strip_prefix("//?/").or_else(|| s.strip_prefix(r"\\?\")) {
        s = rest.to_owned();
    }
    #[cfg(windows)]
    {
        s = s.replace('/', "\\");
    }
    PathBuf::from(s)
}

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    requests: Vec<Value>,
}

impl HostClient {
    async fn spawn(history_path: &Path, ws: &Path) -> Self {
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
        let _ = ws;
        let mut child = command.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            requests: Vec::new(),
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
        let result = timeout(Duration::from_secs(20), async {
            loop {
                let Some(msg) = self.read_frame().await else {
                    panic!("plugin closed stdout early; recent: {recent:#?}");
                };
                recent.push(msg.to_string());
                if recent.len() > 8 {
                    recent.remove(0);
                }
                if msg.get("id").is_some_and(|v| !v.is_null()) {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        let method = method.to_owned();
                        self.requests.push(msg.clone());
                        let result = Self::reply_for(&method, &msg);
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
            "winc/writeFile" => {
                if let (Some(raw_path), Some(text)) = (
                    msg["params"]["path"].as_str(),
                    msg["params"]["text"].as_str(),
                ) {
                    let path = disk_path(raw_path);
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let _ = fs::write(&path, text);
                }
                Value::Null
            }
            "winc/getSecret" => json!({ "value": null }),
            "winc/lspServers" => json!({ "servers": [] }),
            "winc/getSymbols" => json!({ "symbols": [] }),
            "winc/lspRequest" => json!({ "result": [] }),
            "winc/runCommand" => json!({ "ran": true }),
            "winc/openTerminal" => json!({ "id": 12 }),
            "winc/terminalOutput" => json!({
                "output": "",
                "truncated": false,
                "exitStatus": 0
            }),
            "winc/showDiff" | "winc/showPage" | "winc/keepChanges" | "winc/rejectChanges"
            | "winc/sendKeys" | "winc/reveal" => Value::Null,
            _ => Value::Null,
        }
    }

    async fn activate(&mut self, id: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 42, "id": id }
        }))
        .await;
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

fn sse_tool_calls(calls: &[(&str, &str, &str)]) -> String {
    let first_calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, (id, name, _))| {
            json!({
                "index": index,
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": "" }
            })
        })
        .collect();
    let second_calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(index, (_, _, args))| {
            json!({
                "index": index,
                "function": { "arguments": args }
            })
        })
        .collect();
    let first = json!({ "choices": [{ "delta": { "tool_calls": first_calls } }] });
    let second = json!({ "choices": [{ "delta": { "tool_calls": second_calls } }] });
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

fn is_parent_body(body: &Value) -> bool {
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|tool| {
                tool.pointer("/function/name").and_then(Value::as_str) == Some("spawn_subagent")
            })
        })
}

async fn spawn_mock_server<F, Fut>(
    handler: F,
) -> (
    SocketAddr,
    Arc<Mutex<MockState>>,
    tokio::task::JoinHandle<()>,
)
where
    F: Fn(bool, usize, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(MockState::default()));
    let state_srv = state.clone();
    let handler = Arc::new(handler);
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let state = state_srv.clone();
            let handler = handler.clone();
            tokio::spawn(async move {
                let Some(body) = read_http_request(&mut socket).await else {
                    return;
                };
                let subagent = !is_parent_body(&body);
                let index = {
                    let mut guard = state.lock().await;
                    guard.bodies.push(body.clone());
                    if subagent {
                        guard.subagent_calls += 1;
                        guard.subagent_calls - 1
                    } else {
                        guard.parent_calls += 1;
                        guard.parent_calls - 1
                    }
                };
                let sse = handler(subagent, index, body).await;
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

async fn init_host(addr: SocketAddr, root: &Path) -> (HostClient, PathBuf) {
    let ws = root.join("ws");
    let state = root.join("state");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&state).unwrap();
    let history_path = state.join("chat-history.json");
    let mut host = HostClient::spawn(&history_path, &ws).await;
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
            "workspace": { "path": ws.to_string_lossy() },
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
    host.activate("mode").await;
    host.activate("mode_set:agent").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;
    (host, ws)
}

async fn submit(host: &mut HostClient, value: &str) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": value }
    }))
    .await;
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
        "winc_complete_subagent_tools_{tag}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

#[tokio::test]
async fn e2e_subagent_parallel_spawn_runs_concurrently() {
    let root = temp_root("parallel");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let concurrent = Arc::new(AtomicBool::new(false));
    let concurrent_outer = concurrent.clone();
    let (addr, state, server) = spawn_mock_server(move |subagent, index, body| {
        let barrier = barrier.clone();
        let concurrent = concurrent.clone();
        async move {
            if subagent {
                let sampled = tokio::time::timeout(Duration::from_secs(3), barrier.wait())
                    .await
                    .is_ok();
                if sampled {
                    concurrent.store(true, Ordering::SeqCst);
                }
                let text = body["messages"].to_string();
                let label = if text.contains("Task A") {
                    "result A"
                } else {
                    "result B"
                };
                sse_text(label)
            } else if index == 0 {
                sse_tool_calls(&[
                    (
                        "call_a",
                        "spawn_subagent",
                        r#"{"task":"Task A","session":"a"}"#,
                    ),
                    (
                        "call_b",
                        "spawn_subagent",
                        r#"{"task":"Task B","session":"b"}"#,
                    ),
                ])
            } else {
                sse_text("both subagents done")
            }
        }
    })
    .await;

    let (mut host, _ws) = init_host(addr, &root).await;
    submit(&mut host, "Run two subagents").await;
    let final_render = host
        .wait_for(|msg| {
            if msg.get("method").and_then(Value::as_str) != Some("winc/render")
                || msg["params"]["page"] != "chat"
            {
                return false;
            }
            let text = msg.to_string();
            text.contains("both subagents done")
                && text.contains("Subagents (2)")
                && text.contains("Done · session a · Task A")
                && text.contains("Done · session b · Task B")
        })
        .await;
    assert!(
        concurrent_outer.load(Ordering::SeqCst),
        "subagent model requests did not overlap"
    );
    let final_text = final_render.to_string();
    assert!(!final_text.contains("tool_allow"), "{final_text}");
    {
        let guard = state.lock().await;
        assert_eq!(guard.subagent_calls, 2, "expected 2 subagent requests");
        let parents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| is_parent_body(body))
            .collect();
        assert_eq!(parents.len(), 2, "expected 2 parent model calls");
        let second = parents[1]["messages"].as_array().unwrap();
        let tools: Vec<&Value> = second.iter().filter(|m| m["role"] == "tool").collect();
        assert_eq!(
            tools.len(),
            2,
            "both subagent results returned: {second:#?}"
        );
        let combined = serde_json::to_string(&tools).unwrap();
        assert!(combined.contains("result A"), "{combined}");
        assert!(combined.contains("result B"), "{combined}");
    }

    finish_host(host, server, &root).await;
}

#[tokio::test]
async fn e2e_subagent_workspace_writes_require_approval_and_stage_review() {
    let root = temp_root("workspace");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::write(ws.join("src/main.rs"), "fn main() {\n    hi();\n}\n").unwrap();
    let (addr, state, server) = spawn_mock_server(|subagent, index, _body| async move {
        if subagent {
            match index {
                0 => sse_tool_call(
                    "sub_edit",
                    "edit_file",
                    r#"{"path":"src/main.rs","old_string":"hi();","new_string":"hello();"}"#,
                ),
                1 => sse_tool_call(
                    "sub_create",
                    "create_file",
                    r#"{"path":"src/notes.txt","content":"subagent notes\n"}"#,
                ),
                _ => sse_text("workspace subagent done"),
            }
        } else {
            match index {
                0 => sse_tool_call(
                    "call_ws",
                    "spawn_subagent",
                    r#"{"task":"Update files","mode":"workspace","role":"implementer"}"#,
                ),
                _ => sse_text("parent workspace done"),
            }
        }
    })
    .await;

    let (mut host, ws) = init_host(addr, &root).await;
    submit(&mut host, "Update files with a workspace subagent").await;

    let approval = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("tool_allow")
                && text.contains("workspace subagent")
                && text.contains("mode: workspace")
        })
        .await;
    let approval_text = approval.to_string();
    assert!(
        approval_text.contains("role: implementer"),
        "{approval_text}"
    );
    assert!(
        approval_text.contains(
            "Warning: this workspace subagent can edit, create, delete and move workspace files"
        ),
        "{approval_text}"
    );
    assert!(
        approval_text.contains("without further per-action approval cards"),
        "{approval_text}"
    );

    host.activate("tool_allow").await;
    let final_render = host
        .wait_for(|msg| {
            if msg.get("method").and_then(Value::as_str) != Some("winc/render")
                || msg["params"]["page"] != "chat"
            {
                return false;
            }
            let text = msg.to_string();
            text.contains("parent workspace done")
                && text.contains("Done · implementer · workspace · Update files")
                && text.contains("agent_keep")
                && text.contains("edit_undo_file:0")
                && text.contains("edit_undo_file:1")
                && text.contains("Added · src/notes.txt")
        })
        .await;
    let _ = final_render;

    let writes: Vec<&Value> = host
        .requests
        .iter()
        .filter(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .collect();
    assert_eq!(
        writes.len(),
        2,
        "expected two writeFile requests: {writes:?}"
    );
    assert!(
        writes.iter().any(|r| r["params"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("src/main.rs"))
            && r["params"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("hello();"))),
        "{writes:?}"
    );
    assert!(
        writes.iter().any(|r| r["params"]["path"]
            .as_str()
            .is_some_and(|p| p.ends_with("src/notes.txt"))
            && r["params"]["text"]
                .as_str()
                .is_some_and(|t| t.contains("subagent notes"))),
        "{writes:?}"
    );
    assert_eq!(
        fs::read_to_string(ws.join("src/main.rs")).unwrap(),
        "fn main() {\n    hello();\n}\n"
    );
    assert_eq!(
        fs::read_to_string(ws.join("src/notes.txt")).unwrap(),
        "subagent notes\n"
    );

    {
        let guard = state.lock().await;
        let parents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| is_parent_body(body))
            .collect();
        assert_eq!(parents.len(), 2, "expected 2 parent model calls");
        let second_parent = serde_json::to_string(&parents[1]["messages"]).unwrap();
        assert!(
            second_parent.contains("workspace subagent done"),
            "{second_parent}"
        );
        let subagents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| !is_parent_body(body))
            .collect();
        assert_eq!(subagents.len(), 3, "expected 3 subagent model rounds");
        let names: Vec<&str> = subagents[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
            .collect();
        for expected in [
            "read_file",
            "list_dir",
            "grep_search",
            "file_glob",
            "edit_file",
            "create_file",
            "delete_file",
            "move_file",
        ] {
            assert!(names.contains(&expected), "missing {expected}: {names:?}");
        }
        assert!(!names.contains(&"apply_patch"), "{names:?}");
        assert!(!names.contains(&"run_command"), "{names:?}");
        assert!(!names.contains(&"spawn_subagent"), "{names:?}");
        let second_subagent = serde_json::to_string(&subagents[1]["messages"]).unwrap();
        assert!(
            second_subagent.contains("Edited src/main.rs"),
            "{second_subagent}"
        );
        let third_subagent = serde_json::to_string(&subagents[2]["messages"]).unwrap();
        assert!(
            third_subagent.contains("Created src/notes.txt"),
            "{third_subagent}"
        );
    }

    finish_host(host, server, &root).await;
}

#[tokio::test]
async fn e2e_subagent_workspace_delete_and_move_record_review() {
    let root = temp_root("delete_move");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("obsolete.txt"), "bye\n").unwrap();
    fs::write(ws.join("from.txt"), "from content\n").unwrap();
    let (addr, state, server) = spawn_mock_server(|subagent, index, _body| async move {
        if subagent {
            match index {
                0 => sse_tool_call("sub_del", "delete_file", r#"{"path":"obsolete.txt"}"#),
                1 => sse_tool_call(
                    "sub_move",
                    "move_file",
                    r#"{"path":"from.txt","to":"moved/from.txt"}"#,
                ),
                _ => sse_text("cleanup subagent done"),
            }
        } else {
            match index {
                0 => sse_tool_call(
                    "call_ws",
                    "spawn_subagent",
                    r#"{"task":"Clean files","mode":"workspace"}"#,
                ),
                _ => sse_text("parent cleanup done"),
            }
        }
    })
    .await;

    let (mut host, ws) = init_host(addr, &root).await;
    submit(&mut host, "Clean workspace files with a subagent").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("tool_allow")
            && text.contains("workspace subagent")
    })
    .await;
    host.activate("tool_allow").await;
    host.wait_for(|msg| {
        if msg.get("method").and_then(Value::as_str) != Some("winc/render")
            || msg["params"]["page"] != "chat"
        {
            return false;
        }
        let text = msg.to_string();
        text.contains("parent cleanup done")
            && text.contains("Done · workspace · Clean files")
            && text.contains("Deleted · obsolete.txt")
            && text.contains("Moved from.txt -> moved/from.txt")
            && text.contains("agent_keep")
            && text.contains("edit_undo_file:1")
    })
    .await;

    assert!(!ws.join("obsolete.txt").exists());
    assert!(!ws.join("from.txt").exists());
    assert_eq!(
        fs::read_to_string(ws.join("moved/from.txt")).unwrap(),
        "from content\n"
    );
    {
        let guard = state.lock().await;
        let subagents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| !is_parent_body(body))
            .collect();
        assert_eq!(subagents.len(), 3, "expected 3 subagent model rounds");
        let third = serde_json::to_string(&subagents[2]["messages"]).unwrap();
        assert!(third.contains("Deleted obsolete.txt"), "{third}");
        assert!(
            third.contains("Moved from.txt -> moved/from.txt"),
            "{third}"
        );
    }

    finish_host(host, server, &root).await;
}

#[tokio::test]
async fn e2e_subagent_workspace_mcp_tool() {
    let root = temp_root("mcp");
    let ws = root.join("ws");
    let state_dir = root.join("state");
    fs::create_dir_all(ws.join(".winc-complete")).unwrap();
    fs::create_dir_all(&state_dir).unwrap();
    let mcp_log = state_dir.join("mcp-mock.log");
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
        ws.join(".winc-complete/mcp.json"),
        serde_json::to_string_pretty(&mcp_config).unwrap(),
    )
    .unwrap();
    let (addr, state, server) = spawn_mock_server(|subagent, index, _body| async move {
        if subagent {
            match index {
                0 => sse_tool_call("sub_mcp", "mcp__mock__echo", r#"{"text":"hello subagent"}"#),
                _ => sse_text("mcp subagent done"),
            }
        } else {
            match index {
                0 => sse_tool_call(
                    "call_ws",
                    "spawn_subagent",
                    r#"{"task":"Call echo","mode":"workspace"}"#,
                ),
                _ => sse_text("parent mcp done"),
            }
        }
    })
    .await;

    let (mut host, _ws) = init_host(addr, &root).await;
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

    submit(&mut host, "Use the echo MCP tool through a subagent").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("tool_allow")
            && text.contains("workspace subagent")
    })
    .await;
    host.activate("tool_allow").await;
    host.wait_for(|msg| {
        if msg.get("method").and_then(Value::as_str) != Some("winc/render")
            || msg["params"]["page"] != "chat"
        {
            return false;
        }
        let text = msg.to_string();
        text.contains("parent mcp done")
            && text.contains("Done · workspace · Call echo")
            && text.contains("subagent_detail:1")
    })
    .await;

    host.activate("subagent_detail:1").await;
    host.wait_for(|msg| {
        if msg.get("method").and_then(Value::as_str) != Some("winc/render")
            || msg["params"]["page"] != "chat"
        {
            return false;
        }
        let text = msg.to_string();
        text.contains("MCP mcp__mock__echo") && text.contains("mcp subagent done")
    })
    .await;

    {
        let guard = state.lock().await;
        let subagents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| !is_parent_body(body))
            .collect();
        assert_eq!(subagents.len(), 2, "expected 2 subagent model rounds");
        let tools = subagents[0]["tools"].to_string();
        assert!(tools.contains("mcp__mock__echo"), "{tools}");
        let second = serde_json::to_string(&subagents[1]["messages"]).unwrap();
        assert!(
            second.contains("echo: hello subagent"),
            "MCP result missing from subagent messages: {second}"
        );
    }
    let log = fs::read_to_string(&mcp_log).unwrap();
    assert!(
        log.contains("method=tools/call") && log.contains("\"name\":\"echo\""),
        "{log}"
    );

    finish_host(host, server, &root).await;
}

#[tokio::test]
async fn e2e_subagent_role_and_model_override() {
    let root = temp_root("role_model");
    let ws = root.join("ws");
    fs::create_dir_all(&ws).unwrap();
    fs::write(ws.join("main.rs"), "fn main() {}\n").unwrap();
    let (addr, state, server) = spawn_mock_server(|subagent, index, _body| async move {
        if subagent {
            sse_text("reviewer result")
        } else if index == 0 {
            sse_tool_call(
                "call_role",
                "spawn_subagent",
                r#"{"task":"Review code","role":"reviewer","model":"alt-model"}"#,
            )
        } else {
            sse_text("parent reviewed")
        }
    })
    .await;

    let (mut host, _ws) = init_host(addr, &root).await;
    submit(&mut host, "Review the code with a reviewer subagent").await;
    host.wait_for(|msg| {
        if msg.get("method").and_then(Value::as_str) != Some("winc/render")
            || msg["params"]["page"] != "chat"
        {
            return false;
        }
        let text = msg.to_string();
        text.contains("parent reviewed")
            && text.contains("Done · reviewer · alt-model · Review code")
    })
    .await;

    {
        let guard = state.lock().await;
        let parents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| is_parent_body(body))
            .collect();
        let subagents: Vec<&Value> = guard
            .bodies
            .iter()
            .filter(|body| !is_parent_body(body))
            .collect();
        assert_eq!(parents.len(), 2, "expected 2 parent model calls");
        assert_eq!(subagents.len(), 1, "expected 1 subagent model call");
        assert_eq!(parents[0]["model"], "mock-chat");
        assert_eq!(subagents[0]["model"], "alt-model");
        let system = subagents[0]["messages"][0]["content"]
            .as_str()
            .unwrap_or("");
        assert!(system.contains("Role: reviewer"), "{system}");
        assert!(system.contains("correctness"), "{system}");
        let second_parent = serde_json::to_string(&parents[1]["messages"]).unwrap();
        assert!(second_parent.contains("reviewer result"), "{second_parent}");
        let spawn_schema = parents[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == "spawn_subagent")
            .expect("spawn_subagent schema");
        let schema = spawn_schema.to_string();
        for field in ["mode", "role", "model", "session"] {
            assert!(schema.contains(&format!("\"{field}\"")), "{schema}");
        }
        assert!(schema.contains("workspace"), "{schema}");
    }

    finish_host(host, server, &root).await;
}
