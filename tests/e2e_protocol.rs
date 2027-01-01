//! End-to-end protocol tests: spawn the plugin binary, play the Winc host over stdio,
//! and drive a mock FIM HTTP server.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

struct Plugin {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

async fn spawn_plugin() -> Plugin {
    spawn_plugin_with_clipboard(None).await
}

async fn spawn_plugin_with_clipboard(clipboard: Option<&str>) -> Plugin {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "winc_complete_protocol_{}_{}",
        std::process::id(),
        stamp
    ));
    let panel = base.with_extension("panel.json");
    let history = base.with_extension("history.json");
    let embeddings = base.with_extension("embeddings.json");
    let _ = std::fs::remove_file(&panel);
    let _ = std::fs::remove_file(&history);
    let _ = std::fs::remove_file(&embeddings);
    let mut command = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("WINC_COMPLETE_PANEL_SETTINGS", &panel)
        .env("WINC_COMPLETE_CHAT_HISTORY", &history)
        .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings)
        .env("WINC_COMPLETE_MCP_USER_CONFIG", history.with_extension("user-mcp.json"))
        .env("WINC_COMPLETE_AGENT_DATA", history.with_extension("agent-data"));
    if let Some(text) = clipboard {
        command.env("WINC_COMPLETE_CLIPBOARD_TEXT", text);
    }
    let mut child = command.spawn().expect("spawn plugin");
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    Plugin {
        child,
        stdin,
        stdout,
    }
}

async fn write_frame<W: AsyncWriteExt + Unpin>(writer: &mut W, msg: &Value) {
    let body = serde_json::to_vec(msg).unwrap();
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await.unwrap();
    writer.write_all(&body).await.unwrap();
    writer.flush().await.unwrap();
}

async fn read_frame<R: AsyncBufReadExt + AsyncReadExt + Unpin>(reader: &mut R) -> Option<Value> {
    let mut len: Option<usize> = None;
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await.ok()?;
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
    reader.read_exact(&mut buf).await.ok()?;
    serde_json::from_slice(&buf).ok()
}

impl Plugin {
    async fn send(&mut self, msg: &Value) {
        let mut msg = msg.clone();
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
        write_frame(&mut self.stdin, &msg).await;
    }

    /// Reads plugin messages, automatically answering plugin→host requests with safe
    /// defaults, until a notification matches `pred`.
    async fn wait_notification<F>(&mut self, mut pred: F, requests: &mut Vec<Value>) -> Value
    where
        F: FnMut(&Value) -> bool,
    {
        let result = timeout(Duration::from_secs(15), async {
            loop {
                let Some(msg) = read_frame(&mut self.stdout).await else {
                    panic!("plugin closed stdout before the expected notification");
                };
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                let method = msg.get("method").and_then(Value::as_str);
                if has_id {
                    if let Some(method) = method {
                        // Request from the plugin to Winc.
                        requests.push(msg.clone());
                        let id = msg["id"].clone();
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/lspServers" => json!({ "servers": [] }),
                            "winc/getEditor" => Value::Null,
                            _ => Value::Null,
                        };
                        write_frame(
                            &mut self.stdin,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
                        )
                        .await;
                        continue;
                    }
                }
                if method.is_some() && pred(&msg) {
                    return msg;
                }
            }
        })
        .await;
        result.expect("timed out waiting for expected plugin notification")
    }

    /// Reads plugin messages until a response with `id` arrives (auto-answering plugin requests).
    async fn wait_response(&mut self, id: u64, requests: &mut Vec<Value>) -> Value {
        let result = timeout(Duration::from_secs(10), async {
            loop {
                let Some(msg) = read_frame(&mut self.stdout).await else {
                    panic!("plugin closed stdout before response {id}");
                };
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        requests.push(msg.clone());
                        let req_id = msg["id"].clone();
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/lspServers" => json!({ "servers": [] }),
                            _ => Value::Null,
                        };
                        write_frame(
                            &mut self.stdin,
                            &json!({ "jsonrpc": "2.0", "id": req_id, "result": result }),
                        )
                        .await;
                        continue;
                    }
                    if msg.get("id").and_then(Value::as_u64) == Some(id) {
                        return msg;
                    }
                }
            }
        })
        .await;
        result.expect("timed out waiting for plugin response")
    }

    async fn shutdown(mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }
}

