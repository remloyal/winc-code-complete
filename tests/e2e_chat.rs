//! End-to-end chat panel test: page open/render, context attach, streaming reply via
//! `winc/update`, final `winc/render` and applying code back to the editor.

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
    set_inputs: Vec<String>,
    history_path: std::path::PathBuf,
    settings_path: std::path::PathBuf,
    secret_value: Option<String>,
    choose_file_path: Option<String>,
    terminal_output: Option<String>,
    pick_index: Option<u64>,
    lsp_servers: Value,
    lsp_symbol_result: Value,
}

impl HostClient {
    async fn spawn(tag: &str) -> Self {
        Self::spawn_inner(tag, false).await
    }

    /// Spawns a fresh plugin using the history and tab-state files left by an earlier host.
    async fn spawn_existing(tag: &str) -> Self {
        Self::spawn_inner(tag, true).await
    }

    async fn spawn_inner(tag: &str, keep_history_and_tabs: bool) -> Self {
        let stderr_cfg = if std::env::var_os("CHAT_E2E_TRACE").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        };
        let history_path = std::env::temp_dir().join(format!(
            "winc_complete_e2e_chat_{tag}_{}.json",
            std::process::id()
        ));
        let settings_path = history_path.with_extension("panel.json");
        if !keep_history_and_tabs {
            let _ = std::fs::remove_file(&history_path);
            let _ = std::fs::remove_file(history_path.with_extension("tabs.json"));
        }
        let _ = std::fs::remove_file(&settings_path);
        let embeddings_path = history_path.with_extension("embeddings.json");
        let _ = std::fs::remove_file(&embeddings_path);
        let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr_cfg)
            .env("WINC_COMPLETE_CHAT_HISTORY", &history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings_path)
            .env(
                "WINC_COMPLETE_MCP_USER_CONFIG",
                history_path.with_extension("user-mcp.json"),
            )
            .env(
                "WINC_COMPLETE_AGENT_DATA",
                history_path.with_extension("agent-data"),
            )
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
            set_inputs: Vec::new(),
            history_path,
            settings_path,
            secret_value: None,
            choose_file_path: None,
            terminal_output: None,
            pick_index: None,
            lsp_servers: json!([]),
            lsp_symbol_result: Value::Null,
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
        if std::env::var_os("CHAT_E2E_TRACE").is_some() {
            let s = msg.to_string();
            eprintln!("HOST-> {}", &s[..s.len().min(250)]);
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

    async fn respond(&mut self, id: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await;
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
                if std::env::var_os("CHAT_E2E_TRACE").is_some() {
                    let s = msg.to_string();
                    eprintln!("HOST<- {}", &s[..s.len().min(400)]);
                }
                recent.push(msg.to_string());
                if recent.len() > 8 {
                    recent.remove(0);
                }
                if let Some(m) = msg.get("method").and_then(Value::as_str) {
                    self.methods_seen.push(m.to_owned());
                    if m == "winc/setInput" {
                        if let Some(value) = msg["params"]["value"].as_str() {
                            self.set_inputs.push(value.to_owned());
                        }
                    }
                }
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        self.requests.push(msg.clone());
                        let result = self.reply_for(method, &msg);
                        let id = msg["id"].clone();
                        self.respond(&id, result).await;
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

    fn reply_for(&self, method: &str, msg: &Value) -> Value {
        match method {
            "winc/getSecret" => json!({ "value": self.secret_value.clone() }),
            "winc/chooseFile" => json!({
                "paths": self
                    .choose_file_path
                    .clone()
                    .map(|path| vec![path])
                    .unwrap_or_default()
            }),
            "winc/openTerminal" => json!({ "id": 7 }),
            "winc/listTerminals" => json!({
                "terminals": [{ "id": 7, "tab": 2, "title": "Winc Complete", "active": true }]
            }),
            "winc/terminalOutput" => json!({
                "output": self.terminal_output.clone().unwrap_or_default(),
                "truncated": false
            }),
            "winc/showPick" => json!({ "index": self.pick_index }),
            "winc/lspServers" => json!({ "servers": self.lsp_servers.clone() }),
            "winc/lspRequest" => json!({ "result": self.lsp_symbol_result.clone() }),
            "winc/applyEdit" => json!({ "applied": true }),
            "winc/showInput" => json!("Renamed chat"),
            "winc/getEditor" => json!({
                "document": 5,
                "revision": 1,
                "name": "test.py",
                "path": "C:\\tmp\\proj\\test.py",
                "language": "python",
                "readOnly": false,
                "modified": false,
                "selections": [
                    {
                        "start": { "line": 2, "column": 5 },
                        "end": { "line": 2, "column": 13 },
                        "reversed": false
                    }
                ],
                "text": "def foo(x):\n    return x\n"
            }),
            _ => {
                let _ = msg;
                Value::Null
            }
        }
    }

    async fn wait_for_request(&mut self, wanted: &str) -> Value {
        let result = timeout(Duration::from_secs(10), async {
            loop {
                let Some(msg) = self.read_frame().await else {
                    panic!("plugin closed stdout while waiting for {wanted}");
                };
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        let method = method.to_owned();
                        self.requests.push(msg.clone());
                        let result = self.reply_for(&method, &msg);
                        let id = msg["id"].clone();
                        self.respond(&id, result).await;
                        if method == wanted {
                            return msg;
                        }
                    }
                }
            }
        })
        .await;
        result.unwrap_or_else(|_| panic!("timed out waiting for {wanted}"))
    }
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn find_node<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
    match value {
        Value::Array(items) => items.iter().find_map(|item| find_node(item, id)),
        Value::Object(map) => {
            if map.get("id").and_then(Value::as_str) == Some(id) {
                return Some(value);
            }
            map.get("children")
                .and_then(|children| find_node(children, id))
        }
        _ => None,
    }
}

fn menu_index(msg: &Value, label: &str) -> Option<usize> {
    find_node(&msg["params"]["nodes"], "new_menu")?["options"]
        .as_array()?
        .iter()
        .position(|option| option["label"].as_str() == Some(label))
}

async fn read_http_raw(socket: &mut TcpStream) -> Option<(String, String)> {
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
    Some((headers, String::from_utf8_lossy(&body).to_string()))
}

async fn read_http_request(socket: &mut TcpStream) -> Option<(String, Value)> {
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
    serde_json::from_slice(&body).ok().map(|v| (headers, v))
}

#[tokio::test]
async fn e2e_chat_render_stream_and_apply() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let bodies_srv = bodies.clone();

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push((headers, body));
            let head_and_first = concat!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Here is code:\\n```python\\n\"}}]}\n\n"
            );
            let _ = socket.write_all(head_and_first.as_bytes()).await;
            let _ = socket.flush().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let rest = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"x + 1\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"\\n```\"}}]}\n\n",
                "data: [DONE]\n\n"
            );
            let _ = socket.write_all(rest.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("chat").await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage", "winc/getEditor"],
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
            "workspace": { "path": "C:\\tmp\\proj" },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 5,
            "revision": 1,
            "name": "test.py",
            "path": "C:\\tmp\\proj\\test.py",
            "language": "python",
            "readOnly": false,
            "modified": false,
            "text": "def foo(x):\n    return x\n"
        }
    }))
    .await;

    // Open the chat page -> plugin renders full node tree.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;

    let first_render = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    let rendered_text = serde_json::to_string(&first_render["params"]["nodes"]).unwrap();
    assert!(
        rendered_text.contains("\"id\":\"input\""),
        "nodes: {rendered_text}"
    );
    assert!(
        rendered_text.contains("\"id\":\"send\""),
        "nodes: {rendered_text}"
    );

    // Attach editor selection.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "attach" }
    }))
    .await;

    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("rmctx:0")
            && msg.to_string().contains("test.py:2")
    })
    .await;

    // Type and submit a message via the Send button.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "Explain this function" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "send" }
    }))
    .await;

    // Final render after stream completion includes the reply and an Apply button.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("apply:1")
            && msg.to_string().contains("x + 1")
    })
    .await;

    assert!(
        host.methods_seen.iter().any(|m| m == "winc/update"),
        "expected incremental winc/update while streaming"
    );
    assert!(
        host.methods_seen.iter().any(|m| m == "winc/setInput"),
        "expected input clear via winc/setInput"
    );

    {
        let bodies = bodies.lock().await;
        assert_eq!(
            bodies.len(),
            1,
            "expected one chat HTTP call, got {bodies:?}"
        );
        let (headers, body) = &bodies[0];
        assert!(
            headers.starts_with("POST /v1/chat/completions "),
            "headers: {headers}"
        );
        assert_eq!(body["model"], "mock-chat");
        assert_eq!(body["stream"], true);
        let user_msg = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .expect("user message");
        let content = user_msg["content"].as_str().unwrap();
        assert!(
            content.contains("Explain this function"),
            "content: {content}"
        );
        assert!(
            content.contains("return x"),
            "attached code missing: {content}"
        );
    }

    // Click Apply code: plugin applies via winc/applyEdit and renders confirmation.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "apply:1" }
    }))
    .await;

    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Applied code to editor")
    })
    .await;

    let apply_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/applyEdit"))
        .expect("applyEdit request sent");
    assert_eq!(apply_req["params"]["document"], 5);
    assert_eq!(apply_req["params"]["revision"], 1);
    assert_eq!(apply_req["params"]["edits"][0]["text"], "x + 1");
    assert_eq!(
        apply_req["params"]["edits"][0]["start"],
        json!({ "line": 2, "column": 5 })
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
}

