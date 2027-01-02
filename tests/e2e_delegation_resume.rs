//! End-to-end tests for delegated ACP task retry/resume/open-as-tab after cancellation,
//! failure, restart and resumed-session replay/fallback paths.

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

async fn wait_log_count(path: &Path, needle: &str, min_count: usize) -> String {
    timeout(Duration::from_secs(15), async {
        loop {
            let log = fs::read_to_string(path).unwrap_or_default();
            if log.matches(needle).count() >= min_count {
                return log;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {min_count} occurrences of {needle:?}; got: {}",
            fs::read_to_string(path).unwrap_or_default()
        )
    })
}

async fn wait_history_contains(path: &Path, needle: &str) {
    timeout(Duration::from_secs(15), async {
        loop {
            let text = fs::read_to_string(path).unwrap_or_default();
            if text.contains(needle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for history {needle:?}; got: {}",
            fs::read_to_string(path).unwrap_or_default()
        )
    });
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

fn routing_settings(command: &str) -> Value {
    json!({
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
    })
}

fn is_render(msg: &Value) -> bool {
    msg.get("method").and_then(Value::as_str) == Some("winc/render")
        && msg["params"]["page"] == "chat"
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
    host.wait_for(|msg| is_render(msg) && msg.to_string().contains("Mode: Agent"))
        .await;
}

async fn open_chat_page(host: &mut HostClient, root: &Path, tab: u64) {
    host.send(base_initialize(None, root)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": tab, "width": 360, "height": 800 }
    }))
    .await;
}

async fn init_agent_host(host: &mut HostClient, root: &Path) {
    host.send(base_initialize(None, root)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/pageOpened",
        "params": { "page": "chat", "tab": 42, "width": 360, "height": 800 }
    }))
    .await;
    host.wait_for(is_render).await;
    enter_agent_mode(host, 42).await;
}

async fn submit(host: &mut HostClient, tab: u64, value: &str) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": tab, "id": "input", "value": value }
    }))
    .await;
}

async fn activate(host: &mut HostClient, tab: u64, id: &str) {
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": tab, "id": id }
    }))
    .await;
}

async fn exit_host(mut host: HostClient, root: &Path) {
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;
    let _ = fs::remove_dir_all(root);
}

/// Starts a routed ACP_SLOW task, waits until it is running with a persisted session id,
/// then cancels it so the card offers Retry/Resume.
async fn start_slow_task_and_cancel(
    host: &mut HostClient,
    history_path: &Path,
    mock_log: &Path,
    prompt: &str,
) -> Value {
    submit(host, 42, prompt).await;
    host.wait_for(|msg| {
        is_render(msg)
            && msg.to_string().contains("Running · Mock Route")
            && find_node(&msg["params"]["nodes"], "deleg_cancel:1").is_some()
    })
    .await;
    wait_log(mock_log, &[&format!("prompt: {prompt}")]).await;
    wait_history_contains(history_path, "\"session_id\":\"mock-session-1\"").await;
    activate(host, 42, "deleg_cancel:1").await;
    host.wait_for(|msg| {
        is_render(msg)
            && msg.to_string().contains("Cancelled · Mock Route")
            && find_node(&msg["params"]["nodes"], "deleg_retry:1").is_some()
            && find_node(&msg["params"]["nodes"], "deleg_resume:1").is_some()
    })
    .await
}

#[tokio::test]
async fn e2e_retry_action_restarts_task_in_new_session_and_completes() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_deleg_retry_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = routing_settings(&command);
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[("WINC_ACP_MOCK_SLOW_MS", "1200")],
    )
    .await;
    init_agent_host(&mut host, &root).await;
    let prompt = "Please review ACP_SLOW slow task";
    start_slow_task_and_cancel(&mut host, &history_path, &mock_log, prompt).await;
    let log_before = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        !log_before.contains("session/resume:"),
        "no resume before clicking Resume: {log_before}"
    );

    activate(&mut host, 42, "deleg_retry:1").await;
    let running = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("Running · Mock Route")
                && find_node(&msg["params"]["nodes"], "delegation_task:1").is_some()
        })
        .await;
    assert!(
        find_node(&running["params"]["nodes"], "delegation_task:2").is_none(),
        "retry updates the same card in place: {running}"
    );
    wait_log_count(&mock_log, "session/new:", 2).await;
    wait_log_count(&mock_log, &format!("prompt: {prompt}"), 2).await;
    let done = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("Done · Mock Route")
                && msg.to_string().contains("Hello from ACP.")
                && find_node(&msg["params"]["nodes"], "deleg_open_tab:1").is_some()
        })
        .await;
    let done_text = done.to_string();
    assert!(!done_text.contains("Running · Mock Route"), "{done_text}");
    assert!(!done_text.contains("deleg_resume:1"), "{done_text}");
    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        !log.contains("session/resume:"),
        "retry must create a new session instead of resuming: {log}"
    );
    let history = fs::read_to_string(&history_path).unwrap_or_default();
    assert!(
        history.contains(&format!("\"prompt\":\"{prompt}\"")),
        "prompt is preserved for future retries: {history}"
    );
    assert!(
        history.contains("\"status\":\"done\""),
        "card status persisted as done: {history}"
    );
    exit_host(host, &root).await;
}

