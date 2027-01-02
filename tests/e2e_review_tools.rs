//! End-to-end review coverage for `delete_file`, `move_file` and `apply_patch`
//! Delete/Move entries: approval wording, review-card labels, `agent_reject`/`agent_keep`
//! settling and per-file `edit_undo_file:<i>` Undo.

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

/// Converts plugin `abs` paths (`//?/C:/...` on Windows) into plain OS paths for the mock host.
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
    /// Baseline file text recorded on the first mock `winc/writeFile` for a path
    /// (`None` = file did not exist) so `winc/rejectChanges` can restore it.
    baselines: HashMap<String, Option<String>>,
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

    fn reply_for(&mut self, method: &str, msg: &Value) -> Value {
        match method {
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
        }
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
                        let result = self.reply_for(&method, &msg);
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

    async fn wait_for_request(&mut self, method: &str) -> Value {
        let result = timeout(Duration::from_secs(10), async {
            if let Some(found) = self
                .requests
                .iter()
                .rev()
                .find(|r| r.get("method").and_then(Value::as_str) == Some(method))
            {
                return found.clone();
            }
            loop {
                let Some(msg) = self.read_frame().await else {
                    panic!("plugin closed stdout early while waiting for {method}");
                };
                if msg.get("id").is_some_and(|v| !v.is_null()) {
                    if let Some(name) = msg.get("method").and_then(Value::as_str) {
                        let name = name.to_owned();
                        self.requests.push(msg.clone());
                        let result = self.reply_for(&name, &msg);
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

async fn wait_for_render_contains(host: &mut HostClient, needle: &str) {
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains(needle)
    })
    .await;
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

async fn wait_for_input_value(host: &mut HostClient, value: &str) {
    let value = value.to_owned();
    host.wait_for(move |msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "input")
                .is_some_and(|input| input["value"] == value.as_str())
    })
    .await;
}

#[tokio::test]
async fn e2e_local_slash_group_and_argument_options() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_slash_local_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let commands_dir = root.join("ws/.winc-complete/commands");
    fs::create_dir_all(commands_dir.join("git")).unwrap();
    fs::write(
        commands_dir.join("git/commit.md"),
        "---\ndescription: Commit changes\nargument-hint: \"all|staged\"\n---\nCommit $ARGUMENTS",
    )
    .unwrap();
    fs::write(commands_dir.join("git/push.md"), "Push changes.").unwrap();
    fs::write(
        commands_dir.join("goal.md"),
        "---\ndescription: Start a goal\n---\nGoal $ARGUMENTS",
    )
    .unwrap();
    fs::write(commands_dir.join("goal-review.md"), "Review the goal.").unwrap();

    let (base_url, _bodies) = spawn_mock_model(Vec::new()).await;
    let (mut host, _ws) = init_agent_host(&root, &base_url).await;

    // Root palette groups colon namespaces and hyphen families.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    wait_for_panel_update(&mut host, &["slash_group:git", "slash_group:goal", "insertcmd:explain"]).await;

    // Clicking a namespace group opens its children in the composer draft.
    host.activate("slash_group:git").await;
    let render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "input")
                    .is_some_and(|input| input["value"] == "/git:")
                && text.contains("insertcmd:git:commit")
                && text.contains("insertcmd:git:push")
        })
        .await;
    assert_eq!(
        find_node(&render["params"]["nodes"], "input").unwrap()["value"],
        "/git:"
    );

    // Inserting a namespaced command keeps existing insertcmd behavior.
    host.activate("insertcmd:git:commit").await;
    wait_for_input_value(&mut host, "/git:commit ").await;

    // Built-in enumerated hints render clickable options in the local hint bar.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/export " }
    }))
    .await;
    wait_for_panel_update(
        &mut host,
        &["slash_arg:export:0", "slash_arg:export:1", "slash_arg_dismiss"],
    )
    .await;
    host.activate("slash_arg:export:1").await;
    wait_for_input_value(&mut host, "/export html ").await;
    host.activate("slash_arg_dismiss").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "input")
                .is_some_and(|input| input["value"] == "/export html ")
            && find_node(&msg["params"]["nodes"], "slash_panel")
                .is_some_and(|panel| panel["children"] == json!([]))
    })
    .await;

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_delete_file_review_card_and_keep() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_review_delete_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let script = vec![
        sse_tool_call("call_del", "delete_file", r#"{"path":"obsolete.txt"}"#),
        sse_text("Removed obsolete.txt."),
    ];
    let (base_url, _bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("obsolete.txt"), "bye\n").unwrap();

    submit(&mut host, "Delete obsolete.txt").await;

    // Approval card mentions review-card Undo wording.
    let approval = wait_for_approval(&mut host, "delete obsolete.txt").await;
    let approval_text = approval.to_string();
    assert!(approval_text.contains("review card"), "{approval_text}");
    assert!(!approval_text.contains("cannot be undone"), "{approval_text}");

    host.activate("tool_allow").await;
    wait_for_render_contains(&mut host, "edit_undo_file:0").await;
    assert!(!ws.join("obsolete.txt").exists());

    let review = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("agent_keep")
                && text.contains("Deleted · obsolete.txt")
        })
        .await;
    let review_text = review.to_string();
    assert!(review_text.contains("edit_undo_file:0"), "{review_text}");
    assert!(review_text.contains("diff:0"), "{review_text}");
    assert!(!review_text.contains("undohunk:0:"), "{review_text}");
    assert!(review_text.contains("agent_reject"), "{review_text}");

    host.activate("agent_keep").await;
    wait_for_render_contains(&mut host, "Kept the agent's changes.").await;
    assert!(!ws.join("obsolete.txt").exists(), "keep leaves file deleted");
    assert!(
        host.requests
            .iter()
            .all(|r| r.get("method").and_then(Value::as_str) != Some("winc/keepChanges")),
        "deleted-only keep must not send keepChanges for a missing path: {:?}",
        host.requests
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_move_and_patch_review_labels_and_agent_reject_restores() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_review_move_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let patch = concat!(
        "*** Begin Patch\n",
        "*** Delete File: del_patch.txt\n",
        "*** Update File: old.txt\n",
        "*** Move to: renamed.txt\n",
        "@@\n",
        "-old content\n",
        "+new content\n",
        "*** Update File: mod.txt\n",
        "@@\n",
        "-mod old\n",
        "+mod new\n",
        "*** End Patch\n"
    );
    let script = vec![
        sse_tool_call(
            "call_move",
            "move_file",
            r#"{"path":"from.txt","to":"moved/from.txt"}"#,
        ),
        sse_tool_call(
            "call_patch",
            "apply_patch",
            &serde_json::to_string(&json!({ "patch": patch })).unwrap(),
        ),
        sse_text("Done moving and patching."),
    ];
    let (base_url, _bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("from.txt"), "from content\n").unwrap();
    fs::write(ws.join("old.txt"), "old content\n").unwrap();
    fs::write(ws.join("del_patch.txt"), "patch delete\n").unwrap();
    fs::write(ws.join("mod.txt"), "mod old\n").unwrap();

    submit(&mut host, "Move and patch files").await;
    wait_for_approval(&mut host, "move from.txt -> moved/from.txt").await;
    host.activate("tool_allow").await;
    wait_for_approval(&mut host, "apply_patch").await;
    host.activate("tool_allow").await;

    let review = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("agent_reject")
                && text.contains("edit_undo_file:3")
                && text.contains("undohunk:3:0")
                && text.contains("Deleted · del_patch.txt")
                && text.contains("Moved old.txt -> renamed.txt")
                && text.contains("Moved from.txt -> moved/from.txt")
        })
        .await;
    let review_text = review.to_string();
    assert!(review_text.contains("edit_undo_file:0"), "{review_text}");
    assert!(review_text.contains("edit_undo_file:1"), "{review_text}");
    assert!(review_text.contains("edit_undo_file:2"), "{review_text}");
    assert!(review_text.contains("edit_undo_file:3"), "{review_text}");
    assert!(review_text.contains("diff:0"), "{review_text}");
    assert!(review_text.contains("diff:1"), "{review_text}");
    assert!(review_text.contains("diff:2"), "{review_text}");
    assert!(review_text.contains("diff:3"), "{review_text}");
    assert!(review_text.contains("undohunk:3:0"), "{review_text}");
    assert!(!review_text.contains("undohunk:0:"), "{review_text}");
    assert!(!review_text.contains("undohunk:1:"), "{review_text}");
    assert!(!review_text.contains("undohunk:2:"), "{review_text}");

    // Disk state after tools ran and before review settles.
    assert!(!ws.join("from.txt").exists());
    assert_eq!(
        fs::read_to_string(ws.join("moved/from.txt")).unwrap(),
        "from content\n"
    );
    assert!(!ws.join("del_patch.txt").exists());
    assert!(!ws.join("old.txt").exists());
    assert_eq!(
        fs::read_to_string(ws.join("renamed.txt")).unwrap(),
        "new content\n"
    );
    assert_eq!(fs::read_to_string(ws.join("mod.txt")).unwrap(), "mod new\n");

    host.activate("agent_reject").await;
    wait_for_render_contains(&mut host, "Reverted the agent's changes.").await;

    // Everything restored.
    assert_eq!(
        fs::read_to_string(ws.join("from.txt")).unwrap(),
        "from content\n"
    );
    assert!(!ws.join("moved/from.txt").exists());
    assert_eq!(
        fs::read_to_string(ws.join("del_patch.txt")).unwrap(),
        "patch delete\n"
    );
    assert_eq!(
        fs::read_to_string(ws.join("old.txt")).unwrap(),
        "old content\n"
    );
    assert!(!ws.join("renamed.txt").exists());
    assert_eq!(fs::read_to_string(ws.join("mod.txt")).unwrap(), "mod old\n");

    let reject_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/rejectChanges"))
        .expect("rejectChanges for Modified file");
    let reject_paths = reject_req["params"]["paths"].as_array().unwrap();
    assert_eq!(reject_paths.len(), 1, "only Modified file rejected: {reject_req}");
    assert!(reject_paths[0].as_str().unwrap().ends_with("mod.txt"));

    let keep_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/keepChanges"))
        .expect("keepChanges settle for restored Deleted/Moved paths");
    let keep_paths: Vec<&str> = keep_req["params"]["paths"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(keep_paths.iter().any(|p| p.ends_with("del_patch.txt")), "{keep_paths:?}");
    assert!(keep_paths.iter().any(|p| p.ends_with("from.txt")), "{keep_paths:?}");
    assert!(keep_paths.iter().any(|p| p.ends_with("old.txt")), "{keep_paths:?}");

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_per_file_undo_restores_single_deleted_and_moved_file() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_review_undo_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let script = vec![
        sse_tool_call("call_del", "delete_file", r#"{"path":"a.txt"}"#),
        sse_tool_call(
            "call_move",
            "move_file",
            r#"{"path":"b.txt","to":"c.txt"}"#,
        ),
        sse_text("Updated files."),
    ];
    let (base_url, _bodies) = spawn_mock_model(script).await;
    let (mut host, ws) = init_agent_host(&root, &base_url).await;
    fs::write(ws.join("a.txt"), "aaa\n").unwrap();
    fs::write(ws.join("b.txt"), "bbb\n").unwrap();

    submit(&mut host, "Delete a.txt and move b.txt to c.txt").await;
    wait_for_approval(&mut host, "delete a.txt").await;
    host.activate("tool_allow").await;
    wait_for_approval(&mut host, "move b.txt -> c.txt").await;
    host.activate("tool_allow").await;

    let review = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Deleted · a.txt")
                && text.contains("Moved b.txt -> c.txt")
                && text.contains("agent_keep")
        })
        .await;
    let review_text = review.to_string();
    assert!(review_text.contains("edit_undo_file:0"), "{review_text}");
    assert!(review_text.contains("edit_undo_file:1"), "{review_text}");

    // Diff preview for deleted file.
    host.activate("diff:0").await;
    let diff_del = host.wait_for_request("winc/showDiff").await;
    assert_eq!(diff_del["params"]["left"]["title"], "Before (will delete)");
    assert_eq!(diff_del["params"]["left"]["text"], "aaa\n");
    assert_eq!(diff_del["params"]["right"]["title"], "After (deleted)");
    assert_eq!(diff_del["params"]["right"]["text"], "");

    // Diff preview for moved file.
    host.requests
        .retain(|r| r.get("method").and_then(Value::as_str) != Some("winc/showDiff"));
    host.activate("diff:1").await;
    let diff_move = host.wait_for_request("winc/showDiff").await;
    assert_eq!(diff_move["params"]["left"]["title"], "Before (b.txt)");
    assert_eq!(diff_move["params"]["left"]["text"], "bbb\n");
    assert_eq!(diff_move["params"]["right"]["title"], "After (c.txt)");
    assert_eq!(diff_move["params"]["right"]["text"], "bbb\n");

    // Undo only the deleted file (entry 0).
    host.activate("edit_undo_file:0").await;
    let after_first = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Reverted a.txt")
                && text.contains("Moved b.txt -> c.txt")
                && !text.contains("Deleted · a.txt")
        })
        .await;
    assert!(after_first.to_string().contains("edit_undo_file:0"));
    assert_eq!(fs::read_to_string(ws.join("a.txt")).unwrap(), "aaa\n");
    assert!(!ws.join("b.txt").exists());
    assert_eq!(fs::read_to_string(ws.join("c.txt")).unwrap(), "bbb\n");

    // The moved entry is now index 0; undo it too. Wait past the 200ms identical-action
    // click dedupe window because both entries shared the same action id before re-indexing.
    tokio::time::sleep(Duration::from_millis(250)).await;
    host.activate("edit_undo_file:0").await;
    let after_second = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Reverted c.txt")
                && !text.contains("edit_undo_file:")
        })
        .await;
    assert!(!after_second.to_string().contains("agent_keep"));
    assert_eq!(fs::read_to_string(ws.join("b.txt")).unwrap(), "bbb\n");
    assert!(!ws.join("c.txt").exists());

    let keep_requests: Vec<&Value> = host
        .requests
        .iter()
        .filter(|r| r.get("method").and_then(Value::as_str) == Some("winc/keepChanges"))
        .collect();
    assert!(
        keep_requests
            .iter()
            .any(|r| r["params"]["paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|p| p.as_str().is_some_and(|s| s.ends_with("a.txt"))))),
        "keepChanges for restored deleted file: {keep_requests:?}"
    );
    assert!(
        keep_requests
            .iter()
            .any(|r| r["params"]["paths"]
                .as_array()
                .is_some_and(|paths| paths.iter().any(|p| p.as_str().is_some_and(|s| s.ends_with("b.txt"))))),
        "keepChanges for restored moved file: {keep_requests:?}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
