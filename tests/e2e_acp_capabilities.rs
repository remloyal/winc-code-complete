//! End-to-end ACP capability tests: MCP over ACP (`mcp/message`), `systemPrompt` session
//! params, `session/status` resume gating, and `session/set_title`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    requests: Vec<Value>,
}

impl HostClient {
    async fn spawn(history_path: &PathBuf, mock_log: &PathBuf, envs: &[(&str, &str)]) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        let user_mcp_path = history_path.with_file_name("user-mcp.json");
        let agent_data_path = history_path.with_file_name("agent-data");
        let _ = std::fs::remove_file(&settings_path);
        let _ = std::fs::remove_file(&embeddings_path);
        let mut command = Command::new(env!("CARGO_BIN_EXE_winc-complete"));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings_path)
            .env("WINC_COMPLETE_MCP_USER_CONFIG", &user_mcp_path)
            .env("WINC_COMPLETE_AGENT_DATA", &agent_data_path)
            .env("WINC_ACP_MOCK_LOG", mock_log);
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            requests: Vec::new(),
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
        let result = timeout(Duration::from_secs(15), async {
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
                        self.requests.push(msg.clone());
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/lspServers" => json!({ "servers": [] }),
                            "winc/openTerminal" => json!({ "id": 55 }),
                            "winc/showPick" => json!({ "index": null }),
                            "winc/showInput" => json!("Renamed ACP chat"),
                            "winc/writeFile" => Value::Null,
                            "winc/keepChanges" | "winc/rejectChanges" => Value::Null,
                            _ => Value::Null,
                        };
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

    async fn shutdown(mut self) {
        self.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
            .await;
        let status = timeout(Duration::from_secs(5), self.child.wait())
            .await
            .expect("plugin exit timed out")
            .unwrap();
        assert!(status.success(), "plugin exited with {status}");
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

fn init_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_cap_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    root
}

fn agent_settings(command: &str) -> Value {
    json!({
        "provider": "custom",
        "baseUrl": "http://127.0.0.1:1/v1",
        "chatModel": "mock-chat",
        "disabledLanguages": "markdown,plaintext",
        "debounceMs": 50,
        "agentBackend": "acp",
        "acpAgent": "custom",
        "acpCommand": command
    })
}

async fn send_initialize(host: &mut HostClient, root: &Path, settings: Value) {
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
            "settings": settings,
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
            "text": "fn main() {}\n"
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
        "params": { "page": "chat", "tab": 42, "id": "mode" }
    }))
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "mode_set:agent" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Mode: Agent")
            && msg.to_string().contains("ACP · ")
    })
    .await;
}

async fn start_plugin(
    name: &str,
    envs: &[(&str, &str)],
    system_prompt: Option<(&str, &str)>,
) -> (HostClient, PathBuf, PathBuf) {
    let root = init_root(name);
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let mut host = HostClient::spawn(&history_path, &mock_log, envs).await;
    let mut settings = agent_settings(&command);
    if let Some((text, mode)) = system_prompt {
        settings["acpSystemPrompt"] = json!(text);
        settings["acpSystemPromptMode"] = json!(mode);
    }
    send_initialize(&mut host, &root, settings).await;
    (host, root, mock_log)
}

async fn submit(host: &mut HostClient, value: &str) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": value }
    }))
    .await;
}

async fn activate(host: &mut HostClient, id: &str) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": id }
    }))
    .await;
}

async fn wait_done(host: &mut HostClient, extra: &str) -> Value {
    let extra = extra.to_owned();
    host.wait_for(move |msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
            && text.contains("Done.")
            && (extra.is_empty() || text.contains(&extra))
    })
    .await
}

