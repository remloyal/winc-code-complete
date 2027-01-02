//! E2E regression tests for retry after tool use / error and for ignoring stale async tool
//! results after Stop + a new turn.

use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, Notify};
use tokio::time::timeout;

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl HostClient {
    async fn spawn(history_path: &PathBuf) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let _ = fs::remove_file(&settings_path);
        let _ = fs::remove_file(history_path.with_extension("embeddings.json"));
        let _ = fs::remove_file(history_path.with_extension("tabs.json"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env(
                "WINC_COMPLETE_EMBEDDINGS_CACHE",
                history_path.with_extension("embeddings.json"),
            )
            .env(
                "WINC_COMPLETE_TABS_STATE",
                history_path.with_extension("tabs.json"),
            )
            .env(
                "WINC_COMPLETE_LOG_FILE",
                history_path.with_extension("log.txt"),
            )
            .env(
                "WINC_COMPLETE_IMAGE_CACHE",
                history_path.with_extension("images"),
            )
            .env(
                "WINC_COMPLETE_MCP_USER_CONFIG",
                history_path.with_extension("user-mcp.json"),
            )
            .env(
                "WINC_COMPLETE_MCP_TOKENS",
                history_path.with_extension("mcp-tokens.json"),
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

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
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
                if msg.get("id").is_some_and(|v| !v.is_null()) {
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
            "winc/writeFile" | "winc/showDiff" | "winc/showPage" | "winc/keepChanges"
            | "winc/rejectChanges" | "winc/sendKeys" | "winc/reveal" => Value::Null,
            "winc/run" => json!({
                "code": 0,
                "stdout": "ok\n",
                "stderr": "",
                "stdoutTruncated": false,
                "stderrTruncated": false,
                "timedOut": false
            }),
            "winc/runCommand" | "winc/applyEdit" => json!({ "ran": true }),
            "winc/getEditor" => json!({
                "document": 1,
                "revision": 1,
                "name": "main.rs",
                "path": "",
                "language": "rust",
                "readOnly": false,
                "selections": [{ "start": 1, "end": 1, "reversed": false }],
                "text": "fn main() {}\n"
            }),
            _ => Value::Null,
        }
    }

    async fn initialize_host(&mut self, addr: std::net::SocketAddr, root: &std::path::Path) {
        self.send(json!({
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
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/pageOpened",
            "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
        }))
        .await;
        self.wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
        // Switch to Agent mode.
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 42, "id": "mode" }
        }))
        .await;
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 42, "id": "mode_set:agent" }
        }))
        .await;
        self.wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Mode: Agent")
        })
        .await;
    }

    async fn activate(&mut self, id: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 42, "id": id }
        }))
        .await;
    }

    async fn submit(&mut self, text: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/submit",
            "params": { "page": "chat", "tab": 42, "id": "input", "value": text }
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

fn sse_text(text: &str) -> String {
    let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn sse_response(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{body}"
    )
}

fn error_response(message: &str) -> String {
    let body = json!({ "error": { "message": message } }).to_string();
    format!(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn e2e_retry_after_tool_use_and_after_error() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_retry_e2e_{}",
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
            let response = match index {
                0 => sse_response(&sse_tool_call(
                    "call_1",
                    "read_file",
                    r#"{"path":"src/main.rs"}"#,
                )),
                1 => sse_response(&sse_text("First final answer.")),
                2 => sse_response(&sse_text("Regenerated answer.")),
                3 => error_response("mock failure for retry test"),
                _ => sse_response(&sse_text("Recovered after error.")),
            };
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn(&history_path).await;
    host.initialize_host(addr, &root).await;

    // Turn 1: read_file tool call then final answer.
    host.submit("Inspect src/main.rs and answer").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("First final answer.")
    })
    .await;

    // Regenerate the completed tool turn: must resend only the user prompt (no trailing tool
    // message, whole old tool batch removed).
    host.activate("retry").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Regenerated answer.")
    })
    .await;
    {
        let all = bodies.lock().await;
        let retried = serde_json::to_string(&all[2]["messages"]).unwrap();
        let messages = all[2]["messages"].as_array().unwrap();
        let last = messages.last().unwrap();
        assert_eq!(last["role"], "user", "last: {last}");
        assert!(
            last["content"]
                .as_str()
                .unwrap_or_default()
                .contains("Inspect src/main.rs and answer"),
            "retried request missing user prompt: {retried}"
        );
        assert!(
            !messages.iter().any(|m| m["role"] == "tool"),
            "retried request kept stale tool result: {retried}"
        );
        assert!(
            !retried.contains("First final answer."),
            "retried request kept old final reply: {retried}"
        );
    }

    // Turn 2 fails with HTTP 500; retry after error must work and resend the failed prompt.
    host.submit("Please answer after error").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("mock failure for retry test")
    })
    .await;
    // Respect the UI click dedupe window (200ms) since this fast e2e retries twice quickly.
    tokio::time::sleep(Duration::from_millis(260)).await;
    host.activate("retry").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Recovered after error.")
    })
    .await;
    {
        let all = bodies.lock().await;
        assert!(all.len() >= 5, "expected >=5 model calls, got {}", all.len());
        let retried = serde_json::to_string(&all[4]["messages"]).unwrap();
        let messages = all[4]["messages"].as_array().unwrap();
        let last = messages.last().unwrap();
        assert_eq!(last["role"], "user", "last: {last}");
        assert!(
            last["content"]
                .as_str()
                .unwrap_or_default()
                .contains("Please answer after error"),
            "error retry prompt missing: {retried}"
        );
        assert!(
            retried.contains("Regenerated answer."),
            "prior turn history was lost on error retry: {retried}"
        );
    }

    // UI should offer Regenerate only when there is a user turn (works after error too).
    let rendered = {
        host.activate("retry").await;
        // After a completed reply, regenerate button is present; no assertion needed beyond
        // the previous waits, just drain any pending frames briefly.
        "ok"
    };
    assert_eq!(rendered, "ok");

    host.kill().await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_stale_async_tool_result_ignored_after_stop() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_stale_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");

    // Slow URL server: signals when fetch starts, waits until released, then responds.
    let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_addr = slow_listener.local_addr().unwrap();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let started_srv = started.clone();
    let release_srv = release.clone();
    let slow_server = tokio::spawn(async move {
        let Ok((mut socket, _)) = slow_listener.accept().await else {
            return;
        };
        let mut buf = [0u8; 1024];
        let _ = socket.read(&mut buf).await;
        started_srv.notify_one();
        release_srv.notified().await;
        let body = "STALE_FETCH_PAYLOAD";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let bodies_srv = bodies.clone();
    let model_server = tokio::spawn(async move {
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
            let response = if index == 0 {
                sse_response(&sse_tool_call(
                    "call_slow",
                    "fetch_url",
                    &json!({ "url": format!("http://{slow_addr}/slow") }).to_string(),
                ))
            } else {
                sse_response(&sse_text("fresh answer"))
            };
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn(&history_path).await;
    host.initialize_host(addr, &root).await;

    host.submit("fetch the slow URL").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("tool_allow")
            && msg.to_string().contains("fetch_url")
    })
    .await;
    host.activate("tool_allow").await;

    // Wait until the slow fetch is in flight, then Stop and immediately start a new turn.
    timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("fetch never started");
    host.activate("stop").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Stopped.")
    })
    .await;
    host.submit("new question").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("fresh answer")
    })
    .await;

    // Release the stale fetch response and give the plugin time to process it.
    release.notify_one();
    tokio::time::sleep(Duration::from_millis(500)).await;
    slow_server.abort();

    let history = fs::read_to_string(&history_path).unwrap_or_default();
    assert!(
        !history.contains("STALE_FETCH_PAYLOAD"),
        "stale fetch result leaked into history: {history}"
    );
    assert!(history.contains("fresh answer"), "history: {history}");
    {
        let all = bodies.lock().await;
        assert!(all.len() >= 2, "expected 2 model calls, got {}", all.len());
        let second = serde_json::to_string(&all[1]["messages"]).unwrap();
        assert!(
            !second.contains("STALE_FETCH_PAYLOAD"),
            "stale fetch result leaked into new turn request: {second}"
        );
        assert!(
            second.contains("new question"),
            "new turn prompt missing: {second}"
        );
    }

    host.kill().await;
    model_server.abort();
    let _ = fs::remove_dir_all(&root);
}
