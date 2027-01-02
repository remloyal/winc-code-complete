//! End-to-end tests for prompt cache accounting and configuration:
//! (1) Anthropic cache write tokens in the rendered usage footer and cost estimate,
//! (2) OpenAI-compatible prompt_cache_key / prompt_cache_retention request fields,
//! (3) settings UI controls for prompt cache key and retention.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;
use tokio::time::timeout;

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    history_path: std::path::PathBuf,
    settings_path: std::path::PathBuf,
    secret_value: Option<String>,
}

impl HostClient {
    async fn spawn(tag: &str) -> Self {
        let history_path = std::env::temp_dir().join(format!(
            "winc_complete_e2e_prompt_cache_{tag}_{}.json",
            std::process::id()
        ));
        let settings_path = history_path.with_extension("panel.json");
        let tabs_path = history_path.with_extension("tabs.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        let _ = std::fs::remove_file(&history_path);
        let _ = std::fs::remove_file(&tabs_path);
        let _ = std::fs::remove_file(&settings_path);
        let _ = std::fs::remove_file(&embeddings_path);
        let stderr_cfg = if std::env::var_os("CHAT_E2E_TRACE").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        };
        let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr_cfg)
            .env("WINC_COMPLETE_CHAT_HISTORY", &history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_TABS_STATE", &tabs_path)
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
            history_path,
            settings_path,
            secret_value: None,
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

    async fn respond(&mut self, id: &Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
            .await;
    }

    fn reply_for(&self, method: &str) -> Value {
        match method {
            "winc/getSecret" => json!({ "value": self.secret_value.clone() }),
            "winc/showPage" => json!({}),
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
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        let method = method.to_owned();
                        let result = self.reply_for(&method);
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

    async fn shutdown(mut self) {
        let _ = std::fs::remove_file(&self.settings_path);
        let _ = std::fs::remove_file(&self.history_path);
        self.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
            .await;
        let _ = timeout(Duration::from_secs(5), self.child.wait()).await;
    }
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

async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<(String, Value)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = socket.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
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
    let value = serde_json::from_slice::<Value>(&body).ok()?;
    Some((headers, value))
}

/// Starts a mock Anthropic `/v1/messages` server that records request bodies and replies
/// with an SSE stream reporting cache hit/write/miss usage.
async fn spawn_anthropic_cache_server(
    input_tokens: u64,
    cache_read: u64,
    cache_creation: u64,
    output_tokens: u64,
) -> (String, Arc<Mutex<Vec<(String, Value)>>>, tokio::task::JoinHandle<()>) {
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
            let start = json!({
                "type": "message_start",
                "message": {
                    "id": "msg_cache",
                    "role": "assistant",
                    "usage": {
                        "input_tokens": input_tokens,
                        "output_tokens": 1,
                        "cache_read_input_tokens": cache_read,
                        "cache_creation_input_tokens": cache_creation
                    }
                }
            });
            let sse = format!(
                concat!(
                    "event: message_start\n",
                    "data: {start}\n\n",
                    "event: content_block_start\n",
                    "data: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
                    "event: content_block_delta\n",
                    "data: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"Cached reply.\"}}}}\n\n",
                    "event: content_block_stop\n",
                    "data: {{\"type\":\"content_block_stop\",\"index\":0}}\n\n",
                    "event: message_delta\n",
                    "data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":{output_tokens}}}}}\n\n",
                    "event: message_stop\n",
                    "data: {{\"type\":\"message_stop\"}}\n\n"
                ),
                start = start,
                output_tokens = output_tokens
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}"), seen, server)
}

/// Starts a mock OpenAI-compatible `/chat/completions` SSE server capturing request bodies.
async fn spawn_openai_chat_server(
    content: &'static str,
    usage: Value,
) -> (String, Arc<Mutex<Vec<(String, Value)>>>, tokio::task::JoinHandle<()>) {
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
            let chunk = json!({ "choices": [{ "delta": { "content": content } }] });
            let usage_chunk = json!({ "choices": [], "usage": usage });
            let sse = format!(
                "data: {chunk}\n\ndata: {usage_chunk}\n\ndata: [DONE]\n\n"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}"), seen, server)
}

async fn initialize(host: &mut HostClient, settings: Value, workspace: &std::path::Path) {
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
            "settings": settings,
            "workspace": { "path": workspace.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
}

async fn open_chat_page(host: &mut HostClient) {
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
}

async fn send_chat_message(host: &mut HostClient, text: &str) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": text }
    }))
    .await;
}

