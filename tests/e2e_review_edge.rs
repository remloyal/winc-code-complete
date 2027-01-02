//! Edge-case end-to-end coverage for review tools: trash deletion + open-editor guards,
//! partial `apply_patch` behavior (blocked direct action, staged write failure), duplicate
//! path conflicts, and local slash argument schema completions (paths + options).

use std::collections::HashMap;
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

fn norm_key(raw: &str) -> String {
    raw.replace('\\', "/")
}

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    requests: Vec<Value>,
    baselines: HashMap<String, Option<String>>,
    /// When set, `winc/writeFile` for paths containing this substring returns a JSON-RPC error.
    fail_write_contains: Option<String>,
}

impl HostClient {
    async fn spawn(state_dir: &Path) -> Self {
        let history_path = state_dir.join("chat-history.json");
        let settings_path = state_dir.join("chat-panel.json");
        let embeddings_path = state_dir.join("embeddings.json");
        let mut command = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", &history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings_path)
            .env(
                "WINC_COMPLETE_MCP_USER_CONFIG",
                state_dir.join("user-mcp.json"),
            )
            .env(
                "WINC_COMPLETE_AGENT_DATA",
                state_dir.join("agent-data"),
            );
        let mut child = command.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            requests: Vec::new(),
            baselines: HashMap::new(),
            fail_write_contains: None,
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

    fn mock_write_file(&mut self, params: &Value) {
        let Some(raw_path) = params.get("path").and_then(Value::as_str) else {
            return;
        };
        let Some(text) = params.get("text").and_then(Value::as_str) else {
            return;
        };
        let key = norm_key(raw_path);
        let path = disk_path(raw_path);
        self.baselines
            .entry(key)
            .or_insert_with(|| fs::read_to_string(&path).ok());
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, text);
    }

    fn mock_reject_changes(&mut self, params: &Value) {
        let Some(paths) = params.get("paths").and_then(Value::as_array) else {
            return;
        };
        for raw in paths {
            let Some(raw_path) = raw.as_str() else {
                continue;
            };
            let key = norm_key(raw_path);
            let path = disk_path(raw_path);
            if let Some(baseline) = self.baselines.remove(&key) {
                match baseline {
                    Some(orig) => {
                        let _ = fs::write(&path, orig);
                    }
                    None => {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
        }
    }

    fn mock_keep_changes(&mut self, params: &Value) {
        if let Some(paths) = params.get("paths").and_then(Value::as_array) {
            for raw in paths {
                if let Some(raw_path) = raw.as_str() {
                    self.baselines.remove(&norm_key(raw_path));
                }
            }
        }
    }

    /// Returns the full JSON-RPC response (result or injected error) for a host request.
    fn reply_for(&mut self, method: &str, msg: &Value) -> Value {
        let id = msg["id"].clone();
        if method == "winc/writeFile" {
            let path = msg["params"]
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("");
            if self
                .fail_write_contains
                .as_deref()
                .is_some_and(|needle| norm_key(path).contains(needle))
            {
                return json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": "mock write failure" }
                });
            }
        }
        let result = match method {
            "winc/writeFile" => {
                self.mock_write_file(&msg["params"]);
                Value::Null
            }
            "winc/rejectChanges" => {
                self.mock_reject_changes(&msg["params"]);
                Value::Null
            }
            "winc/keepChanges" => {
                self.mock_keep_changes(&msg["params"]);
                Value::Null
            }
            "winc/getSecret" => json!({ "value": null }),
            "winc/lspServers" => json!({ "servers": [] }),
            "winc/getSymbols" => json!({ "symbols": [] }),
            "winc/lspRequest" => json!({ "result": [] }),
            "winc/showDiff" | "winc/showPage" | "winc/reveal" | "winc/sendKeys" => Value::Null,
            _ => Value::Null,
        };
        json!({ "jsonrpc": "2.0", "id": id, "result": result })
    }

    async fn wait_for<F>(&mut self, mut pred: F) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        let mut recent: Vec<String> = Vec::new();
        let result = timeout(Duration::from_secs(30), async {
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
                        let response = self.reply_for(&method, &msg);
                        self.send(response).await;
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

    async fn activate(&mut self, id: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 42, "id": id }
        }))
        .await;
    }

    async fn shutdown(mut self) {
        let _ = self
            .send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
            .await;
        if timeout(Duration::from_secs(3), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
            let _ = self.child.wait().await;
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

async fn spawn_mock_model(script: Vec<String>) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    tokio::spawn(async move {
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
            let sse = script
                .get(call_index)
                .cloned()
                .unwrap_or_else(|| sse_text("Done."));
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}/v1"), bodies)
}

async fn init_agent_host(root: &Path, base_url: &str) -> (HostClient, PathBuf) {
    let state_dir = root.join("_state");
    let ws = root.join("ws");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&ws).unwrap();
    let mut host = HostClient::spawn(&state_dir).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": [],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": base_url,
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

async fn wait_for_approval(host: &mut HostClient, needle: &str) -> Value {
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("tool_allow")
            && text.contains(needle)
    })
    .await
}

