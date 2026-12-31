//! End-to-end ACP agent test: spawn the plugin binary, configure the external ACP backend
//! pointing at the plugin's own `--acp-mock` agent, and verify streaming, permission approval,
//! `fs/read_text_file`, staged `fs/write_text_file` and Keep/Undo review.

use std::fs;
use std::path::PathBuf;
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
    async fn spawn(history_path: &PathBuf, mock_log: &PathBuf) -> Self {
        let settings_path = history_path.with_extension("panel.json");
        let embeddings_path = history_path.with_extension("embeddings.json");
        let _ = std::fs::remove_file(&settings_path);
        let _ = std::fs::remove_file(&embeddings_path);
        let mut child = Command::new(env!("CARGO_BIN_EXE_winc-complete"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env("WINC_COMPLETE_CHAT_HISTORY", history_path)
            .env("WINC_COMPLETE_PANEL_SETTINGS", &settings_path)
            .env("WINC_COMPLETE_EMBEDDINGS_CACHE", &embeddings_path)
            .env("WINC_ACP_MOCK_LOG", mock_log)
            .spawn()
            .expect("spawn plugin");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            requests: Vec::new(),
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
        done_text.contains("[terminal term-"),
        "terminal tool content missing: {done_text}"
    );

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