#[tokio::test]
async fn e2e_restore_stale_running_task_offers_retry_resume_and_resumes_session() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_deleg_restore_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = routing_settings(&command);
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[("WINC_ACP_MOCK_SLOW_MS", "1500")],
    )
    .await;
    init_agent_host(&mut host, &root).await;
    let prompt = "Please review ACP_SLOW stale task";
    submit(&mut host, 42, prompt).await;
    host.wait_for(|msg| {
        is_render(msg) && msg.to_string().contains("Running · Mock Route")
    })
    .await;
    wait_log(&mock_log, &[&format!("prompt: {prompt}"), "slow trigger"]).await;
    wait_history_contains(&history_path, "\"status\":\"running\"").await;
    wait_history_contains(&history_path, "\"session_id\":\"mock-session-1\"").await;
    wait_history_contains(&history_path, &format!("\"prompt\":\"{prompt}\"")).await;

    // Abrupt plugin kill while the task is still running: no cleanup runs.
    host.child.kill().await.unwrap();
    let _ = timeout(Duration::from_secs(5), host.child.wait()).await;

    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[("WINC_ACP_MOCK_SLOW_MS", "1500")],
    )
    .await;
    open_chat_page(&mut host, &root, 42).await;
    let restored = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("Cancelled · Mock Route")
                && find_node(&msg["params"]["nodes"], "delegation_task:1").is_some()
                && find_node(&msg["params"]["nodes"], "deleg_retry:1").is_some()
                && find_node(&msg["params"]["nodes"], "deleg_resume:1").is_some()
        })
        .await;
    assert!(
        !restored.to_string().contains("Running · Mock Route"),
        "{restored}"
    );
    let history = fs::read_to_string(&history_path).unwrap_or_default();
    assert!(
        history.contains("\"status\":\"cancelled\""),
        "stale running task persisted as cancelled: {history}"
    );

    activate(&mut host, 42, "deleg_resume:1").await;
    host.wait_for(|msg| {
        is_render(msg) && msg.to_string().contains("Running · Mock Route")
    })
    .await;
    let log = wait_log(&mock_log, &["session/resume:"]).await;
    assert!(
        log.contains("\"sessionId\":\"mock-session-1\""),
        "resume reuses the stored session id: {log}"
    );
    let done = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("Done · Mock Route")
                && msg.to_string().contains("Hello from ACP.")
                && find_node(&msg["params"]["nodes"], "deleg_open_tab:1").is_some()
        })
        .await;
    assert!(done.to_string().contains("delegation_task:1"), "{done}");
    let history = fs::read_to_string(&history_path).unwrap_or_default();
    assert!(history.contains("\"status\":\"done\""), "{history}");
    exit_host(host, &root).await;
}

#[tokio::test]
async fn e2e_resume_uses_session_load_when_resume_is_unsupported() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_deleg_load_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = routing_settings(&command);
    let env = [("WINC_ACP_MOCK_NO_RESUME", "1"), ("WINC_ACP_MOCK_SLOW_MS", "800")];
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &env,
    )
    .await;
    init_agent_host(&mut host, &root).await;
    let prompt = "Please review ACP_SLOW load task";
    start_slow_task_and_cancel(&mut host, &history_path, &mock_log, prompt).await;

    activate(&mut host, 42, "deleg_resume:1").await;
    wait_log(&mock_log, &["session/load:"]).await;
    // Replayed notifications flow through the delegated incoming update path; user message
    // chunks are ignored as no-ops.
    let replay = host
        .wait_for(|msg| {
            let text = msg.to_string();
            is_render(msg)
                && text.contains("Running · Mock Route")
                && text.contains("Replayed session.")
                && text.contains("delegation_task:1")
        })
        .await;
    assert!(
        !replay.to_string().contains("Previous question"),
        "user_message_chunk replay must be a no-op: {replay}"
    );
    let done = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("Done · Mock Route")
                && msg.to_string().contains("Hello from ACP.")
        })
        .await;
    assert!(done.to_string().contains("delegation_task:1"), "{done}");
    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        !log.contains("session/resume:"),
        "resume capability was disabled: {log}"
    );
    exit_host(host, &root).await;
}

