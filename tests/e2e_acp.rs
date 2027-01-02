//! End-to-end ACP agent test: spawn the plugin binary, configure the external ACP backend
//! pointing at the plugin's own `--acp-mock` agent, and verify streaming, permission approval,
//! `fs/read_text_file`, staged `fs/write_text_file` and Keep/Undo review.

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
    seen: Vec<Value>,
    pick_index: Option<u64>,
}

impl HostClient {
    async fn spawn(history_path: &PathBuf, mock_log: &PathBuf) -> Self {
        Self::spawn_with_env(history_path, mock_log, &[]).await
    }

    async fn spawn_with_env(
        history_path: &PathBuf,
        mock_log: &PathBuf,
        envs: &[(&str, &str)],
    ) -> Self {
        Self::spawn_inner(history_path, mock_log, envs, None).await
    }

    async fn spawn_with_panel_settings(
        history_path: &PathBuf,
        mock_log: &PathBuf,
        envs: &[(&str, &str)],
        panel_settings: &Value,
    ) -> Self {
        Self::spawn_inner(history_path, mock_log, envs, Some(panel_settings)).await
    }

    async fn spawn_inner(
        history_path: &PathBuf,
        mock_log: &PathBuf,
        envs: &[(&str, &str)],
        panel_settings: Option<&Value>,
    ) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        let user_mcp_path = history_path.with_file_name("user-mcp.json");
        let agent_data_path = history_path.with_file_name("agent-data");
        if let Some(settings) = panel_settings {
            let _ = std::fs::write(
                &settings_path,
                serde_json::to_string_pretty(settings).unwrap_or_default(),
            );
        } else {
            let _ = std::fs::remove_file(&settings_path);
        }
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
                        self.respond_to_request(&msg, method).await;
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

    async fn respond_to_request(&mut self, msg: &Value, method: &str) {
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
    }

    async fn wait_for_reveal(&mut self, id_prefix: &str) -> Value {
        let result = timeout(Duration::from_secs(5), async {
            loop {
                if let Some(req) = self.requests.iter().find(|req| {
                    req.get("method").and_then(Value::as_str) == Some("winc/reveal")
                        && req
                            .pointer("/params/id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| id.starts_with(id_prefix))
                }) {
                    return req.clone();
                }
                let Some(msg) = self.read_frame().await else {
                    panic!("plugin closed stdout while waiting for reveal {id_prefix}");
                };
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                match msg.get("method").and_then(Value::as_str) {
                    Some(method) if has_id => self.respond_to_request(&msg, method).await,
                    _ => self.seen.push(msg),
                }
            }
        })
        .await;
        result.unwrap_or_else(|_| panic!("timed out waiting for reveal {id_prefix}"))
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

fn find_node_id_with_prefix(value: &Value, prefix: &str) -> Option<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_node_id_with_prefix(item, prefix)),
        Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(Value::as_str) {
                if id.starts_with(prefix) {
                    return Some(id.to_owned());
                }
            }
            map.get("children")
                .and_then(|children| find_node_id_with_prefix(children, prefix))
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
            "timed out waiting for mock log {:?}; got: {}",
            needles,
            fs::read_to_string(path).unwrap_or_default()
        )
    })
}

