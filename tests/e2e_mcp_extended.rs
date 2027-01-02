//! End-to-end tests for extended MCP browser and server controls:
//! resource templates, custom URI reads, prompt argument forms, per-tool toggles and OAuth clear.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    history_path: std::path::PathBuf,
    settings_path: std::path::PathBuf,
    tokens_path: std::path::PathBuf,
    set_inputs: Vec<String>,
    last_render: Value,
}

impl HostClient {
    async fn spawn(
        tag: &str,
        settings_path: std::path::PathBuf,
        tokens_path: std::path::PathBuf,
    ) -> Self {
        let history_path = std::env::temp_dir().join(format!(
            "winc_complete_e2e_mcp_extended_{tag}_{}.json",
            std::process::id()
        ));
        let tabs_path = history_path.with_extension("tabs.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        for path in [&history_path, &tabs_path, &settings_path, &embeddings_path] {
            let _ = std::fs::remove_file(path);
        }
        let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", &history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_TABS_STATE", &tabs_path)
            .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings_path)
            .env("WINC_COMPLETE_MCP_TOKENS", &tokens_path)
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
            tokens_path,
            set_inputs: Vec::new(),
            last_render: Value::Null,
        }
    }

    async fn send(&mut self, msg: Value) {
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
            "winc/getSecret" => json!({ "value": null }),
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
                if msg.get("method").and_then(Value::as_str) == Some("winc/setInput") {
                    if let Some(value) = msg["params"]["value"].as_str() {
                        self.set_inputs.push(value.to_owned());
                    }
                }
                if msg.get("method").and_then(Value::as_str) == Some("winc/render") {
                    self.last_render = msg.clone();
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
        result.unwrap_or_else(|_| {
            panic!(
                "timed out waiting; recent: {recent:#?}\nlast render: {}",
                self.last_render
            )
        })
    }

    fn find_id(&self, prefix: &str) -> Option<String> {
        fn walk(node: &Value, prefix: &str, out: &mut Vec<String>) {
            if let Some(id) = node.get("id").and_then(Value::as_str) {
                if id.starts_with(prefix) {
                    out.push(id.to_owned());
                }
            }
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for child in children {
                    walk(child, prefix, out);
                }
            }
        }
        let mut ids = Vec::new();
        if let Some(nodes) = self.last_render["params"]["nodes"].as_array() {
            for node in nodes {
                walk(node, prefix, &mut ids);
            }
        }
        ids.into_iter().next()
    }

    async fn click(&mut self, id: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/activate",
            "params": { "page": "chat", "tab": 42, "id": id }
        }))
        .await;
    }

    async fn input(&mut self, id: &str, value: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "winc/input",
            "params": { "page": "chat", "tab": 42, "id": id, "value": value }
        }))
        .await;
    }

    async fn shutdown(mut self) {
        let _ = std::fs::remove_file(&self.settings_path);
        let _ = std::fs::remove_file(&self.history_path);
        let _ = std::fs::remove_file(&self.tokens_path);
        let _ = self
            .send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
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
            let (key, value) = line.split_once(':')?;
            if key.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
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
    serde_json::from_slice(&body).ok().map(|v| (headers, v))
}

async fn spawn_chat_stub() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some(_) = read_http_request(&mut socket).await else {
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
    (format!("http://{addr}/v1"), server)
}

async fn spawn_oauth_mcp_server() -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_, message)) = read_http_request(&mut socket).await else {
                continue;
            };
            let method = message.get("method").and_then(Value::as_str).unwrap_or("");
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            if method == "notifications/initialized" {
                let _ = socket
                    .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                let _ = socket.shutdown().await;
                continue;
            }
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                    "serverInfo": { "name": "oauth-mock", "version": "1.0.0" }
                }),
                "tools/list" => json!({ "tools": [] }),
                "resources/list" => json!({ "resources": [] }),
                "resources/templates/list" => json!({ "resourceTemplates": [] }),
                "prompts/list" => json!({ "prompts": [] }),
                _ => json!({}),
            };
            let payload = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-oauth\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}/mcp"), server)
}