async fn wait_log(path: &PathBuf, needles: &[&str]) -> String {
    timeout(Duration::from_secs(10), async {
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

async fn wait_log_count(path: &PathBuf, needle: &str, count: usize) -> String {
    timeout(Duration::from_secs(10), async {
        loop {
            let log = fs::read_to_string(path).unwrap_or_default();
            if log.lines().filter(|line| line.contains(needle)).count() >= count {
                return log;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {count} occurrences of {needle:?}; got: {}",
            fs::read_to_string(path).unwrap_or_default()
        )
    })
}

fn log_count(path: &Path, needle: &str) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

fn parse_log_line(log: &str, prefix: &str) -> Value {
    let line = log
        .lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing log line {prefix:?}: {log}"));
    serde_json::from_str(line.trim_start_matches(prefix))
        .unwrap_or_else(|_| panic!("invalid JSON in log line: {line}"))
}

async fn mock_request(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let line = format!(
        "{}\n",
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    );
    stdin.write_all(line.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
    let mut line = String::new();
    timeout(Duration::from_secs(10), async {
        loop {
            line.clear();
            if stdout.read_line(&mut line).await.unwrap_or(0) == 0 {
                panic!("mock agent closed stdout before replying to {method}");
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for mock reply to {method}"))
}

#[tokio::test]
async fn e2e_acp_mcp_over_acp_transport_roundtrip() {
    let (mut host, root, mock_log) =
        start_plugin("mcp_acp", &[("WINC_ACP_MOCK_MCP_ACP", "1")], None).await;

    submit(&mut host, "hello mcp").await;
    wait_done(
        &mut host,
        "MCP tools: 4, read: fn main() {}, folders: true.",
    )
    .await;

    let log = wait_log(&mock_log, &["session/new:"]).await;
    let params = parse_log_line(&log, "session/new: ");
    let servers = params["mcpServers"]
        .as_array()
        .unwrap_or_else(|| panic!("session/new mcpServers missing: {params}"));
    let builtin = servers
        .iter()
        .find(|server| server["name"] == json!("winc"))
        .unwrap_or_else(|| panic!("built-in winc server missing: {params}"));
    assert_eq!(
        builtin,
        &json!({
            "type": "acp",
            "name": "winc",
            "serverId": "winc-workspace"
        }),
        "session/new should use the ACP transport for the built-in server: {params}"
    );
    assert_eq!(
        servers
            .iter()
            .filter(|server| server["name"] == json!("winc"))
            .count(),
        1,
        "built-in server must not be duplicated: {params}"
    );

    submit(&mut host, "ACP_MCP_UNKNOWN").await;
    wait_done(&mut host, "Unknown MCP: -32602.").await;

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_system_prompt_sent_with_override_capability() {
    let (mut host, root, mock_log) = start_plugin(
        "prompt_override",
        &[("WINC_ACP_MOCK_SYSTEM_PROMPT", "override")],
        Some(("Be concise.", "override")),
    )
    .await;

    submit(&mut host, "hello prompt").await;
    wait_done(&mut host, "").await;

    let log = wait_log(&mock_log, &["session/new:"]).await;
    let params = parse_log_line(&log, "session/new: ");
    assert_eq!(
        params["systemPrompt"],
        json!({
            "mode": "override",
            "content": [{ "type": "text", "text": "Be concise." }]
        }),
        "session/new should carry the override system prompt: {params}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_system_prompt_falls_back_to_append_and_is_skipped_without_capability() {
    // Capability without override mode: configured override falls back to append.
    let (mut host, root, mock_log) = start_plugin(
        "prompt_fallback",
        &[("WINC_ACP_MOCK_SYSTEM_PROMPT", "1")],
        Some(("Be concise.", "override")),
    )
    .await;
    submit(&mut host, "hello prompt").await;
    wait_done(&mut host, "").await;
    let log = wait_log(&mock_log, &["session/new:"]).await;
    let params = parse_log_line(&log, "session/new: ");
    assert_eq!(
        params["systemPrompt"]["mode"],
        json!("append"),
        "override should fall back to append without the capability: {params}"
    );
    assert_eq!(
        params["systemPrompt"]["content"],
        json!([{ "type": "text", "text": "Be concise." }]),
        "{params}"
    );
    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);

    // Capability absent: no systemPrompt field is sent even when configured.
    let (mut host, root, mock_log) =
        start_plugin("prompt_absent", &[], Some(("Be concise.", "override"))).await;
    submit(&mut host, "hello prompt").await;
    wait_done(&mut host, "").await;
    let log = wait_log(&mock_log, &["session/new:"]).await;
    let params = parse_log_line(&log, "session/new: ");
    assert!(
        params.get("systemPrompt").is_none(),
        "systemPrompt must be omitted without the capability: {params}"
    );
    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_session_status_saved_resumes_normally() {
    let (mut host, root, mock_log) = start_plugin(
        "status_saved",
        &[("WINC_ACP_MOCK_SESSION_STATUS", "saved")],
        None,
    )
    .await;
    submit(&mut host, "first status message").await;
    wait_done(&mut host, "").await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    activate(&mut host, "session_tab_close:1").await;
    wait_log_count(&mock_log, "session/new:", 2).await;
    activate(&mut host, "conv:1").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
            && msg.to_string().contains("first status message")
    })
    .await;
    let log = wait_log(
        &mock_log,
        &["session/status:", "session/resume:", "\"sessionId\":\"mock-session-1\""],
    )
    .await;
    let status = parse_log_line(&log, "session/status: ");
    assert_eq!(
        status["sessionId"],
        json!("mock-session-1"),
        "session/status params should carry the stored session id: {status}"
    );
    let resume = parse_log_line(&log, "session/resume: ");
    assert_eq!(
        resume["sessionId"],
        json!("mock-session-1"),
        "session/resume should run after status reports saved: {resume}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_session_status_not_found_falls_back_to_new_session() {
    let (mut host, root, mock_log) = start_plugin(
        "status_notfound",
        &[("WINC_ACP_MOCK_SESSION_STATUS", "notfound")],
        None,
    )
    .await;
    submit(&mut host, "first status message").await;
    wait_done(&mut host, "").await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    activate(&mut host, "session_tab_close:1").await;
    wait_log_count(&mock_log, "session/new:", 2).await;
    activate(&mut host, "conv:1").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
            && msg.to_string().contains("first status message")
    })
    .await;
    let log = wait_log(&mock_log, &["session/status:"]).await;
    let status = parse_log_line(&log, "session/status: ");
    assert_eq!(status["sessionId"], json!("mock-session-1"), "{status}");
    // The unavailable stored session is skipped and a fresh session is created quickly.
    wait_log_count(&mock_log, "session/new:", 3).await;
    assert_eq!(
        log_count(&mock_log, "session/resume:"),
        0,
        "unavailable stored session must not trigger session/resume: {}",
        fs::read_to_string(&mock_log).unwrap_or_default()
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_mock_session_set_title_capability_and_request() {
    let root = init_root("mock_title");
    let mock_log = root.join("mock-title.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
        .arg("--acp-mock")
        .env("WINC_ACP_MOCK_LOG", &mock_log)
        .env("WINC_ACP_MOCK_TITLE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mock agent");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let init = mock_request(&mut stdin, &mut stdout, 1, "initialize", json!({})).await;
    assert_eq!(
        init["result"]["agentCapabilities"]["sessionCapabilities"]["title"],
        json!({}),
        "title capability should be advertised: {init}"
    );
    let titled = mock_request(
        &mut stdin,
        &mut stdout,
        2,
        "session/set_title",
        json!({ "sessionId": "mock-session-1", "title": "Renamed ACP chat" }),
    )
    .await;
    assert_eq!(titled["result"], json!({}), "{titled}");

    let log = wait_log(&mock_log, &["session/set_title:"]).await;
    let params = parse_log_line(&log, "session/set_title: ");
    assert_eq!(
        params,
        json!({ "sessionId": "mock-session-1", "title": "Renamed ACP chat" }),
        "session/set_title params: {params}"
    );

    drop(stdin);
    let _ = timeout(Duration::from_secs(5), child.kill()).await;
    let _ = child.wait().await;
    let _ = fs::remove_dir_all(&root);
}
