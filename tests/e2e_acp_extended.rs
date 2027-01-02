//! End-to-end ACP extended menu tests: status notice, logout, provider configuration,
//! `session/options`, and archive/unarchive session listing flows.

use std::collections::VecDeque;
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
    last_render: Option<Value>,
    pick_responses: VecDeque<Option<u64>>,
    input_responses: VecDeque<Option<String>>,
}

impl HostClient {
    async fn spawn(history_path: &PathBuf, mock_log: &PathBuf, envs: &[(&str, &str)]) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        let user_mcp_path = history_path.with_file_name("user-mcp.json");
        let agent_data_path = history_path.with_file_name("agent-data");
        let _ = fs::remove_file(&settings_path);
        let _ = fs::remove_file(&embeddings_path);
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
            last_render: None,
            pick_responses: VecDeque::new(),
            input_responses: VecDeque::new(),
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
                if msg.get("method").and_then(Value::as_str) == Some("winc/render") {
                    self.last_render = Some(msg.clone());
                }
                let has_id = msg.get("id").is_some_and(|v| !v.is_null());
                if has_id {
                    if let Some(method) = msg.get("method").and_then(Value::as_str) {
                        self.requests.push(msg.clone());
                        let result = match method {
                            "winc/getSecret" => json!({ "value": null }),
                            "winc/lspServers" => json!({ "servers": [] }),
                            "winc/openTerminal" => json!({ "id": 55 }),
                            "winc/showPick" => {
                                json!({ "index": self.pick_responses.pop_front().flatten() })
                            }
                            "winc/showInput" => match self.input_responses.pop_front().flatten() {
                                Some(text) => json!(text),
                                None => Value::Null,
                            },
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

fn init_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_acp_ext_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    root
}

async fn start_plugin(name: &str, envs: &[(&str, &str)]) -> (HostClient, PathBuf, PathBuf) {
    let root = init_root(name);
    let history_path = root.join("chat-history.json");
    let mock_log = root.join("mock-acp.log");
    let command = format!("\"{}\" --acp-mock", env!("CARGO_BIN_EXE_winc-complete"));
    let mut host = HostClient::spawn(&history_path, &mock_log, envs).await;
    let settings = json!({
        "provider": "custom",
        "baseUrl": "http://127.0.0.1:1/v1",
        "chatModel": "mock-chat",
        "disabledLanguages": "markdown,plaintext",
        "debounceMs": 50,
        "agentBackend": "acp",
        "acpAgent": "custom",
        "acpCommand": command
    });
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

async fn wait_done(host: &mut HostClient) {
    host.wait_for(|msg| {
        let text = msg.to_string();
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && text.contains("Hello from ACP.")
            && text.contains("Done.")
    })
    .await;
}

async fn click_menu(host: &mut HostClient, label: &str) {
    let cached = host
        .last_render
        .clone()
        .filter(|msg| menu_index(msg, label).is_some());
    let msg = match cached {
        Some(msg) => msg,
        None => {
            host.wait_for(|msg| {
                msg.get("method").and_then(Value::as_str) == Some("winc/render")
                    && menu_index(msg, label).is_some()
            })
            .await
        }
    };
    let index = menu_index(&msg, label)
        .unwrap_or_else(|| panic!("menu item {label:?} not found in {msg}"));
    host.send(json!({
        "jsonrpc": "2.0",
        "method": "winc/change",
        "params": { "page": "chat", "tab": 42, "id": "new_menu", "value": index }
    }))
    .await;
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

fn parse_log_line(log: &str, prefix: &str) -> Value {
    let line = log
        .lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("missing log line {prefix:?}: {log}"));
    serde_json::from_str(line.trim_start_matches(prefix))
        .unwrap_or_else(|_| panic!("invalid JSON in log line: {line}"))
}

fn stored_acp_session_id(root: &Path) -> Value {
    let history: Value = serde_json::from_str(
        &fs::read_to_string(root.join("chat-history.json")).unwrap_or_default(),
    )
    .unwrap_or(Value::Null);
    history["conversations"]
        .as_array()
        .and_then(|items| items.first())
        .and_then(|conv| conv.get("acp_session_id"))
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn e2e_acp_status_notice_combines_auth_quota_providers() {
    let (mut host, root, mock_log) =
        start_plugin("status", &[("WINC_ACP_MOCK_STATUS_MENU", "1")]).await;
    submit(&mut host, "hello status").await;
    wait_done(&mut host).await;

    click_menu(&mut host, "ACP status…").await;
    let msg = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("ACP status")
                && text.contains("Mock Plan")
                && text.contains("mock-provider")
        })
        .await;
    let text = msg.to_string();
    assert!(text.contains("Authenticated"), "{text}");
    assert!(text.contains("Mock Account"), "{text}");
    assert!(text.contains("(active)"), "{text}");
    assert!(text.contains("Mock Plan"), "{text}");
    assert!(text.contains("Requests"), "{text}");
    assert!(text.contains("120/1000 requests"), "{text}");
    assert!(text.contains("Tokens"), "{text}");
    assert!(text.contains("mock-provider"), "{text}");
    assert!(text.contains("mock-secondary"), "{text}");
    assert!(text.contains("enabled"), "{text}");

    let log = wait_log(
        &mock_log,
        &["auth/status:", "quota/status:", "providers/list:"],
    )
    .await;
    assert!(!log.contains("Mock Account"), "{log}");
    assert!(!log.contains("mock@example.test"), "{log}");

    // quota/status_update notifications cache updated quota text without failing the turn.
    submit(&mut host, "ACP_QUOTA_UPDATE").await;
    wait_done(&mut host).await;
    let log = wait_log(&mock_log, &["quota/status_update:"]).await;
    assert!(log.contains("Updated Plan"), "{log}");

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_logout_resets_session_and_clears_cached_status() {
    let (mut host, root, mock_log) =
        start_plugin("logout", &[("WINC_ACP_MOCK_STATUS_MENU", "1")]).await;
    submit(&mut host, "hello logout").await;
    wait_done(&mut host).await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && menu_index(msg, "Close current ACP session").is_some()
    })
    .await;

    click_menu(&mut host, "Sign out of ACP agent").await;
    let signed_out = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Signed out of ACP agent.")
        })
        .await;
    assert!(
        menu_index(&signed_out, "Close current ACP session").is_none(),
        "active session must be cleared after logout: {signed_out}"
    );
    let stored = stored_acp_session_id(&root);
    assert!(
        stored.is_null(),
        "conversation ACP session id should be cleared: {stored}"
    );
    wait_log(&mock_log, &["logout:"]).await;

