//! End-to-end ACP lifecycle tests: stop-and-send with watchdog/cancel-ack, deferred
//! `session/load` with queued prompts, failed reopen rollback, fork card cleanup, and
//! missing-executable errors.
//!
//! The file also contains an internal sync test (`acp_test_agent_helper`) that acts as a
//! deterministic ACP agent over stdio when spawned with `WINC_TEST_ACP_AGENT=1`; normal test
//! runs skip it immediately.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

struct HostClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    requests: Vec<Value>,
    seen: Vec<Value>,
    pick_index: Option<u64>,
}

impl HostClient {
    async fn spawn_with_env(
        history_path: &PathBuf,
        mock_log: &PathBuf,
        envs: &[(&str, &str)],
    ) -> Self {
        Self::spawn_inner(history_path, mock_log, envs).await
    }

    async fn spawn_inner(
        history_path: &PathBuf,
        mock_log: &PathBuf,
        envs: &[(&str, &str)],
    ) -> Self {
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
            .env("WINC_ACP_MOCK_LOG", mock_log)
            .env("WINC_TEST_ACP_LOG", mock_log);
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
            seen: Vec::new(),
            pick_index: None,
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
                self.seen.push(msg.clone());
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        self.requests.push(msg.clone());
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/lspServers" => json!({ "servers": [] }),
                            "winc/openTerminal" => json!({ "id": 55 }),
                            "winc/showPick" => json!({ "index": self.pick_index }),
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

fn menu_index(msg: &Value, label: &str) -> Option<usize> {
    find_node(&msg["params"]["nodes"], "new_menu")?["options"]
        .as_array()?
        .iter()
        .position(|option| option["label"].as_str() == Some(label))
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
            "timed out waiting for log {:?}; got: {}",
            needles,
            fs::read_to_string(path).unwrap_or_default()
        )
    })
}