fn initialize_params(settings: Value) -> Value {
    json!({
        "protocol": 1,
        "version": "0.4.0",
        "capabilities": {
            "revision": 48,
            "notifications": ["winc/setGhostText"],
            "limits": { "ghostBytes": 16384, "ghostLines": 64 }
        },
        "plugin": "remloyal.winc-complete",
        "locale": "en-US",
        "settings": settings,
        "workspace": { "path": "C:\\tmp\\proj" },
        "folders": [],
        "window": {},
        "appearance": {}
    })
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

#[tokio::test]
async fn e2e_custom_provider_ghost_text_and_prefix_following() {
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
            let sse = concat!(
                "data: {\"choices\":[{\"text\":\"    if a <= 1:\\n\"}]}\n\n",
                "data: {\"choices\":[{\"text\":\"        return a\"}]}\n\n",
                "data: {\"choices\":[{\"text\":\"\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":5,\"prompt_cache_hit_tokens\":10,\"prompt_cache_miss_tokens\":10}}\n\n",
                "data: [DONE]\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut plugin = spawn_plugin().await;
    let mut requests = Vec::new();

    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/initialize",
            "params": initialize_params(json!({
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "qwen2.5-coder:7b",
                "template": "qwen-coder",
                "contextSize": "compact",
                "multiline": "auto",
                "debounceMs": 50,
                "disabledLanguages": "markdown,plaintext",
                "customApiKey": ""
            }))
        }))
        .await;

    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentOpened",
            "params": {
                "document": 1,
                "revision": 1,
                "name": "main.py",
                "path": "C:\\tmp\\proj\\main.py",
                "language": "python",
                "readOnly": false,
                "modified": false,
                "text": "def fib(a):\n    "
            }
        }))
        .await;

    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 1,
                "selections": [
                    { "start": { "line": 2, "column": 5 }, "end": { "line": 2, "column": 5 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 2 }
            }
        }))
        .await;

    // User types "x" at the end of line 2.
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentChanged",
            "params": {
                "document": 1,
                "revision": 2,
                "modified": true,
                "baseRevision": 1,
                "changes": [
                    { "start": { "line": 2, "column": 5 }, "end": { "line": 2, "column": 5 }, "text": "x" }
                ]
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 2,
                "selections": [
                    { "start": { "line": 2, "column": 6 }, "end": { "line": 2, "column": 6 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 2 }
            }
        }))
        .await;

    // Wait for the final ghost text published for revision 2.
    let ghost = plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["revision"] == 2
                    && msg["params"]["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("return a"))
            },
            &mut requests,
        )
        .await;
    assert_eq!(ghost["params"]["document"], 1);
    assert_eq!(ghost["params"]["position"]["line"], 2);
    assert_eq!(ghost["params"]["position"]["column"], 6);
    assert_eq!(ghost["params"]["text"], "    if a <= 1:\n        return a");

    // Manual `winc/completion` (Ctrl+Space) offers the active ghost as a popup item.
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 900,
            "method": "winc/completion",
            "params": {
                "document": 1,
                "revision": 2,
                "position": { "line": 2, "column": 6 },
                "trigger": "invoked"
            }
        }))
        .await;
    let reply = plugin.wait_response(900, &mut requests).await;
    let items = reply["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "reply: {reply}");
    assert_eq!(items[0]["insertText"], "    if a <= 1:\n        return a");
    assert_eq!(
        items[0]["range"]["start"],
        json!({ "line": 2, "column": 6 })
    );
    // Automatic triggers must return no items (popup stays out of ghost text's way).
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 901,
            "method": "winc/completion",
            "params": {
                "document": 1,
                "revision": 2,
                "position": { "line": 2, "column": 6 },
                "trigger": "character",
                "character": "."
            }
        }))
        .await;
    let auto = plugin.wait_response(901, &mut requests).await;
    assert!(auto["result"]["items"].as_array().unwrap().is_empty());

    // Verify the compiled Continue template prompt reached the mock server.
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected exactly one FIM request");
        let body = &bodies[0];
        assert_eq!(body["model"], "qwen2.5-coder:7b");
        assert_eq!(body["stream"], true);
        assert!(
            body.get("suffix").is_none(),
            "template mode sends a single prompt"
        );
        let prompt = body["prompt"].as_str().unwrap();
        assert!(
            prompt.contains("<|fim_prefix|>def fib(a):\n    x<|fim_suffix|>"),
            "prompt: {prompt}"
        );
        assert!(prompt.contains("<|file_sep|>main.py"), "prompt: {prompt}");
        assert!(prompt.contains("recent edits"), "prompt: {prompt}");
        assert!(prompt.ends_with("<|fim_middle|>"), "prompt: {prompt}");
        let stop = body["stop"].as_array().unwrap();
        assert!(stop.iter().any(|s| s == "<|fim_middle|>"));
        assert!(stop.iter().any(|s| s == "\n\n\n"));
    }

    // User types a space matching the ghost prefix: keep remaining ghost in sync.
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentChanged",
            "params": {
                "document": 1,
                "revision": 3,
                "modified": true,
                "baseRevision": 2,
                "changes": [
                    { "start": { "line": 2, "column": 6 }, "end": { "line": 2, "column": 6 }, "text": " " }
                ]
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 3,
                "selections": [
                    { "start": { "line": 2, "column": 7 }, "end": { "line": 2, "column": 7 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 2 }
            }
        }))
        .await;

    let followed = plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["revision"] == 3
            },
            &mut requests,
        )
        .await;
    assert_eq!(followed["params"]["position"]["line"], 2);
    assert_eq!(followed["params"]["position"]["column"], 7);
    assert_eq!(
        followed["params"]["text"],
        "   if a <= 1:\n        return a"
    );

    // Accepting the ghost clears internal state without errors.
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/ghostTextAccepted",
            "params": { "document": 1, "position": { "line": 2, "column": 7 } }
        }))
        .await;

    // Winc inserts the accepted suggestion as a document change; the plugin must update its
    // document state but not immediately request another completion.
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentChanged",
            "params": {
                "document": 1,
                "revision": 4,
                "modified": true,
                "baseRevision": 3,
                "changes": [
                    {
                        "start": { "line": 2, "column": 7 },
                        "end": { "line": 2, "column": 7 },
                        "text": "   if a <= 1:\n        return a"
                    }
                ]
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 4,
                "selections": [
                    { "start": { "line": 3, "column": 17 }, "end": { "line": 3, "column": 17 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 4 }
            }
        }))
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let mut unexpected = Vec::new();
    while let Ok(Some(msg)) =
        timeout(Duration::from_millis(100), read_frame(&mut plugin.stdout)).await
    {
        if msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText") {
            unexpected.push(msg);
        }
    }
    assert!(
        unexpected.is_empty(),
        "unexpected ghost after accepting: {unexpected:?}"
    );
    assert_eq!(
        bodies.lock().await.len(),
        1,
        "plugin must not request a new completion for the accepted insertion"
    );

    plugin
        .send(&json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), plugin.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    server.abort();
}