#[tokio::test]
async fn e2e_chat_quick_actions_explain_and_fix_selection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let text = if index == 0 { "Explained." } else { "Fixed." };
            let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("quick").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage", "winc/getEditor"],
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
            "workspace": { "path": "C:\\tmp\\proj" },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 5,
            "revision": 1,
            "name": "test.py",
            "path": "C:\\tmp\\proj\\test.py",
            "language": "python",
            "readOnly": false,
            "modified": false,
            "text": "def foo(x):\n    return x\n"
        }
    }))
    .await;

    // The page is not open yet: the selection context-menu action must open it, attach the
    // selection, and send the expanded slash command immediately.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/action",
        "params": { "action": "explain" }
    }))
    .await;
    let render = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Explained.")
        })
        .await;
    assert!(
        render.to_string().contains("retry"),
        "reply should be regenerable: {render}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/action",
        "params": { "action": "fix" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Fixed.")
    })
    .await;

    assert!(host.requests.iter().any(|r| {
        r.get("method").and_then(Value::as_str) == Some("winc/showPage")
            && r["params"]["page"] == "chat"
    }));
    assert_eq!(
        host.requests
            .iter()
            .filter(|r| r.get("method").and_then(Value::as_str) == Some("winc/getEditor"))
            .count(),
        2
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 2, "expected explain + fix requests");
        let first = serde_json::to_string(&bodies[0]["messages"]).unwrap();
        assert!(first.contains("Explain this code clearly"), "{first}");
        assert!(first.contains("test.py:2"), "{first}");
        assert!(first.contains("return x"), "{first}");
        let second = serde_json::to_string(&bodies[1]["messages"]).unwrap();
        assert!(second.contains("Find and fix bugs"), "{second}");
        assert!(second.contains("return x"), "{second}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
}

#[tokio::test]
async fn e2e_chat_quick_action_without_show_page_notifies_instead() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let chunk = json!({ "choices": [{ "delta": { "content": "Fallback reply." } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("fallback").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 47,
                "notifications": ["winc/setGhostText", "winc/notify"],
                "requests": ["winc/getEditor"],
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
            "workspace": { "path": "C:\\tmp\\proj" },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 5,
            "revision": 1,
            "name": "test.py",
            "path": "C:\\tmp\\proj\\test.py",
            "language": "python",
            "readOnly": false,
            "modified": false,
            "text": "def foo(x):\n    return x\n"
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/action",
        "params": { "action": "fix" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Fallback reply.")
    })
    .await;

    assert!(
        !host
            .requests
            .iter()
            .any(|r| r.get("method").and_then(Value::as_str) == Some("winc/showPage")),
        "showPage must not be requested when the host does not advertise it"
    );
    assert!(
        host.methods_seen.iter().any(|m| m == "winc/notify"),
        "a notice should tell the user to open the panel: {:?}",
        host.methods_seen
    );
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 1);
        let first = serde_json::to_string(&bodies[0]["messages"]).unwrap();
        assert!(first.contains("Find and fix bugs"), "{first}");
        assert!(first.contains("return x"), "{first}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
}

#[tokio::test]
async fn e2e_chat_mentions_usage_edit_and_history() {
    let root = std::env::temp_dir().join(format!("winc_complete_mentions_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn foo() {\n    println!(\"hi\");\n}\n";
    std::fs::write(root.join("src/main.rs"), source).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let text = if index == 0 { "Reply one" } else { "Reply two" };
            let chunk = json!({
                "choices": [{ "delta": { "content": text } }],
                "usage": { "prompt_tokens": 12, "completion_tokens": 5 }
            });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("manage").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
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

    // Attach all open editor files via the composer button.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "attach_open" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("rmctx:0")
            && msg.to_string().contains("src/main.rs")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Explain @file:src/main.rs and @symbol:foo"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Reply one")
            && msg.to_string().contains("Tokens: 12 in / 5 out")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(user.contains("<code label=\"src/main.rs\">"), "{user}");
        assert!(user.contains("fn foo()"), "{user}");
        assert!(user.contains("symbol:foo"), "{user}");
        assert!(user.contains("src/main.rs:1"), "{user}");
    }

    // Retry any assistant message by index.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "retry:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Reply two")
    })
    .await;
    assert_eq!(bodies.lock().await.len(), 2);

    // Load a previous user message back into the composer for editing.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "edit:0" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("\"id\":\"send\"")
            && !msg.to_string().contains("Reply two")
    })
    .await;
    assert!(
        host.set_inputs
            .iter()
            .any(|v| v.contains("@file:src/main.rs")),
        "setInput values: {:?}",
        host.set_inputs
    );

    // History view: rename and two-step delete.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "new" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "history" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("rename:1")
            && msg.to_string().contains("delconv:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "rename:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Renamed chat")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "delconv:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("confirmdelconv:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "confirmdelconv:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("history_list")
            && !msg.to_string().contains("Renamed chat")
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
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_file_line_range_mention_and_per_message_usage() {
    let root = std::env::temp_dir().join(format!("winc_complete_range_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn foo() {\n    let x = 1;\n    println!(\"{}\", x);\n}\n";
    std::fs::write(root.join("src/main.rs"), source).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let chunk = if index == 0 {
                json!({
                    "choices": [{ "delta": { "content": "Range reply" } }],
                    "usage": {
                        "prompt_tokens": 34,
                        "completion_tokens": 9,
                        "prompt_cache_hit_tokens": 16,
                        "prompt_cache_miss_tokens": 18
                    }
                })
            } else {
                json!({
                    "choices": [{ "delta": { "content": "Second reply" } }]
                })
            };
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("range").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "autoContext": false,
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
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Check @file:src/main.rs:2-3"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Range reply")
            && text.contains("Tokens: 34 in / 9 out · cache 16 hit / 18 miss")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            user.contains(
                "<code label=\"src/main.rs:2-3\">\n    let x = 1;\n    println!(\"{}\", x);\n\n</code>"
            ),
            "{user}"
        );
        assert!(!user.contains("fn foo() {"), "{user}");
    }

    // Out-of-range mention reports a notice instead of attaching the file.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Check @file:src/main.rs:9-10"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Second reply")
            && text.contains("line 9 is beyond end of file (4 lines)")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let user = bodies[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!user.contains("<code label="), "{user}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_auto_context_custom_commands_rules_globs_and_history_search() {
    let root = std::env::temp_dir().join(format!("winc_complete_v003_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("web")).unwrap();
    std::fs::create_dir_all(root.join(".winc-complete/commands")).unwrap();
    std::fs::create_dir_all(root.join(".winc-complete/rules")).unwrap();
    let source = "fn foo() {\n    println!(\"hi\");\n}\n";
    let web_source = "export const x = 1;\n";
    std::fs::write(root.join("src/main.rs"), source).unwrap();
    std::fs::write(root.join("web/app.ts"), web_source).unwrap();
    std::fs::write(
        root.join(".winc-complete/commands/review.md"),
        "---\ndescription: Review code\n---\nReview this code for $ARGUMENTS and list risks.",
    )
    .unwrap();
    std::fs::write(
        root.join(".winc-complete/rules/rust.md"),
        "---\nglobs: [\"src/**/*.rs\"]\n---\nRULE-RUST-MARKER",
    )
    .unwrap();
    std::fs::write(
        root.join(".winc-complete/rules/web.md"),
        "---\nglobs: \"*.ts\"\n---\nRULE-WEB-MARKER",
    )
    .unwrap();
    std::fs::write(
        root.join(".winc-complete/rules/global.md"),
        "RULE-GLOBAL-MARKER",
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
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let text = if index == 0 { "Reply one" } else { "Reply two" };
            let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("v003").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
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
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/selectionChanged",
        "params": {
            "document": 5,
            "revision": 1,
            "selections": [
                {
                    "start": { "line": 1, "column": 1 },
                    "end": { "line": 2, "column": 15 },
                    "reversed": false
                }
            ],
            "visibleLines": { "start": 1, "end": 10 }
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;
    let initial = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    assert!(
        initial.to_string().contains("Custom commands: /review"),
        "custom command hint missing: {initial}"
    );

    // Auto context: selection is attached automatically; /review expands with $ARGUMENTS;
    // matching rust/global rules are injected, web-scoped rule is not.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "/review focus on api"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Reply one")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let messages = bodies[0]["messages"].as_array().unwrap();
        let system = messages.iter().find(|m| m["role"] == "system").unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(system.contains("RULE-RUST-MARKER"), "{system}");
        assert!(system.contains("RULE-GLOBAL-MARKER"), "{system}");
        assert!(!system.contains("RULE-WEB-MARKER"), "{system}");
        let user = messages.iter().find(|m| m["role"] == "user").unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(user.contains("<code label=\"main.rs:1-2\">"), "{user}");
        assert!(user.contains("fn foo()"), "{user}");
        assert!(
            user.contains("Review this code for focus on api and list risks."),
            "{user}"
        );
    }

    // Second conversation on a TypeScript file: auto context attaches the whole file and
    // the web-scoped rule replaces the rust-scoped one.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "new" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/documentOpened",
        "params": {
            "document": 6,
            "revision": 1,
            "name": "app.ts",
            "path": root.join("web/app.ts").to_string_lossy(),
            "language": "typescript",
            "readOnly": false,
            "modified": false,
            "text": web_source
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/selectionChanged",
        "params": {
            "document": 6,
            "revision": 1,
            "selections": [
                {
                    "start": { "line": 1, "column": 1 },
                    "end": { "line": 1, "column": 1 },
                    "reversed": false
                }
            ],
            "visibleLines": { "start": 1, "end": 10 }
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Beta topic about web"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Reply two")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let messages = bodies[1]["messages"].as_array().unwrap();
        let system = messages.iter().find(|m| m["role"] == "system").unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(system.contains("RULE-WEB-MARKER"), "{system}");
        assert!(system.contains("RULE-GLOBAL-MARKER"), "{system}");
        assert!(!system.contains("RULE-RUST-MARKER"), "{system}");
        let user = messages.iter().find(|m| m["role"] == "user").unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            user.contains("<code label=\"app.ts (current file)\">"),
            "{user}"
        );
        assert!(user.contains("export const x = 1;"), "{user}");
    }

    // History search filters conversations by title/message content via winc/update.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "history" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("history_search")
            && msg.to_string().contains("conv:1")
            && msg.to_string().contains("conv:2")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "history_search", "value": "focus" }
    }))
    .await;
    let filtered_first = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "history_list"
        })
        .await;
    let text = filtered_first.to_string();
    assert!(text.contains("conv:1"), "{text}");
    assert!(!text.contains("conv:2"), "{text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "history_search", "value": "beta" }
    }))
    .await;
    let filtered_second = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "history_list"
        })
        .await;
    let text = filtered_second.to_string();
    assert!(text.contains("conv:2"), "{text}");
    assert!(!text.contains("conv:1"), "{text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "history_search", "value": "zzzz" }
    }))
    .await;
    let filtered_none = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "history_list"
        })
        .await;
    assert!(filtered_none
        .to_string()
        .contains("No matching conversations"));

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_settings_page_save_reset_and_policy_toolbar() {
    let mut host = HostClient::spawn("settings").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": "C:\\tmp\\settings" },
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
    let first = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    let first_text = first.to_string();
    assert!(first_text.contains("\"id\":\"bar_policy\""), "{first_text}");
    assert!(first_text.contains("\"id\":\"settings\""), "{first_text}");
    assert!(
        first_text.contains("\"id\":\"quick_model\""),
        "{first_text}"
    );
    assert!(first_text.contains("Manage models…"), "{first_text}");

    // Open the in-page settings view.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings" }
    }))
    .await;
    let settings = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("settings_form")
        })
        .await;
    let text = settings.to_string();
    assert!(text.contains("settings_tabs"), "{text}");
    assert!(text.contains("settings_tab:0"), "{text}");
    assert!(text.contains("prof:0:provider"), "{text}");
    assert!(text.contains("prof:0:chat"), "{text}");
    assert!(text.contains("prof:0:base_url"), "{text}");
    assert!(text.contains("prof_add"), "{text}");
    assert!(text.contains("save_settings"), "{text}");
    assert!(text.contains("reset_settings"), "{text}");
    assert!(text.contains("api_key_help"), "{text}");
    assert!(!text.contains("\"id\":\"input\""), "{text}");
    assert!(!text.contains("set_auto_context"), "{text}");
    assert!(!text.contains("set_acp_command"), "{text}");

    // Switch to the Agent tab: backend/approval/auto-context controls live there.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:3" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("set_auto_context")
            && msg.to_string().contains("set_backend")
    })
    .await;

    // Changing backend to ACP reveals the ACP agent fields.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "set_backend", "property": "value", "value": 1 }
    }))
    .await;
    let acp_fields = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("set_acp_command")
                && msg.to_string().contains("set_acp_agent")
        })
        .await;
    assert!(acp_fields.to_string().contains("set_acp_command"));

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "set_approval", "property": "value", "value": 2 }
    }))
    .await;
    host.wait_for(|msg| msg.get("method").and_then(Value::as_str) == Some("winc/render"))
        .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "set_auto_context", "property": "value", "value": false }
    }))
    .await;
    host.wait_for(|msg| msg.get("method").and_then(Value::as_str) == Some("winc/render"))
        .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "model:0:0:id", "value": "page-model" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "save_settings" }
    }))
    .await;
    let saved_render = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Saved page settings.")
        })
        .await;
    assert!(!saved_render.to_string().contains("settings_form"));

    let saved_text = std::fs::read_to_string(&host.settings_path).expect("panel settings file");
    let saved: Value = serde_json::from_str(&saved_text).unwrap();
    assert_eq!(
        saved["provider_profiles"][0]["chat_model"], "page-model",
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["models"][0]["id"], "page-model",
        "{saved}"
    );
    assert_eq!(saved["approval_policy"], "auto");
    assert_eq!(saved["agent_backend"], "acp");
    assert_eq!(saved["auto_context"], false);
    assert!(saved.get("provider").is_none(), "{saved}");
    assert!(saved.get("base_url").is_none(), "{saved}");
    assert!(saved.get("chat_model").is_none(), "{saved}");

    // Reopening settings shows overrides active and the saved draft values; reset clears them.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings" }
    }))
    .await;
    let reopened = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("settings_form")
        })
        .await;
    let text = reopened.to_string();
    assert!(text.contains("Using page settings"), "{text}");
    assert!(text.contains("page-model"), "{text}");
    assert!(!text.contains("set_acp_command"), "{text}");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:3" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("set_acp_command")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "reset_settings" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Using default settings.")
            && !msg.to_string().contains("Using page settings")
    })
    .await;
    assert!(
        !host.settings_path.exists(),
        "reset should remove the overrides file"
    );

    // The composer toolbar approval-policy dropdown persists a single override.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_back" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("\"id\":\"bar_policy\"")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "bar_policy", "property": "value", "value": 1 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Approval policy: Auto edits")
    })
    .await;
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&host.settings_path).unwrap()).unwrap();
    assert_eq!(saved["approval_policy"], "edits");
    assert!(saved.get("chat_model").is_none(), "{saved}");

    // The single-model quick selector is still visible; its final entry opens model settings.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "quick_model", "property": "value", "value": 1 }
    }))
    .await;
    let manage = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("settings_form")
                && msg.to_string().contains("settings_tab:0")
        })
        .await;
    assert!(manage.to_string().contains("prof:0:chat"), "{manage}");

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
}