    click_menu(&mut host, "ACP status…").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("Unauthenticated")
    })
    .await;

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_configure_provider_flow_sends_providers_set() {
    let (mut host, root, mock_log) =
        start_plugin("configure", &[("WINC_ACP_MOCK_STATUS_MENU", "1")]).await;
    submit(&mut host, "hello providers").await;
    wait_done(&mut host).await;

    host.pick_responses.push_back(Some(0));
    host.pick_responses.push_back(Some(1));
    host.input_responses
        .push_back(Some("https://new.example.test".to_owned()));
    host.input_responses
        .push_back(Some("{\"X-Key\":\"abc\"}".to_owned()));

    click_menu(&mut host, "Configure ACP provider…").await;
    let notice = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg
                    .to_string()
                    .contains("Configured ACP provider mock-provider.")
        })
        .await;
    assert!(notice.to_string().contains("Configured ACP provider"));

    let log = wait_log(&mock_log, &["providers/list:", "providers/set:"]).await;
    let set = parse_log_line(&log, "providers/set: ");
    assert_eq!(set["providerId"], json!("mock-provider"));
    assert_eq!(set["apiType"], json!("oauth"));
    assert_eq!(set["baseUrl"], json!("https://new.example.test"));
    assert_eq!(set["headers"], json!({ "X-Key": "abc" }));
    wait_log_count(&mock_log, "providers/list:", 2).await;

    let provider_pick = host
        .requests
        .iter()
        .find(|req| {
            req.get("method").and_then(Value::as_str) == Some("winc/showPick")
                && req["params"]["title"] == json!("Configure ACP provider")
        })
        .unwrap_or_else(|| panic!("provider picker request missing: {:?}", host.requests));
    let items = provider_pick["params"]["items"].as_array().unwrap();
    assert!(items
        .iter()
        .any(|item| item["label"]
            .as_str()
            .unwrap_or("")
            .contains("mock-provider")));
    assert!(host.requests.iter().any(|req| {
        req.get("method").and_then(Value::as_str) == Some("winc/showPick")
            && req["params"]["title"] == json!("Choose provider protocol")
    }));
    let base_input = host
        .requests
        .iter()
        .find(|req| {
            req.get("method").and_then(Value::as_str) == Some("winc/showInput")
                && req["params"]["title"] == json!("ACP provider base URL")
        })
        .unwrap_or_else(|| panic!("base URL input missing: {:?}", host.requests));
    assert_eq!(
        base_input["params"]["value"],
        json!("https://api.example.test"),
        "base URL should be prefilled from current provider config"
    );
    let headers_input = host
        .requests
        .iter()
        .find(|req| {
            req.get("method").and_then(Value::as_str) == Some("winc/showInput")
                && req["params"]["title"] == json!("Provider headers JSON (optional)")
        })
        .unwrap_or_else(|| panic!("headers input missing: {:?}", host.requests));
    assert_eq!(headers_input["params"]["value"], json!("{\"X-Test\":\"1\"}"));

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_disable_provider_flow_uses_cache_and_sends_request() {
    let (mut host, root, mock_log) =
        start_plugin("disable", &[("WINC_ACP_MOCK_STATUS_MENU", "1")]).await;
    submit(&mut host, "hello disable").await;
    wait_done(&mut host).await;

    click_menu(&mut host, "ACP status…").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg.to_string().contains("mock-secondary")
    })
    .await;
    wait_log(&mock_log, &["providers/list:"]).await;

    host.pick_responses.push_back(Some(0));
    click_menu(&mut host, "Disable ACP provider…").await;
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && msg
                .to_string()
                .contains("Disabled ACP provider mock-secondary.")
    })
    .await;
    let log = wait_log(&mock_log, &["providers/disable:"]).await;
    let disable = parse_log_line(&log, "providers/disable: ");
    assert_eq!(disable["providerId"], json!("mock-secondary"));
    wait_log_count(&mock_log, "providers/list:", 2).await;

    let pick = host
        .requests
        .iter()
        .find(|req| {
            req.get("method").and_then(Value::as_str) == Some("winc/showPick")
                && req["params"]["title"] == json!("Disable ACP provider")
        })
        .unwrap_or_else(|| panic!("disable picker missing: {:?}", host.requests));
    let items = pick["params"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "only enabled non-required providers: {pick}");
    assert!(items[0]["label"]
        .as_str()
        .unwrap_or("")
        .contains("mock-secondary"));

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_session_options_notice_and_params() {
    let (mut host, root, mock_log) =
        start_plugin("options", &[("WINC_ACP_MOCK_STATUS_MENU", "1")]).await;
    submit(&mut host, "hello options").await;
    wait_done(&mut host).await;

    click_menu(&mut host, "ACP session options…").await;
    let msg = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("ACP session options")
                && text.contains("Modes: ask")
                && text.contains("Config options")
        })
        .await;
    let text = msg.to_string();
    assert!(text.contains("Modes"), "{text}");
    assert!(text.contains("ask"), "{text}");
    assert!(text.contains("Model: Mock Model 1"), "{text}");
    assert!(text.contains("Verbosity"), "{text}");

    let log = wait_log(&mock_log, &["session/options:"]).await;
    let params = parse_log_line(&log, "session/options: ");
    assert_eq!(
        params["cwd"],
        json!(root.to_string_lossy().to_string()),
        "{params}"
    );
    assert_eq!(params["sessionId"], json!("mock-session-1"), "{params}");
    assert!(
        params.get("additionalDirectories").is_none(),
        "no extra dirs configured: {params}"
    );

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn e2e_acp_archive_session_and_unarchive_before_resume() {
    let (mut host, root, mock_log) =
        start_plugin("archive", &[("WINC_ACP_MOCK_STATUS_MENU", "1")]).await;
    submit(&mut host, "hello archive").await;
    wait_done(&mut host).await;
    wait_log_count(&mock_log, "session/new:", 1).await;

    assert!(menu_index(
        host.last_render.as_ref().expect("last render"),
        "Archived Session (archived)"
    )
    .is_none());

    // Toggle archived sessions on and refresh the list with `archived: include`.
    click_menu(&mut host, "Show archived ACP sessions").await;
    let listed = host
        .wait_for(|msg| {
            let text = msg.to_string();
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && text.contains("Hide archived ACP sessions")
                && text.contains("Archived Session (archived)")
        })
        .await;
    assert!(menu_index(&listed, "Archived Session (archived)").is_some());
    let log = wait_log(&mock_log, &["session/list:"]).await;
    let list_params = parse_log_line(&log, "session/list: ");
    assert_eq!(list_params["archived"], json!("include"), "{list_params}");

    // Archive the active session: server call, local state cleared, notice shown.
    click_menu(&mut host, "Archive current ACP session").await;
    let archived = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("Archived ACP session.")
        })
        .await;
    assert!(
        menu_index(&archived, "Close current ACP session").is_none(),
        "active session should be cleared after archive: {archived}"
    );
    assert!(
        stored_acp_session_id(&root).is_null(),
        "conversation ACP session id should be cleared after archive"
    );
    let log = wait_log(&mock_log, &["session/archive:"]).await;
    let archive = parse_log_line(&log, "session/archive: ");
    assert_eq!(archive["sessionId"], json!("mock-session-1"));
    wait_log_count(&mock_log, "session/list:", 2).await;

    // Loading an archived session unarchives it before session/resume.
    host.wait_for(|msg| {
        msg.get("method").and_then(Value::as_str) == Some("winc/render")
            && menu_index(msg, "Archived Session (archived)").is_some()
    })
    .await;
    click_menu(&mut host, "Archived Session (archived)").await;
    let resumed = host
        .wait_for(|msg| {
            msg.get("method").and_then(Value::as_str) == Some("winc/render")
                && msg.to_string().contains("ACP session resumed.")
        })
        .await;
    assert!(resumed.to_string().contains("ACP session resumed."));
    let log = wait_log(
        &mock_log,
        &["session/unarchive:", "session/resume:"],
    )
    .await;
    let unarchive_at = log
        .lines()
        .position(|line| line.starts_with("session/unarchive: "))
        .expect("unarchive log line");
    let resume_at = log
        .lines()
        .position(|line| line.starts_with("session/resume: "))
        .expect("resume log line");
    assert!(
        unarchive_at < resume_at,
        "unarchive must run before resume: {log}"
    );
    let unarchive = parse_log_line(&log, "session/unarchive: ");
    assert_eq!(unarchive["sessionId"], json!("mock-session-archived"));
    let resume = parse_log_line(&log, "session/resume: ");
    assert_eq!(resume["sessionId"], json!("mock-session-archived"));

    host.shutdown().await;
    let _ = fs::remove_dir_all(&root);
}
