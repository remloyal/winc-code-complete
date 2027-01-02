//! End-to-end tests for ACP routing/delegation: Auto mode delegation with command and
//! session option overrides, expanded detail card, and parallel `delegate_to_acp` calls with
//! individual cancellation.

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

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl HostClient {
    async fn spawn_with_panel_settings(
        history_path: &PathBuf,
        panel_settings: &Value,
        mock_log: &Path,
        env: &[(&str, &str)],
    ) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let _ = fs::write(
            &settings_path,
            serde_json::to_string_pretty(panel_settings).unwrap_or_default(),
        );
        let embeddings_path = history_path.with_extension("embeddings.json");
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
            )
            .env("WINC_ACP_MOCK_LOG", mock_log);
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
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
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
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
            "winc/lspServers" => json!({
                "servers": [{ "name": "rust-analyzer", "encoding": "utf-8" }]
            }),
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
            "winc/runCommand" => json!({ "ran": true }),
            "winc/openTerminal" => json!({ "id": 12 }),
            "winc/terminalOutput" => json!({
                "output": "ready\n",
                "truncated": false,
                "exitStatus": 0
            }),
            _ => Value::Null,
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

fn sse_text(text: &str) -> String {
    let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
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

async fn wait_log(path: &Path, needles: &[&str]) -> String {
    timeout(Duration::from_secs(15), async {
        loop {
            let log = fs::read_to_string(path).unwrap_or_default();
            if needles.iter().all(|needle| log.contains(needle)) {
                return log;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for mock log {:?}; got: {}",
            needles,
            fs::read_to_string(path).unwrap_or_default()
        )
    })
}

fn base_initialize(addr: Option<std::net::SocketAddr>, root: &Path) -> Value {
    json!({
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
                "baseUrl": format!(
                    "http://{}/v1",
                    addr.map(|a| a.to_string()).unwrap_or_else(|| "127.0.0.1:1".to_owned())
                ),
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "builtin",
                "approvalPolicy": "auto"
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [],
            "window": {},
            "appearance": {}
        }
    })
}

async fn enter_agent_mode(host: &mut HostClient, tab: u64) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": tab, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": tab, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
    })
    .await;
}

#[tokio::test]
async fn e2e_auto_routing_applies_command_and_option_overrides_without_card() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_auto_route_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    // `preset` is "claude" but `command` overrides it; the mock log proves the override ran.
    let panel_settings = json!({
        "acp_routing": {
            "mode": "auto",
            "agents": [{
                "preset": "claude",
                "label": "Mock Route",
                "roles": ["review"],
                "command": command,
                "model": "mock-model-2",
                "mode": "architect",
                "config_options": { "verbosity": "high", "fast": true },
                "enabled": true,
                "is_default": true
            }]
        }
    });
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[],
    )
    .await;
    host.send(base_initialize(None, &root)).await;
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
    enter_agent_mode(&mut host, 42).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "Please review this change ACP_MODES"
        }
    }))
    .await;
    // Auto mode delegates immediately: no route_use confirmation button appears.
    let running = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "delegation_card").is_some()
                && msg.to_string().contains("Running · Mock Route")
        })
        .await;
    let running_text = running.to_string();
    assert!(!running_text.contains("route_use"), "{running_text}");
    assert!(
        !running_text.contains("Route this task to an ACP agent?"),
        "{running_text}"
    );

    let log = wait_log(
        &mock_log,
        &[
            "session/new:",
            "set_config_option:",
            "configId\":\"model\"",
            "mock-model-2",
            "set_mode:",
            "modeId\":\"architect\"",
            "configId\":\"fast\"",
            "configId\":\"verbosity\"",
            "prompt: Please review this change ACP_MODES",
        ],
    )
    .await;
    assert!(log.contains("set_config_option:"), "{log}");

    let done = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Done · Mock Route")
                && text.contains("Hello from ACP.")
        })
        .await;
    assert!(find_node(&done["params"]["nodes"], "delegation_task:1").is_some());

    // Expand the delegated task detail card and check the captured thought/steps/output.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "deleg_detail:1" }
    }))
    .await;
    let expanded = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("deleg_thought:1")
                && text.contains("Inspecting modes and options.")
                && text.contains(
                    "options: model=mock-model-2, mode=architect, fast=true, verbosity=high",
                )
        })
        .await;
    assert!(find_node(&expanded["params"]["nodes"], "deleg_prompt:1").is_some());
    assert!(find_node(&expanded["params"]["nodes"], "deleg_answer:1").is_some());
    assert!(expanded.to_string().contains("Hide"));

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;

    // Restart with the same history: persisted delegated task cards are restored.
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[],
    )
    .await;
    host.send(base_initialize(None, &root)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("delegation_task:1")
            && text.contains("Done · Mock Route")
    })
    .await;
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_parallel_delegate_to_acp_tools_and_individual_cancel() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_parallel_delegate_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = json!({
        "always_allow_tools": ["delegate_to_acp"],
        "acp_routing": {
            "mode": "manual",
            "agents": [{
                "preset": "custom",
                "label": "Mock Route",
                "roles": ["review"],
                "command": command,
                "enabled": true,
                "is_default": true
            }]
        }
    });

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
            let call_index = {
                let mut all = bodies_srv.lock().await;
                all.push(body);
                all.len() - 1
            };
            let sse = if call_index == 0 {
                let first = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        {
                            "index": 0,
                            "id": "call_stuck",
                            "type": "function",
                            "function": { "name": "delegate_to_acp", "arguments": "" }
                        },
                        {
                            "index": 1,
                            "id": "call_slow",
                            "type": "function",
                            "function": { "name": "delegate_to_acp", "arguments": "" }
                        }
                    ] } }]
                });
                let second = json!({
                    "choices": [{ "delta": { "tool_calls": [
                        {
                            "index": 0,
                            "function": {
                                "arguments": "{\"task\":\"ACP_STUCK stuck task\",\"role\":\"review\"}"
                            }
                        },
                        {
                            "index": 1,
                            "function": {
                                "arguments": "{\"task\":\"ACP_SLOW quick task\",\"role\":\"review\"}"
                            }
                        }
                    ] } }]
                });
                format!("data: {first}\n\ndata: {second}\n\ndata: [DONE]\n\n")
            } else {
                sse_text("Both delegated results received.")
            };
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{sse}"
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[("WINC_ACP_MOCK_SLOW_MS", "1200")],
    )
    .await;
    host.send(base_initialize(Some(addr), &root)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 7, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg["params"]["page"] == "chat"
    })
    .await;
    enter_agent_mode(&mut host, 7).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 7, "id": "input", "value": "Delegate two tasks" }
    }))
    .await;
    let both_running = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "delegation_task:1").is_some()
                && find_node(nodes, "delegation_task:2").is_some()
                && find_node(nodes, "deleg_cancel:1").is_some()
        })
        .await;
    assert!(both_running.to_string().contains("Running · Mock Route"));
    wait_log(
        &mock_log,
        &[
            "prompt: ACP_STUCK stuck task",
            "prompt: ACP_SLOW quick task",
            "stuck trigger",
        ],
    )
    .await;

    // Cancel only the stuck task (task id 1); the slow task must finish on its own.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 7, "id": "deleg_cancel:1" }
    }))
    .await;
    let finished = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Cancelled · Mock Route")
                && text.contains("Done · Mock Route")
                && text.contains("Both delegated results received.")
        })
        .await;
    assert!(!finished.to_string().contains("Running · Mock Route"));

    let bodies = bodies.lock().await;
    let second_request = bodies.get(1).expect("second model request").to_string();
    assert!(
        second_request.contains("Delegated task cancelled by user."),
        "{second_request}"
    );
    assert!(
        second_request.contains("Hello from ACP."),
        "{second_request}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    server.abort();
    let _ = fs::remove_dir_all(&root);
}