#[tokio::test]
async fn e2e_chat_settings_test_connection_success_and_errors() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_srv = seen.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            seen_srv.lock().await.push((headers.clone(), body));
            let (status, payload) = if headers.starts_with("POST /bad/") {
                (
                    "401 Unauthorized",
                    json!({ "error": { "message": "Invalid API key" } }),
                )
            } else {
                (
                    "200 OK",
                    json!({
                        "id": "chatcmpl-test",
                        "model": "mock-chat",
                        "choices": [{ "message": { "role": "assistant", "content": "pong" } }]
                    }),
                )
            };
            let body = payload.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("conntest").await;
    host.secret_value = Some("test-key".into());
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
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
            "workspace": { "path": "C:\\tmp\\conntest" },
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
        "params": { "page": "chat", "tab": 42, "id": "settings" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("settings_form")
    })
    .await;

    // Success: minimal POST /chat/completions with the stored API key and draft values.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "test_connection" }
    }))
    .await;
    let ok = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Connection OK:")
                && msg.to_string().contains("HTTP 200")
        })
        .await;
    assert!(ok.to_string().contains("\"tone\":\"success\""), "{ok}");
    {
        let seen = seen.lock().await;
        assert_eq!(
            seen.len(),
            1,
            "expected one test request, got {}",
            seen.len()
        );
        let (headers, body) = &seen[0];
        assert!(
            headers.starts_with("POST /v1/chat/completions "),
            "headers: {headers}"
        );
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("authorization: bearer test-key"),
            "headers: {headers}"
        );
        assert_eq!(body["model"], "mock-chat");
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_tokens"], 1);
    }

    // Server error: 401 with provider message is surfaced in the settings view.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": {
            "page": "chat", "tab": 42, "id": "prof:0:base_url",
            "value": format!("http://{addr}/bad")
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "test_connection" }
    }))
    .await;
    let failed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Connection failed: HTTP 401")
                && msg.to_string().contains("Invalid API key")
        })
        .await;
    assert!(
        failed.to_string().contains("\"tone\":\"error\""),
        "{failed}"
    );

    // Missing key: reported without sending a request (DeepSeek requires a key).
    host.secret_value = None;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "prof:0:provider",
            "property": "value", "value": 0
        }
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
        "params": { "page": "chat", "tab": 42, "id": "test_connection" }
    }))
    .await;
    let missing = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("Connection failed: missing API key")
        })
        .await;
    assert!(
        missing.to_string().contains("\"tone\":\"error\""),
        "{missing}"
    );
    assert_eq!(
        seen.lock().await.len(),
        2,
        "missing key must not call server"
    );

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
}