#[tokio::test]
async fn e2e_mcp_templates_prompt_form_tool_toggle_and_oauth_clear() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_mcp_extended_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
    let settings_path = root.join("panel-settings.json");
    let tokens_path = root.join("mcp-tokens.json");
    let mcp_log = root.join("mcp-mock.log");

    let (chat_url, chat_server) = spawn_chat_stub().await;
    let (oauth_url, oauth_server) = spawn_oauth_mcp_server().await;

    let mcp_config = json!({
        "mcpServers": {
            "mock": {
                "command": env!("CARGO_BIN_EXE_winc-complete"),
                "args": ["--mcp-mock"],
                "env": { "WINC_MCP_MOCK_LOG": mcp_log.to_string_lossy() }
            },
            "oauthmock": {
                "url": oauth_url,
                "transport": "http",
                "oauth": {}
            }
        }
    });
    std::fs::write(
        root.join(".winc-complete/mcp.json"),
        serde_json::to_string_pretty(&mcp_config).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &tokens_path,
        serde_json::to_string_pretty(&json!({
            "version": 1,
            "tokens": {
                "cached": {
                    "server": "oauthmock",
                    "url": oauth_url,
                    "client_id": "client-1",
                    "access_token": "tok-test"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let mut host = HostClient::spawn("extended", settings_path.clone(), tokens_path.clone()).await;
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
                "baseUrl": chat_url,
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
    host.click("settings").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("settings_form")
    })
    .await;
    host.click("settings_tab:2").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mcp_server_extras")
            && text.contains("OAuth: Authorized")
    })
    .await;

    // Expand the browser and use a resource template to fill the custom URI input.
    host.click("mcp_browse_toggle").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mcp_browse_template:0")
            && text.contains("mock://files/{path}")
    })
    .await;
    host.click("mcp_browse_template:0").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("URI template: mock://files/{path}")
    })
    .await;
    host.input("mcp_prompt_arg:resource_uri", "mock://files/hello.txt")
        .await;
    host.click("mcp_browse_read_uri").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mock file content for hello.txt")
            && text.contains("mcp_browse_attach")
    })
    .await;

    // Prompt argument form: required validation then command insertion.
    host.click("mcp_browse_prompt:0").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Prompt: mock/greet")
            && text.contains("mcp_browse_prompt_insert")
    })
    .await;
    host.click("mcp_browse_prompt_insert").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Missing required argument(s): who")
    })
    .await;
    host.input("mcp_prompt_arg:0", "Bob").await;
    // Click dedupe window in handle_chat_action: wait before clicking the same id again.
    tokio::time::sleep(Duration::from_millis(700)).await;
    host.click("mcp_browse_prompt_insert").await;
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
            .any(|value| value == "/mcp:mock:greet who=Bob "),
        "expected /mcp:mock:greet who=Bob in composer inputs: {:?}",
        host.set_inputs
    );

    // Per-tool toggle: disable `echo` then re-enable it without reconnecting.
    host.click("settings").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("settings_form")
    })
    .await;
    host.click("settings_tab:2").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("mcp_server_extras")
    })
    .await;
    let toggle_id = host
        .find_id("mcp_tool_toggle:")
        .expect("tool toggle button rendered");
    host.click(&toggle_id).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("MCP tool mock/echo disabled.")
    })
    .await;
    for _ in 0..20 {
        if settings_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(&settings_path).unwrap_or_else(|err| {
            panic!("panel settings file ({}) missing: {err}; render={}", settings_path.display(), host.last_render)
        }),
    )
    .expect("valid settings json");
    assert_eq!(
        saved["mcp_disabled_tools"],
        json!(["mock::echo"]),
        "{saved}"
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    host.click(&toggle_id).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("MCP tool mock/echo enabled.")
    })
    .await;
    let saved: Value = std::fs::read_to_string(&settings_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(Value::Null);
    assert!(saved["mcp_disabled_tools"].is_null(), "{saved}");

    // OAuth re-authorize: clears the cached token, marks pending, and reconnects.
    let reauth_id = host
        .find_id("mcp_oauth_reauth:")
        .expect("OAuth re-authorize button rendered");
    host.click(&reauth_id).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("Opening browser for OAuth authorization…")
    })
    .await;
    let tokens: Value =
        serde_json::from_str(&std::fs::read_to_string(&tokens_path).expect("token file"))
            .expect("valid token json");
    assert_eq!(tokens["tokens"], json!({}), "{tokens}");

    // OAuth clear: removes the cached token and triggers a reconnect.
    let clear_id = host
        .find_id("mcp_oauth_clear:")
        .expect("OAuth clear button rendered");
    host.click(&clear_id).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Cleared OAuth token for oauthmock.")
    })
    .await;
    let tokens: Value =
        serde_json::from_str(&std::fs::read_to_string(&tokens_path).expect("token file"))
            .expect("valid token json");
    assert_eq!(tokens["tokens"], json!({}), "{tokens}");

    host.shutdown().await;
    chat_server.abort();
    oauth_server.abort();
    let _ = std::fs::remove_dir_all(&root);
}
