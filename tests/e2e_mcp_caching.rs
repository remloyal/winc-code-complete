//! End-to-end tests for (1) Anthropic explicit prompt caching breakpoints and cache usage
//! accounting and (2) the settings MCP resources & prompts browser.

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
    set_inputs: Vec<String>,
}

impl HostClient {
    async fn spawn(tag: &str) -> Self {
        let history_path = std::env::temp_dir().join(format!(
            "winc_complete_e2e_mcp_caching_{tag}_{}.json",
            std::process::id()
        ));
        let settings_path = history_path.with_extension("panel.json");
        let tabs_path = history_path.with_extension("tabs.json");
        let _ = std::fs::remove_file(&history_path);
        let _ = std::fs::remove_file(&tabs_path);
        let _ = std::fs::remove_file(&settings_path);
        let embeddings_path = history_path.with_extension("embeddings.json");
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
            set_inputs: Vec::new(),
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
                if std::env::var_os("CHAT_E2E_TRACE").is_some() {
                    let s = msg.to_string();
                    eprintln!("HOST<- {}", &s[..s.len().min(400)]);
                }
                recent.push(msg.to_string());
                if recent.len() > 8 {
                    recent.remove(0);
                }
                if let Some(m) = msg.get("method").and_then(Value::as_str) {
                    if m == "winc/setInput" {
                        if let Some(value) = msg["params"]["value"].as_str() {
                            self.set_inputs.push(value.to_owned());
                        }
                    }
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
/// with an SSE stream reporting cache hit/miss usage.
async fn spawn_anthropic_cache_server(
    input_tokens: u64,
    cache_read: u64,
    cache_creation: u64,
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
                    "data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}},\"usage\":{{\"output_tokens\":12}}}}\n\n",
                    "event: message_stop\n",
                    "data: {{\"type\":\"message_stop\"}}\n\n"
                ),
                start = start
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

async fn initialize_chat(
    host: &mut HostClient,
    addr: &str,
    workspace: &std::path::Path,
    prompt_caching: Option<bool>,
) {
    let mut settings = json!({
        "provider": "anthropic",
        "baseUrl": addr,
        "chatModel": "claude-sonnet-4",
        "autoContext": false,
        "disabledLanguages": "markdown,plaintext",
        "debounceMs": 50
    });
    if let Some(enabled) = prompt_caching {
        settings["promptCaching"] = json!(enabled);
    }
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
async fn e2e_anthropic_prompt_caching_breakpoints_and_cache_usage() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_cache_on_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let (addr, seen, server) = spawn_anthropic_cache_server(20, 80, 30).await;
    let mut host = HostClient::spawn("cache_on").await;
    host.secret_value = Some("anthropic-test-key".to_owned());
    initialize_chat(&mut host, &addr, &root, Some(true)).await;

    send_chat_message(&mut host, "Hello cached Claude").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Cached reply.")
            && text.contains("cache 80 hit / 50 miss")
    })
    .await;

    {
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 1, "one chat request expected");
        let headers = &seen[0].0;
        assert!(headers.starts_with("POST /v1/messages "), "{headers}");
        let body = &seen[0].1;
        // Explicit cache breakpoint on the system prompt block.
        let system = body["system"].as_array().expect("system array with caching");
        assert_eq!(system.len(), 1);
        assert_eq!(system[0]["type"], "text");
        assert_eq!(system[0]["cache_control"], json!({ "type": "ephemeral" }));
        assert!(system[0]["text"].as_str().unwrap_or("").len() > 10);
        // Explicit cache breakpoint on the last message's last text block.
        let messages = body["messages"].as_array().expect("messages array");
        let last = messages.last().expect("last message");
        let last_blocks = last["content"]
            .as_array()
            .expect("last message content converted to block array");
        let last_block = last_blocks.last().expect("last content block");
        assert_eq!(last_block["type"], "text");
        assert_eq!(last_block["text"], "Hello cached Claude");
        assert_eq!(last_block["cache_control"], json!({ "type": "ephemeral" }));
        // At most two breakpoints total.
        assert_eq!(body.to_string().matches("\"cache_control\"").count(), 2);
    }

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_anthropic_without_prompt_caching_keeps_plain_request_body() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_cache_off_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let (addr, seen, server) = spawn_anthropic_cache_server(20, 0, 0).await;
    let mut host = HostClient::spawn("cache_off").await;
    host.secret_value = Some("anthropic-test-key".to_owned());
    // promptCaching omitted => defaults to false.
    initialize_chat(&mut host, &addr, &root, None).await;