#[tokio::test]
async fn e2e_chat_compact_summary_and_export_files() {
    let root = std::env::temp_dir().join(format!("winc_complete_export_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let chunk =
                json!({ "choices": [{ "delta": { "content": format!("Answer {index}") } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("export").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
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

    for (index, question) in ["first question", "second question", "third question"]
        .iter()
        .enumerate()
    {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/submit",
            "params": {
                "page": "chat", "tab": 42, "id": "input",
                "value": question
            }
        }))
        .await;
        let reply = format!("Answer {index}");
        host.wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains(&reply)
        })
        .await;
    }

    // /compact summarizes the oldest turn and renders a summary card.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/compact" }
    }))
    .await;
    let compacted = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("Compacted 2 messages into a summary (4 kept).")
                && msg.to_string().contains("summary_card")
        })
        .await;
    let compacted_text = compacted.to_string();
    assert!(
        compacted_text.contains("first question"),
        "{compacted_text}"
    );

    // The next model call receives the compacted summary as a system message.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "fourth question"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Answer 3")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 4, "expected 4 model calls");
        let messages = bodies[3]["messages"].as_array().unwrap();
        let system_messages: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "system")
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(
            system_messages.iter().any(|text| text
                .contains("Summary of earlier conversation (compacted):")
                && text.contains("first question")),
            "summary system message missing: {system_messages:?}"
        );
        let user_texts: Vec<&str> = messages
            .iter()
            .filter(|m| m["role"] == "user")
            .filter_map(|m| m["content"].as_str())
            .collect();
        assert!(
            !user_texts.contains(&"first question"),
            "compacted user turn should be replaced by summary: {user_texts:?}"
        );
        assert!(user_texts.contains(&"fourth question"), "{user_texts:?}");
    }

    // Export current conversation as Markdown (winc/writeFile + winc/keepChanges).
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "export" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Exported to winc-complete-chat-")
    })
    .await;
    let md_export = host
        .requests
        .iter()
        .rev()
        .find(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/writeFile")
                && r["params"]["path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with(".md"))
        })
        .cloned()
        .expect("markdown export writeFile request");
    let md_path = md_export["params"]["path"].as_str().unwrap().to_owned();
    let md_text = md_export["params"]["text"].as_str().unwrap();
    assert!(
        md_text.contains("# first question") || md_text.contains("# "),
        "{md_text}"
    );
    assert!(
        md_text.contains("## Summary of earlier messages"),
        "{md_text}"
    );
    assert!(md_text.contains("first question"), "{md_text}");
    assert!(md_text.contains("fourth question"), "{md_text}");
    assert!(md_text.contains("Answer 3"), "{md_text}");
    assert!(
        host.requests.iter().any(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/keepChanges")
                && r["params"]["paths"][0].as_str() == Some(md_path.as_str())
        }),
        "expected keepChanges for exported file"
    );

    // Export the current conversation as self-contained HTML via `/export html`.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/export html" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Exported to winc-complete-chat-")
            && msg.to_string().contains(".html")
    })
    .await;
    let html_export = host
        .requests
        .iter()
        .rev()
        .find(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/writeFile")
                && r["params"]["path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with(".html"))
        })
        .cloned()
        .expect("html export writeFile request");
    let html_path = html_export["params"]["path"].as_str().unwrap().to_owned();
    let html_text = html_export["params"]["text"].as_str().unwrap();
    assert!(html_text.contains("<!DOCTYPE html>"), "{html_text}");
    assert!(html_text.contains("fourth question"), "{html_text}");
    assert!(
        host.requests.iter().any(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/keepChanges")
                && r["params"]["paths"][0].as_str() == Some(html_path.as_str())
        }),
        "expected keepChanges for exported HTML file"
    );

    // Export all conversations as JSON from the history view.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "history" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("export_json")
            && msg.to_string().contains("export_all_md")
            && msg.to_string().contains("export_all_html")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "export_json" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("Exported to winc-complete-history-")
    })
    .await;
    let json_export = host
        .requests
        .iter()
        .rev()
        .find(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/writeFile")
                && r["params"]["path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with(".json"))
        })
        .cloned()
        .expect("json export writeFile request");
    let exported: Value =
        serde_json::from_str(json_export["params"]["text"].as_str().unwrap()).unwrap();
    assert_eq!(exported["conversations"].as_array().unwrap().len(), 1);
    assert!(
        exported["conversations"][0]["summary"]
            .as_str()
            .is_some_and(|s| s.contains("first question")),
        "{exported}"
    );

    // Export all conversations as one self-contained HTML document from the history view.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "export_all_html" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("Exported to winc-complete-history-")
            && msg.to_string().contains(".html")
    })
    .await;
    let history_html = host
        .requests
        .iter()
        .rev()
        .find(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/writeFile")
                && r["params"]["path"]
                    .as_str()
                    .is_some_and(|p| p.ends_with(".html"))
        })
        .cloned()
        .expect("history html export writeFile request");
    let history_html_text = history_html["params"]["text"].as_str().unwrap();
    assert!(
        history_html_text.contains("<!DOCTYPE html>"),
        "{history_html_text}"
    );
    assert!(
        history_html_text.contains("fourth question"),
        "{history_html_text}"
    );

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_symbol_mention_resolves_via_lsp_document_symbols() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_lsp_symbol_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn foo() {\n    let x = 1;\n}\n\nfn bar() {}\n";
    std::fs::write(root.join("src/main.rs"), source).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let chunk = json!({ "choices": [{ "delta": { "content": "Symbol explained" } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("lspsym").await;
    host.lsp_servers = json!([{ "name": "rust-analyzer", "encoding": "utf-16" }]);
    host.lsp_symbol_result = json!([
        {
            "name": "foo",
            "kind": 12,
            "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 2, "character": 1 } },
            "selectionRange": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 6 } }
        },
        {
            "name": "bar",
            "kind": 12,
            "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 4, "character": 11 } },
            "selectionRange": { "start": { "line": 4, "character": 3 }, "end": { "line": 4, "character": 6 } }
        }
    ]);
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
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
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/selectionChanged",
        "params": {
            "document": 5,
            "revision": 1,
            "selections": [
                { "start": { "line": 2, "column": 1 }, "end": { "line": 2, "column": 1 }, "reversed": false }
            ],
            "visibleLines": { "start": 1, "end": 10 }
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
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Explain @symbol:foo"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Symbol explained")
    })
    .await;

    let lsp_request = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/lspRequest"))
        .cloned()
        .expect("documentSymbol LSP request");
    assert_eq!(
        lsp_request["params"]["method"], "textDocument/documentSymbol",
        "{lsp_request}"
    );
    assert_eq!(lsp_request["params"]["document"], 5);
    assert!(
        lsp_request["params"]["params"]["textDocument"]["uri"]
            .as_str()
            .is_some_and(|uri| uri.ends_with("/src/main.rs")),
        "{lsp_request}"
    );

    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one model call");
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            user.contains("<code label=\"src/main.rs:1-3\">"),
            "LSP symbol label missing: {user}"
        );
        assert!(user.contains("fn foo() {"), "{user}");
        assert!(user.contains("let x = 1;"), "{user}");
        assert!(
            !user.contains("<code label=\"symbol:foo\">"),
            "grep fallback should not be used when LSP resolves: {user}"
        );
    }

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_image_attachment_via_picker_and_mention_style_wire() {
    let root = std::env::temp_dir().join(format!("winc_complete_image_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let png_path = root.join("shot.png");
    std::fs::write(
        &png_path,
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3],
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
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let chunk = json!({ "choices": [{ "delta": { "content": "I see the image." } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("image").await;
    host.choose_file_path = Some(png_path.to_string_lossy().to_string());
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "autoContext": false,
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
        "params": { "page": "chat", "tab": 42, "id": "attach_image" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("🖼 shot.png")
            && text.contains("rmimg:0")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Describe this image"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("I see the image.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap();
        let parts = user["content"]
            .as_array()
            .expect("multimodal content array");
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "Describe this image");
        assert_eq!(parts[1]["type"], "image_url");
        assert!(parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));
    }

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_anthropic_provider_native_messages() {
    let root = std::env::temp_dir().join(format!("winc_complete_anthropic_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let seen_srv = seen.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            seen_srv.lock().await.push((headers, body));
            let sse = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":21,\"output_tokens\":1}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Claude reply\"}}\n\n",
                "event: content_block_stop\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("anthropic").await;
    host.secret_value = Some("anthropic-test-key".to_owned());
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "anthropic",
                "baseUrl": format!("http://{addr}"),
                "chatModel": "claude-sonnet-4-5",
                "autoContext": false,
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
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Hello Claude"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Claude reply")
            && text.contains("Tokens: 21 in / 7 out")
    })
    .await;
    {
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 1);
        let headers = &seen[0].0;
        assert!(headers.starts_with("POST /v1/messages "), "{headers}");
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("x-api-key: anthropic-test-key"),
            "{headers}"
        );
        assert!(
            headers
                .to_ascii_lowercase()
                .contains("anthropic-version: 2023-06-01"),
            "{headers}"
        );
        assert_eq!(seen[0].1["model"], "claude-sonnet-4-5");
        assert!(seen[0].1.get("system").is_some());
        assert_eq!(seen[0].1["messages"][0]["role"], "user");
    }

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_slash_help_pins_branch_and_import_history() {
    let root = std::env::temp_dir().join(format!("winc_complete_m3_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let import_path = root.join("import.json");
    std::fs::write(
        &import_path,
        r#"{"conversations":[{"id":99,"title":"Imported chat title","messages":[{"role":"user","content":"from import"}],"updated_at":123}]}"#,
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, _body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let chunk = json!({ "choices": [{ "delta": { "content": "Hello there." } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("m3").await;
    host.choose_file_path = Some(import_path.to_string_lossy().to_string());
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "autoContext": false,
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

    // Typing `/` updates the slash palette node in place.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && text.contains("insertcmd:help")
            && text.contains("insertcmd:explain")
            && find_node(&msg["params"]["node"], "insertcmd:explain")
                .is_some_and(|button| button["primary"] == true)
    })
    .await;

    // While the palette shows, the composer input declares slash navigation keys.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "input"
            && msg["params"]["node"]["keys"]
                .as_array()
                .is_some_and(|keys| {
                    ["up", "down", "tab", "enter", "escape"]
                        .iter()
                        .all(|key| keys.iter().any(|item| item == key))
                })
    })
    .await;
    // Down/Up move the highlight, Enter inserts the selected command without sending, and
    // Escape closes the palette until the draft changes.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/key",
        "params": { "page": "chat", "tab": 42, "id": "input", "key": "down" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && find_node(&msg["params"]["node"], "insertcmd:fix")
                .is_some_and(|button| button["primary"] == true)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/key",
        "params": { "page": "chat", "tab": 42, "id": "input", "key": "up" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && find_node(&msg["params"]["node"], "insertcmd:explain")
                .is_some_and(|button| button["primary"] == true)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/key",
        "params": { "page": "chat", "tab": 42, "id": "input", "key": "enter" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "input")
                .is_some_and(|input| input["value"] == "/explain ")
    })
    .await;
    assert!(
        host.set_inputs.iter().any(|value| value == "/explain "),
        "Enter should insert the highlighted command: {:?}",
        host.set_inputs
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && find_node(&msg["params"]["node"], "insertcmd:explain").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/key",
        "params": { "page": "chat", "tab": 42, "id": "input", "key": "escape" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "input")
                .is_some_and(|input| input.get("keys").is_none())
            && find_node(&msg["params"]["nodes"], "slash_panel")
                .is_some_and(|panel| panel["children"] == json!([]))
    })
    .await;

    // `/help` shows the help card locally without calling the model.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/help" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Slash commands")
            && text.contains("insertcmd:refactor")
            && text.contains("help_close")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "insertcmd:explain" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !msg.to_string().contains("Slash commands")
    })
    .await;
    assert!(host.set_inputs.iter().any(|value| value == "/explain "));

    // Send a normal turn, pin the reply, and branch from it.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "Hi" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Hello there.")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "pinmsg:1" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("pinned_card")
            && text.contains("Pinned messages")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "branch:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Hello there.")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "history" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Branch:")
            && text.contains("pinconv:")
    })
    .await;

    // Import conversations from a JSON file picked through winc/chooseFile.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "import_history" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Imported 1 conversation(s).")
            && text.contains("Imported chat title")
    })
    .await;

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_codebase_embeddings_and_winc_terminal_context() {
    let root = std::env::temp_dir().join(format!("winc_complete_m4_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/auth.rs"),
        "pub fn validate_jwt(token: &str) -> bool {\n    token.starts_with(\"jwt_\")\n}\n",
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let embeddings_inputs = Arc::new(Mutex::new(Vec::<String>::new()));
    let embeddings_srv = embeddings_inputs.clone();
    let chat_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let chat_srv = chat_bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            if headers.starts_with("POST /v1/embeddings") {
                let inputs: Vec<String> = body["input"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                embeddings_srv.lock().await.extend(inputs.clone());
                let data: Vec<Value> = inputs
                    .iter()
                    .map(|input| {
                        let vector = if input.to_ascii_lowercase().contains("jwt") {
                            json!([1.0, 0.0])
                        } else {
                            json!([0.0, 1.0])
                        };
                        json!({ "embedding": vector })
                    })
                    .collect();
                let payload = json!({ "data": data }).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            } else {
                let index = {
                    let mut all = chat_srv.lock().await;
                    all.push(body);
                    all.len() - 1
                };
                let text = if index == 0 {
                    "Codebase answer."
                } else {
                    "Terminal answer."
                };
                let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
                let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("m4").await;
    host.terminal_output = Some("cargo test passed: 9 tests\n".to_owned());
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "embeddingModel": "mock-embed",
                "autoContext": false,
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

    // Wait for the background workspace embedding index to be built.
    for _ in 0..50 {
        if !embeddings_inputs.lock().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "How does jwt validation work @codebase"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Codebase answer.")
    })
    .await;
    {
        let bodies = chat_bodies.lock().await;
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(user.contains("<code label=\"codebase\">"), "{user}");
        assert!(user.contains("src/auth.rs"), "{user}");
        assert!(user.contains("validate_jwt"), "{user}");
    }

    // Open a Winc terminal, poll listTerminals/terminalOutput, then use @terminal.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "open_terminal" }
    }))
    .await;
    host.wait_for_request("winc/terminalOutput").await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Summarize @terminal"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Terminal answer.")
    })
    .await;
    {
        let bodies = chat_bodies.lock().await;
        let user = bodies[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(user.contains("<code label=\"terminal\">"), "{user}");
        assert!(user.contains("cargo test passed"), "{user}");
    }
    assert!(host
        .requests
        .iter()
        .any(|request| request["method"] == "winc/openTerminal"));
    assert!(host
        .requests
        .iter()
        .any(|request| request["method"] == "winc/listTerminals"));

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_nextedit_showpick_and_format_request() {
    let root = std::env::temp_dir().join(format!("winc_complete_m5_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn old() {}\n";
    let source_path = root.join("src/main.rs");
    std::fs::write(&source_path, source).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let patch = "*** Begin Patch\n*** Update File: src/main.rs\n@@\n-fn old() {}\n+fn new() {}\n*** End Patch";
            let chunk = json!({ "choices": [{ "delta": { "content": patch } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("m5").await;
    host.secret_value = Some("test-key".to_owned());
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "autoContext": false,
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
        "method": "winc/documentOpened",
        "params": {
            "document": 5,
            "revision": 1,
            "name": "main.rs",
            "path": source_path.to_string_lossy(),
            "language": "rust",
            "readOnly": false,
            "modified": false,
            "text": source
        }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/selectionChanged",
        "params": {
            "document": 5,
            "revision": 1,
            "selections": [
                { "start": { "line": 1, "column": 1 }, "end": { "line": 1, "column": 1 }, "reversed": false }
            ],
            "visibleLines": { "start": 1, "end": 1 }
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

    // `winc/format` host request returns an edits array.
    host.send(json!({
        "jsonrpc": "2.0",
        "id": 950,
        "method": "winc/format",
        "params": {
            "document": 5,
            "revision": 1,
            "language": "unknown-language",
            "options": { "tabSize": 4, "insertSpaces": true }
        }
    }))
    .await;
    let format_reply = host
        .wait_for(|msg| msg.get("id").and_then(Value::as_u64) == Some(950))
        .await;
    assert!(format_reply["result"]["edits"].is_array(), "{format_reply}");

    // Settings provider profile model editing.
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
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "model:0:0:id", "value": "profile-model" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:0" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"id\":\"prof:0:chat\"")
            && text.contains("profile-model")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_back" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("\"id\":\"input\"")
    })
    .await;

    // Next-edit prediction returns a patch, stages it through winc/writeFile and shows the diff.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/action",
        "params": { "action": "nextEdit" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Next edit staged")
            && text.contains("diff:0")
    })
    .await;
    assert!(host.requests.iter().any(|request| {
        request["method"] == "winc/writeFile"
            && request["params"]["text"]
                .as_str()
                .is_some_and(|text| text.contains("fn new() {}"))
    }));
    assert!(host
        .requests
        .iter()
        .any(|request| request["method"] == "winc/showDiff"));
    {
        let bodies = bodies.lock().await;
        let system = bodies[0]["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("next-edit prediction"), "{system}");
    }

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_prompt_file_mention() {
    let root = std::env::temp_dir().join(format!("winc_complete_prompt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete/prompts")).unwrap();
    std::fs::write(
        root.join(".winc-complete/prompts/review.md"),
        "Review carefully for missing tests and edge cases.",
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
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push(body);
            let chunk = json!({ "choices": [{ "delta": { "content": "Prompt applied." } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("prompt").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "autoContext": false,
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
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Use @prompt:review on this code"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Prompt applied.")
    })
    .await;
    {
        let bodies = bodies.lock().await;
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(user.contains("<code label=\"prompt:review\">"), "{user}");
        assert!(
            user.contains("Review carefully for missing tests"),
            "{user}"
        );
    }
    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_mention_suggestions_and_full_page_settings() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_chat_mentions_settings_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete/prompts")).unwrap();
    std::fs::write(
        root.join(".winc-complete/prompts/review.md"),
        "Review carefully.",
    )
    .unwrap();

    let mut host = HostClient::spawn("mentions_settings").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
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
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "please @prompt:re" }
    }))
    .await;
    let panel = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "mention_panel"
                && msg.to_string().contains("review.md")
        })
        .await;
    let panel_text = panel.to_string();
    assert!(panel_text.contains("mention:0"), "{panel_text}");
    assert!(panel_text.contains("review"), "{panel_text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mention:0" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("please @prompt:review")
    })
    .await;
    assert!(
        host.set_inputs
            .iter()
            .any(|value| value == "please @prompt:review "),
        "{:?}",
        host.set_inputs
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings" }
    }))
    .await;
    let settings = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("settings_form")
        })
        .await;
    let settings_text = settings.to_string();
    assert!(settings_text.contains("settings_tabs"), "{settings_text}");
    assert!(settings_text.contains("settings_tab:0"), "{settings_text}");
    assert!(settings_text.contains("Model & service"), "{settings_text}");
    for id in [
        "prof:0:name",
        "prof:0:provider",
        "prof:0:base_url",
        "prof:0:chat",
        "prof:0:completion",
        "model:0:0:id",
        "model:0:0:name",
        "model:0:0:ctx",
        "model:0:0:max",
        "model:0:0:image",
        "fetch_models:0",
        "model_add:0",
        "prof_add",
        "set_config_file",
        "test_connection",
        "api_key_help",
    ] {
        assert!(settings_text.contains(id), "missing {id}: {settings_text}");
    }
    for id in [
        "set_embedding_model",
        "set_template",
        "set_backend",
        "set_rules_file",
    ] {
        assert!(!settings_text.contains(id), "unexpected off-tab {id}");
    }
    for (id, value) in [
        ("prof:0:name", "magpie2"),
        ("prof:0:base_url", "http://127.0.0.1:9/v1"),
        ("model:0:0:id", "group/model-a"),
        ("set_config_file", ".winc-complete/config.json"),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "model_add:0" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("model:0:1:id")
    })
    .await;
    for (id, value) in [
        ("model:0:1:id", "group/model-b"),
        ("model:0:1:name", "Model B"),
        ("model:0:1:ctx", "1048576"),
        ("model:0:1:max", "524288"),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "model:0:1:image",
            "property": "value", "value": true
        }
    }))
    .await;
    host.wait_for(|msg| msg.get("method").and_then(Value::as_str) == Some("winc/render"))
        .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "prof:0:completion",
            "property": "value", "value": 2
        }
    }))
    .await;
    host.wait_for(|msg| msg.get("method").and_then(Value::as_str) == Some("winc/render"))
        .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "prof_add" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("prof:1:name")
    })
    .await;
    for (id, value) in [
        ("prof:1:name", "backup"),
        ("prof:1:base_url", "http://127.0.0.1:8/v1"),
        ("model:1:0:id", "backup-model"),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "prof_activate:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("prof:1:chat")
    })
    .await;

    // Tab 1: inline completion (FIM).
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:1" }
    }))
    .await;
    let fim_tab = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Inline completion")
        })
        .await;
    let fim_text = fim_tab.to_string();
    for id in [
        "set_template",
        "set_context_size",
        "set_multiline",
        "set_debounce_ms",
        "set_candidates",
        "set_disabled_languages",
        "set_terminal_context",
        "set_clipboard_context",
    ] {
        assert!(fim_text.contains(id), "missing {id}: {fim_text}");
    }
    for (id, value) in [
        ("set_template", json!(2)),
        ("set_context_size", json!(2)),
        ("set_multiline", json!(1)),
        ("set_terminal_context", json!(false)),
        ("set_clipboard_context", json!(true)),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/change",
            "params": { "page": "chat", "tab": 42, "id": id, "property": "value", "value": value }
        }))
        .await;
        host.wait_for(|msg| msg.get("method").and_then(Value::as_str) == Some("winc/render"))
            .await;
    }
    for (id, value) in [
        ("set_debounce_ms", "120"),
        ("set_candidates", "3"),
        ("set_disabled_languages", "markdown, plaintext, toml"),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }

    // Tab 2: embeddings.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:2" }
    }))
    .await;
    let embed_tab = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Embeddings")
        })
        .await;
    let embed_text = embed_tab.to_string();
    assert!(embed_text.contains("set_embedding_model"), "{embed_text}");
    assert!(
        embed_text.contains("set_embedding_base_url"),
        "{embed_text}"
    );
    for (id, value) in [
        ("set_embedding_model", "text-embed"),
        ("set_embedding_base_url", "http://127.0.0.1:9/v1"),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }

    // Tab 3: Agent & context.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:3" }
    }))
    .await;
    let agent_tab = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Agent & context")
        })
        .await;
    let agent_text = agent_tab.to_string();
    for id in [
        "set_backend",
        "set_approval",
        "set_always_allow_tools",
        "set_auto_context",
        "set_context_window",
    ] {
        assert!(agent_text.contains(id), "missing {id}: {agent_text}");
    }
    for (id, value) in [
        ("set_context_window", "32000"),
        ("set_always_allow_tools", "edit_file, run_command"),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }

    // Tab 4: project rules.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:4" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Project rules")
            && msg.to_string().contains("set_rules_file")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "save_settings" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Saved page settings.")
    })
    .await;
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&host.settings_path).unwrap()).unwrap();
    assert_eq!(saved["provider_profiles"].as_array().unwrap().len(), 2);
    assert_eq!(saved["provider_profiles"][0]["name"], "magpie2", "{saved}");
    assert_eq!(
        saved["provider_profiles"][0]["base_url"], "http://127.0.0.1:9/v1",
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["chat_model"], "group/model-a",
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["completion_model"], "group/model-b",
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["models"][1]["id"], "group/model-b",
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["models"][1]["context_window"], 1_048_576,
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["models"][1]["max_output_tokens"], 524_288,
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["models"][1]["input_image"], true,
        "{saved}"
    );
    assert_eq!(saved["provider_profiles"][1]["name"], "backup", "{saved}");
    assert_eq!(
        saved["provider_profiles"][1]["chat_model"], "backup-model",
        "{saved}"
    );
    assert_eq!(saved["active_profile"], "p2", "{saved}");
    assert_eq!(saved["template"], "deepseek", "{saved}");
    assert_eq!(saved["context_size"], "large", "{saved}");
    assert_eq!(saved["multiline"], "always", "{saved}");
    assert_eq!(saved["terminal_context"], false, "{saved}");
    assert_eq!(saved["clipboard_context"], true, "{saved}");
    assert_eq!(saved["debounce_ms"], 120, "{saved}");
    assert_eq!(saved["candidates"], 3, "{saved}");
    assert_eq!(saved["context_window"], 32_000, "{saved}");
    assert_eq!(
        saved["disabled_languages"], "markdown, plaintext, toml",
        "{saved}"
    );
    assert_eq!(saved["embedding_model"], "text-embed", "{saved}");
    assert_eq!(
        saved["embedding_base_url"], "http://127.0.0.1:9/v1",
        "{saved}"
    );
    assert_eq!(
        saved["config_file"], ".winc-complete/config.json",
        "{saved}"
    );
    assert_eq!(
        saved["always_allow_tools"],
        json!(["edit_file", "run_command"]),
        "{saved}"
    );

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_dynamic_model_list_picker() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let requests_srv = requests.clone();
    let chat_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let chat_bodies_srv = chat_bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, raw_body)) = read_http_raw(&mut socket).await else {
                continue;
            };
            let request_line = headers.lines().next().unwrap_or("").trim().to_owned();
            requests_srv.lock().await.push(request_line.clone());
            if request_line.starts_with("POST /v1/chat/completions ") {
                if let Ok(body) = serde_json::from_str::<Value>(&raw_body) {
                    chat_bodies_srv.lock().await.push(body);
                }
                let chunk = json!({ "choices": [{ "delta": { "content": "Reasoned." } }] });
                let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
                continue;
            }
            let body = r#"{"data":[{"id":"group/model-a","display_name":"Model A","context_window":1000000,"max_output_tokens":393216,"modalities":{"input":["text","image","pdf"]},"reasoning_levels":["low","high","max"],"supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"max"}],"supported_parameters":["tools","tool_choice","reasoning"]},{"id":"group/model-b","context_length":1048576,"max_output_tokens":524288,"modalities":{"input":["text"]},"supported_reasoning_levels":[{"effort":"high"}],"supported_parameters":["tools"]}]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("dynamic_models").await;
    host.pick_index = Some(1);
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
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
            "workspace": { "path": "C:\\tmp\\models" },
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
        "params": { "page": "chat", "tab": 42, "id": "fetch_models:0" }
    }))
    .await;
    let fetched = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Select models")
                && text.contains("model_picker_list")
                && text.contains("model_pick:0")
                && text.contains("model_pick:1")
                && text.contains("group/model-a")
                && text.contains("group/model-b")
        })
        .await;
    let fetched_text = fetched.to_string();
    assert!(
        fetched_text.contains("Selected 0 of 2 models"),
        "{fetched_text}"
    );
    assert!(
        fetched_text.contains("Select at least one model to update the list."),
        "{fetched_text}"
    );
    assert!(
        fetched_text.contains("\"float\":\"above\""),
        "{fetched_text}"
    );
    assert!(
        fetched_text.contains("\"id\":\"model_picker_popup\""),
        "{fetched_text}"
    );
    assert!(fetched_text.contains("settings_tabs"), "{fetched_text}");
    assert!(fetched_text.contains("prof:0:chat"), "{fetched_text}");

    // Search filters the candidate list without replacing the search input.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "model_picker_search", "value": "model-b" }
    }))
    .await;
    let filtered = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "model_picker_list"
                && text.contains("Showing 1")
                && text.contains("model_pick:1")
        })
        .await;
    let filtered_text = filtered.to_string();
    assert!(!filtered_text.contains("model_pick:0"), "{filtered_text}");

    // Check the filtered model, clear the search, then check the other one.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "model_pick:1",
            "property": "value", "value": true
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "model_picker_list"
            && text.contains("Selected 1 of 2 models")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "model_picker_search", "value": "" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "model_picker_list"
            && text.contains("model_pick:0")
            && text.contains("model_pick:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "model_pick:0",
            "property": "value", "value": true
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "model_picker_list"
            && text.contains("Selected 2 of 2 models")
    })
    .await;

    // Update list replaces the profile model list with the checked candidates.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "model_picker_apply" }
    }))
    .await;
    let applied = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Updated model list: 2 model(s).")
                && text.contains("prof:0:chat")
                && text.contains("group/model-a")
                && text.contains("group/model-b")
        })
        .await;
    let applied_text = applied.to_string();
    assert!(applied_text.contains("model:0:0:id"), "{applied_text}");
    assert!(applied_text.contains("model:0:1:id"), "{applied_text}");
    assert!(applied_text.contains("Model A"), "{applied_text}");
    assert!(applied_text.contains("1000000"), "{applied_text}");
    assert!(applied_text.contains("393216"), "{applied_text}");
    assert!(
        applied_text.contains("model:0:0:reasoning_on"),
        "{applied_text}"
    );
    assert!(applied_text.contains("\"toggle\":true"), "{applied_text}");
    assert!(applied_text.contains("model:0:0:text"), "{applied_text}");
    assert!(applied_text.contains("model:0:0:level:0"), "{applied_text}");
    assert!(applied_text.contains("model:0:0:api:0"), "{applied_text}");
    assert!(applied_text.contains("model:0:0:api:1"), "{applied_text}");
    assert!(applied_text.contains("model:0:0:api:2"), "{applied_text}");
    assert!(applied_text.contains("reasoning_add:0:0"), "{applied_text}");
    assert!(
        applied_text.contains("tools, tool_choice, reasoning"),
        "{applied_text}"
    );

    // Add and remove a reasoning tier row.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "reasoning_add:0:0" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("model:0:0:level:3")
            && text.contains("model:0:0:api:3")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "reasoning_del:0:0:3" }
    }))
    .await;
    host.wait_for(|msg| {
        let msg_text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !msg_text.contains("model:0:0:level:3")
            && msg_text.contains("model:0:0:level:2")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "prof:0:chat",
            "property": "value", "value": 1
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"id\":\"prof:0:chat\"")
            && text.contains("\"value\":1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "save_settings" }
    }))
    .await;
    let saved_render = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Saved page settings.")
        })
        .await;
    let saved_text = saved_render.to_string();
    assert!(
        saved_text.contains("\"id\":\"reasoning_effort\""),
        "{saved_text}"
    );
    assert!(saved_text.contains("Reasoning: default"), "{saved_text}");
    assert!(saved_text.contains("Reasoning: high"), "{saved_text}");
    assert!(
        saved_text.contains("\"id\":\"quick_model\""),
        "{saved_text}"
    );
    assert!(
        saved_text.contains("\"label\":\"Model A · group/model-a\""),
        "{saved_text}"
    );
    assert!(
        saved_text.contains("\"group\":\"127.0.0.1:"),
        "{saved_text}"
    );
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(&host.settings_path).unwrap()).unwrap();
    let models = saved["provider_profiles"][0]["models"].as_array().unwrap();
    assert_eq!(models.len(), 2, "{saved}");
    assert_eq!(models[0]["id"], "group/model-a", "{saved}");
    assert_eq!(models[0]["display_name"], "Model A", "{saved}");
    assert_eq!(models[0]["context_window"], 1_000_000, "{saved}");
    assert_eq!(models[0]["max_output_tokens"], 393_216, "{saved}");
    assert_eq!(models[0]["input_text"], true, "{saved}");
    assert_eq!(models[0]["input_image"], true, "{saved}");
    assert_eq!(models[0]["reasoning"], true, "{saved}");
    assert_eq!(
        models[0]["reasoning_levels"],
        serde_json::json!([
            {"tier": "low", "api_value": "low"},
            {"tier": "high", "api_value": "high"},
            {"tier": "max", "api_value": "max"}
        ]),
        "{saved}"
    );
    assert_eq!(
        models[0]["supported_parameters"],
        serde_json::json!(["tools", "tool_choice", "reasoning"]),
        "{saved}"
    );
    assert_eq!(models[1]["id"], "group/model-b", "{saved}");
    assert_eq!(models[1]["display_name"], "group/model-b", "{saved}");
    assert_eq!(models[1]["context_window"], 1_048_576, "{saved}");
    assert_eq!(models[1]["max_output_tokens"], 524_288, "{saved}");
    assert_eq!(models[1]["input_text"], true, "{saved}");
    assert_eq!(models[1]["input_image"], false, "{saved}");
    assert_eq!(models[1]["reasoning"], true, "{saved}");
    assert_eq!(
        models[1]["reasoning_levels"],
        serde_json::json!([{"tier": "high", "api_value": "high"}]),
        "{saved}"
    );
    assert_eq!(
        models[1]["supported_parameters"],
        serde_json::json!(["tools"]),
        "{saved}"
    );
    assert_eq!(
        saved["provider_profiles"][0]["chat_model"], "group/model-b",
        "{saved}"
    );
    // Select the only configured reasoning level and send a chat message.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "reasoning_effort",
            "property": "value", "value": 1
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("\"id\":\"reasoning_effort\"")
    })
    .await;
    let persisted_reasoning: Value =
        serde_json::from_str(&std::fs::read_to_string(&host.settings_path).unwrap()).unwrap();
    assert_eq!(
        persisted_reasoning["provider_profiles"][0]["models"][1]["reasoning_selected"], "high",
        "{persisted_reasoning}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello reasoner" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reasoned.")
    })
    .await;
    {
        let bodies = chat_bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one chat request: {bodies:?}");
        assert_eq!(bodies[0]["model"], "group/model-b");
        assert_eq!(bodies[0]["reasoning_effort"], "high");
        assert_eq!(bodies[0]["max_tokens"], 524_288);
        let user = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "user")
            .expect("user message");
        assert!(
            user["content"].as_str().unwrap().contains("hello reasoner"),
            "{user}"
        );
    }

    // Quick-switch the active model from the composer bottom bar.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": {
            "page": "chat", "tab": 42, "id": "quick_model",
            "property": "value", "value": 0
        }
    }))
    .await;
    let switched = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Switched model:")
        })
        .await;
    let switched_text = switched.to_string();
    assert!(
        switched_text.contains("\"text\":\"custom/group/model-a\""),
        "{switched_text}"
    );
    assert!(
        switched_text.contains("\"id\":\"quick_model\""),
        "{switched_text}"
    );
    let after_switch: Value =
        serde_json::from_str(&std::fs::read_to_string(&host.settings_path).unwrap()).unwrap();
    assert_eq!(
        after_switch["provider_profiles"][0]["chat_model"], "group/model-a",
        "{after_switch}"
    );
    let seen = requests.lock().await;
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].starts_with("GET /v1/models"), "{seen:?}");
    assert!(seen[1].starts_with("POST /v1/chat/completions"), "{seen:?}");

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
}