#[tokio::test]
async fn e2e_acp_agent_stream_permission_files_and_review() {
    let root = std::env::temp_dir().join(format!("winc_complete_acp_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
        "method": "winc/selectionChanged",
        "params": {
            "document": 5,
            "revision": 1,
            "selections": [
                {
                    "start": { "line": 1, "column": 1 },
                    "end": { "line": 1, "column": 3 },
                    "reversed": false
                }
            ],
            "visibleLines": { "start": 1, "end": 10 }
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

    let requests_before_submit = host.requests.len();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "Please permission write read"
        }
    }))
    .await;

    // The mock agent asks permission before writing/reading files.
    let approval = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Allow tool call:")
                && msg.to_string().contains("Run test command")
                && msg.to_string().contains("tool_allow")
        })
        .await;
    let approval_text = approval.to_string();
    assert!(approval_text.contains("tool_deny"), "{approval_text}");
    assert!(approval_text.contains("cargo test"), "{approval_text}");
    let waiting_tab = find_node(&approval["params"]["nodes"], "session_tab:1")
        .expect("session tab while waiting for approval");
    assert!(
        waiting_tab["text"].as_str().unwrap_or("").starts_with("! "),
        "tab should show an attention marker while waiting for approval: {waiting_tab}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;

    // Final reply references the chosen permission option and the handled fs requests.
    let done = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Done.")
                && msg.to_string().contains("agent_keep")
        })
        .await;
    let done_text = done.to_string();
    assert!(
        done_text.contains("Hello from ACP."),
        "reply missing: {done_text}"
    );
    assert!(
        done_text.contains("Permission outcome: allow_once."),
        "permission outcome missing: {done_text}"
    );
    assert!(done_text.contains("Wrote file."), "{done_text}");
    assert!(done_text.contains("Read: fn main() {}."), "{done_text}");
    assert!(done_text.contains("acp_written.txt"), "{done_text}");
    let done_tab = find_node(&done["params"]["nodes"], "session_tab:1")
        .expect("session tab after approval");
    assert!(
        !done_tab["text"].as_str().unwrap_or("").starts_with("! "),
        "attention marker should clear after approval: {done_tab}"
    );

    let write_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/writeFile"))
        .expect("writeFile staged from fs/write_text_file");
    assert!(
        write_req["params"]["path"]
            .as_str()
            .unwrap()
            .ends_with("acp_written.txt"),
        "write path: {write_req}"
    );
    assert_eq!(write_req["params"]["text"], "hello acp\n");
    assert!(
        !host.requests[requests_before_submit..]
            .iter()
            .any(|r| r.get("method").and_then(Value::as_str) == Some("winc/getSecret")),
        "an ACP agent turn must not read chat API keys"
    );

    // Keep the staged ACP file write.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "agent_keep" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Kept the agent's changes.")
    })
    .await;
    let keep_req = host
        .requests
        .iter()
        .find(|r| r.get("method").and_then(Value::as_str) == Some("winc/keepChanges"))
        .expect("keepChanges request");
    assert!(
        keep_req["params"]["paths"][0]
            .as_str()
            .unwrap()
            .ends_with("acp_written.txt"),
        "keep: {keep_req}"
    );

    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        log.contains("prompt: Please permission write read"),
        "{log}"
    );
    assert!(
        log.contains("prompt blocks: resource,text"),
        "auto-attached context should be sent as an embedded resource block: {log}"
    );
    assert!(
        log.contains("allow_once"),
        "permission response missing: {log}"
    );
    assert!(
        log.contains("write response:") && log.contains("reply 101:"),
        "fs/write_text_file not answered: {log}"
    );
    assert!(
        log.contains("reply 102:") && log.contains("fn main() {}"),
        "fs/read_text_file not answered: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_terminal_flow() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_terminal_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "ACP_TERMINAL"
        }
    }))
    .await;

    let done = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Terminal exit: 0")
                && msg.to_string().contains("output: hello")
                && msg.to_string().contains("released: true")
                && msg.to_string().contains("Done.")
        })
        .await;
    let done_text = done.to_string();
    assert!(
        !done_text.contains("[terminal term-"),
        "completed tool result should stay folded: {done_text}"
    );
    let group_id = find_node_id_with_prefix(&done["params"]["nodes"], "tool_group:")
        .expect("collapsed tool group");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": group_id }
    }))
    .await;
    let opened = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node_id_with_prefix(&msg["params"]["nodes"], "tool_detail:").is_some()
        })
        .await;
    assert!(
        !opened.to_string().contains("[terminal term-"),
        "tool result stays folded inside Details: {opened}"
    );
    host.wait_for_reveal("tool_group_head:").await;
    let detail_id = find_node_id_with_prefix(&opened["params"]["nodes"], "tool_detail:")
        .expect("folded tool detail toggle");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": detail_id }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("[terminal term-")
    })
    .await;
    host.wait_for_reveal("tool_head:").await;

    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        log.contains("prompt: ACP_TERMINAL"),
        "prompt missing: {log}"
    );
    assert!(log.contains("terminal create:"), "{log}");
    assert!(
        log.contains("terminal wait:") && log.contains("\"exitCode\":0"),
        "wait_for_exit response missing: {log}"
    );
    assert!(
        log.contains("terminal output:")
            && log.contains("hello")
            && log.contains("\"truncated\":false"),
        "terminal output missing: {log}"
    );
    assert!(
        log.contains("terminal release:") && log.contains("\"result\":{}"),
        "terminal release missing: {log}"
    );
    for line in log.lines().filter(|line| line.starts_with("terminal ")) {
        assert!(
            !line.contains("\"error\""),
            "terminal request failed: {line}"
        );
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_menu_agent_switches_and_starts_conversation() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_menu_switch_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let settings_path = history_path.with_extension("panel.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "acpAgent": "custom",
                "acpCommand": command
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
    let first = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    assert!(menu_index(&first, "Default Agent (rig-agent)").is_some(), "{first}");
    assert!(
        menu_index(&first, "Choose ACP agent…").is_some(),
        "{first}"
    );
    assert!(menu_index(&first, "ACP Agent · Custom ACP").is_none(), "{first}");
    assert!(menu_index(&first, "Claude Code").is_none(), "{first}");
    assert!(menu_index(&first, "Codex").is_none(), "{first}");
    assert!(menu_index(&first, "OpenCode").is_none(), "{first}");
    let options = find_node(&first["params"]["nodes"], "new_menu").unwrap()["options"]
        .as_array()
        .unwrap()
        .clone();
    let builtin_option = options
        .iter()
        .find(|option| option["label"] == "Default Agent (rig-agent)")
        .unwrap();
    assert_eq!(builtin_option["note"], "current", "{first}");

    // Pick Codex through the compact ACP agent picker without opening settings.
    host.pick_index = Some(1);
    let choose_index = menu_index(&first, "Choose ACP agent…").expect("choose menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": choose_index }
    }))
    .await;
    let codex = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Switched to ACP agent: Codex")
                && msg.to_string().contains("Mode: Agent")
                && msg.to_string().contains("ACP · codex")
        })
        .await;
    let saved: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(saved["agent_backend"], "acp", "{saved}");
    assert_eq!(saved["acp_agent"], "codex", "{saved}");
    let codex_options = find_node(&codex["params"]["nodes"], "new_menu").unwrap()["options"]
        .as_array()
        .unwrap()
        .clone();
    assert!(codex_options
        .iter()
        .all(|option| !option["label"].as_str().is_some_and(|label| label.starts_with("ACP Agent ·"))));
    let builtin_option = codex_options
        .iter()
        .find(|option| option["label"] == "Default Agent (rig-agent)")
        .unwrap();
    assert!(builtin_option.get("note").is_none(), "{codex}");

    // Pick OpenCode through the picker.
    host.pick_index = Some(5);
    let choose_index = menu_index(&codex, "Choose ACP agent…").expect("choose menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": choose_index }
    }))
    .await;
    let opencode = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Switched to ACP agent: OpenCode")
                && msg.to_string().contains("ACP · opencode")
        })
        .await;
    let saved: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(saved["agent_backend"], "acp", "{saved}");
    assert_eq!(saved["acp_agent"], "opencode", "{saved}");
    let opencode_options = find_node(&opencode["params"]["nodes"], "new_menu").unwrap()["options"]
        .as_array()
        .unwrap()
        .clone();
    assert!(opencode_options
        .iter()
        .all(|option| !option["label"].as_str().is_some_and(|label| label.starts_with("ACP Agent ·"))));
    assert!(opencode_options
        .iter()
        .all(|option| option["label"] != "Codex"));

    // Switch to the configured custom ACP agent and immediately run a prompt.
    host.pick_index = Some(16);
    let custom_index = menu_index(&opencode, "Choose ACP agent…").expect("choose menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": custom_index }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("Switched to ACP agent: Custom ACP")
    })
    .await;
    let saved: Value = serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(saved["agent_backend"], "acp", "{saved}");
    assert!(saved.get("acp_agent").is_none(), "{saved}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello from menu" }
    }))
    .await;
    let replied = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Hello from ACP.")
        })
        .await;
    wait_log(&mock_log, &["prompt: hello from menu"]).await;

    // Switch back to the built-in agent: clears the ACP override and starts a fresh chat.
    let builtin_index = menu_index(&replied, "Default Agent (rig-agent)").expect("Built-in menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": builtin_index }
    }))
    .await;
    let builtin = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Switched to Default Agent (rig-agent).")
                && text.contains("Mode: Agent")
                && !text.contains("ACP · ")
        })
        .await;
    assert!(
        !builtin.to_string().contains("Hello from ACP."),
        "{builtin}"
    );
    assert!(
        !settings_path.exists(),
        "switching back to the base backend should clear the override"
    );
    let builtin_options = find_node(&builtin["params"]["nodes"], "new_menu").unwrap()["options"]
        .as_array()
        .unwrap()
        .clone();
    let builtin_option = builtin_options
        .iter()
        .find(|option| option["label"] == "Default Agent (rig-agent)")
        .unwrap();
    assert_eq!(builtin_option["note"], "current", "{builtin}");

    let _ = fs::remove_file(&history_path);
    let _ = fs::remove_file(&settings_path);
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn acp_mock_protocol_covers_session_control_methods() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_protocol_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let log = root.join("mock.log");
    let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
        .arg("--acp-mock")
        .env("WINC_ACP_MOCK_LOG", &log)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mock agent");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    async fn request(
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
    }

    let init = request(&mut stdin, &mut stdout, 1, "initialize", json!({})).await;
    assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        init["result"]["agentCapabilities"]["sessionCapabilities"]["list"],
        json!({})
    );

    let session = request(
        &mut stdin,
        &mut stdout,
        2,
        "session/new",
        json!({ "cwd": root.to_string_lossy(), "mcpServers": [] }),
    )
    .await;
    assert_eq!(session["result"]["sessionId"], "mock-session-1");
    assert_eq!(session["result"]["modes"]["availableModes"][0]["id"], "ask");
    assert_eq!(session["result"]["configOptions"][0]["id"], "model");

    let list = request(
        &mut stdin,
        &mut stdout,
        3,
        "session/list",
        json!({ "cwd": root.to_string_lossy() }),
    )
    .await;
    assert_eq!(list["result"]["sessions"][0]["sessionId"], "mock-session-1");
    assert!(list["result"]["nextCursor"].is_null());

    let load = request(
        &mut stdin,
        &mut stdout,
        4,
        "session/load",
        json!({ "sessionId": "mock-session-1", "cwd": root.to_string_lossy(), "mcpServers": [] }),
    )
    .await;
    assert_eq!(load["result"]["sessionId"], "mock-session-1");
    assert!(load["result"]["modes"]["availableModes"].is_array());

    let resume = request(
        &mut stdin,
        &mut stdout,
        5,
        "session/resume",
        json!({ "sessionId": "mock-session-1", "cwd": root.to_string_lossy(), "mcpServers": [] }),
    )
    .await;
    assert_eq!(resume["result"]["configOptions"][0]["id"], "model");

    let mode = request(
        &mut stdin,
        &mut stdout,
        6,
        "session/set_mode",
        json!({ "sessionId": "mock-session-1", "modeId": "code" }),
    )
    .await;
    assert!(mode.get("error").is_none(), "{mode}");
    let config = request(
        &mut stdin,
        &mut stdout,
        7,
        "session/set_config_option",
        json!({ "sessionId": "mock-session-1", "configId": "model", "value": "mock-model-2" }),
    )
    .await;
    assert_eq!(
        config["result"]["configOptions"][0]["currentValue"],
        "mock-model-2"
    );

    let prompt_line = format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "session/prompt",
            "params": {
                "sessionId": "mock-session-1",
                "prompt": [{ "type": "text", "text": "ACP_USAGE" }]
            }
        })
    );
    stdin.write_all(prompt_line.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
    let mut usage = None;
    let mut line = String::new();
    loop {
        line.clear();
        if stdout.read_line(&mut line).await.unwrap_or(0) == 0 {
            panic!("mock agent closed stdout before replying to prompt");
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("method").and_then(Value::as_str) == Some("session/update") {
            let update = &message["params"]["update"];
            if update["sessionUpdate"] == "usage_update" {
                usage = Some(update.clone());
            }
            continue;
        }
        if message.get("id").and_then(Value::as_u64) == Some(11) {
            assert_eq!(message["result"]["stopReason"], "end_turn");
            break;
        }
    }
    let usage = usage.expect("usage_update notification");
    assert_eq!(usage["used"], 12000);
    assert_eq!(usage["size"], 200000);
    assert_eq!(usage["cost"]["amount"], 0.25);
    assert_eq!(usage["cost"]["currency"], "USD");

    for (id, method, params) in [
        (8, "session/close", json!({ "sessionId": "mock-session-1" })),
        (
            9,
            "session/delete",
            json!({ "sessionId": "mock-session-1" }),
        ),
        (10, "authenticate", json!({ "methodId": "mock-auth" })),
    ] {
        let reply = request(&mut stdin, &mut stdout, id, method, params).await;
        assert!(reply.get("error").is_none(), "{method}: {reply}");
    }
    drop(stdin);
    let _ = child.kill().await;
    let log_text = fs::read_to_string(&log).unwrap_or_default();
    assert!(log_text.contains("set_mode:"), "{log_text}");
    assert!(log_text.contains("\"configId\":\"model\""), "{log_text}");
    assert!(log_text.contains("session/list:"), "{log_text}");
    assert!(log_text.contains("session/load:"), "{log_text}");
    assert!(log_text.contains("session/resume:"), "{log_text}");
    assert!(log_text.contains("session/close:"), "{log_text}");
    assert!(log_text.contains("session/delete:"), "{log_text}");
    assert!(log_text.contains("authenticate:"), "{log_text}");
    assert!(
        log_text.contains("usage_update:") && log_text.contains("\"used\":12000"),
        "{log_text}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_modes_config_commands_and_thought() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_modes_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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

    // Entering Agent mode prewarms the ACP session so model/mode options are available
    // in the composer before the first prompt is sent.
    let prewarmed = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "acp_mode").is_some()
                && find_node(nodes, "acp_config:model").is_some()
        })
        .await;
    let prewarmed_text = prewarmed.to_string();
    assert!(
        !prewarmed_text.contains("Hello from ACP."),
        "prewarm should not send a prompt: {prewarmed_text}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "ACP_MODES"
        }
    }))
    .await;

    let thought = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "acp_thought").is_some()
        })
        .await;
    assert!(
        thought
            .to_string()
            .contains("Inspecting modes and options."),
        "thought missing: {thought}"
    );

    let done = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Done.")
                && msg.to_string().contains("Hello from ACP.")
                && find_node(&msg["params"]["nodes"], "acp_mode").is_some()
        })
        .await;
    let nodes = &done["params"]["nodes"];
    let mode = find_node(nodes, "acp_mode").expect("mode select");
    assert_eq!(mode["value"], 0);
    assert_eq!(mode["options"], json!(["Mode: Ask", "Mode: Code"]));
    let model = find_node(nodes, "acp_config:model").expect("model config");
    assert_eq!(model["value"], 0);
    assert_eq!(
        model["options"],
        json!(["Model: Mock Model 1", "Model: Mock Model 2"])
    );
    let verbosity = find_node(nodes, "acp_config:verbosity").expect("verbosity config");
    assert_eq!(verbosity["value"], 1, "config_option_update applied");
    let fast = find_node(nodes, "acp_config:fast").expect("boolean config");
    assert_eq!(fast["value"], false);
    let done_text = done.to_string();
    assert!(
        !done_text.contains("insertcmd:review"),
        "ACP commands should only be shown via the slash palette: {done_text}"
    );
    assert!(
        !done_text.contains("Inspecting modes and options."),
        "thought should be cleared after the turn: {done_text}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    let slash = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "slash_panel"
                && text.contains("insertcmd:review")
                && text.contains("insertcmd:test")
        })
        .await;
    assert!(
        slash.to_string().contains("insertcmd:compact"),
        "ACP commands missing from slash palette: {slash}"
    );
    assert!(
        slash.to_string().contains("insertcmd:name"),
        "ACP command with input hint missing: {slash}"
    );
    assert!(
        slash.to_string().contains("args: <name>"),
        "ACP command input hint missing: {slash}"
    );
    assert!(
        slash.to_string().contains("insertcmd:session"),
        "ACP command without input missing: {slash}"
    );
    let long_button = find_node(&slash["params"]["node"], "insertcmd:longcmd")
        .expect("long-description command button");
    let long_tooltip = long_button["tooltip"].as_str().unwrap_or_default();
    assert!(
        long_tooltip.chars().count() <= 500,
        "ACP command tooltip must fit Winc's strict winc/update limit: {} chars",
        long_tooltip.chars().count()
    );
    assert!(
        slash.to_string().contains("insertcmd:longcmd"),
        "long-description command must stay in the slash palette: {slash}"
    );
    assert!(
        slash.to_string().contains("acp_cmd_group:morph"),
        "colon-separated ACP commands should collapse into a next-level group at the root: {slash}"
    );
    assert!(
        !slash.to_string().contains("insertcmd:morph:plan"),
        "grouped commands should not be listed flat at the root: {slash}"
    );
    assert!(
        slash.to_string().contains("acp_cmd_group:goal"),
        "hyphen-suffixed commands should group under their parent command: {slash}"
    );
    assert!(
        !slash.to_string().contains("insertcmd:goal-contract"),
        "hyphen subcommands should not be listed flat at the root: {slash}"
    );

    // Choosing a command group drills into its next-level commands inside the slash palette.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_cmd_group:morph" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"value\":\"/morph:\"")
            && text.contains("insertcmd:morph:plan")
            && text.contains("insertcmd:morph:work")
            && text.contains("Subcommands")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "insertcmd:morph:plan" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"value\":\"/morph:plan \"")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && text.contains("insertcmd:name")
    })
    .await;

    // A hyphen group with a parent command opens the next level with both the main command and
    // its subcommands.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_cmd_group:goal" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"value\":\"/goal\"")
            && text.contains("insertcmd:goal")
            && text.contains("insertcmd:goal-contract")
            && text.contains("insertcmd:goal-status")
            && text.contains("Subcommands · /goal (3)")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "insertcmd:goal-contract" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"value\":\"/goal-contract \"")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
            && text.contains("acp_cmd_group:goal")
    })
    .await;

    // Enumerated argument hints expose clickable next-level options; picking one inserts the
    // completed command without sending.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "insertcmd:autocompact" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"value\":\"/autocompact \"")
            && text.contains("Next options:")
            && text.contains("\"id\":\"acp_arg:0\"")
            && text.contains("\"id\":\"acp_arg:1\"")
            && text.contains("\"id\":\"acp_arg:2\"")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_arg:1" }
    }))
    .await;
    let picked = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("\"value\":\"/autocompact off \"")
        })
        .await;
    assert!(
        find_node(&picked["params"]["nodes"], "acp_arg:1")
            .is_some_and(|node| node["primary"] == true),
        "selected argument option should be highlighted: {picked}"
    );
    let before_autocompact_submit = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        !before_autocompact_submit.contains("prompt: /autocompact"),
        "picking an argument option must not auto-send: {before_autocompact_submit}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "slash_panel"
    })
    .await;

    // Selecting a command with an input hint inserts it and shows the argument bar.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "insertcmd:name" }
    }))
    .await;
    let command_bar = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("\"id\":\"acp_command_bar\"")
                && text.contains("Input: <name>")
                && text.contains("\"value\":\"/name \"")
        })
        .await;
    assert!(
        command_bar.to_string().contains("acp_cmd_cancel"),
        "command bar cancel missing: {command_bar}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_cmd_cancel" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !msg.to_string().contains("Input: <name>")
    })
    .await;

    // Selecting a command without an input hint also only inserts it into the composer so the
    // send stays an explicit, interactive action.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "insertcmd:session" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("\"value\":\"/session \"")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let before_submit = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        !before_submit.contains("prompt: /session"),
        "selecting a no-argument ACP command must not auto-send: {before_submit}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/session" }
    }))
    .await;
    wait_log(&mock_log, &["prompt: /session"]).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_mode", "value": 1 }
    }))
    .await;
    let mode_changed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "acp_mode")
                    .is_some_and(|node| node["value"] == 1)
        })
        .await;
    assert!(
        find_node(&mode_changed["params"]["nodes"], "acp_mode")
            .is_some_and(|node| node["value"] == 1),
        "mode select not updated: {mode_changed}"
    );
    wait_log(
        &mock_log,
        &[
            "set_mode:",
            "\"modeId\":\"code\"",
            "\"sessionId\":\"mock-session-1\"",
        ],
    )
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:model", "value": 1 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model")
                .is_some_and(|node| node["value"] == 1)
    })
    .await;
    wait_log(
        &mock_log,
        &[
            "set_config_option:",
            "\"configId\":\"model\"",
            "\"value\":\"mock-model-2\"",
            "\"sessionId\":\"mock-session-1\"",
        ],
    )
    .await;

    // Boolean config option toggles through a checkbox value.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:fast", "value": true }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:fast")
                .is_some_and(|node| node["value"] == true)
    })
    .await;
    wait_log(
        &mock_log,
        &[
            "set_config_option:",
            "\"configId\":\"fast\"",
            "\"type\":\"boolean\"",
            "\"value\":true",
        ],
    )
    .await;
    let capability_log =
        wait_log(&mock_log, &["\"configOptions\":{\"boolean\":{}}", "\"plan\":{}"]).await;
    assert!(
        capability_log.contains("\"configOptions\":{\"boolean\":{}}"),
        "initialize should advertise boolean session config option support: {capability_log}"
    );
    assert!(
        capability_log.contains("\"plan\":{}"),
        "initialize should advertise plan_update support: {capability_log}"
    );
    assert!(
        capability_log.contains("\"subagents\":{}"),
        "initialize should advertise subagent support: {capability_log}"
    );
    assert!(
        capability_log.contains("\"notices\":{}") && capability_log.contains("\"compaction\":{}"),
        "initialize should advertise notices and compaction support: {capability_log}"
    );

    // Commands advertised by the ACP agent take precedence over colliding local built-ins and
    // are sent raw, without plugin slash expansion or auto-attached context blocks.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/compact" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "/test" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    let log = wait_log(&mock_log, &["prompt: /compact", "prompt: /test"]).await;
    assert!(
        log.lines().any(|line| line == "prompt: /compact"),
        "ACP /compact must be sent raw: {log}"
    );
    assert!(
        log.lines().any(|line| line == "prompt: /test"),
        "ACP /test must bypass plugin expansion and auto context: {log}"
    );
    assert!(
        !log.contains("Write focused unit tests"),
        "local /test expansion must be skipped for ACP-owned command: {log}"
    );

    // Experimental plan_update/plan_removed drive the todo card.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_PLAN" }
    }))
    .await;
    let planned = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "todo_card").is_some()
                && find_node(nodes, "send").is_some()
                && find_node(nodes, "stop").is_none()
                && text.contains("Inspect files")
                && text.contains("Implement change")
                && text.contains("Run tests")
                && text.contains("1/3")
        })
        .await;
    assert!(planned.to_string().contains("todo_card"), "{planned}");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_PLAN_REMOVE" }
    }))
    .await;
    let after_plan = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "todo_card").is_none()
                && find_node(nodes, "send").is_some()
                && find_node(nodes, "stop").is_none()
                && msg.to_string().contains("ACP_PLAN_REMOVE")
                && menu_index(msg, "Fork current ACP session").is_some()
        })
        .await;
    let index = menu_index(&after_plan, "Fork current ACP session").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("Forked ACP session: mock-session-forked")
    })
    .await;
    let log = wait_log(
        &mock_log,
        &["session/fork:", "\"sessionId\":\"mock-session-1\""],
    )
    .await;
    assert!(
        log.lines()
            .filter(|line| line.starts_with("session/fork:"))
            .count()
            == 1,
        "expected one session/fork request: {log}"
    );

    // Standard/newer notice update is shown as the composer notice.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_NOTICE" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "send").is_some()
            && find_node(nodes, "stop").is_none()
            && msg.to_string().contains("Notice from mock")
    })
    .await;

    // Compaction status/summary updates render the compaction card and replace chunk text.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_COMPACT" }
    }))
    .await;
    let compacted = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "acp_compaction_card").is_some()
                && find_node(nodes, "send").is_some()
                && find_node(nodes, "stop").is_none()
                && text.contains("Context: compacted")
                && text.contains("Final summary")
        })
        .await;
    assert!(
        !compacted.to_string().contains("Draft summary"),
        "completed summary should replace chunk text: {compacted}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_control_failures_keep_previous_values() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_control_failure_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_FAIL_CONTROL", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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

    let ready = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "acp_mode").is_some()
                && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
        })
        .await;
    let nodes = &ready["params"]["nodes"];
    assert_eq!(find_node(nodes, "acp_mode").unwrap()["value"], 0);
    assert_eq!(find_node(nodes, "acp_config:model").unwrap()["value"], 0);

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_mode", "value": 1 }
    }))
    .await;
    let mode_failed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ACP set_mode failed")
        })
        .await;
    assert!(
        mode_failed
            .to_string()
            .contains("Mock control request failed"),
        "mode failure detail missing: {mode_failed}"
    );
    assert_eq!(
        find_node(&mode_failed["params"]["nodes"], "acp_mode").unwrap()["value"],
        0,
        "mode should remain on the previous option: {mode_failed}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:model", "value": 1 }
    }))
    .await;
    let config_failed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ACP set_config_option failed")
        })
        .await;
    let failed_nodes = &config_failed["params"]["nodes"];
    assert!(
        config_failed
            .to_string()
            .contains("Mock control request failed"),
        "config failure detail missing: {config_failed}"
    );
    assert_eq!(
        find_node(failed_nodes, "acp_mode").unwrap()["value"],
        0,
        "mode should still keep the previous option: {config_failed}"
    );
    assert_eq!(
        find_node(failed_nodes, "acp_config:model").unwrap()["value"],
        0,
        "model should remain on the previous option: {config_failed}"
    );

    wait_log(&mock_log, &["set_mode failed", "set_config_option failed"]).await;
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_workspace_mcp_usage_and_session_controls() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_mcp_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("extra")).unwrap();
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join(".winc-complete/mcp.json"),
        r#"{
          "mcpServers": {
            "local": { "command": "npx", "args": ["-y", "mcp-fs"], "env": { "TOKEN": "secret-token" } },
            "remote": { "type": "http", "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer secret" } },
            "legacy": { "type": "sse", "url": "https://example.com/sse" }
          }
        }"#,
    )
    .unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
            },
            "workspace": { "path": root.to_string_lossy() },
            "folders": [
                { "path": root.join("extra").to_string_lossy(), "remote": null }
            ],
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

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat", "tab": 42, "id": "input",
            "value": "hello ACP_USAGE"
        }
    }))
    .await;
    let menu = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Hello from ACP.")
                && msg.to_string().contains("Done.")
                && msg
                    .to_string()
                    .contains("ACP usage: 12000 / 200000 tokens (6%)")
                && msg.to_string().contains("0.25 USD")
                && menu_index(msg, "Refresh ACP sessions").is_some()
        })
        .await;

    let log = wait_log(
        &mock_log,
        &["session/new:", "prompt: hello ACP_USAGE", "usage_update:"],
    )
    .await;
    let session_new = log
        .lines()
        .find(|line| line.starts_with("session/new: "))
        .expect("session/new log");
    let params: Value =
        serde_json::from_str(session_new.trim_start_matches("session/new: ")).unwrap();
    let servers = params["mcpServers"].as_array().expect("mcpServers array");
    // The built-in read-only `winc` server plus local/remote workspace servers; SSE is filtered.
    assert_eq!(servers.len(), 3, "{params}");
    assert!(
        servers.iter().all(|server| server["name"] != "legacy"),
        "SSE MCP server must be filtered when the agent does not advertise sse support: {params}"
    );
    let by_name = |name: &str| {
        servers
            .iter()
            .find(|server| server["name"] == name)
            .unwrap_or_else(|| panic!("missing mcp server {name}: {params}"))
    };
    let builtin = by_name("winc");
    assert!(builtin["command"].as_str().is_some(), "{builtin}");
    let builtin_args = builtin["args"].as_array().expect("builtin args");
    assert!(
        builtin_args
            .iter()
            .any(|arg| arg.as_str() == Some("--mcp-workspace")),
        "{builtin}"
    );
    assert!(
        builtin_args
            .iter()
            .any(|arg| arg.as_str() == Some(root.to_string_lossy().as_ref())),
        "{builtin}"
    );
    let local = by_name("local");
    assert_eq!(local["command"], "npx");
    assert_eq!(local["args"], json!(["-y", "mcp-fs"]));
    assert_eq!(
        local["env"],
        json!([{ "name": "TOKEN", "value": "secret-token" }])
    );
    let remote = by_name("remote");
    assert_eq!(remote["type"], "http");
    assert_eq!(remote["url"], "https://example.com/mcp");
    assert_eq!(
        remote["headers"],
        json!([{ "name": "Authorization", "value": "Bearer secret" }])
    );
    assert_eq!(
        params["additionalDirectories"],
        json!([root.join("extra").to_string_lossy()]),
        "session/new should include extra workspace folders: {params}"
    );
    assert!(log.contains("\"used\":12000"), "{log}");
    assert!(log.contains("\"currency\":\"USD\""), "{log}");

    let index = menu_index(&menu, "Refresh ACP sessions").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let listed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Loaded 1 ACP session(s).")
                && menu_index(msg, "Mock session").is_some()
        })
        .await;

    let index = menu_index(&listed, "Mock session").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let loaded = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ACP session resumed.")
                && menu_index(msg, "Close current ACP session").is_some()
        })
        .await;
    let loaded_text = loaded.to_string();
    assert!(
        !loaded_text.contains("ACP usage:"),
        "usage should reset after session/resume: {loaded}"
    );
    let log = wait_log(&mock_log, &["session/resume:"]).await;
    let resume_line = log
        .lines()
        .find(|line| line.starts_with("session/resume: "))
        .expect("session/resume log");
    let resume_params: Value =
        serde_json::from_str(resume_line.trim_start_matches("session/resume: ")).unwrap();
    assert_eq!(
        resume_params["mcpServers"].as_array().map(Vec::len),
        Some(3),
        "session/resume should filter MCP servers by agent capabilities: {resume_params}"
    );
    assert_eq!(
        resume_params["additionalDirectories"],
        json!([root.join("extra").to_string_lossy()]),
        "session/resume should include extra workspace folders: {resume_params}"
    );

    let index = menu_index(&loaded, "Close current ACP session").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let closed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Closed the active ACP session.")
        })
        .await;
    assert!(menu_index(&closed, "Close current ACP session").is_none());

    let index = menu_index(&closed, "Mock session").expect("session entry after close");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let loaded = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ACP session resumed.")
                && menu_index(msg, "Delete current ACP session").is_some()
        })
        .await;

    let index = menu_index(&loaded, "Delete current ACP session").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let deleted = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Deleted the active ACP session.")
        })
        .await;
    assert!(menu_index(&deleted, "Mock session").is_none());

    let index = menu_index(&deleted, "Sign in to ACP agent…").expect("auth menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("ACP authentication completed: mock-auth")
    })
    .await;

    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    for needle in [
        "session/list:",
        "session/resume:",
        "session/close:",
        "session/delete:",
        "authenticate:",
    ] {
        assert!(log.contains(needle), "missing {needle}: {log}");
    }

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_session_new_mcp_failure_retries_without_mcp_servers() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_mcp_fallback_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join(".winc-complete/mcp.json"),
        r#"{
          "mcpServers": {
            "local": { "command": "npx", "args": ["-y", "mcp-fs"], "env": { "TOKEN": "abc" } }
          }
        }"#,
    )
    .unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_FAIL_MCP", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Hello from ACP.")
            && msg.to_string().contains("Done.")
    })
    .await;

    let log = wait_log_count(&mock_log, "session/new:", 2).await;
    let session_news: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("session/new: "))
        .collect();
    assert_eq!(session_news.len(), 2, "{log}");
    let first: Value =
        serde_json::from_str(session_news[0].trim_start_matches("session/new: ")).unwrap();
    let first_servers = first["mcpServers"].as_array().expect("first mcpServers");
    assert!(!first_servers.is_empty(), "{first}");
    let local = first_servers
        .iter()
        .find(|server| server["name"] == "local")
        .unwrap_or_else(|| panic!("missing local MCP server: {first}"));
    assert_eq!(
        local["env"],
        json!([{ "name": "TOKEN", "value": "abc" }]),
        "{local}"
    );
    let second: Value =
        serde_json::from_str(session_news[1].trim_start_matches("session/new: ")).unwrap();
    assert_eq!(second["mcpServers"], json!([]), "{second}");
    assert!(
        log.contains("session/new mcp servers rejected"),
        "mock should have rejected the first request: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_initialize_rejects_unsupported_protocol_version() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_protover_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_PROTOCOL_VERSION", "2")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
    let rejected = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("Unsupported ACP protocolVersion 2 (expected 1)")
        })
        .await;
    let rejected_text = rejected.to_string();
    assert!(
        rejected_text.contains("ACP agent error (-32603)"),
        "protocol error detail missing: {rejected_text}"
    );
    let log = wait_log(&mock_log, &["initialize:"]).await;
    assert!(
        !log.contains("session/new:"),
        "protocol version mismatch must not create a session: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_auth_required_notice_and_sign_in() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_auth_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_AUTH_REQUIRED", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello" }
    }))
    .await;

    let failed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("requires sign-in")
                && msg.to_string().contains("Sign in to ACP agent")
        })
        .await;
    let failed_text = failed.to_string();
    assert!(
        failed_text.contains("ACP agent requires sign-in — open + → Sign in to ACP agent."),
        "auth hint missing: {failed_text}"
    );
    assert!(
        failed_text.contains("-32000") && failed_text.contains("Authentication required"),
        "original error detail missing: {failed_text}"
    );

    let index = menu_index(&failed, "Sign in to ACP agent…").expect("sign-in menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let signed_in = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("ACP authentication completed: mock-auth")
        })
        .await;
    assert!(
        signed_in.to_string().contains("retrying the last prompt"),
        "auth completion should announce the automatic retry: {signed_in}"
    );

    // The original prompt is retried automatically after sign-in and succeeds.
    let replied = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Hello from ACP.")
                && msg.to_string().contains("Done.")
        })
        .await;
    assert!(
        !replied.to_string().contains("ACP agent error"),
        "retried prompt should clear the previous error: {replied}"
    );

    let log = wait_log(
        &mock_log,
        &[
            "session/new auth required",
            "authenticate:",
            "prompt: hello",
        ],
    )
    .await;
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("session/new: "))
            .count(),
        2,
        "session/new should fail before sign-in and succeed after it: {log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("prompt: "))
            .count(),
        1,
        "original prompt should be retried exactly once: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_disconnect_resumes_existing_session() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_resume_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mode: Agent")
            && text.contains("ACP · ")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_DISCONNECT" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && (text.contains("ACP agent disconnected") || text.contains("ACP agent error"))
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "after reconnect" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
    })
    .await;
    let log = wait_log(
        &mock_log,
        &[
            "disconnect trigger",
            "session/resume:",
            "\"sessionId\":\"mock-session-1\"",
            "prompt: after reconnect",
        ],
    )
    .await;
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("session/new: "))
            .count(),
        1,
        "should not create a second session: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_init_command_sets_environment_and_supports_command_placeholder() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_init_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let init_log = root.join("init-acp.log");
    let marker = root.join("init-marker.txt");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let init_command = if cfg!(windows) {
        format!(
            "set \"WINC_ACP_MOCK_LOG={}\" && echo init>\"{}\" && {{command}}",
            init_log.display(),
            marker.display()
        )
    } else {
        format!(
            "export WINC_ACP_MOCK_LOG=\"{}\" && echo init > \"{}\" && {{command}}",
            init_log.display(),
            marker.display()
        )
    };

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command,
                "acpInitCommand": init_command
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
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Mode: Agent")
            && text.contains("ACP · ")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "init command test" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
    })
    .await;

    let _log = wait_log(&init_log, &["session/new:", "prompt: init command test"]).await;
    let marker_text = fs::read_to_string(&marker).expect("init command marker file");
    assert!(marker_text.contains("init"), "{marker_text}");
    assert!(
        !mock_log.exists(),
        "init command should have overridden WINC_ACP_MOCK_LOG"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_initialize_timeout_reports_error_and_logs_tab_shows_log_file() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_timeout_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let log_file = root.join("logs").join("winc-complete.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[
            ("WINC_ACP_MOCK_HANG_INIT", "1"),
            ("WINC_COMPLETE_ACP_TIMEOUT_MS", "250"),
        ],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
    let timed_out = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Timed out waiting for `initialize`")
        })
        .await;
    let timed_out_text = timed_out.to_string();
    assert!(
        timed_out_text.contains("ACP agent error (-32098)"),
        "timeout error missing: {timed_out_text}"
    );
    assert!(
        timed_out_text.contains("acp-mock"),
        "launch command missing from error: {timed_out_text}"
    );

    let log_text = timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(text) = fs::read_to_string(&log_file) {
                if text.contains("Timed out waiting for `initialize`") {
                    return text;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("log file should capture the timeout");
    for needle in [
        "starting (log file:",
        "acp launch:",
        "acp initialize start",
        "acp request timeout",
        "Timed out waiting for `initialize`",
    ] {
        assert!(
            log_text.contains(needle),
            "missing {needle:?} in log:\n{log_text}"
        );
    }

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
        "params": { "page": "chat", "tab": 42, "id": "settings_tab:3" }
    }))
    .await;
    let logs_tab = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("logs_view")
                && text.contains("acp launch:")
        })
        .await;
    let logs_text = logs_tab.to_string();
    assert!(logs_text.contains("logs_refresh"), "{logs_text}");
    assert!(logs_text.contains("logs_clear"), "{logs_text}");
    assert!(logs_text.contains("winc-complete.log"), "{logs_text}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "logs_clear" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Log file cleared.")
            && text.contains("No log entries yet.")
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