#[tokio::test]
async fn e2e_missing_deepseek_key_shows_no_key_status() {
    let mut plugin = spawn_plugin().await;
    let mut requests = Vec::new();

    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/initialize",
            "params": initialize_params(json!({ "provider": "deepseek" }))
        }))
        .await;

    let status = plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setStatus")
                    && msg["params"]["text"] == "No Key"
            },
            &mut requests,
        )
        .await;
    assert_eq!(status["params"]["text"], "No Key");
    assert_eq!(status["params"]["id"], "winc-complete");

    assert!(
        requests.iter().any(|r| {
            r.get("method").and_then(Value::as_str) == Some("winc/getSecret")
                && r["params"]["key"] == "deepseekApiKey"
        }),
        "expected a winc/getSecret request for deepseekApiKey, got: {requests:?}"
    );

    plugin
        .send(&json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), plugin.child.wait()).await;
    plugin.shutdown().await;
}

async fn read_http_with_path(socket: &mut TcpStream) -> Option<(String, Value)> {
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
    let path = headers
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("")
        .to_owned();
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
    serde_json::from_slice(&body)
        .ok()
        .map(|value| (path, value))
}

#[tokio::test]
async fn e2e_custom_chat_only_gateway_falls_back_to_chat_completions() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let legacy_paths = Arc::new(Mutex::new(Vec::<String>::new()));
    let chat_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let legacy_srv = legacy_paths.clone();
    let chat_srv = chat_bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((path, body)) = read_http_with_path(&mut socket).await else {
                continue;
            };
            let response = if path == "/v1/completions" {
                legacy_srv.lock().await.push(path);
                let payload = r#"{"error":{"message":"magpie serves /v1/chat/completions, /v1/responses","type":"not_found_error"}}"#;
                format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                )
            } else if path == "/v1/chat/completions" {
                chat_srv.lock().await.push(body);
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"return a\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nnot found"
                    .to_owned()
            };
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut plugin = spawn_plugin().await;
    let mut requests = Vec::new();
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/initialize",
            "params": initialize_params(json!({
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "group/deepseek-flash",
                "template": "auto",
                "contextSize": "compact",
                "multiline": "auto",
                "debounceMs": 50,
                "disabledLanguages": "markdown,plaintext",
                "customApiKey": ""
            }))
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentOpened",
            "params": {
                "document": 1,
                "revision": 1,
                "name": "main.py",
                "path": "C:\\tmp\\proj\\main.py",
                "language": "python",
                "readOnly": false,
                "modified": false,
                "text": "def fib(a):\n    "
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 1,
                "selections": [
                    { "start": { "line": 2, "column": 5 }, "end": { "line": 2, "column": 5 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 2 }
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/action",
            "params": { "action": "trigger" }
        }))
        .await;

    let ghost = plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("return a"))
            },
            &mut requests,
        )
        .await;
    assert_eq!(ghost["params"]["text"], "return a");
    assert_eq!(legacy_paths.lock().await.as_slice(), ["/v1/completions"]);
    {
        let bodies = chat_bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one chat fallback request");
        let body = &bodies[0];
        assert_eq!(body["model"], "group/deepseek-flash");
        assert_eq!(body["stream"], true);
        assert!(body["stop"].is_array());
        assert_eq!(body["reasoning_effort"], "low");
        assert!(body["max_tokens"].as_u64().unwrap() >= 512);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[1]["role"], "user");
        let user = messages[1]["content"].as_str().unwrap();
        assert!(user.contains("def fib(a):"), "{user}");
        assert!(user.contains("Code before cursor:"), "{user}");
        assert!(user.contains("main.py"), "{user}");
    }

    plugin
        .send(&json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), plugin.child.wait()).await;
    plugin.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn e2e_multi_candidate_cycling_and_transform_completion() {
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
            let sse = concat!(
                "data: {\"choices\":[{\"index\":0,\"text\":\"alpha()\"},{\"index\":1,\"text\":\"beta()\"}]}\n\n",
                "data: {\"choices\":[{\"index\":0,\"text\":\"\"},{\"index\":1,\"text\":\"\"}]}\n\n",
                "data: [DONE]\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut plugin = spawn_plugin().await;
    let mut requests = Vec::new();
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/initialize",
            "params": initialize_params(json!({
                "provider": "custom",
                "baseUrl": format!("http://{addr}/v1"),
                "model": "qwen2.5-coder:7b",
                "template": "qwen-coder",
                "contextSize": "compact",
                "multiline": "auto",
                "debounceMs": 50,
                "candidates": 2,
                "disabledLanguages": "markdown,plaintext",
                "customApiKey": ""
            }))
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentOpened",
            "params": {
                "document": 1,
                "revision": 1,
                "name": "main.rs",
                "path": "C:\\tmp\\proj\\main.rs",
                "language": "rust",
                "readOnly": false,
                "modified": false,
                "text": "fn main() {\n    "
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 1,
                "selections": [
                    { "start": { "line": 2, "column": 5 }, "end": { "line": 2, "column": 5 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 2 }
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/action",
            "params": { "action": "trigger" }
        }))
        .await;
    let first = plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["text"] == "alpha()"
            },
            &mut requests,
        )
        .await;
    assert_eq!(first["params"]["text"], "alpha()");
    {
        let bodies = bodies.lock().await;
        assert_eq!(bodies[0]["n"], 2);
    }

    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/action",
            "params": { "action": "nextCandidate" }
        }))
        .await;
    plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["text"] == "beta()"
            },
            &mut requests,
        )
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/action",
            "params": { "action": "prevCandidate" }
        }))
        .await;
    plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["text"] == "alpha()"
            },
            &mut requests,
        )
        .await;

    // Transform-mode completion keeps LSP items except exact duplicate insertText.
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "id": 910,
            "method": "winc/completion",
            "params": {
                "document": 1,
                "revision": 1,
                "position": { "line": 2, "column": 5 },
                "trigger": "invoked",
                "items": [
                    { "label": "alpha", "insertText": "alpha()" },
                    { "label": "beta", "insertText": "beta" }
                ]
            }
        }))
        .await;
    let reply = plugin.wait_response(910, &mut requests).await;
    assert_eq!(reply["result"]["keep"], json!([1]));
    let items = reply["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["insertText"], "alpha()");
    assert_eq!(items[1]["insertText"], "beta()");

    let _ = plugin.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn e2e_embeddings_semantic_fim_context() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_protocol_embed_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn main() {\n    \n}\n";
    std::fs::write(root.join("src/main.rs"), source).unwrap();
    std::fs::write(
        root.join("src/auth.rs"),
        "pub fn validate_jwt(token: &str) -> bool {\n    token.starts_with(\"jwt_\")\n}\n",
    )
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let embedding_calls = Arc::new(Mutex::new(0usize));
    let embedding_srv = embedding_calls.clone();
    let fim_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let fim_srv = fim_bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            if body.get("input").is_some() {
                *embedding_srv.lock().await += 1;
                let inputs: Vec<String> = body["input"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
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
                fim_srv.lock().await.push(body);
                let sse = "data: {\"choices\":[{\"text\":\"done()\"}]}\n\ndata: [DONE]\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
            let _ = socket.shutdown().await;
        }
    });

    let mut plugin = spawn_plugin().await;
    let mut requests = Vec::new();
    let mut params = initialize_params(json!({
        "provider": "custom",
        "baseUrl": format!("http://{addr}/v1"),
        "model": "qwen2.5-coder:7b",
        "template": "qwen-coder",
        "contextSize": "compact",
        "multiline": "auto",
        "debounceMs": 50,
        "embeddingModel": "mock-embed",
        "disabledLanguages": "markdown,plaintext",
        "customApiKey": ""
    }));
    params["workspace"] = json!({ "path": root.to_string_lossy() });
    plugin
        .send(&json!({ "jsonrpc": "2.0", "method": "winc/initialize", "params": params }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentOpened",
            "params": {
                "document": 1,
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
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 1,
                "selections": [
                    { "start": { "line": 2, "column": 5 }, "end": { "line": 2, "column": 5 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 3 }
            }
        }))
        .await;
    // Wait for the workspace embedding index to be built.
    for _ in 0..60 {
        if *embedding_calls.lock().await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/action",
            "params": { "action": "trigger" }
        }))
        .await;
    plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["text"] == "done()"
            },
            &mut requests,
        )
        .await;
    {
        let bodies = fim_bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one FIM request");
        let prompt = bodies[0]["prompt"].as_str().unwrap_or("");
        assert!(prompt.contains("Semantic codebase matches:"), "{prompt}");
        assert!(prompt.contains("src/auth.rs"), "{prompt}");
        assert!(prompt.contains("validate_jwt"), "{prompt}");
    }
    let _ = plugin.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_clipboard_context_in_fim_when_enabled() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fim_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let fim_srv = fim_bodies.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(body) = read_http_request(&mut socket).await else {
                continue;
            };
            fim_srv.lock().await.push(body);
            let sse = "data: {\"choices\":[{\"text\":\"done()\"}]}\n\ndata: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let root = std::env::temp_dir().join(format!(
        "winc_complete_clipboard_e2e_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    let source = "fn main() {\n    \n}\n";
    std::fs::write(root.join("src/main.rs"), source).unwrap();

    let mut plugin = spawn_plugin_with_clipboard(Some("clipboard_secret_marker")).await;
    let mut requests = Vec::new();
    let mut params = initialize_params(json!({
        "provider": "custom",
        "baseUrl": format!("http://{addr}/v1"),
        "model": "qwen2.5-coder:7b",
        "template": "qwen-coder",
        "contextSize": "compact",
        "multiline": "auto",
        "debounceMs": 50,
        "clipboardContext": true,
        "disabledLanguages": "markdown,plaintext",
        "customApiKey": ""
    }));
    params["workspace"] = json!({ "path": root.to_string_lossy() });
    plugin
        .send(&json!({ "jsonrpc": "2.0", "method": "winc/initialize", "params": params }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/documentOpened",
            "params": {
                "document": 1,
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
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/selectionChanged",
            "params": {
                "document": 1,
                "revision": 1,
                "selections": [
                    { "start": { "line": 2, "column": 5 }, "end": { "line": 2, "column": 5 }, "reversed": false }
                ],
                "visibleLines": { "start": 1, "end": 3 }
            }
        }))
        .await;
    plugin
        .send(&json!({
            "jsonrpc": "2.0",
            "method": "winc/action",
            "params": { "action": "trigger" }
        }))
        .await;
    plugin
        .wait_notification(
            |msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/setGhostText")
                    && msg["params"]["text"] == "done()"
            },
            &mut requests,
        )
        .await;
    {
        let bodies = fim_bodies.lock().await;
        assert_eq!(bodies.len(), 1, "expected one FIM request");
        let prompt = bodies[0]["prompt"].as_str().unwrap_or("");
        assert!(prompt.contains("// Clipboard:"), "{prompt}");
        assert!(prompt.contains("clipboard_secret_marker"), "{prompt}");
    }
    let _ = plugin.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