async fn wait_log_count(path: &PathBuf, needle: &str, count: usize) {
    timeout(Duration::from_secs(10), async {
        loop {
            let log = fs::read_to_string(path).unwrap_or_default();
            if log.lines().filter(|line| line.contains(needle)).count() >= count {
                return;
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
    });
}

fn log_count(path: &Path, needle: &str) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

fn helper_command() -> String {
    format!(
        "\"{}\" --exact acp_test_agent_helper --nocapture",
        std::env::current_exe().unwrap().display()
    )
}

fn agent_settings(root: &Path, command: &str) -> Value {
    json!({
        "provider": "custom",
        "baseUrl": "http://127.0.0.1:1/v1",
        "chatModel": "mock-chat",
        "disabledLanguages": "markdown,plaintext",
        "debounceMs": 50,
        "agentBackend": "acp",
        "acpAgent": "custom",
        "acpCommand": command,
        "workspace": root.to_string_lossy(),
    })
}

async fn enable_agent_mode(host: &mut HostClient) {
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

fn init_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_lifecycle_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    root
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
}

fn helper_envs() -> Vec<(&'static str, &'static str)> {
    vec![("WINC_TEST_ACP_AGENT", "1")]
}

#[tokio::test]
async fn e2e_acp_stop_and_send_waits_for_cancel_ack() {
    let root = init_root("stop_send_cancel");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let mut envs = helper_envs();
    envs.push(("WINC_COMPLETE_ACP_STOP_TIMEOUT_MS", "8000"));
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    submit(&mut host, "HOLD first turn").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    wait_log(&log_path, &["prompt: HOLD first turn"]).await;

    submit(&mut host, "send after cancel").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Queued · send after cancel")
            && text.contains("acp_queue_stop_send:1")
    })
    .await;

    activate(&mut host, "acp_queue_stop_send:1").await;
    let log = wait_log(&log_path, &["session/cancel:", "prompt: send after cancel"]).await;
    let cancel_at = log
        .lines()
        .position(|line| line.contains("session/cancel:"))
        .expect("session/cancel logged");
    let prompt_at = log
        .lines()
        .position(|line| line == "prompt: send after cancel")
        .expect("queued prompt sent");
    assert!(
        prompt_at > cancel_at,
        "queued message must be sent after cancel: {log}"
    );
    assert_eq!(log_count(&log_path, "session/new:"), 1, "cancel must keep connection: {log}");

    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Helper reply.")
            && !text.contains("acp_queue_stop_send:1")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_stop_and_send_after_ignored_cancel_watchdog() {
    let root = init_root("stop_send_watchdog");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let mut envs = helper_envs();
    envs.push(("WINC_TEST_ACP_IGNORE_CANCEL", "1"));
    envs.push(("WINC_COMPLETE_ACP_STOP_TIMEOUT_MS", "250"));
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    submit(&mut host, "STUCK first turn").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    wait_log(&log_path, &["prompt: STUCK first turn"]).await;

    submit(&mut host, "queued after stuck").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Queued · queued after stuck")
            && text.contains("acp_queue_stop_send:1")
    })
    .await;

    activate(&mut host, "acp_queue_stop_send:1").await;
    let log = wait_log(&log_path, &["session/cancel:", "prompt: queued after stuck"]).await;
    assert_eq!(
        log.lines().filter(|line| line.starts_with("initialize:")).count(),
        2,
        "watchdog should restart the agent connection: {log}"
    );
    assert!(
        log.lines().any(|line| line.starts_with("session/resume:")),
        "restart should resume the captured session: {log}"
    );
    assert_eq!(
        log.lines().filter(|line| *line == "prompt: queued after stuck").count(),
        1,
        "queued message must be sent once after restart: {log}"
    );

    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("queued after stuck")
            && text.contains("Helper reply.")
            && !text.contains("acp_queue_stop_send:1")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_deferred_load_sends_prompt_queued_during_prewarm() {
    let root = init_root("deferred_load_prompt");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let mut envs = helper_envs();
    envs.push(("WINC_TEST_ACP_NO_RESUME", "1"));
    envs.push(("WINC_TEST_ACP_LOAD_DELAY_MS", "1000"));
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    submit(&mut host, "first message").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Helper reply.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;
    wait_log(&log_path, &["prompt: first message"]).await;

    let history: Value = serde_json::from_str(&fs::read_to_string(&history_path).unwrap_or_default())
        .unwrap_or(Value::Null);
    let stored = history["conversations"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["acp_session_id"].as_str() == Some("helper-session-1")));
    assert!(
        stored.is_some(),
        "helper-session-1 should be persisted on the conversation: {history}"
    );

    activate(&mut host, "session_tab_close:1").await;
    wait_log_count(&log_path, "session/new:", 2).await;
    activate(&mut host, "conv:1").await;

    // Wait until the deferred load request reached the slow agent, then queue a prompt.
    wait_log(&log_path, &["session/load:"]).await;
    submit(&mut host, "queued during prewarm").await;

    wait_log(&log_path, &["prompt: queued during prewarm"]).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Replayed session.")
            && text.contains("queued during prewarm")
            && text.contains("Helper reply.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(log_count(&log_path, "session/load:"), 1, "{log}");
    assert!(
        log.lines()
            .any(|line| line.starts_with("session/load:") && line.contains("helper-session-1")),
        "deferred load should load the saved session: {log}"
    );
    assert_eq!(
        log_count(&log_path, "session/new:"),
        2,
        "queued prompt during deferred load must not create a new session: {log}"
    );
    assert!(
        !log.contains("session/resume:"),
        "load-only agent must use session/load: {log}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_failed_deferred_load_falls_back_and_keeps_prompt() {
    let root = init_root("deferred_load_fail");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let mut envs = helper_envs();
    envs.push(("WINC_TEST_ACP_NO_RESUME", "1"));
    envs.push(("WINC_TEST_ACP_FAIL_LOAD", "1"));
    envs.push(("WINC_TEST_ACP_LOAD_DELAY_MS", "800"));
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    submit(&mut host, "first message").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Helper reply.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;

    activate(&mut host, "session_tab_close:1").await;
    wait_log_count(&log_path, "session/new:", 2).await;
    activate(&mut host, "conv:1").await;
    wait_log(&log_path, &["session/load:"]).await;
    submit(&mut host, "prompt after failed load").await;

    wait_log(&log_path, &["prompt: prompt after failed load"]).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("prompt after failed load")
            && text.contains("Helper reply.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(
        log_count(&log_path, "session/load:"),
        1,
        "failed deferred load must not retry forever: {log}"
    );
    assert_eq!(
        log_count(&log_path, "session/new:"),
        3,
        "failed deferred load should fall back to a fresh session: {log}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

async fn populate_cards(host: &mut HostClient, log_path: &PathBuf) {
    submit(host, "PLAN COMPACT SUBAGENT").await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "todo_card").is_some()
            && find_node(nodes, "acp_compaction_card").is_some()
            && find_node(nodes, "acp_subagents_card").is_some()
            && text.contains("Inspect files")
            && text.contains("Final summary")
            && text.contains("Research helper")
            && find_node(nodes, "retry").is_some()
            && find_node(nodes, "stop").is_none()
    })
    .await;
    wait_log(log_path, &["prompt: PLAN COMPACT SUBAGENT"]).await;
}