#[tokio::test]
async fn e2e_resume_failure_falls_back_to_new_session_and_reports_warning_step() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_deleg_fallback_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = routing_settings(&command);
    let env = [("WINC_ACP_MOCK_FAIL_MCP", "1"), ("WINC_ACP_MOCK_SLOW_MS", "800")];
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &env,
    )
    .await;
    init_agent_host(&mut host, &root).await;
    let prompt = "Please review ACP_SLOW fallback task";
    start_slow_task_and_cancel(&mut host, &history_path, &mock_log, prompt).await;

    activate(&mut host, 42, "deleg_resume:1").await;
    wait_log(&mock_log, &["session/resume:"]).await;
    // Resume rejects MCP servers (FAIL_MCP) -> warning step + new session with MCP fallback.
    wait_log_count(&mock_log, "session/new:", 4).await;
    let done = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("Done · Mock Route")
                && msg.to_string().contains("Hello from ACP.")
        })
        .await;
    assert!(done.to_string().contains("delegation_task:1"), "{done}");

    activate(&mut host, 42, "deleg_detail:1").await;
    let expanded = host
        .wait_for(|msg| {
            is_render(msg)
                && msg.to_string().contains("resume warning: session/resume failed")
                && find_node(&msg["params"]["nodes"], "deleg_answer:1").is_some()
        })
        .await;
    assert!(
        expanded.to_string().contains("Resuming session"),
        "resume marker step is kept: {expanded}"
    );
    exit_host(host, &root).await;
}

#[tokio::test]
async fn e2e_open_task_as_tab_creates_conversation_with_transcript() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_deleg_open_tab_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let panel_settings = routing_settings(&command);
    let mut host = HostClient::spawn_with_panel_settings(
        &history_path,
        &panel_settings,
        &mock_log,
        &[],
    )
    .await;
    init_agent_host(&mut host, &root).await;
    let prompt = "Please review ACP_IMAGE screenshot task";
    submit(&mut host, 42, prompt).await;
    host.wait_for(|msg| {
        is_render(msg)
            && msg.to_string().contains("Done · Mock Route")
            && msg.to_string().contains("Hello from ACP.")
            && find_node(&msg["params"]["nodes"], "deleg_open_tab:1").is_some()
    })
    .await;

    activate(&mut host, 42, "deleg_open_tab:1").await;
    let opened = host
        .wait_for(|msg| {
            let text = msg.to_string();
            is_render(msg)
                && text.contains("Delegated: Mock Route")
                && text.contains(prompt)
                && text.contains("Hello from ACP.")
        })
        .await;
    assert!(
        find_node(&opened["params"]["nodes"], "deleg_open_tab:1").is_none(),
        "the new tab shows the transcript, not the old task card: {opened}"
    );

    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let conversations = history["conversations"].as_array().unwrap();
    let conversation = conversations
        .iter()
        .find(|conv| conv["title"] == "Delegated: Mock Route")
        .unwrap_or_else(|| panic!("missing delegated conversation: {history}"));
    assert_eq!(conversation["agent_backend"], "acp");
    assert_eq!(conversation["acp_agent"], "custom");
    assert_eq!(conversation["acp_session_id"], "mock-session-1");
    let messages = conversation["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], prompt);
    assert_eq!(messages[1]["role"], "assistant");
    assert!(messages[1]["content"]
        .as_str()
        .unwrap()
        .contains("Hello from ACP."));
    assert_eq!(
        messages[1]["images"].as_array().map(Vec::len),
        Some(1),
        "task images move to the transcript assistant message: {conversation}"
    );
    assert_eq!(history["active"].as_u64(), Some(0));
    exit_host(host, &root).await;
}
