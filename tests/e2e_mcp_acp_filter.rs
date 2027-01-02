//! Integration tests for the stdio MCP proxy, workspace MCP disabled-tool filtering and ACP
//! session forwarding of proxy-wrapped MCP servers.

use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

struct StdioMcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl StdioMcp {
    async fn spawn(cmd: &mut Command) -> Self {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn mcp process");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    async fn send(&mut self, msg: &Value) {
        let mut line = msg.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn read_line(&mut self) -> Value {
        let mut line = String::new();
        let read = timeout(Duration::from_secs(15), self.stdout.read_line(&mut line))
            .await
            .expect("timed out reading MCP reply")
            .expect("read MCP reply");
        assert!(read > 0, "MCP process closed stdout");
        serde_json::from_str(&line).expect("valid MCP JSON reply")
    }

    async fn request(&mut self, msg: Value) -> Value {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        self.send(&msg).await;
        loop {
            let reply = self.read_line().await;
            if reply.get("id") == Some(&id) {
                return reply;
            }
        }
    }

    async fn shutdown(mut self) {
        drop(self.stdin);
        let _ = timeout(Duration::from_secs(5), self.child.wait()).await;
    }
}

fn mock_proxy_config() -> Value {
    json!({
        "name": "mock",
        "command": env!("CARGO_BIN_EXE_winc-complete"),
        "args": ["--mcp-mock"]
    })
}

async fn spawn_proxy(disabled: &[&str]) -> StdioMcp {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
    cmd.arg("--mcp-proxy")
        .env(
            "WINC_MCP_PROXY_CONFIG",
            serde_json::to_string(&mock_proxy_config()).unwrap(),
        )
        .env(
            "WINC_MCP_PROXY_DISABLED",
            serde_json::to_string(disabled).unwrap(),
        );
    StdioMcp::spawn(&mut cmd).await
}

#[tokio::test]
async fn proxy_filters_disabled_tools_and_passes_through_capabilities() {
    let mut proxy = spawn_proxy(&["echo"]).await;
    let init = proxy
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }
        }))
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "winc-mcp-proxy");
    assert_eq!(init["result"]["protocolVersion"], "2024-11-05");
    assert!(init["result"]["capabilities"].get("tools").is_some(), "{init}");
    assert!(init["result"]["capabilities"].get("prompts").is_some(), "{init}");
    assert!(init["result"]["capabilities"].get("resources").is_some(), "{init}");
    proxy
        .send(&json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}))
        .await;

    let tools = proxy
        .request(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, vec!["add"], "{tools}");

    let disabled_call = proxy
        .request(json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params": { "name": "echo", "arguments": { "text": "hi" } }
        }))
        .await;
    assert_eq!(disabled_call["result"]["isError"], true, "{disabled_call}");
    assert_eq!(
        disabled_call["result"]["content"][0]["text"],
        "Tool disabled in Winc Complete settings"
    );

    let add = proxy
        .request(json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params": { "name": "add", "arguments": { "a": 2, "b": 3 } }
        }))
        .await;
    assert_eq!(add["result"]["isError"], false, "{add}");
    assert_eq!(add["result"]["content"][0]["text"], "sum: 5");

    let prompts = proxy
        .request(json!({"jsonrpc":"2.0","id":5,"method":"prompts/list","params":{}}))
        .await;
    assert_eq!(prompts["result"]["prompts"][0]["name"], "greet");
    let prompt = proxy
        .request(json!({
            "jsonrpc":"2.0","id":6,"method":"prompts/get",
            "params": { "name": "greet", "arguments": { "who": "Alice" } }
        }))
        .await;
    assert_eq!(
        prompt["result"]["messages"][0]["content"]["text"],
        "Hello, Alice!"
    );

    let resources = proxy
        .request(json!({"jsonrpc":"2.0","id":7,"method":"resources/list","params":{}}))
        .await;
    assert_eq!(resources["result"]["resources"][0]["uri"], "mock://readme");
    let templates = proxy
        .request(json!({"jsonrpc":"2.0","id":8,"method":"resources/templates/list","params":{}}))
        .await;
    assert_eq!(
        templates["result"]["resourceTemplates"][0]["uriTemplate"],
        "mock://files/{path}"
    );
    let read = proxy
        .request(json!({
            "jsonrpc":"2.0","id":9,"method":"resources/read",
            "params": { "uri": "mock://readme" }
        }))
        .await;
    assert!(read["result"]["contents"][0]["text"]
        .as_str()
        .unwrap_or("")
        .contains("# Mock README"), "{read}");

    let unknown = proxy
        .request(json!({"jsonrpc":"2.0","id":10,"method":"unknown/method","params":{}}))
        .await;
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");

    let ping = proxy
        .request(json!({"jsonrpc":"2.0","id":11,"method":"ping","params":{}}))
        .await;
    assert_eq!(ping["result"], json!({}));
    proxy.shutdown().await;
}