async fn refresh_and_pick_other_session(host: &mut HostClient, log_path: &PathBuf) {
    let menu = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && menu_index(msg, "Refresh ACP sessions").is_some()
                && find_node(&msg["params"]["nodes"], "stop").is_none()
        })
        .await;
    let index = menu_index(&menu, "Refresh ACP sessions").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let listed = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Loaded 1 ACP session(s).")
                && menu_index(msg, "Other Session").is_some()
                && find_node(&msg["params"]["nodes"], "stop").is_none()
        })
        .await;
    wait_log(log_path, &["session/list:"]).await;
    let index = menu_index(&listed, "Other Session").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
}

fn assert_cards_visible(msg: &Value, label: &str) {
    let nodes = &msg["params"]["nodes"];
    let text = msg.to_string();
    assert!(find_node(nodes, "todo_card").is_some(), "{label}: todo card missing: {text}");
    assert!(
        find_node(nodes, "acp_compaction_card").is_some(),
        "{label}: compaction card missing: {text}"
    );
    assert!(
        find_node(nodes, "acp_subagents_card").is_some(),
        "{label}: subagent card missing: {text}"
    );
    assert!(text.contains("Inspect files"), "{label}: {text}");
    assert!(text.contains("Final summary"), "{label}: {text}");
    assert!(text.contains("Research helper"), "{label}: {text}");
}

fn stored_session_for_message(history_path: &Path, message: &str) -> Option<String> {
    let history: Value =
        serde_json::from_str(&fs::read_to_string(history_path).unwrap_or_default())
            .unwrap_or(Value::Null);
    history["conversations"]
        .as_array()
        .and_then(|items| {
            items.iter().find(|item| {
                item["messages"].as_array().is_some_and(|messages| {
                    messages.iter().any(|entry| entry["content"].as_str() == Some(message))
                })
            })
        })
        .and_then(|item| item["acp_session_id"].as_str())
        .map(str::to_owned)
}