#[tokio::test]
async fn e2e_chat_acp_header_menu_sessions_and_auth() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_chat_acp_menu_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn("acp_menu").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
    let first = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    let first_text = first.to_string();
    assert!(first_text.contains("\"id\":\"new_menu\""), "{first_text}");
    assert!(first_text.contains("New ACP conversation"), "{first_text}");
    assert!(first_text.contains("Claude Code"), "{first_text}");
    assert!(first_text.contains("Custom ACP"), "{first_text}");

    // The New ACP conversation entry resets the chat and enters Agent mode.
    let new_acp_index = menu_index(&first, "New ACP conversation").expect("new ACP menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "property": "value", "value": new_acp_index }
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
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello" }
    }))
    .await;
    let greeted = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Hello from ACP.")
        })
        .await;

    // Refresh ACP sessions with no listed sessions yet.
    let refresh_index = menu_index(&greeted, "Refresh ACP sessions").expect("refresh menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "property": "value", "value": refresh_index }
    }))
    .await;
    let listed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Loaded 1 ACP session(s).")
                && msg.to_string().contains("Mock session")
        })
        .await;
    let listed_text = listed.to_string();
    assert!(
        listed_text.contains("Close current ACP session"),
        "{listed_text}"
    );
    assert!(
        listed_text.contains("Delete current ACP session"),
        "{listed_text}"
    );
    assert!(
        listed_text.contains("Sign in to ACP agent"),
        "{listed_text}"
    );

    // Sign in using the menu entry (single mock auth method is used directly).
    let auth_index = menu_index(&listed, "Sign in to ACP agent…").expect("auth menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "property": "value", "value": auth_index }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("ACP authentication completed: mock-auth")
    })
    .await;

    // Close the active session via the menu.
    let close_index = menu_index(&listed, "Close current ACP session").expect("close menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "property": "value", "value": close_index }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Closed the active ACP session.")
    })
    .await;

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_mcp_prompts_slash_panel_and_command() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_chat_mcp_prompts_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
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
    std::fs::write(
        root.join(".winc-complete/mcp.json"),
        serde_json::to_string_pretty(&mcp_config).unwrap(),
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            bodies_srv.lock().await.push((headers, body));
            let chunk = json!({ "choices": [{ "delta": { "content": "MCP prompt done." } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("mcp_prompts").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage", "winc/getEditor"],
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
    let mut mcp_ready = false;
    for _ in 0..100 {
        if std::fs::read_to_string(&mcp_log)
            .map(|text| text.contains("method=prompts/list"))
            .unwrap_or(false)
        {
            mcp_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(mcp_ready, "MCP mock server did not receive prompts/list");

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

    // Typing `/m` surfaces MCP prompts in the slash panel with insertcmd support.
    let mut panel_ready = false;
    for _ in 0..100 {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": "input", "value": "/m" }
        }))
        .await;
        let panel = host
            .wait_for(|msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/update")
                    && msg["params"]["id"] == "slash_panel"
            })
            .await;
        let panel_text = panel.to_string();
        if panel_text.contains("/mcp:mock:greet") {
            assert!(
                panel_text.contains("insertcmd:mcp:mock:greet"),
                "{panel_text}"
            );
            panel_ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(panel_ready, "slash panel never showed /mcp:mock:greet");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "/mcp:mock:greet who=Alice"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("MCP prompt done.")
    })
    .await;

    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one model request");
        let user_msg = bodies[0].1["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .expect("user message");
        let content = user_msg["content"].as_str().unwrap();
        assert!(content.contains("Hello, Alice!"), "content: {content}");
        assert!(!content.contains("/mcp:mock:greet"), "content: {content}");
    }
    let log = std::fs::read_to_string(&mcp_log).unwrap();
    assert!(log.contains("method=prompts/get"), "{log}");
    assert!(log.contains("\"who\":\"Alice\""), "{log}");

    // Missing required argument: keep the draft, show a notice and do not call the model.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/mcp:mock:greet" }
    }))
    .await;
    let missing = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("Missing required MCP prompt argument")
        })
        .await;
    assert!(
        missing.to_string().contains("/mcp:mock:greet"),
        "{}",
        missing.to_string()
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        bodies.lock().await.len(),
        1,
        "missing argument must not trigger a model request"
    );

    // `/help` card also lists MCP prompts.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/help" }
    }))
    .await;
    let help = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("MCP prompts")
        })
        .await;
    let help_text = help.to_string();
    assert!(help_text.contains("/mcp:mock:greet"), "{help_text}");
    assert!(
        help_text.contains("insertcmd:mcp:mock:greet"),
        "{help_text}"
    );

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    let _ = std::fs::remove_dir_all(&root);
    server.abort();
}