    send_chat_message(&mut host, "Plain Claude").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Cached reply.")
            && text.contains("Tokens: 20 in / 12 out")
    })
    .await;

    {
        let seen = seen.lock().await;
        assert_eq!(seen.len(), 1, "one chat request expected");
        let body = &seen[0].1;
        assert!(
            !body.to_string().contains("cache_control"),
            "no cache_control expected when promptCaching is off: {body}"
        );
        assert!(
            body["system"].is_string(),
            "system stays a string without caching: {body}"
        );
        assert!(
            body["messages"][0]["content"].is_string(),
            "user content stays a string without caching: {body}"
        );
    }

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_mcp_browser_lists_reads_attaches_resource_and_uses_prompt() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_mcp_browser_{}",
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

    // A chat endpoint that is never called; only the settings/MCP UI is exercised.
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

    let mut host = HostClient::spawn("mcp_browser").await;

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

    // Wait until the mock MCP server has completed its startup list_prompts call.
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
    assert!(mcp_ready, "MCP mock server did not connect");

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

    // Open settings -> Agent & context tab.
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
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("mcp_browser_card")
            && msg.to_string().contains("mcp_browse_toggle")
    })
    .await;

    // Expand the browser: resources/prompts are fetched from the mock MCP server.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mcp_browse_toggle" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mcp_browse_res:0")
            && text.contains("mock://readme")
            && text.contains("mcp_browse_prompt:0")
            && text.contains("greet")
    })
    .await;

    // Read resource 0 and verify the detail card renders.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mcp_browse_res:0" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mock README")
            && text.contains("mock MCP server")
            && text.contains("mcp_browse_attach")
    })
    .await;

    // Attach the resource text to chat context; returns to the chat view.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mcp_browse_attach" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mock://readme")
            && text.contains("Attached MCP resource to chat context.")
            && !text.contains("settings_form")
    })
    .await;

    // Reopen settings and use prompt 0: opens the argument form for `who`.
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
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mcp_browse_prompt:0")
            && text.contains("greet")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mcp_browse_prompt:0" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Prompt: mock/greet")
            && text.contains("mcp_browse_prompt_insert")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "mcp_prompt_arg:0", "value": "Alice" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mcp_browse_prompt_insert" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mock/greet ready")
            && !text.contains("settings_form")
    })
    .await;
    assert!(
        host.set_inputs
            .iter()
            .any(|value| value == "/mcp:mock:greet who=Alice "),
        "expected /mcp:mock:greet who=Alice in composer inputs: {:?}",
        host.set_inputs
    );

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_chat_settings_prompt_caching_toggle_and_save() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_cache_toggle_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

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
            let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn("cache_toggle").await;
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

    // Open settings on the Model & service tab: toggle renders as Disabled.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "settings" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("prompt_caching_toggle")
            && text.contains("\"text\":\"Disabled\"")
    })
    .await;

    // Toggle it on.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "prompt_caching_toggle" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("prompt_caching_toggle")
            && text.contains("\"text\":\"Enabled\"")
    })
    .await;

    // Save the settings: the override is persisted.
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
    assert_eq!(saved["prompt_caching"], json!(true), "{saved}");

    host.shutdown().await;
    server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