#[tokio::test]
async fn e2e_acp_failed_manual_resume_restores_cards_and_session_id() {
    let root = init_root("manual_resume_fail");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let envs = vec![
        ("WINC_TEST_ACP_AGENT", "1"),
        ("WINC_TEST_ACP_FAIL_REOPEN", "1"),
    ];
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    populate_cards(&mut host, &log_path).await;
    assert_eq!(
        stored_session_for_message(&history_path, "PLAN COMPACT SUBAGENT").as_deref(),
        Some("helper-session-1")
    );

    refresh_and_pick_other_session(&mut host, &log_path).await;
    let failed = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("ACP resume failed")
                && find_node(&msg["params"]["nodes"], "send").is_some()
        })
        .await;
    assert_cards_visible(&failed, "after failed resume");

    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        log.lines()
            .any(|line| line.starts_with("session/resume:") && line.contains("other-session")),
        "resume-capable agent should prefer session/resume: {log}"
    );
    assert_eq!(
        log_count(&log_path, "session/load:"),
        0,
        "resume should be preferred over load: {log}"
    );
    assert_eq!(
        stored_session_for_message(&history_path, "PLAN COMPACT SUBAGENT").as_deref(),
        Some("helper-session-1"),
        "failed rollback must restore conversation acp_session_id"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_failed_manual_load_restores_cards_and_session_id() {
    let root = init_root("manual_load_fail");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let envs = vec![
        ("WINC_TEST_ACP_AGENT", "1"),
        ("WINC_TEST_ACP_NO_RESUME", "1"),
        ("WINC_TEST_ACP_FAIL_REOPEN", "1"),
    ];
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    populate_cards(&mut host, &log_path).await;
    refresh_and_pick_other_session(&mut host, &log_path).await;
    let failed = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("ACP load failed")
                && find_node(&msg["params"]["nodes"], "send").is_some()
        })
        .await;
    assert_cards_visible(&failed, "after failed load");

    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        log.lines()
            .any(|line| line.starts_with("session/load:") && line.contains("other-session")),
        "load-only agent should use session/load: {log}"
    );
    assert_eq!(
        stored_session_for_message(&history_path, "PLAN COMPACT SUBAGENT").as_deref(),
        Some("helper-session-1"),
        "failed rollback must restore conversation acp_session_id"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_fork_clears_parent_session_cards() {
    let root = init_root("fork_cards");
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let mut host = HostClient::spawn_with_env(&history_path, &mock_log, &[]).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    submit(&mut host, "ACP_PLAN ACP_COMPACT ACP_SUBAGENT").await;
    let cards = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "todo_card").is_some()
                && find_node(nodes, "acp_compaction_card").is_some()
                && find_node(nodes, "acp_subagents_card").is_some()
                && text.contains("Inspect files")
                && text.contains("Final summary")
                && text.contains("Research helper")
                && find_node(nodes, "retry").is_some()
                && find_node(nodes, "stop").is_none()
        })
        .await;
    assert_cards_visible(&cards, "before fork");
    wait_log(&mock_log, &["prompt: ACP_PLAN ACP_COMPACT ACP_SUBAGENT"]).await;

    let menu = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && menu_index(msg, "Fork current ACP session").is_some()
                && find_node(&msg["params"]["nodes"], "retry").is_some()
                && find_node(&msg["params"]["nodes"], "stop").is_none()
        })
        .await;
    let index = menu_index(&menu, "Fork current ACP session").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let forked = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Forked ACP session: mock-session-forked")
        })
        .await;
    let nodes = &forked["params"]["nodes"];
    let text = forked.to_string();
    assert!(find_node(nodes, "todo_card").is_none(), "todo card stuck after fork: {text}");
    assert!(
        find_node(nodes, "acp_compaction_card").is_none(),
        "compaction card stuck after fork: {text}"
    );
    assert!(
        find_node(nodes, "acp_subagents_card").is_none(),
        "subagent card stuck after fork: {text}"
    );
    assert!(!text.contains("Research helper"), "subagent content stuck after fork: {text}");
    assert_eq!(
        stored_session_for_message(&history_path, "ACP_PLAN ACP_COMPACT ACP_SUBAGENT").as_deref(),
        Some("mock-session-forked"),
        "fork must persist the new session id on the conversation"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_retry_starts_fresh_session() {
    let root = init_root("retry_fresh");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let command = helper_command();
    let envs = helper_envs();
    let mut host = HostClient::spawn_with_env(&history_path, &log_path, &envs).await;
    send_initialize(&mut host, &root, agent_settings(&root, &command)).await;

    enable_agent_mode(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&log_path, "session/new:", 1).await;

    submit(&mut host, "first message").await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Helper reply.")
            && find_node(&msg["params"]["nodes"], "retry").is_some()
    })
    .await;
    wait_log(&log_path, &["prompt: first message"]).await;

    activate(&mut host, "retry").await;
    wait_log_count(&log_path, "prompt: first message", 2).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Helper reply.")
            && find_node(&msg["params"]["nodes"], "retry").is_some()
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;

    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(
        log_count(&log_path, "session/new:"),
        2,
        "retry must create a fresh session: {log}"
    );
    assert_eq!(
        log_count(&log_path, "session/resume:"),
        0,
        "retry must not resume the old session: {log}"
    );
    assert_eq!(
        log_count(&log_path, "session/load:"),
        0,
        "retry must not load the old session: {log}"
    );
    assert_eq!(
        stored_session_for_message(&history_path, "first message").as_deref(),
        Some("helper-session-2"),
        "retry should persist the new session id"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_missing_mi_executable_fails_immediately() {
    let root = init_root("missing_mi");
    let history_path = root.join("chat-history.json");
    let log_path = root.join("agent.log");
    let empty_bin = root.join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let empty_path = empty_bin.to_string_lossy().into_owned();
    let mut host =
        HostClient::spawn_with_env(&history_path, &log_path, &[("PATH", &empty_path)]).await;
    let settings = json!({
        "provider": "custom",
        "baseUrl": "http://127.0.0.1:1/v1",
        "chatModel": "mock-chat",
        "disabledLanguages": "markdown,plaintext",
        "debounceMs": 50,
        "agentBackend": "acp",
        "acpAgent": "mi",
        "workspace": root.to_string_lossy(),
    });
    send_initialize(&mut host, &root, settings).await;

    let started = Instant::now();
    enable_agent_mode(&mut host).await;
    let failed = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Executable 'mi' not found on PATH")
                && text.contains("Command: mi acp")
        })
        .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "missing executable must fail immediately without waiting for the 45s setup timeout ({elapsed:?})"
    );
    let text = failed.to_string();
    assert!(text.contains("preset `mi`"), "{text}");
    assert!(text.contains("acpCommand"), "{text}");

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