#[tokio::test]
async fn e2e_chat_auto_generates_conversation_title() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let is_title_request = body["messages"][0]["content"]
                .as_str()
                .is_some_and(|content| content.contains("Generate a concise conversation title"));
            bodies_srv.lock().await.push(body);
            let reply = if is_title_request {
                "Login bug fix"
            } else {
                "Fixed the login bug."
            };
            let sse = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({ "choices": [{ "delta": { "content": reply } }] })
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("auto_title").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "autoTitle": true
            },
            "workspace": { "path": "C:\\tmp\\auto-title" },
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
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "login bug" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Fixed the login bug.")
    })
    .await;
    // The title event triggers a follow-up render after the background request completes.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Fixed the login bug.")
    })
    .await;

    let history_path = {
        let text = host.settings_path.to_string_lossy().into_owned();
        std::path::PathBuf::from(format!("{}.json", text.trim_end_matches(".panel.json")))
    };
    let mut title = String::new();
    for _ in 0..100 {
        if let Ok(history) = std::fs::read_to_string(&history_path) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&history) {
                title = parsed["conversations"][0]["title"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned();
                if title == "Login bug fix" {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert_eq!(title, "Login bug fix");
    {
        let bodies = bodies.lock().await;
        assert_eq!(
            bodies.len(),
            2,
            "expected chat + title requests: {bodies:?}"
        );
        assert_eq!(bodies[0]["model"], "mock-chat");
        let title_text = serde_json::to_string(&bodies[1]).unwrap();
        assert!(
            title_text.contains("Generate a concise conversation title"),
            "{title_text}"
        );
        assert_eq!(bodies[1]["max_tokens"], 64, "{}", bodies[1]);
    }

    let _ = std::fs::remove_file(&history_path);
    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
}

#[tokio::test]
async fn e2e_chat_in_conversation_search_filters_messages() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let reply = if index == 0 {
                "First answer."
            } else {
                "Second answer."
            };
            let chunk = json!({ "choices": [{ "delta": { "content": reply } }] });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("chat_find").await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText"],
                "requests": ["winc/showPage"],
                "limits": { "ghostBytes": 16384, "ghostLines": 64 }
            },
            "plugin": "remloyal.winc-complete",
            "locale": "en-US",
            "settings": {
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "chatModel": "mock-chat",
                "autoContext": false,
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50
            },
            "workspace": { "path": "C:\\tmp\\find" },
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
    for (question, answer) in [
        ("alpha question", "First answer."),
        ("beta question", "Second answer."),
    ] {
        host.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/submit",
            "params": { "page": "chat", "tab": 42, "id": "input", "value": question }
        }))
        .await;
        host.wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains(answer)
        })
        .await;
    }

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "find" }
    }))
    .await;
    let opened = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("\"id\":\"chat_search\"")
        })
        .await;
    assert!(opened.to_string().contains("\"id\":\"find_close\""));

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "chat_search", "value": "alpha" }
    }))
    .await;
    let filtered = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "chat_root"
                && msg.to_string().contains("Showing 1 matching messages for")
        })
        .await;
    let filtered_text = filtered.to_string();
    assert!(filtered_text.contains("alpha question"), "{filtered_text}");
    assert!(!filtered_text.contains("beta question"), "{filtered_text}");
    assert!(!filtered_text.contains("Second answer."), "{filtered_text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "chat_search", "value": "zzz" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "chat_root"
            && msg.to_string().contains("No messages match")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "find_close" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !msg.to_string().contains("\"id\":\"chat_search\"")
            && msg.to_string().contains("beta question")
            && msg.to_string().contains("Second answer.")
    })
    .await;

    let _ = std::fs::remove_file(&host.settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
}