async fn wait_log_count(path: &PathBuf, needle: &str, expected: usize) -> String {
    timeout(Duration::from_secs(10), async {
        loop {
            let log = fs::read_to_string(path).unwrap_or_default();
            if log.lines().filter(|line| line.contains(needle)).count() >= expected {
                return log;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {expected}x {needle:?}; got: {}",
            fs::read_to_string(path).unwrap_or_default()
        )
    })
}

#[tokio::test]
async fn e2e_acp_multiple_tabs_keep_sessions_and_route_background_events() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_tabs_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    // First tab conversation.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "first tab" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;

    // New tab starts its own ACP process/session while the first tab stays open.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_new" }
    }))
    .await;
    let two_tabs = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:1").is_some()
                && find_node(nodes, "session_tab:2").is_some()
                && find_node(nodes, "acp_config:model").is_some()
        })
        .await;
    let tabs_text = two_tabs.to_string();
    assert!(tabs_text.contains("first tab"), "{tabs_text}");
    wait_log_count(&mock_log, "session/new:", 2).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "second tab" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("second tab")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;

    // Switching back keeps the first tab's messages and ACP session without reconnecting.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:1" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("first tab")
            && !text.contains("ACP agent error")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "third tab1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    wait_log(&mock_log, &["prompt: third tab1"]).await;
    let log = wait_log_count(&mock_log, "session/new:", 2).await;
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("session/new:"))
            .count(),
        2,
        "switching tabs must not recreate ACP sessions: {log}"
    );

    // Start a slow turn in tab 1, switch to tab 2, and verify the background turn still finishes.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_SLOW background job" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:2" }
    }))
    .await;
    let tab2_active = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "session_tab:2")
                    .is_some_and(|node| node["primary"] == true)
        })
        .await;
    assert!(
        tab2_active.to_string().contains("second tab"),
        "tab 2 should keep its conversation: {tab2_active}"
    );
    wait_log(&mock_log, &["slow trigger", "slow done"]).await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "session_tab:1")
                .is_some_and(|node| !node["text"].as_str().unwrap_or("").starts_with("●"))
    })
    .await;

    // Switching back shows the completed background reply.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:1" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("ACP_SLOW background job")
            && text.contains("Hello from ACP.")
    })
    .await;

    // Closing the active tab switches back to the remaining tab and removes its button.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:2" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "session_tab:2")
                .is_some_and(|node| node["primary"] == true)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:2" }
    }))
    .await;
    let closed = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:1").is_some()
                && find_node(nodes, "session_tab:2").is_none()
        })
        .await;
    assert!(
        closed.to_string().contains("ACP_SLOW background job"),
        "tab 1 should remain active after closing tab 2: {closed}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

fn write_mock_preset_wrapper(dir: &Path, program: &str, marker: &str, launch_log: &Path) {
    let exe = env!("CARGO_BIN_EXE_winc-complete");
    let log = launch_log.to_string_lossy();
    #[cfg(windows)]
    {
        let script =
            format!("@echo {marker}>>\"{log}\"\r\n@\"{exe}\" --acp-mock %*\r\n");
        fs::write(dir.join(format!("{program}.cmd")), script).unwrap();
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = format!(
            "#!/bin/sh\necho {marker} >> \"{log}\"\nexec \"{exe}\" --acp-mock \"$@\"\n"
        );
        let path = dir.join(program);
        fs::write(&path, script).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }
}

fn path_with_prepended(dir: &Path) -> String {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(current) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&current));
    }
    std::env::join_paths(paths)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn log_count(path: &Path, needle: &str) -> usize {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

#[tokio::test]
async fn e2e_acp_tabs_keep_independent_agents_and_sessions() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_agent_tabs_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let preset_log = root.join("preset-launch.log");
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    write_mock_preset_wrapper(&bin_dir, "opencode", "PRESET_OPENCODE", &preset_log);
    write_mock_preset_wrapper(&bin_dir, "pi-acp", "PRESET_PI", &preset_log);
    let path = path_with_prepended(&bin_dir);

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("PATH", path.as_str())],
    )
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
                "agentBackend": "acp",
                "acpAgent": "opencode"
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
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("ACP · opencode")
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&preset_log, "PRESET_OPENCODE", 1).await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    // Tab 1 uses the opencode preset and gets its own session.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "first opencode" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
            && text.contains("first opencode")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;
    wait_log(&mock_log, &["prompt: first opencode"]).await;

    // Open a second tab (inherits opencode) and prewarm it.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_new" }
    }))
    .await;
    let tab2 = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "session_tab:1").is_some()
                && find_node(nodes, "session_tab:2").is_some()
                && find_node(nodes, "acp_config:model").is_some()
                && msg.to_string().contains("ACP · opencode")
        })
        .await;
    wait_log_count(&preset_log, "PRESET_OPENCODE", 2).await;
    wait_log_count(&mock_log, "session/new:", 2).await;

    // Switch this new tab to the pi preset: it opens a new pi tab and leaves the opencode tabs
    // untouched.
    host.pick_index = Some(6);
    let pi_index = menu_index(&tab2, "Choose ACP agent…").expect("pi menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": pi_index }
    }))
    .await;
    let pi_tab = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Switched to ACP agent: pi")
                && text.contains("ACP · pi")
                && find_node(&msg["params"]["nodes"], "session_tab:3").is_some()
        })
        .await;
    assert!(!pi_tab.to_string().contains("ACP · opencode"), "{pi_tab}");
    wait_log_count(&preset_log, "PRESET_PI", 1).await;
    wait_log_count(&mock_log, "session/new:", 3).await;

    // Tab 1 still has its opencode agent/session; switching back must not relaunch or reset it.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:1" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("ACP · opencode")
            && text.contains("first opencode")
            && !text.contains("ACP · pi")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(log_count(&preset_log, "PRESET_OPENCODE"), 2);
    assert_eq!(log_count(&preset_log, "PRESET_PI"), 1);
    assert_eq!(log_count(&mock_log, "session/new:"), 3);
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "again opencode" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("again opencode")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;
    wait_log(&mock_log, &["prompt: again opencode"]).await;
    assert_eq!(log_count(&mock_log, "session/new:"), 3);

    // The pi tab keeps its own agent and works independently.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:3" }
    }))
    .await;
    let pi_ready = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("ACP · pi")
                && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
        })
        .await;
    assert!(
        !find_node(&pi_ready["params"]["nodes"], "chat_root")
            .unwrap()
            .to_string()
            .contains("first opencode"),
        "pi tab must not show tab 1 messages: {pi_ready}"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello pi" }
    }))
    .await;
    let pi_replied = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Hello from ACP.")
                && text.contains("hello pi")
                && find_node(&msg["params"]["nodes"], "send").is_some()
        })
        .await;
    wait_log(&mock_log, &["prompt: hello pi"]).await;
    assert_eq!(log_count(&mock_log, "session/new:"), 3);

    // Switching to the built-in agent opens a built-in tab without touching existing ACP tabs.
    let builtin_index = menu_index(&pi_replied, "Default Agent (rig-agent)").expect("Built-in menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": builtin_index }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Switched to Default Agent (rig-agent).")
            && text.contains("Mode: Agent")
            && !text.contains("ACP · ")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(log_count(&preset_log, "PRESET_OPENCODE"), 2);
    assert_eq!(log_count(&preset_log, "PRESET_PI"), 1);
    assert_eq!(log_count(&mock_log, "session/new:"), 3);

    // Switching back to the pi tab still shows ACP · pi and keeps its session.
    tokio::time::sleep(Duration::from_millis(220)).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab:3" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("ACP · pi")
            && text.contains("hello pi")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "pi again" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("pi again")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;
    wait_log(&mock_log, &["prompt: pi again"]).await;
    assert_eq!(log_count(&mock_log, "session/new:"), 3);

    // Per-conversation agent choices are persisted in chat history.
    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap()).unwrap();
    let conversations = history["conversations"].as_array().unwrap();
    let conversation_with = |needle: &str| {
        conversations
            .iter()
            .find(|conversation| conversation.to_string().contains(needle))
            .unwrap_or_else(|| panic!("missing conversation containing {needle}: {history}"))
    };
    assert_eq!(
        conversation_with("first opencode")["acp_agent"],
        "opencode"
    );
    assert_eq!(conversation_with("hello pi")["acp_agent"], "pi");
    assert_eq!(
        conversation_with("hello pi")["agent_backend"],
        "acp"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_queued_followups_stop_send_and_remove() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_queue_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    // Queue a follow-up while the first turn is running; it is sent automatically after the turn.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_SLOW first turn" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "queued follow up" }
    }))
    .await;
    let queued = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Queued · queued follow up")
                && text.contains("acp_queue_stop_send:1")
                && text.contains("acp_queue_remove:1")
                && text.contains("\"value\":\"\"")
        })
        .await;
    assert!(
        queued.to_string().contains("Queue a follow-up"),
        "{queued}"
    );
    wait_log(&mock_log, &["prompt: queued follow up"]).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("queued follow up")
            && !text.contains("Queued · queued follow up")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    assert_eq!(log_count(&mock_log, "prompt: queued follow up"), 1);

    // Stop pauses queued messages; Send now sends one later.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_SLOW second turn" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "paused message" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Queued · paused message")
            && text.contains("acp_queue_stop_send:2")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "stop" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Stopped.")
            && text.contains("Not sent · paused message")
            && text.contains("acp_queue_send:2")
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !fs::read_to_string(&mock_log)
            .unwrap_or_default()
            .contains("prompt: paused message"),
        "stopped queue must not auto-send"
    );
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_queue_send:2" }
    }))
    .await;
    wait_log(&mock_log, &["prompt: paused message"]).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("paused message")
            && !text.contains("Not sent · paused message")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    // Stop and send cancels the current turn and sends the chosen queued message.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_SLOW third turn" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "stop and send message" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Queued · stop and send message")
            && text.contains("acp_queue_stop_send:3")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_queue_stop_send:3" }
    }))
    .await;
    wait_log(&mock_log, &["prompt: stop and send message"]).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("stop and send message")
            && !text.contains("acp_queue_stop_send:3")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    // Removing a queued message drops it without sending.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_SLOW fourth turn" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "to remove" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Queued · to remove")
            && text.contains("acp_queue_remove:4")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_queue_remove:4" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !text.contains("Queued · to remove")
            && !text.contains("acp_queue_remove:4")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !fs::read_to_string(&mock_log)
            .unwrap_or_default()
            .contains("prompt: to remove"),
        "removed queued message must not be sent"
    );
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_terminal_auth_launches_winc_terminal_and_retries() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_terminal_auth_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let marker = root.join("mock-auth.marker");
    let marker_text = marker.to_string_lossy().into_owned();
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[
            ("WINC_ACP_MOCK_AUTH_REQUIRED", "1"),
            ("WINC_ACP_MOCK_TERMINAL_AUTH", "1"),
            ("WINC_ACP_MOCK_AUTH_FILE", marker_text.as_str()),
        ],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "hello" }
    }))
    .await;

    let failed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("requires sign-in")
                && msg.to_string().contains("Sign in to ACP agent")
        })
        .await;
    let index = menu_index(&failed, "Sign in to ACP agent…").expect("sign-in menu item");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let opened = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("Opened terminal #55 to sign in with Mock terminal login")
        })
        .await;
    assert!(
        opened.to_string().contains("waiting prompt will retry automatically"),
        "terminal sign-in notice should mention automatic retry: {opened}"
    );

    let open_req = host
        .requests
        .iter()
        .find(|request| {
            request.get("method").and_then(Value::as_str) == Some("winc/openTerminal")
        })
        .expect("winc/openTerminal request");
    assert_eq!(
        open_req["params"]["title"],
        json!("ACP sign-in: Mock terminal login")
    );
    assert_eq!(open_req["params"]["show"], json!(true));
    assert_eq!(open_req["params"]["save"], json!("none"));
    let argv = open_req["params"]["argv"]
        .as_array()
        .expect("openTerminal argv");
    assert_eq!(argv[0].as_str(), Some(env!("CARGO_BIN_EXE_winc-complete")));
    assert_eq!(argv[1].as_str(), Some("--acp-mock"));
    assert_eq!(argv[2].as_str(), Some("--terminal-login"));
    let env = open_req["params"]["env"].as_object().expect("terminal env");
    assert_eq!(
        env.get("WINC_ACP_MOCK_LOGIN").and_then(Value::as_str),
        Some("1")
    );
    assert!(!env.contains_key("PATH"), "reserved env must be omitted: {env:?}");
    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    assert!(
        !log.contains("authenticate:"),
        "terminal sign-in must not call authenticate: {log}"
    );

    // The terminal login process succeeds; the waiting prompt retries and completes.
    fs::write(&marker, "ok").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/terminalExited",
        "params": { "id": 55, "code": 0, "signal": null }
    }))
    .await;
    let retrying = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("ACP sign-in completed — retrying the last prompt")
        })
        .await;
    assert!(retrying.to_string().contains("ACP sign-in completed"));
    let replied = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Hello from ACP.")
                && msg.to_string().contains("Done.")
        })
        .await;
    assert!(
        !replied.to_string().contains("ACP agent error"),
        "retried prompt should clear the auth error: {replied}"
    );

    let log = wait_log(&mock_log, &["session/new auth required", "prompt: hello"]).await;
    assert!(
        !log.contains("authenticate:"),
        "terminal sign-in must not call authenticate: {log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("prompt: "))
            .count(),
        1,
        "the original prompt should be retried exactly once: {log}"
    );
    assert!(
        log.lines()
            .filter(|line| line.starts_with("session/new:"))
            .count()
            >= 2,
        "session/new should fail before terminal sign-in and succeed after it: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_session_info_update_renames_tab() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_title_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "ACP_SESSION_TITLE" }
    }))
    .await;
    let renamed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ACP Named Session")
                && msg.to_string().contains("Hello from ACP.")
                && msg.to_string().contains("Done.")
        })
        .await;
    assert!(
        find_node(&renamed["params"]["nodes"], "session_tab:1")
            .is_some_and(|node| node.to_string().contains("ACP Named Session")),
        "tab title should reflect session_info_update: {renamed}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_searchable_model_picker_selects_option() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_acp_picker_e2e_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_MANY_MODELS", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_config_pick:model").is_some()
            && msg.to_string().contains("Model: Mock Model 1")
    })
    .await;

    // A long ACP select opens a searchable picker instead of a native dropdown.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_config_pick:model" }
    }))
    .await;
    let popup = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "acp_option_popup").is_some()
                && find_node(nodes, "acp_option_pick:39").is_some()
                && msg.to_string().contains("Mock Model 40")
        })
        .await;
    assert!(popup.to_string().contains("acp_option_search"));

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": {
            "page": "chat", "tab": 42, "id": "acp_option_search", "value": "40"
        }
    }))
    .await;
    let filtered = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "acp_option_list"
                && text.contains("acp_option_pick:39")
                && text.contains("Mock Model 40")
                && !text.contains("acp_option_pick:38")
        })
        .await;
    assert!(
        filtered.to_string().contains("Model: Mock Model 40"),
        "filtered option label missing: {filtered}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_option_pick:39" }
    }))
    .await;
    let picked = host
        .wait_for(|msg| {
            let text = msg.to_string();
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "acp_config_pick:model").is_some()
                && find_node(nodes, "acp_option_popup").is_none()
                && text.contains("Model: Mock Model 40")
        })
        .await;
    assert!(picked.to_string().contains("Model: Mock Model 40"));
    let log = wait_log(&mock_log, &["set_config_option:", "mock-model-40"]).await;
    assert!(
        log.lines()
            .filter(|line| line.starts_with("set_config_option:"))
            .any(|line| line.contains("mock-model-40")),
        "set_config_option should send the chosen model: {log}"
    );

    // Cancel closes the picker without changing the model.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_config_pick:model" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_option_popup").is_some()
            && find_node(nodes, "acp_option_cancel").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_option_cancel" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_option_popup").is_none()
            && find_node(nodes, "acp_config_pick:model").is_some()
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_reopened_conversation_resumes_stored_session() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_resume_conv_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_RESET_CONFIG_ON_REOPEN", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:model", "value": 1 }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:model")
                .is_some_and(|node| node["value"] == 1)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:fast", "value": true }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "acp_config:fast")
                .is_some_and(|node| node["value"] == true)
    })
    .await;
    wait_log_count(&mock_log, "set_config_option:", 2).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "first message" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Hello from ACP.")
            && msg.to_string().contains("Done.")
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    let history: Value =
        serde_json::from_str(&fs::read_to_string(&history_path).unwrap_or_default())
            .unwrap_or(Value::Null);
    let stored = history["conversations"]
        .as_array()
        .and_then(|items| {
            items.iter().find(|item| {
                item["messages"]
                    .as_array()
                    .is_some_and(|messages| {
                        messages.iter().any(|message| {
                            message["content"].as_str() == Some("first message")
                        })
                    })
            })
        })
        .and_then(|item| item["acp_session_id"].as_str());
    assert_eq!(
        stored,
        Some("mock-session-1"),
        "ACP session id should be persisted on the conversation: {history}"
    );

    // Closing the last tab opens a fresh conversation; reopening the archived conversation
    // should resume its stored ACP session instead of opening a new one.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:1" }
    }))
    .await;
    wait_log_count(&mock_log, "session/new:", 2).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "conv:1" }
    }))
    .await;
    let resumed = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "acp_config:model").is_some()
                && msg.to_string().contains("first message")
        })
        .await;
    assert!(
        resumed.to_string().contains("first message"),
        "reopened conversation messages missing: {resumed}"
    );
    let log = wait_log(&mock_log, &["session/resume:", "\"sessionId\":\"mock-session-1\""]).await;
    assert!(
        log.lines()
            .filter(|line| line.starts_with("session/new:"))
            .count()
            == 2,
        "reopening the conversation should resume instead of session/new: {log}"
    );
    assert!(
        log.lines()
            .filter(|line| line.starts_with("session/resume:"))
            .count()
            == 1,
        "expected exactly one session/resume: {log}"
    );
    // Remembered options are re-applied when a resumed session reports different defaults.
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_config:model").is_some_and(|node| node["value"] == 1)
            && find_node(nodes, "acp_config:fast").is_some_and(|node| node["value"] == true)
    })
    .await;
    let log = wait_log_count(&mock_log, "session/resume:", 1).await;
    let resume_at = log
        .lines()
        .position(|line| line.starts_with("session/resume:"))
        .expect("session/resume log line");
    let after_resume: Vec<&str> = log.lines().skip(resume_at + 1).collect();
    assert_eq!(
        after_resume
            .iter()
            .filter(|line| line.contains("set_config_option:")
                && line.contains("\"configId\":\"model\"")
                && line.contains("\"value\":\"mock-model-2\""))
            .count(),
        1,
        "resume should re-apply the remembered model: {log}"
    );
    assert_eq!(
        after_resume
            .iter()
            .filter(|line| line.contains("set_config_option:")
                && line.contains("\"configId\":\"fast\"")
                && line.contains("\"value\":true"))
            .count(),
        1,
        "resume should re-apply the remembered boolean option: {log}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "second message" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("second message")
            && msg.to_string().contains("Hello from ACP.")
            && msg
                .to_string()
                .matches("Hello from ACP.")
                .count()
                >= 2
    })
    .await;
    let log = wait_log(&mock_log, &["prompt: second message"]).await;
    assert!(
        log.lines()
            .filter(|line| line.starts_with("session/new:"))
            .count()
            == 2,
        "resumed conversation prompt must not create another session: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_searchable_session_picker_loads_selected() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_session_picker_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_MANY_SESSIONS", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
    let initial = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
                && menu_index(msg, "Refresh ACP sessions").is_some()
        })
        .await;

    let index = menu_index(&initial, "Refresh ACP sessions").unwrap();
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
                && text.contains("Loaded 3 ACP session(s).")
                && menu_index(msg, "Search ACP sessions…").is_some()
                && menu_index(msg, "Beta Session").is_some()
        })
        .await;

    let index = menu_index(&listed, "Search ACP sessions…").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    let opened = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "acp_session_popup").is_some()
                && find_node(nodes, "acp_session_search").is_some()
                && find_node(nodes, "acp_session_pick:1").is_some()
                && text.contains("Open ACP session")
                && text.contains("Alpha Session")
                && text.contains("Beta Session")
                && text.contains("Gamma Session")
        })
        .await;
    assert!(opened.to_string().contains("acp_session_cancel"));

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/input",
        "params": {
            "page": "chat", "tab": 42, "id": "acp_session_search", "value": "Beta"
        }
    }))
    .await;
    let filtered = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/update")
                && msg["params"]["id"] == "acp_session_list"
                && text.contains("acp_session_pick:1")
                && text.contains("Beta Session")
                && !text.contains("Alpha Session")
                && !text.contains("Gamma Session")
        })
        .await;
    assert!(
        filtered.to_string().contains("for \\\"Beta\\\""),
        "filtered update should show the query: {filtered}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_session_pick:1" }
    }))
    .await;
    let loaded = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("ACP session resumed.")
                && text.contains("Beta Session")
                && find_node(nodes, "acp_session_popup").is_none()
        })
        .await;
    assert!(
        loaded.to_string().contains("Beta Session"),
        "resumed session title should be applied: {loaded}"
    );
    let log = wait_log(&mock_log, &["session/resume:", "mock-session-2"]).await;
    assert!(
        log.lines()
            .filter(|line| line.starts_with("session/resume:"))
            .any(|line| line.contains("mock-session-2")),
        "session/resume should receive the picked session id: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_reopened_conversation_loads_when_resume_unsupported() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_load_fallback_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_NO_RESUME", "1")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "first message" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Hello from ACP.")
            && msg.to_string().contains("Done.")
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    // Closing the last tab creates a fresh conversation (session/new #2). Reopening the
    // archived conversation must fall back to session/load because resume is unsupported.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:1" }
    }))
    .await;
    wait_log_count(&mock_log, "session/new:", 2).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "conv:1" }
    }))
    .await;
    let loaded = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "send").is_some()
                && find_node(nodes, "stop").is_none()
                && text.contains("ACP session loaded.")
                && text.contains("Previous question")
                && text.contains("Replayed session.")
        })
        .await;
    let chat_root = find_node(&loaded["params"]["nodes"], "chat_root")
        .map(|node| node.to_string())
        .unwrap_or_default();
    assert!(
        !chat_root.contains("first message"),
        "session/load replay should replace local message history: {chat_root}"
    );
    assert!(
        chat_root.contains("Previous question") && chat_root.contains("Replayed session."),
        "replayed history missing: {chat_root}"
    );
    let log = wait_log(&mock_log, &["session/load:", "mock-session-1"]).await;
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("session/load:"))
            .count(),
        1,
        "expected one deferred session/load: {log}"
    );
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("session/new:"))
            .count(),
        2,
        "deferred session/load must not create an extra session/new: {log}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "second message" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("second message")
            && msg.to_string().contains("Replayed session.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    let log = wait_log(&mock_log, &["prompt: second message"]).await;
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("session/new:"))
            .count(),
        2,
        "prompt after deferred load must use the loaded session: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_subagent_cards_permissions_toggle_and_stop() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_subagent_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    // A subagent permission request is attributed to the child session and can be approved.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "ACP_SUBAGENT ACP_SUBAGENT_PERMISSION check"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Research helper · Run subagent command")
            && find_node(&msg["params"]["nodes"], "tool_allow").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;
    wait_log(&mock_log, &["subagent permission response", "allow_once"]).await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("acp_subagents_card")
            && text.contains("Research helper")
            && text.contains("Completed")
            && !text.contains("acp_subagent_stop:0")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    // Expanding the card shows messages, thoughts, tool steps and directed answers.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_subagent_toggle:0" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Inspecting files.")
            && text.contains("Looking for entry points.")
            && text.contains("Read repository · completed")
            && text.contains("Found 3 files.")
            && text.contains("Hide")
    })
    .await;

    // A running subagent exposes Stop; stopping cancels only its child session.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "ACP_SUBAGENT ACP_SUBAGENT_HOLD second"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Running")
            && text.contains("acp_subagent_stop:1")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "acp_subagent_stop:1" }
    }))
    .await;
    let log = wait_log(&mock_log, &["session/cancel:"]).await;
    assert!(
        log.lines()
            .any(|line| line.contains("session/cancel:") && line.contains("mock-subagent-2")),
        "expected child session cancel: {log}"
    );
    assert!(
        !log.lines()
            .any(|line| line.contains("session/cancel:") && line.contains("mock-session-1")),
        "main session must not be cancelled: {log}"
    );
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Cancelled")
            && !text.contains("acp_subagent_stop:")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_images_paste_drop_menu_and_agent_images() {
    fn collect_type<'a>(value: &'a Value, kind: &str, out: &mut Vec<&'a Value>) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| collect_type(item, kind, out)),
            Value::Object(map) => {
                if map.get("type").and_then(Value::as_str) == Some(kind) {
                    out.push(value);
                }
                if let Some(children) = map.get("children") {
                    collect_type(children, kind, out);
                }
            }
            _ => {}
        }
    }
    fn image_keys(nodes: &Value) -> Vec<String> {
        let mut found = Vec::new();
        collect_type(nodes, "image", &mut found);
        found
            .into_iter()
            .filter_map(|node| node.get("key").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_images_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    let png_b: &[u8] = b"\x89PNG\r\n\x1a\n\x05\x06\x07\x08";
    let png_c: &[u8] = b"\x89PNG\r\n\x1a\n\x09\x0a\x0b\x0c";
    let drop_a = root.join("drop-a.png");
    let drop_c = root.join("drop-c.png");
    fs::write(&drop_a, png_b).unwrap();
    fs::write(&drop_c, png_c).unwrap();
    fs::write(root.join("src/notes.txt"), "notes content\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText", "winc/paste", "winc/drop"],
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
    let initial = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg["params"]["page"] == "chat"
        })
        .await;
    assert_eq!(
        find_node(&initial["params"]["nodes"], "input").unwrap()["images"],
        true,
        "composer input should advertise images: {initial}"
    );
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    // Pasting image bytes uploads them via winc/putImage before the preview node renders.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/paste",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "mime": "image/png",
            "data": "iVBORw0KGgoBAgME"
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("rmimg:0")
            && !image_keys(&msg["params"]["nodes"]).is_empty()
    })
    .await;

    // Dropping an image and a workspace text file attaches the image and adds the file context.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/drop",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "chat_root",
            "paths": [drop_a.to_string_lossy(), root.join("src/notes.txt").to_string_lossy()]
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("rmimg:1")
            && text.contains("notes.txt")
    })
    .await;

    // Context menu action on a file attaches its image too.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/action",
        "params": {
            "action": "attach-image",
            "context": { "paths": [drop_c.to_string_lossy()] }
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("rmimg:2")
    })
    .await;

    // Prompt with 3 images + ACP_IMAGE trigger returns an agent image and a tool image.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "Describe ACP_IMAGE" }
    }))
    .await;
    let final_render = host
        .wait_for(|msg| {
            let keys = image_keys(&msg["params"]["nodes"]);
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && keys.len() >= 5
                && msg.to_string().contains("Hello from ACP.")
                && find_node(&msg["params"]["nodes"], "send").is_some()
                && find_node(&msg["params"]["nodes"], "stop").is_none()
        })
        .await;
    let final_keys = image_keys(&final_render["params"]["nodes"]);
    assert_eq!(final_keys.len(), 5, "3 user + 1 agent + 1 tool images: {final_render}");

    // Every key referenced by the final render was uploaded with non-null data after its last drop.
    let render_index = host
        .seen
        .iter()
        .rposition(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && image_keys(&msg["params"]["nodes"]) == final_keys
        })
        .expect("final render in seen messages");
    for key in &final_keys {
        let last_upload = host
            .seen
            .iter()
            .rposition(|msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/putImage")
                    && msg["params"]["key"].as_str().unwrap_or("") == key
            })
            .unwrap_or_else(|| panic!("missing putImage for {key}"));
        assert!(
            host.seen[last_upload]["params"]["data"].is_string(),
            "key {key} was released and never re-uploaded"
        );
        assert!(
            last_upload < render_index,
            "putImage for {key} must precede the render referencing it"
        );
    }

    let log = fs::read_to_string(&mock_log).unwrap_or_default();
    let block_line = log
        .lines()
        .rfind(|line| line.starts_with("prompt blocks:"))
        .unwrap_or("");
    assert_eq!(
        block_line.matches("image").count(),
        3,
        "expected 3 ACP image blocks in prompt: {block_line}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_builtin_winc_workspace_mcp_server_process() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_builtin_mcp_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {\n    println!(\"ok\");\n}\n").unwrap();
    fs::write(root.join(".env"), "SECRET=1\n").unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
        .arg("--mcp-workspace")
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn builtin mcp server");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"src/main.rs"}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"read_file","arguments":{"path":".env"}}}),
    ];
    for request in requests {
        stdin
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
    }
    stdin.flush().await.unwrap();

    let mut replies = Vec::new();
    let read = timeout(Duration::from_secs(10), async {
        for _ in 0..4 {
            let mut line = String::new();
            stdout.read_line(&mut line).await.unwrap();
            replies.push(serde_json::from_str::<Value>(&line).unwrap());
        }
    })
    .await;
    assert!(read.is_ok(), "builtin mcp server replies timed out: {replies:?}");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "winc");
    let tools = replies[1]["result"]["tools"].to_string();
    assert!(tools.contains("read_file"), "{tools}");
    assert!(tools.contains("list_workspace_folders"), "{tools}");
    assert_eq!(
        replies[2]["result"]["content"][0]["text"],
        "fn main() {\n    println!(\"ok\");\n}"
    );
    assert_eq!(replies[3]["result"]["isError"], true, "{:?}", replies[3]);

    drop(stdin);
    let status = timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("builtin mcp server exit timed out")
        .unwrap();
    assert!(status.success(), "builtin mcp server exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_remembers_model_and_boolean_options_per_agent_but_not_mode() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_prefs_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_mode", "value": 1 }
    }))
    .await;
    host.wait_for(|msg| {
        find_node(&msg["params"]["nodes"], "acp_mode")
            .is_some_and(|node| node["value"] == 1)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:model", "value": 1 }
    }))
    .await;
    host.wait_for(|msg| {
        find_node(&msg["params"]["nodes"], "acp_config:model")
            .is_some_and(|node| node["value"] == 1)
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "acp_config:fast", "value": true }
    }))
    .await;
    let menu = host.wait_for(|msg| {
        find_node(&msg["params"]["nodes"], "acp_config:fast")
            .is_some_and(|node| node["value"] == true)
    })
    .await;
    let settings_path = history_path.with_extension("panel.json");
    let saved = fs::read_to_string(&settings_path).unwrap_or_default();
    assert!(saved.contains("acp_prefs"), "{saved}");
    assert!(saved.contains("mock-model-2"), "{saved}");
    assert!(saved.contains("fast"), "{saved}");

    let index = menu_index(&menu, "New ACP conversation").unwrap();
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
    wait_log_count(&mock_log, "session/new:", 2).await;
    wait_log_count(&mock_log, "\"value\":\"mock-model-2\"", 2).await;
    wait_log_count(&mock_log, "\"configId\":\"fast\"", 2).await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "acp_config:model")
                .is_some_and(|node| node["value"] == 1)
            && find_node(nodes, "acp_config:fast")
                .is_some_and(|node| node["value"] == true)
            && find_node(nodes, "acp_mode")
                .is_some_and(|node| node["value"] == 0)
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_stop_watchdog_restarts_stuck_agent() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_watchdog_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_COMPLETE_ACP_STOP_TIMEOUT_MS", "250")],
    )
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "ACP_STUCK hang"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "stream_md"
            && msg.to_string().contains("Stuck working.")
    })
    .await;
    wait_log(&mock_log, &["stuck trigger"]).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "stop" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Stopped.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
    })
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("ACP agent did not stop — restarted.")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    let log = wait_log(&mock_log, &["session/resume:"]).await;
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("initialize:"))
            .count(),
        2,
        "watchdog should start a fresh agent connection: {log}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_queues_multiple_permission_requests() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_multi_perm_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "ACP_MULTI_PERMISSION"
        }
    }))
    .await;
    let first = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(&msg["params"]["nodes"], "approval_card").is_some()
                && text.contains("First multi tool")
                && text.contains("+1 more pending")
                && find_node(&msg["params"]["nodes"], "tool_allow").is_some()
        })
        .await;
    assert!(first.to_string().contains("First multi tool"), "{first}");
    assert!(
        !fs::read_to_string(&mock_log)
            .unwrap_or_default()
            .contains("multi permission 1 response"),
        "the first permission must wait for the user"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;
    let second = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Second multi tool")
                && !text.contains("+1 more pending")
                && find_node(&msg["params"]["nodes"], "tool_deny").is_some()
        })
        .await;
    assert!(second.to_string().contains("Second multi tool"), "{second}");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_deny" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Multi outcomes: allow_once/reject_once")
            && text.contains("Done.")
    })
    .await;
    let log = wait_log(
        &mock_log,
        &["multi permission 1 response:", "multi permission 2 response:"],
    )
    .await;
    let first_line = log
        .lines()
        .find(|line| line.starts_with("multi permission 1 response:"))
        .unwrap_or_default();
    let second_line = log
        .lines()
        .find(|line| line.starts_with("multi permission 2 response:"))
        .unwrap_or_default();
    assert!(
        first_line.contains("\"optionId\":\"allow_once\"") && !first_line.contains("cancelled"),
        "first permission response: {first_line}"
    );
    assert!(
        second_line.contains("\"optionId\":\"reject_once\"") && !second_line.contains("cancelled"),
        "second permission response: {second_line}"
    );

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_close_running_tab_requires_confirmation() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_close_confirm_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn(&history_path, &mock_log).await;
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
            "settings": {
                "provider": "custom",
                "baseUrl": "http://127.0.0.1:1/v1",
                "chatModel": "mock-chat",
                "disabledLanguages": "markdown,plaintext",
                "debounceMs": 50,
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "ACP_STUCK hang"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/update")
            && msg["params"]["id"] == "stream_md"
            && msg.to_string().contains("Stuck working.")
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:1" }
    }))
    .await;
    let confirm = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "tab_close_card").is_some()
                && find_node(nodes, "tab_close_confirm").is_some()
                && find_node(nodes, "tab_close_cancel").is_some()
                && find_node(nodes, "session_tab:1").is_some()
        })
        .await;
    assert!(confirm.to_string().contains("Close session tab?"), "{confirm}");

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tab_close_cancel" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "tab_close_card").is_none()
            && find_node(nodes, "session_tab:1").is_some()
            && find_node(nodes, "stop").is_some()
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "session_tab_close:1" }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "tab_close_card").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tab_close_confirm" }
    }))
    .await;
    host.wait_for(|msg| {
        let nodes = &msg["params"]["nodes"];
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(nodes, "tab_close_card").is_none()
            && find_node(nodes, "session_tab:1").is_none()
            && find_node(nodes, "session_tab:2").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 2).await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_queues_attachment_only_followup() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_queue_ctx_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/notes.txt"), "notes content\n").unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let mut host = HostClient::spawn_with_env(
        &history_path,
        &mock_log,
        &[("WINC_ACP_MOCK_SLOW_MS", "1500")],
    )
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/initialize",
        "params": {
            "protocol": 1,
            "version": "0.4.0",
            "capabilities": {
                "revision": 48,
                "notifications": ["winc/setGhostText", "winc/drop"],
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
                "agentBackend": "acp",
                "acpAgent": "custom",
                "acpCommand": command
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
            && find_node(&msg["params"]["nodes"], "acp_config:model").is_some()
    })
    .await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "ACP_SLOW first turn"
        }
    }))
    .await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/drop",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "chat_root",
            "paths": [root.join("src/notes.txt").to_string_lossy()]
        }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("notes.txt")
            && find_node(&msg["params"]["nodes"], "stop").is_some()
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "send" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Queued · 1 context item(s)")
            && text.contains("acp_queue_stop_send:1")
            && !text.contains("rmctx:0")
    })
    .await;
    let log = wait_log(&mock_log, &["prompt blocks: resource"]).await;
    assert!(
        log.lines().any(|line| line == "prompt: "),
        "context-only queued prompt should have no text blocks: {log}"
    );
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && !text.contains("Queued · 1 context item(s)")
            && find_node(&msg["params"]["nodes"], "send").is_some()
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;

    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_route_suggestion_delegates_and_routes_permissions() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_route_e2e_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));

    let panel_settings = json!({
        "acp_routing": {
            "mode": "suggest",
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
        &mock_log,
        &[("WINC_ACP_MOCK_SLOW_MS", "2000")],
        &panel_settings,
    )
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
                "agentBackend": "builtin"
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
    })
    .await;

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": {
            "page": "chat",
            "tab": 42,
            "id": "input",
            "value": "Please review this permission change"
        }
    }))
    .await;
    let suggestion = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "route_suggest_card").is_some()
                && find_node(nodes, "route_use").is_some()
                && find_node(nodes, "route_use_default").is_some()
                && text.contains("Mock Route")
                && text.contains("Matches configured role: review")
                && text.contains("Please review this permission change")
        })
        .await;
    assert!(
        !fs::read_to_string(&mock_log)
            .unwrap_or_default()
            .contains("session/new:"),
        "suggestion must not spawn the ACP agent before confirmation: {suggestion}"
    );

    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "route_use" }
    }))
    .await;
    let running = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Running · Mock Route")
                && find_node(&msg["params"]["nodes"], "delegation_card").is_some()
        })
        .await;
    assert!(running.to_string().contains("delegation_task:1"), "{running}");
    wait_log(&mock_log, &["session/new:", "prompt: Please review this permission change"]).await;

    let approval = host
        .wait_for(|msg| {
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && find_node(nodes, "approval_card").is_some()
                && msg.to_string().contains("Mock Route · Run test command")
                && find_node(nodes, "tool_allow").is_some()
        })
        .await;
    assert!(approval.to_string().contains("tool_deny"), "{approval}");
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "tool_allow" }
    }))
    .await;
    let done = host
        .wait_for(|msg| {
            let text = msg.to_string();
            let nodes = &msg["params"]["nodes"];
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Hello from ACP.")
                && text.contains("Permission outcome: allow_once.")
                && text.contains("Done · Mock Route")
                && !text.contains("Running · Mock Route")
                && find_node(nodes, "tool_allow").is_none()
        })
        .await;
    assert!(done.to_string().contains("delegation_task:1"), "{done}");
    let log = wait_log(&mock_log, &["allow_once"]).await;
    assert!(log.contains("permission response") || log.contains("reply"), "{log}");

    // A second routed turn can be stopped, cancelling the delegated ACP process.
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/submit",
        "params": { "page": "chat", "tab": 42, "id": "input", "value": "Please review ACP_SLOW long task" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("route_suggest_card")
            && text.contains("route_use")
            && text.contains("Please review ACP_SLOW long task")
    })
    .await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "route_use" }
    }))
    .await;
    wait_log(&mock_log, &["prompt: Please review ACP_SLOW long task", "slow trigger"]).await;
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/activate",
        "params": { "page": "chat", "tab": 42, "id": "stop" }
    }))
    .await;
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Stopped.")
            && text.contains("Cancelled · Mock Route")
            && !text.contains("Running · Mock Route")
            && find_node(&msg["params"]["nodes"], "stop").is_none()
    })
    .await;
    host.send(json!({ "jsonrpc": "2.0", "method": "winc/exit", "params": {} }))
        .await;
    let status = timeout(Duration::from_secs(5), host.child.wait())
        .await
        .expect("plugin exit timed out")
        .unwrap();
    assert!(status.success(), "plugin exited with {status}");
    let _ = fs::remove_dir_all(&root);
}