#[tokio::test]
async fn proxy_without_disabled_tools_exposes_all_tools() {
    let mut proxy = spawn_proxy(&[]).await;
    let init = proxy
        .request(json!({
            "jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}
        }))
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "winc-mcp-proxy");
    let tools = proxy
        .request(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(names, vec!["echo", "add"], "{tools}");
    let echo = proxy
        .request(json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params": { "name": "echo", "arguments": { "text": "hello" } }
        }))
        .await;
    assert_eq!(echo["result"]["content"][0]["text"], "echo: hello");
    proxy.shutdown().await;
}

#[tokio::test]
async fn workspace_stdio_server_honors_disabled_tools_env() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_ws_disabled_env_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.txt"), "hello\n").unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
    cmd.arg("--mcp-workspace")
        .arg(&root)
        .env("WINC_MCP_DISABLED_TOOLS", r#"["read_file"]"#);
    let mut server = StdioMcp::spawn(&mut cmd).await;
    let tools = server
        .request(json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
        .await;
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(!names.contains(&"read_file"), "{tools}");
    assert!(names.contains(&"list_directory"), "{tools}");
    let call = server
        .request(json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params": { "name": "read_file", "arguments": { "path": "notes.txt" } }
        }))
        .await;
    assert_eq!(call["result"]["isError"], true, "{call}");
    assert_eq!(
        call["result"]["content"][0]["text"],
        "Tool disabled in Winc Complete settings"
    );
    let list = server
        .request(json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params": { "name": "list_directory", "arguments": {} }
        }))
        .await;
    assert_eq!(list["result"]["isError"], false, "{list}");
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// ACP session/new forwarding e2e
// ---------------------------------------------------------------------------

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl HostClient {
    async fn spawn(envs: &[(String, String)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
        }
    }

    async fn send(&mut self, msg: Value) {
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
        let mut recent = Vec::new();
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
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/showPage" => json!({}),
                            _ => Value::Null,
                        };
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

    async fn click(&mut self, id: &str) {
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
        let _ = timeout(Duration::from_secs(5), self.child.wait()).await;
    }
}

fn text_of(node: &Value) -> &str {
    node.get("text").and_then(Value::as_str).unwrap_or("").trim()
}

fn find_tool_toggle(node: &Value, tool: &str) -> Option<String> {
    if let Some(items) = node.as_array() {
        return items
            .iter()
            .find_map(|child| find_tool_toggle(child, tool));
    }
    let children = node.get("children").and_then(Value::as_array)?;
    if children.iter().any(|child| text_of(child) == tool) {
        for child in children {
            if let Some(id) = child.get("id").and_then(Value::as_str) {
                if id.starts_with("mcp_tool_toggle:") {
                    return Some(id.to_owned());
                }
            }
        }
    }
    for child in children {
        if let Some(found) = find_tool_toggle(child, tool) {
            return Some(found);
        }
    }
    None
}

fn env_value(server: &Value, key: &str) -> Option<String> {
    server["env"]
        .as_array()?
        .iter()
        .find(|item| item["name"] == key)
        .and_then(|item| item["value"].as_str())
        .map(str::to_owned)
}