#[tokio::test]
async fn e2e_chat_multiple_tabs_preserve_drafts_and_background_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let counter = Arc::new(Mutex::new(0usize));
    let counter_srv = counter.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let index = {
                let mut n = counter_srv.lock().await;
                *n += 1;
                *n
            };
            let slow = body.to_string().contains("SLOW background");
            if slow {
                tokio::time::sleep(Duration::from_millis(350)).await;
            }
            let chunk = json!({
                "choices": [{ "delta": { "content": format!("Reply {index}") } }]
            });
            let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("tabs").await;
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
                "debounceMs": 50,
                "autoContext": false
            },
            "workspace": { "path": "C:/tmp/proj" },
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

    // First tab conversation + draft.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello one" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reply 1")
            && text.contains("\"id\":\"send\"")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "draft one" }
    }))
    .await;

    // Open a second tab and send a turn there.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_new" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "session_tab:1").is_some()
            && find_node(nodes, "session_tab:2").is_some()
            && !msg.to_string().contains("Reply 1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello two" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reply 2")
            && text.contains("\"id\":\"send\"")
    })
    .await;

    // Switch back to tab 1: messages and draft are restored.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:1" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reply 1")
            && text.contains("\"value\":\"draft one\"")
            && find_node(&msg["params"]["nodes"], "session_tab:1")
                .is_some_and(|node| node["primary"] == true)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:2" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Reply 2")
            && !text.contains("Reply 1")
            && text.contains("\"value\":\"\"")
    })
    .await;

    // Start a slow turn in tab 2, switch to tab 1 while it runs, and verify the reply is routed
    // back to tab 2 without leaking into tab 1.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "SLOW background" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:1" }
    }))
    .await;
    let background_render = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Reply 1")
                && !text.contains("SLOW background")
                && find_node(nodes, "session_tab:2")
                    .is_some_and(|node| !node["text"].as_str().unwrap_or("").starts_with("●"))
        })
        .await;
    assert!(
        !background_render.to_string().contains("Reply 3"),
        "background reply must not leak into tab 1: {background_render}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:2" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("SLOW background")
            && text.contains("Reply 3")
    })
    .await;

    // Closing the active tab falls back to tab 1 with its draft and messages intact.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:2" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "session_tab:1").is_some()
            && find_node(nodes, "session_tab:2").is_none()
            && text.contains("Reply 1")
            && text.contains("\"value\":\"draft one\"")
    })
    .await;

    // Closing the last tab opens a fresh conversation tab; the old chat stays in history.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:1" }
    }))
    .await;
    let last_closed = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:1").is_none()
                && find_node(nodes, "session_tab:3").is_some()
                && text.contains("Ask about your code.")
                && !text.contains("Reply 1")
        })
        .await;
    assert!(
        last_closed.to_string().contains("session_tab_new"),
        "{last_closed}"
    );

    // Clicking + also opens another tab from an already empty tab, with distinct labels.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_new" }
    }))
    .await;
    let multiple_empty = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:3").is_some()
                && find_node(nodes, "session_tab:4").is_some()
                && text.contains("New chat #3")
                && text.contains("New chat #4")
        })
        .await;
    assert!(
        multiple_empty.to_string().contains("session_tab:4"),
        "{multiple_empty}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
    let _ = std::fs::remove_file(host.settings_path);
}