#[tokio::test]
async fn e2e_anthropic_cache_write_tokens_usage_and_cost() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_prompt_cache_anthropic_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // input=100k, cache_read=200k, cache_creation=100k, output=100k on claude-sonnet-4:
    // 0.2M * 0.3 + 0.1M * 3.75 + 0.1M * 3.0 + 0.1M * 15.0 = $2.2350
    let (addr, seen, server) =
        spawn_anthropic_cache_server(100_000, 200_000, 100_000, 100_000).await;
    let mut host = HostClient::spawn("anthropic").await;
    host.secret_value = Some("anthropic-test-key".to_owned());
    initialize(
        &mut host,
        json!({
            "provider": "anthropic",
            "baseUrl": addr,
            "chatModel": "claude-sonnet-4",
            "promptCaching": true,
            "autoContext": false,
            "disabledLanguages": "markdown,plaintext",
            "debounceMs": 50
        }),
        &root,
    )
    .await;
    open_chat_page(&mut host).await;

    let footer = "Tokens: 400000 in / 100000 out · cache 200000 hit / 200000 miss / 100000 write · est. $2.2350";
    send_chat_message(&mut host, "Hello cached Claude").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Cached reply.")
            && text.contains(footer)
    })
    .await;

    let seen = seen.lock().await;
    assert_eq!(seen.len(), 1, "one chat request expected");
    let body = &seen[0].1;
    assert_eq!(
        body.to_string().matches("\"cache_control\"").count(),
        2,
        "{body}"
    );

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_custom_provider_sends_prompt_cache_key_and_retention() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_prompt_cache_custom_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let (addr, seen, server) = spawn_openai_chat_server(
        "Custom cached reply.",
        json!({
            "prompt_tokens": 34,
            "completion_tokens": 9,
            "prompt_cache_hit_tokens": 16,
            "prompt_cache_miss_tokens": 18
        }),
    )
    .await;
    let mut host = HostClient::spawn("custom").await;
    initialize(
        &mut host,
        json!({
            "provider": "custom",
            "baseUrl": format!("{addr}/v1"),
            "chatModel": "mock-chat",
            "promptCacheKey": "e2e-session-key",
            "promptCacheRetention": "24h",
            "disabledLanguages": "markdown,plaintext",
            "debounceMs": 50
        }),
        &root,
    )
    .await;
    open_chat_page(&mut host).await;

    send_chat_message(&mut host, "Hello custom").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Custom cached reply.")
            && text.contains("Tokens: 34 in / 9 out · cache 16 hit / 18 miss")
    })
    .await;

    let seen = seen.lock().await;
    assert_eq!(seen.len(), 1, "one chat request expected");
    let headers = &seen[0].0;
    assert!(
        headers.starts_with("POST /v1/chat/completions "),
        "{headers}"
    );
    let body = &seen[0].1;
    assert_eq!(body["prompt_cache_key"], "e2e-session-key", "{body}");
    assert_eq!(body["prompt_cache_retention"], "24h", "{body}");

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_settings_prompt_cache_key_and_retention_controls() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_prompt_cache_settings_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // A chat endpoint that is never called; only settings UI is exercised.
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
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"unused\"}}]}\n\ndata: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("settings").await;
    initialize(
        &mut host,
        json!({
            "provider": "custom",
            "baseUrl": format!("http://{addr}/v1"),
            "chatModel": "mock-chat",
            "promptCacheKey": "initial-key",
            "promptCacheRetention": "24h",
            "disabledLanguages": "markdown,plaintext",
            "debounceMs": 50
        }),
        &root,
    )
    .await;
    open_chat_page(&mut host).await;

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
    let key_node = find_node(&settings["params"]["nodes"], "set_prompt_cache_key")
        .expect("set_prompt_cache_key input node");
    assert_eq!(key_node["type"], "input");
    assert_eq!(key_node["value"], "initial-key");
    let retention_node = find_node(&settings["params"]["nodes"], "set_prompt_cache_retention")
        .expect("set_prompt_cache_retention select node");
    assert_eq!(retention_node["type"], "select");
    assert_eq!(retention_node["value"], 2);
    assert_eq!(
        retention_node["options"],
        json!(["Provider default", "In-memory", "24h"])
    );

    // Edit the key and switch retention to in_memory (index 1).
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "set_prompt_cache_key", "value": "edited-key" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "set_prompt_cache_retention", "value": 1 }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("settings_form")
            && find_node(&msg["params"]["nodes"], "set_prompt_cache_key")
                .is_some_and(|node| node["value"] == "edited-key")
            && find_node(&msg["params"]["nodes"], "set_prompt_cache_retention")
                .is_some_and(|node| node["value"] == 1)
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
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(&host.settings_path).expect("panel settings file"),
    )
    .expect("valid panel settings json");
    assert_eq!(saved["prompt_cache_key"], "edited-key", "{saved}");
    assert_eq!(saved["prompt_cache_retention"], "in_memory", "{saved}");

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