/// Deterministic ACP agent used by the lifecycle e2e tests. It only runs when spawned with
/// `WINC_TEST_ACP_AGENT=1`; normal `cargo test` invocations skip it.
#[test]
fn acp_test_agent_helper() {
    if std::env::var("WINC_TEST_ACP_AGENT").as_deref() != Ok("1") {
        return;
    }
    use std::io::{BufRead, BufReader, Write};

    fn send(out: &mut impl Write, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap_or_default();
        line.push('\n');
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    fn reply(out: &mut impl Write, id: &Value, result: Value) {
        send(out, json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
    fn error_reply(out: &mut impl Write, id: &Value, code: i64, message: &str) {
        send(
            out,
            json!({"jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message }}),
        );
    }
    fn update(out: &mut impl Write, session: &str, update: Value) {
        send(
            out,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": session, "update": update }
            }),
        );
    }
    fn chunk(out: &mut impl Write, session: &str, text: &str) {
        update(
            out,
            session,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            }),
        );
    }
    fn env_flag(name: &str) -> bool {
        std::env::var(name)
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    }
    fn modes_payload() -> Value {
        json!({
            "currentModeId": "ask",
            "availableModes": [
                { "id": "ask", "name": "Ask", "description": "Ask before acting" },
                { "id": "code", "name": "Code", "description": "Edit files directly" }
            ]
        })
    }
    fn config_payload() -> Value {
        json!([
            {
                "id": "model",
                "name": "Model",
                "description": "Model used by the agent",
                "category": "model",
                "type": "select",
                "currentValue": "helper-model-1",
                "options": [
                    { "value": "helper-model-1", "name": "Helper Model 1", "description": "Fast" },
                    { "value": "helper-model-2", "name": "Helper Model 2", "description": "Smart" }
                ]
            }
        ])
    }

    let log_path = std::env::var_os("WINC_TEST_ACP_LOG");
    let log = move |line: &str| {
        if let Some(path) = &log_path {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    };
    let no_resume = env_flag("WINC_TEST_ACP_NO_RESUME");
    let fail_load = env_flag("WINC_TEST_ACP_FAIL_LOAD");
    let fail_reopen = env_flag("WINC_TEST_ACP_FAIL_REOPEN");
    let ignore_cancel = env_flag("WINC_TEST_ACP_IGNORE_CANCEL");
    let load_delay_ms: u64 = std::env::var("WINC_TEST_ACP_LOAD_DELAY_MS")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0);

    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut session = String::from("helper-session-1");
    let mut session_counter = 0u64;
    let mut cwd = std::env::current_dir()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut pending_prompt: Option<Value> = None;
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            line.clear();
            continue;
        };
        line.clear();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                log(&format!("initialize: {params}"));
                let resume_capability = if no_resume { Value::Null } else { json!({}) };
                reply(
                    &mut out,
                    &id,
                    json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": true,
                            "sessionCapabilities": {
                                "list": {},
                                "resume": resume_capability,
                                "close": {},
                                "delete": {},
                                "fork": {}
                            },
                            "promptCapabilities": { "image": true, "embeddedContext": true },
                            "mcpCapabilities": { "http": true, "sse": false }
                        },
                        "authMethods": []
                    }),
                );
            }
            "session/new" => {
                log(&format!("session/new: {params}"));
                if let Some(dir) = params.get("cwd").and_then(Value::as_str) {
                    cwd = dir.to_owned();
                }
                session_counter += 1;
                session = format!("helper-session-{session_counter}");
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(),
                        "configOptions": config_payload()
                    }),
                );
            }
            "session/list" => {
                log(&format!("session/list: {params}"));
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessions": [{
                            "sessionId": "other-session",
                            "cwd": cwd,
                            "title": "Other Session",
                            "updatedAt": "2026-01-03T00:00:00Z"
                        }],
                        "nextCursor": null
                    }),
                );
            }
            "session/load" | "session/resume" => {
                log(&format!("{method}: {params}"));
                if method == "session/load" && load_delay_ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(load_delay_ms));
                }
                if fail_reopen || (method == "session/load" && fail_load) {
                    error_reply(
                        &mut out,
                        &id,
                        -32000,
                        if method == "session/load" {
                            "test load failed"
                        } else {
                            "test resume failed"
                        },
                    );
                    continue;
                }
                if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
                    session = sid.to_owned();
                }
                if method == "session/load" {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "user_message_chunk",
                            "content": { "type": "text", "text": "Previous question" }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Replayed session." }
                        }),
                    );
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(),
                        "configOptions": config_payload()
                    }),
                );
            }
            "session/fork" => {
                log(&format!("session/fork: {params}"));
                session = "helper-session-forked".to_owned();
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(),
                        "configOptions": config_payload()
                    }),
                );
            }
            "session/close" | "session/delete" => {
                log(&format!("{method}: {params}"));
                reply(&mut out, &id, json!({}));
            }
            "session/set_mode" | "session/set_config_option" => {
                log(&format!("{method}: {params}"));
                reply(&mut out, &id, json!({}));
            }
            "session/cancel" => {
                log(&format!("session/cancel: {params}"));
                if !ignore_cancel {
                    if let Some(pid) = pending_prompt.take() {
                        reply(&mut out, &pid, json!({ "stopReason": "cancelled" }));
                    }
                }
            }
            "session/prompt" => {
                let prompt: String = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|block| block.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                log(&format!("prompt: {prompt}"));
                if prompt.contains("HOLD") || prompt.contains("STUCK") {
                    pending_prompt = Some(id);
                    continue;
                }
                if prompt.contains("PLAN") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "plan_update",
                            "plan": {
                                "type": "items",
                                "planId": "helper-plan",
                                "entries": [
                                    { "content": "Inspect files", "status": "completed", "priority": "high" },
                                    { "content": "Implement change", "status": "in_progress", "priority": "high" },
                                    { "content": "Run tests", "status": "pending", "priority": "medium" }
                                ]
                            }
                        }),
                    );
                }
                if prompt.contains("COMPACT") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_update",
                            "compactionId": "helper-compact",
                            "status": "in_progress"
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_summary_chunk",
                            "compactionId": "helper-compact",
                            "content": { "type": "text", "text": "Draft summary" }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_update",
                            "compactionId": "helper-compact",
                            "status": "completed",
                            "summary": [{ "type": "text", "text": "Final summary" }]
                        }),
                    );
                }
                if prompt.contains("SUBAGENT") {
                    let child = "helper-subagent-1";
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "subagent_update",
                            "sessionId": child,
                            "title": "Research helper",
                            "description": "Inspects repository",
                            "cwd": cwd,
                            "state": { "state": "running" }
                        }),
                    );
                    update(
                        &mut out,
                        child,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Inspecting." }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "subagent_update",
                            "sessionId": child,
                            "state": { "state": "idle", "stopReason": "end_turn" }
                        }),
                    );
                }
                chunk(&mut out, &session, "Helper reply.");
                reply(&mut out, &id, json!({ "stopReason": "end_turn" }));
            }
            "authenticate" => {
                log(&format!("authenticate: {params}"));
                reply(&mut out, &id, json!({}));
            }
            other => {
                log(&format!("unsupported: {other}"));
                if message.get("id").is_some() {
                    error_reply(&mut out, &id, -32601, &format!("unsupported method {other}"));
                }
            }
        }
    }
}