async fn wait_log_contains(path: &std::path::Path, needle: &str) {
    for _ in 0..150 {
        if std::fs::read_to_string(path)
            .map(|text| text.contains(needle))
            .unwrap_or(false)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "log {} never contained {needle}: {:?}",
        path.display(),
        std::fs::read_to_string(path)
    );
}

#[tokio::test]
async fn e2e_mcp_acp_session_forwards_proxy_entry_when_tool_disabled() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_e2e_mcp_acp_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
    let settings_path = root.join("panel-settings.json");
    let history_path = root.join("chat-history.json");
    let tabs_path = root.join("tabs.json");
    let embeddings_path = root.join("embeddings.json");
    let user_mcp_path = root.join("user-mcp.json");
    let agent_data_path = root.join("agent-data");
    let mcp_log = root.join("mcp-mock.log");
    let acp_log = root.join("acp-mock.log");
    let _ = std::fs::remove_file(&settings_path);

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

    let acp_command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let mut host = HostClient::spawn(&[
        ("WINC_COMPLETE_CHAT_HISTORY".into(), history_path.to_string_lossy().into()),
        ("WINC_COMPLETE_PANEL_SETTINGS".into(), settings_path.to_string_lossy().into()),
        ("WINC_COMPLETE_TABS_STATE".into(), tabs_path.to_string_lossy().into()),
        ("WINC_COMPLETE_EMBEDDINGS_CACHE".into(), embeddings_path.to_string_lossy().into()),
        ("WINC_COMPLETE_MCP_USER_CONFIG".into(), user_mcp_path.to_string_lossy().into()),
        ("WINC_COMPLETE_AGENT_DATA".into(), agent_data_path.to_string_lossy().into()),
        ("WINC_ACP_MOCK_LOG".into(), acp_log.to_string_lossy().into()),
    ])
    .await;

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
                "autoTitle": false,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": acp_command
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    }))
    .await;
    wait_log_contains(&mcp_log, "method=prompts/list").await;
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

    // Open settings -> Agent tab -> disable the `echo` tool.
    host.click("settings").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("settings_form")
    })
    .await;
    host.click("settings_tab:2").await;
    let render = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("mcp_server_extras")
                && text.contains("mcp_tool_toggle")
        })
        .await;
    let toggle_id = find_tool_toggle(&render["params"]["nodes"], "echo")
        .expect("echo tool toggle rendered");
    host.click(&toggle_id).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("MCP tool mock/echo disabled.")
    })
    .await;
    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(&settings_path).expect("panel settings file"),
    )
    .expect("valid settings json");
    assert_eq!(saved["mcp_disabled_tools"], json!(["mock::echo"]), "{saved}");

    // Return to chat and switch to Agent mode to trigger ACP session/new.
    host.click("settings_back").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !msg.to_string().contains("settings_form")
    })
    .await;
    host.click("mode").await;
    host.click("mode_set:agent").await;
    wait_log_contains(&acp_log, "session/new:").await;
    let log = std::fs::read_to_string(&acp_log).unwrap();
    let line = log
        .lines()
        .find(|line| line.starts_with("session/new: "))
        .expect("session/new log line");
    let params: Value = serde_json::from_str(&line["session/new: ".len()..]).expect("valid params");
    let servers = params["mcpServers"].as_array().expect("mcpServers array");
    let mock = servers
        .iter()
        .find(|server| server["name"] == "mock")
        .expect("mock server forwarded");
    assert!(mock.get("type").is_none(), "{mock}");
    let command = mock["command"].as_str().unwrap_or("");
    assert!(
        command.contains("winc-complete") && !command.starts_with(r"\\?\"),
        "{mock}"
    );
    assert_eq!(mock["args"], json!([]));
    let config_json = env_value(mock, "WINC_MCP_PROXY_CONFIG").expect("proxy config env");
    let config: Value = serde_json::from_str(&config_json).expect("valid proxy config");
    assert_eq!(config["name"], "mock");
    assert_eq!(config["args"], json!(["--mcp-mock"]));
    assert_eq!(
        env_value(mock, "WINC_MCP_PROXY_DISABLED").as_deref(),
        Some("[\"echo\"]")
    );

    host.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