async fn wait_for_render_contains(host: &mut HostClient, needle: &str) -> Value {
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains(needle)
    })
    .await
}

fn find_node<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if let Some(items) = node.as_array() {
        return items.iter().find_map(|child| find_node(child, id));
    }
    let object = node.as_object()?;
    if object.get("id").and_then(Value::as_str) == Some(id) {
        return Some(node);
    }
    object
        .get("children")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|child| find_node(child, id))
}

async fn wait_for_panel_update(host: &mut HostClient, needles: &[&str]) {
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && needles.iter().all(|needle| text.contains(needle))
    })
    .await;
}

async fn wait_for_input_value(host: &mut HostClient, value: &str) -> Value {
    let value = value.to_owned();
    host.wait_for(move |msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "input")
                .is_some_and(|input| input["value"] == value.as_str())
    })
    .await
}

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_review_edge_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    root
}

#[tokio::test]
async fn e2e_open_editor_blocks_delete_and_move_until_closed() {
    let root = temp_root("open_editor");
    let script = vec![
        sse_tool_call("call_del_open", "delete_file", r#"{"path":"target.txt"}"#),
        sse_tool_call(
            "call_move_open",
            "move_file",
            r#"{"path":"target.txt","to":"moved.txt"}"#,
        ),
        sse_text("First turn done."),
        sse_tool_call("call_del_closed", "delete_file", r#"{"path":"target.txt"}"#),
        sse_text("Second turn done."),
    ];
    let (base_url, bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("target.txt"), "hello open\n").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 7,
            "revision": 1,
            "name": "target.txt",
            "path": ws.join("target.txt").to_string_lossy(),
            "language": "plaintext",
            "readOnly": false,
            "modified": false,
            "text": "hello open\n"
        }
    }))
    .await;

    submit(&mut host, "Delete target.txt").await;
    let approval = wait_for_approval(&mut host, "delete target.txt").await;
    let approval_card = find_node(&approval["params"]["nodes"], "approval_card")
        .cloned()
        .unwrap_or_else(|| approval.clone());
    assert!(
        approval_card.to_string().contains("open in the Winc editor"),
        "approval should warn about open editor: {approval_card}"
    );
    host.activate("tool_allow").await;

    // Move while still open is refused too.
    let move_approval = wait_for_approval(&mut host, "move target.txt -> moved.txt").await;
    let move_card = find_node(&move_approval["params"]["nodes"], "approval_card")
        .cloned()
        .unwrap_or_else(|| move_approval.clone());
    assert!(
        move_card.to_string().contains("open in the Winc editor"),
        "move approval should warn: {move_card}"
    );
    host.activate("tool_allow").await;
    wait_for_render_contains(&mut host, "First turn done.").await;

    assert_eq!(fs::read_to_string(ws.join("target.txt")).unwrap(), "hello open\n");
    assert!(!ws.join("moved.txt").exists());
    let first_turn = {
        let all = bodies.lock().await;
        let combined = all
            .iter()
            .map(|body| body.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        combined
    };
    assert!(
        first_turn.contains("open in the Winc editor"),
        "tool result should explain refusal: {first_turn}"
    );
    assert!(
        first_turn.contains("Error:"),
        "tool result should be an Error: {first_turn}"
    );

    // Close the tab, then the same delete succeeds (moved to trash + recorded).
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentClosed",
        "params": { "document": 7 }
    }))
    .await;
    submit(&mut host, "Delete target.txt again").await;
    let approval2 = wait_for_approval(&mut host, "delete target.txt").await;
    let approval2_card = find_node(&approval2["params"]["nodes"], "approval_card")
        .cloned()
        .unwrap_or_else(|| approval2.clone());
    assert!(
        !approval2_card.to_string().contains("open in the Winc editor"),
        "approval after close should not warn: {approval2_card}"
    );
    host.activate("tool_allow").await;

    let review = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Deleted · target.txt")
                && text.contains("edit_undo_file:0")
        })
        .await;
    assert!(review.to_string().contains("agent_keep"), "{review}");
    assert!(!ws.join("target.txt").exists());
    wait_for_render_contains(&mut host, "Second turn done.").await;
    let all_bodies = {
        let all = bodies.lock().await;
        all.iter()
            .map(|body| body.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        all_bodies.contains("moved to trash"),
        "delete result should mention trash: {all_bodies}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_patch_open_editor_delete_blocked_but_update_applied() {
    let root = temp_root("patch_mixed");
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Delete File: open_del.txt\n",
        "*** Update File: update.txt\n",
        "@@\n",
        "-v1\n",
        "+v2\n",
        "*** End Patch\n"
    );
    let script = vec![
        sse_tool_call(
            "call_patch",
            "apply_patch",
            &serde_json::to_string(&json!({ "patch": patch })).unwrap(),
        ),
        sse_text("Patch handled."),
    ];
    let (base_url, bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("open_del.txt"), "keep me\n").unwrap();
    fs::write(ws.join("update.txt"), "v1\n").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 5,
            "revision": 1,
            "name": "open_del.txt",
            "path": ws.join("open_del.txt").to_string_lossy(),
            "language": "plaintext",
            "readOnly": false,
            "modified": false,
            "text": "keep me\n"
        }
    }))
    .await;

    submit(&mut host, "Apply mixed patch").await;
    wait_for_approval(&mut host, "open_del.txt").await;
    host.activate("tool_allow").await;

    let final_render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Patch handled.")
                && text.contains("edit_undo_file:0")
        })
        .await;
    let render_text = final_render.to_string();
    assert!(render_text.contains("update.txt"), "{render_text}");
    assert!(!render_text.contains("Deleted · open_del.txt"), "{render_text}");
    assert!(!render_text.contains("edit_undo_file:1"), "{render_text}");

    assert_eq!(fs::read_to_string(ws.join("open_del.txt")).unwrap(), "keep me\n");
    assert_eq!(fs::read_to_string(ws.join("update.txt")).unwrap(), "v2\n");
    let tool_turn = {
        let all = bodies.lock().await;
        all.get(1).map(|body| body.to_string()).unwrap_or_default()
    };
    assert!(
        tool_turn.contains("open_del.txt is open in the Winc editor"),
        "should report blocked delete: {tool_turn}"
    );
    assert!(tool_turn.contains("Patched update.txt"), "{tool_turn}");

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_patch_staged_write_failure_records_only_successful_files() {
    let root = temp_root("patch_stage_fail");
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Update File: good.txt\n",
        "@@\n",
        "-old good\n",
        "+new good\n",
        "*** Update File: bad.txt\n",
        "@@\n",
        "-old bad\n",
        "+new bad\n",
        "*** End Patch\n"
    );
    let script = vec![
        sse_tool_call(
            "call_patch",
            "apply_patch",
            &serde_json::to_string(&json!({ "patch": patch })).unwrap(),
        ),
        sse_text("Patch partial done."),
    ];
    let (base_url, bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("good.txt"), "old good\n").unwrap();
    fs::write(ws.join("bad.txt"), "old bad\n").unwrap();
    host.fail_write_contains = Some("bad.txt".to_owned());

    submit(&mut host, "Apply two-file patch").await;
    wait_for_approval(&mut host, "good.txt").await;
    host.activate("tool_allow").await;

    let final_render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Patch partial done.")
                && text.contains("edit_undo_file:0")
        })
        .await;
    let render_text = final_render.to_string();
    assert!(render_text.contains("good.txt"), "{render_text}");
    assert!(!render_text.contains("edit_undo_file:1"), "{render_text}");
    assert_eq!(fs::read_to_string(ws.join("good.txt")).unwrap(), "new good\n");
    assert_eq!(fs::read_to_string(ws.join("bad.txt")).unwrap(), "old bad\n");

    let tool_turn = {
        let all = bodies.lock().await;
        all.get(1).map(|body| body.to_string()).unwrap_or_default()
    };
    assert!(tool_turn.contains("Patched good.txt"), "{tool_turn}");
    assert!(
        tool_turn.contains("failed to write bad.txt") && tool_turn.contains("mock write failure"),
        "{tool_turn}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_patch_rejects_aliased_duplicate_paths_without_changes() {
    let root = temp_root("patch_dup");
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Delete File: dup.txt\n",
        "*** Update File: ./dup.txt\n",
        "@@\n",
        "-old dup\n",
        "+new dup\n",
        "*** End Patch\n"
    );
    let script = vec![
        sse_tool_call(
            "call_patch",
            "apply_patch",
            &serde_json::to_string(&json!({ "patch": patch })).unwrap(),
        ),
        sse_text("Duplicate patch done."),
    ];
    let (base_url, bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("dup.txt"), "old dup\n").unwrap();

    submit(&mut host, "Apply duplicate patch").await;
    wait_for_approval(&mut host, "dup.txt").await;
    host.activate("tool_allow").await;
    let final_render = wait_for_render_contains(&mut host, "Duplicate patch done.").await;

    assert_eq!(fs::read_to_string(ws.join("dup.txt")).unwrap(), "old dup\n");
    let tool_turn = {
        let all = bodies.lock().await;
        all.get(1).map(|body| body.to_string()).unwrap_or_default()
    };
    assert!(
        tool_turn.contains("duplicate file path in patch"),
        "{tool_turn}"
    );
    assert!(!final_render.to_string().contains("edit_undo_file:"));

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_local_slash_custom_argument_schema_paths_then_options() {
    let root = temp_root("slash_schema");
    let ws = root.join("ws");
    fs::create_dir_all(ws.join(".winc-complete/commands")).unwrap();
    fs::create_dir_all(ws.join("src")).unwrap();
    fs::create_dir_all(ws.join("docs")).unwrap();
    fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(ws.join("docs/guide.md"), "guide\n").unwrap();
    fs::write(
        ws.join(".winc-complete/commands/deploy.md"),
        "---\ndescription: Deploy target\narguments: path, mode=fast|slow\n---\nDeploy $ARGUMENTS",
    )
    .unwrap();

    let (base_url, _bodies) = spawn_mock_model(Vec::new()).await;
    let (mut host, _ws) = init_agent_host(&root, &base_url).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/deploy " }
    }))
    .await;
    wait_for_panel_update(
        &mut host,
        &["slash_arg:deploy:0", "docs/guide.md", "src/main.rs"],
    )
    .await;

    // First candidate (sorted: docs/guide.md) replaces the empty first token.
    host.activate("slash_arg:deploy:0").await;
    let after_path_render = wait_for_input_value(&mut host, "/deploy docs/guide.md ").await;
    let after_path_text = after_path_render.to_string();
    assert!(
        after_path_text.contains("slash_arg:deploy:1") && after_path_text.contains("slow"),
        "second argument should show mode options: {after_path_text}"
    );

    // Second argument shows mode options; index 1 inserts "slow".
    host.activate("slash_arg:deploy:1").await;
    let after_mode_render = wait_for_input_value(&mut host, "/deploy docs/guide.md slow ").await;
    assert!(after_mode_render.to_string().contains("slow"));

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