#[tokio::test]
async fn e2e_chat_open_tabs_restore_after_restart() {
    let tag = "persist_tabs";
    let mut host = HostClient::spawn(tag).await;
    let png_dir = host.history_path.with_extension("assets");
    let _ = std::fs::remove_dir_all(&png_dir);
    std::fs::create_dir_all(&png_dir).unwrap();
    let png_path = png_dir.join("shot.png");
    std::fs::write(
        &png_path,
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3],
    )
    .unwrap();
    host.choose_file_path = Some(png_path.to_string_lossy().to_string());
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
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "autoContext": false
            },
            "workspace": { "path": "C:/tmp/proj" },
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

    // Second tab goes to Agent mode while the first stays in Chat mode.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_new" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "session_tab:2")
                .is_some_and(|node| node["primary"] == true)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
            && find_node(nodes, "session_tab:2")
                .is_some_and(|node| node["primary"] == true)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "attach_image" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("shot.png")
            && text.contains("rmimg:0")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "attach" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("test.py:2")
            && text.contains("rmctx:0")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": {
            "page": "chat", "tab": 42, "id": "input", "value": "draft on tab two"
        }
    }))
    .await;
    let tabs_path = host.history_path.with_extension("tabs.json");
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&tabs_path).unwrap())
        .expect("tab state should be saved");
    assert_eq!(saved["tabs"].as_array().map(Vec::len), Some(2), "{saved}");
    assert_eq!(saved["active_tab_id"], json!(2), "{saved}");
    assert_eq!(saved["tabs"][1]["agent_mode"], json!(true), "{saved}");
    assert_eq!(saved["tabs"][0]["agent_mode"], json!(false), "{saved}");
    assert_eq!(saved["tabs"][1]["draft"], json!("draft on tab two"), "{saved}");
    assert!(
        saved["tabs"][1]["attached"][0]["label"]
            .as_str()
            .unwrap_or("")
            .ends_with("test.py:2"),
        "{saved}"
    );
    assert_eq!(saved["tabs"][1]["attached"][0]["code"], json!("return x"), "{saved}");
    assert_eq!(saved["tabs"][1]["attached_images"][0]["name"], json!("shot.png"), "{saved}");
    let history_path = host.history_path.clone();
    let settings_path = host.settings_path.clone();

    // A fresh plugin process restores the ordered tabs, active tab and per-tab mode.
    let mut host = HostClient::spawn_existing(tag).await;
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
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "autoContext": false
            },
            "workspace": { "path": "C:/tmp/proj" },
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
    let restored = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:1").is_some()
                && find_node(nodes, "session_tab:2").is_some()
                && find_node(nodes, "session_tab:2")
                    .is_some_and(|node| node["primary"] == true)
                && text.contains("New chat #1")
                && text.contains("New chat #2")
                && text.contains("Mode: Agent")
                && text.contains("\"value\":\"draft on tab two\"")
                && text.contains("test.py:2")
                && text.contains("shot.png")
                && text.contains("rmctx:0")
                && text.contains("rmimg:0")
        })
        .await;
    assert!(
        restored.to_string().contains("session_tab:1"),
        "{restored}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:1" }
    }))
    .await;
    let switched = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:1")
                    .is_some_and(|node| node["primary"] == true)
                && msg.to_string().contains("Mode: Chat")
        })
        .await;
    assert!(
        !switched.to_string().contains("draft on tab two")
            && !switched.to_string().contains("test.py:2")
            && !switched.to_string().contains("shot.png"),
        "tab 1 should not inherit tab 2's restored draft/attachments: {switched}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = std::fs::remove_file(history_path);
    let _ = std::fs::remove_file(tabs_path);
    let _ = std::fs::remove_file(settings_path);
    let _ = std::fs::remove_dir_all(&png_dir);
}