fn find_node_by_type<'a>(value: &'a Value, kind: &str) -> Option<&'a Value> {
    match value {
        Value::Array(items) => items.iter().find_map(|item| find_node_by_type(item, kind)),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some(kind) {
                return Some(value);
            }
            map.get("children")
                .and_then(|children| find_node_by_type(children, kind))
        }
        _ => None,
    }
}

#[tokio::test]
async fn e2e_delegated_task_captures_images_and_renders_them_in_card() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_deleg_images_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = json!({
        "acp_routing": {
            "mode": "auto",
            "agents": [{
                "preset": "custom",
                "label": "Mock Route",
                "roles": ["review"],
                "command": command,
                "enabled": true,
                "is_default": true
            }]
        }
    });
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[],
    )
    .await;
    host.send(base_initialize(None, &root)).await;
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
    enter_agent_mode(&mut host, 42).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "Please review ACP_IMAGE screenshot task"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Done · Mock Route")
            && text.contains("Hello from ACP.")
            && find_node(&msg["params"]["nodes"], "deleg_open_tab:1").is_some()
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "deleg_detail:1" }
    }))
    .await;
    let expanded = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "deleg_answer:1").is_some()
                && msg.to_string().contains("Images")
        })
        .await;
    let image_node = find_node_by_type(&expanded["params"]["nodes"], "image")
        .unwrap_or_else(|| panic!("missing rendered image node: {expanded}"));
    assert_eq!(image_node["alt"], "agent image");
    assert!(
        image_node["key"]
            .as_str()
            .is_some_and(|key| !key.is_empty()),
        "{image_node}"
    );

    let history: Value = serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let task = history["conversations"][0]["delegated_tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|task| task["id"] == 1))
        .expect("persisted delegated task");
    let images = task["images"].as_array().expect("persisted task images");
    assert_eq!(images.len(), 1, "chunk and tool copies dedupe: {task}");
    assert_eq!(images[0]["name"], "agent image");
    let path = images[0]["path"].as_str().expect("image path");
    assert!(
        Path::new(path).is_file(),
        "cached image file missing: {path}"
    );
    assert_eq!(task["prompt"], "Please review ACP_IMAGE screenshot task");

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    let _ = fs::remove_dir_all(&root);
}
