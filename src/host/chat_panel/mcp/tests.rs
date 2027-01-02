    use super::mcp_controls::build_mcp_prompt_command;
    use super::*;
    use crate::autocomplete::generate::FimClient;
    use crate::mcp::{McpServerConfig, McpTransport};
    use crate::rpc::RpcSender;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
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
        Some(String::from_utf8_lossy(&body).to_string())
    }

    async fn spawn_mcp_http_server() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let Some(body) = read_http_request(&mut socket).await else {
                    continue;
                };
                let Ok(message) = serde_json::from_str::<Value>(&body) else {
                    continue;
                };
                let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                let id = message.get("id").cloned().unwrap_or(Value::Null);
                if method == "notifications/initialized" {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let _ = socket.shutdown().await;
                    continue;
                }
                let result = match method {
                    "initialize" => json!({
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                        "serverInfo": { "name": "mcp-browser-mock", "version": "1.0.0" }
                    }),
                    "tools/list" => json!({ "tools": [] }),
                    "resources/list" => json!({
                        "resources": [
                            {
                                "uri": "mock://readme",
                                "name": "Mock README",
                                "description": "Mock README resource",
                                "mimeType": "text/markdown"
                            },
                            {
                                "uri": "mock://notes",
                                "name": "Mock notes",
                                "description": "Mock notes resource",
                                "mimeType": "text/plain"
                            }
                        ]
                    }),
                    "resources/read" => {
                        let uri = message
                            .pointer("/params/uri")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        json!({
                            "contents": [{
                                "uri": uri,
                                "mimeType": "text/markdown",
                                "text": format!("# Mock README\n\nResource body for {uri}")
                            }]
                        })
                    }
                    "prompts/list" => json!({
                        "prompts": [{
                            "name": "greet",
                            "description": "Greeting prompt",
                            "arguments": [{
                                "name": "who",
                                "description": "Who to greet",
                                "required": true
                            }]
                        }]
                    }),
                    _ => json!({}),
                };
                let payload = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-browser\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{addr}/mcp"), server)
    }

    fn test_engine(
        connections: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)>,
    ) -> (
        Engine,
        tokio::sync::mpsc::UnboundedReceiver<Value>,
        tokio::sync::mpsc::UnboundedReceiver<WorkerEvent>,
    ) {
        let (rpc_tx, rpc_rx) = tokio::sync::mpsc::unbounded_channel();
        let (worker_tx, worker_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine = Engine::new(
            RpcSender::new(rpc_tx),
            FimClient::new().expect("fim client"),
            worker_tx,
        );
        engine.chat.open = true;
        engine.chat.settings_mode = true;
        engine.chat.settings_tab = crate::chat::SettingsTab::Agent;
        engine.chat.mcp_disabled.clear();
        engine.chat.mcp_connections = connections;
        (engine, rpc_rx, worker_rx)
    }

    async fn next_browser_event(
        worker_rx: &mut tokio::sync::mpsc::UnboundedReceiver<WorkerEvent>,
    ) -> WorkerEvent {
        tokio::time::timeout(Duration::from_secs(10), worker_rx.recv())
            .await
            .expect("timed out waiting for worker event")
            .expect("worker channel closed")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_browser_actions_fetch_read_attach_and_use_prompt() {
        let (url, server) = spawn_mcp_http_server().await;
        let config = McpServerConfig {
            name: "mock".into(),
            command: String::new(),
            args: Vec::new(),
            env: Vec::new(),
            url: Some(url),
            headers: Vec::new(),
            transport: McpTransport::Http,
            oauth: None,
        };
        let (connection, tools) = tokio::task::spawn_blocking(move || {
            crate::mcp::reconnect(&config, &std::env::temp_dir())
        })
        .await
        .unwrap()
        .expect("reconnect mock MCP server");
        assert!(tools.iter().any(|tool| tool.original_name == "@read_resource"));
        let (mut engine, mut rpc_rx, mut worker_rx) =
            test_engine(vec![("mock".into(), connection.clone())]);

        assert!(!engine.handle_mcp_browser_action("unrelated_action"));

        // Toggle opens the browser and auto-refreshes when empty.
        assert!(engine.handle_mcp_browser_action("mcp_browse_toggle"));
        assert!(engine.mcp_browser.open);
        assert!(engine.mcp_browser.loading);
        assert_eq!(engine.mcp_browser.pending_servers, vec!["mock".to_owned()]);

        let event = next_browser_event(&mut worker_rx).await;
        let WorkerEvent::McpBrowserLoaded {
            request_id,
            server: event_server,
            kind,
            result,
            ..
        } = event
        else {
            panic!("unexpected worker event");
        };
        assert_eq!(kind, "list");
        assert_eq!(event_server, "mock");
        engine.mcp_browser_loaded(request_id, event_server, kind, result);
        assert!(!engine.mcp_browser.loading);
        assert!(engine.mcp_browser.error.is_none());
        assert_eq!(engine.mcp_browser.resources.len(), 2);
        assert_eq!(engine.mcp_browser.resources[0].uri, "mock://readme");
        assert_eq!(engine.mcp_browser.resources[0].name, "Mock README");
        assert_eq!(engine.mcp_browser.resources[0].mime_type, "text/markdown");
        assert_eq!(engine.mcp_browser.prompts.len(), 1);
        assert_eq!(engine.mcp_browser.prompts[0].1.name, "greet");
        assert_eq!(engine.mcp_browser.prompts[0].1.arguments[0].name, "who");

        // Settings render includes the MCP browser card and the prompt caching toggle.
        let mut rendered = String::new();
        while let Ok(msg) = rpc_rx.try_recv() {
            if msg.get("method").and_then(Value::as_str) == Some("winc/render") {
                rendered = msg.to_string();
            }
        }
        assert!(rendered.contains("mcp_browser_card"), "{rendered}");
        assert!(rendered.contains("mcp_browse_res:0"), "{rendered}");
        assert!(rendered.contains("mcp_browse_prompt:0"), "{rendered}");

        // Model tab renders the prompt caching toggle switch.
        engine.chat.settings_tab = crate::chat::SettingsTab::Model;
        engine.render_chat_full();
        let mut model_rendered = String::new();
        while let Ok(msg) = rpc_rx.try_recv() {
            if msg.get("method").and_then(Value::as_str) == Some("winc/render") {
                model_rendered = msg.to_string();
            }
        }
        assert!(
            model_rendered.contains("prompt_caching_toggle"),
            "{model_rendered}"
        );
        assert!(model_rendered.contains("\"text\":\"Disabled\""));
        engine.chat.settings_tab = crate::chat::SettingsTab::Agent;

        // Server filter actions.
        assert!(engine.handle_mcp_browser_action("mcp_browse_server:mock"));
        assert_eq!(engine.mcp_browser.server.as_deref(), Some("mock"));
        assert!(engine.handle_mcp_browser_action("mcp_browse_server_all"));
        assert_eq!(engine.mcp_browser.server, None);

        // Stale list responses are ignored (wrong request_id).
        engine.mcp_browser_loaded(
            9999,
            "mock".into(),
            "list".into(),
            Ok(json!({ "resources": [], "prompts": [] })),
        );
        assert_eq!(engine.mcp_browser.resources.len(), 2);

        // Partial failure from another server keeps existing results and sets an aggregated error.
        engine.mcp_browser.request_seq += 1;
        let current_seq = engine.mcp_browser.request_seq;
        engine.mcp_browser.pending_servers = vec!["mock".into(), "other".into()];
        engine.mcp_browser.loading = true;
        engine.mcp_browser_loaded(
            current_seq,
            "other".into(),
            "list".into(),
            Err("connection refused".into()),
        );
        assert!(engine.mcp_browser.loading);
        assert_eq!(
            engine.mcp_browser.error.as_deref(),
            Some("other: connection refused")
        );
        assert_eq!(engine.mcp_browser.resources.len(), 2);
        engine.mcp_browser_loaded(
            current_seq,
            "mock".into(),
            "list".into(),
            Ok(json!({ "resources": [], "prompts": [] })),
        );
        assert!(!engine.mcp_browser.loading);
        assert!(engine.mcp_browser.resources.is_empty());
        // Restore list state for the remaining steps (as a fresh refresh would).
        engine.mcp_browser.request_seq += 1;
        engine.mcp_browser.error = None;
        let restore_seq = engine.mcp_browser.request_seq;
        engine.mcp_browser.pending_servers = vec!["mock".into()];
        engine.mcp_browser.loading = true;
        engine.mcp_browser_loaded(
            restore_seq,
            "mock".into(),
            "list".into(),
            Ok(json!({
                "resources": [{
                    "uri": "mock://readme",
                    "name": "Mock README",
                    "description": "Mock README resource",
                    "mimeType": "text/markdown"
                }],
                "prompts": [{
                    "name": "greet",
                    "description": "Greeting prompt",
                    "arguments": [{ "name": "who", "required": true }]
                }]
            })),
        );
        assert_eq!(engine.mcp_browser.resources.len(), 1);
        assert_eq!(engine.mcp_browser.prompts.len(), 1);
        assert!(engine.mcp_browser.error.is_none());

        // Read resource 0.
        assert!(engine.handle_mcp_browser_action("mcp_browse_res:0"));
        let event = next_browser_event(&mut worker_rx).await;
        let WorkerEvent::McpBrowserLoaded {
            request_id,
            server: event_server,
            kind,
            result,
            ..
        } = event
        else {
            panic!("unexpected worker event");
        };
        assert_eq!(kind, "read");
        assert_eq!(event_server, "mock");
        engine.mcp_browser_loaded(request_id, event_server, kind, result);
        assert_eq!(engine.mcp_browser.detail_uri.as_deref(), Some("mock://readme"));
        assert!(engine
            .mcp_browser
            .detail_title
            .as_deref()
            .unwrap_or("")
            .contains("Mock README"));
        assert!(engine
            .mcp_browser
            .detail_text
            .as_deref()
            .unwrap_or("")
            .contains("Resource body for mock://readme"));
        assert!(engine.mcp_browser.error.is_none());

        // Stale read responses are ignored.
        let stale_text = engine.mcp_browser.detail_text.clone();
        engine.mcp_browser_loaded(
            request_id.wrapping_sub(1),
            "mock".into(),
            "read".into(),
            Ok(json!({ "uri": "mock://readme", "text": "stale" })),
        );
        assert_eq!(engine.mcp_browser.detail_text, stale_text);

        // Attach exits settings mode and adds the resource text to chat context.
        assert!(engine.handle_mcp_browser_action("mcp_browse_attach"));
        assert!(!engine.chat.settings_mode);
        assert_eq!(engine.chat.session.attached.len(), 1);
        assert_eq!(engine.chat.session.attached[0].label, "mock://readme");
        assert!(engine.chat.session.attached[0]
            .code
            .contains("Resource body for mock://readme"));
        let mut rendered = String::new();
        while let Ok(msg) = rpc_rx.try_recv() {
            if msg.get("method").and_then(Value::as_str) == Some("winc/render") {
                rendered = msg.to_string();
            }
        }
        assert!(rendered.contains("mock://readme"), "{rendered}");
        assert!(!rendered.contains("settings_form"), "{rendered}");

        // Using a prompt with arguments opens the argument form; filling it and inserting
        // builds `/mcp:<server>:<name> key=value ... ` and returns to chat.
        engine.chat.settings_mode = true;
        assert!(engine.handle_mcp_browser_action("mcp_browse_prompt:0"));
        assert!(engine.chat.settings_mode);
        let draft = engine.mcp_browser.prompt_draft.as_ref().expect("prompt draft");
        assert_eq!(draft.server, "mock");
        assert_eq!(draft.prompt.name, "greet");
        assert_eq!(draft.args.len(), 1);
        assert!(draft.args[0].required);
        assert!(engine.handle_mcp_prompt_input("mcp_prompt_arg:0", "Alice"));
        assert_eq!(engine.mcp_browser.prompt_draft.as_ref().unwrap().args[0].value, "Alice");
        // Missing required args show an error instead of inserting.
        assert!(engine.handle_mcp_prompt_input("mcp_prompt_arg:0", ""));
        assert!(engine.handle_mcp_browser_action("mcp_browse_prompt_insert"));
        assert!(engine.mcp_browser.prompt_error.is_some());
        assert!(engine.chat.settings_mode);
        assert!(engine.handle_mcp_prompt_input("mcp_prompt_arg:0", "Alice"));
        assert!(engine.handle_mcp_browser_action("mcp_browse_prompt_insert"));
        assert!(!engine.chat.settings_mode);
        assert_eq!(engine.chat.session.draft, "/mcp:mock:greet who=Alice ");
        let mut input_value = None;
        while let Ok(msg) = rpc_rx.try_recv() {
            if msg.get("method").and_then(Value::as_str) == Some("winc/setInput") {
                input_value = msg
                    .pointer("/params/value")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
        assert_eq!(input_value.as_deref(), Some("/mcp:mock:greet who=Alice "));
        assert!(engine
            .chat
            .session
            .notice
            .as_deref()
            .unwrap_or("")
            .contains("mock/greet ready"));

        connection.stop();
        server.abort();
    }

    #[test]
    fn prompt_command_draft_formats_quotes_and_validates_required() {
        use crate::chat::mcp_browse::{McpPromptArgDraft, McpPromptDraft};
        use crate::mcp::{McpPrompt, McpPromptArg};

        let draft = McpPromptDraft {
            server: "demo".into(),
            prompt: McpPrompt {
                name: "ask".into(),
                description: String::new(),
                arguments: vec![McpPromptArg {
                    name: "topic".into(),
                    description: String::new(),
                    required: true,
                }],
            },
            args: vec![McpPromptArgDraft {
                name: "topic".into(),
                description: String::new(),
                required: true,
                value: String::new(),
            }],
        };
        assert_eq!(build_mcp_prompt_command(&draft).unwrap_err(), "topic");

        let draft = McpPromptDraft {
            args: vec![McpPromptArgDraft {
                name: "topic".into(),
                description: String::new(),
                required: true,
                value: "hello world".into(),
            }],
            ..draft
        };
        assert_eq!(
            build_mcp_prompt_command(&draft).unwrap(),
            "/mcp:demo:ask topic=\"hello world\" "
        );
    }

    #[test]
    fn tool_filters_and_server_views_reflect_disabled_tools() {
        let (rpc_tx, _rpc_rx) = tokio::sync::mpsc::unbounded_channel();
        let (worker_tx, _worker_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine = Engine::new(
            RpcSender::new(rpc_tx),
            FimClient::new().expect("fim client"),
            worker_tx,
        );
        let tool = |server: &str, original_name: &str| crate::mcp::McpTool {
            exposed_name: format!("mcp__{server}__{original_name}"),
            server: server.into(),
            original_name: original_name.into(),
            description: String::new(),
            schema: json!({}),
        };
        engine.chat.mcp_all_tools = vec![
            tool("demo", "echo"),
            tool("demo", "add"),
            tool("other", "ping"),
        ];
        engine.apply_mcp_tool_filters();
        assert_eq!(engine.chat.mcp_tools.len(), 3);

        let settings_path = std::env::temp_dir().join(format!(
            "winc_complete_mcp_tool_filters_{}.json",
            std::process::id()
        ));
        let old_settings = std::env::var_os("WINC_COMPLETE_PANEL_SETTINGS");
        std::env::set_var("WINC_COMPLETE_PANEL_SETTINGS", &settings_path);
        engine.persist_mcp_disabled_tools(vec!["demo::add".into()]);
        assert_eq!(engine.chat.mcp_tools.len(), 2);
        assert!(!engine.chat.mcp_tools.iter().any(|t| t.original_name == "add"));
        let saved = crate::chat::panel_settings::SavedPanelSettings::load_from(&settings_path)
            .expect("saved panel settings");
        assert_eq!(saved.mcp_disabled_tools, Some(vec!["demo::add".into()]));

        engine.chat.mcp_all_tools.push(tool("demo", "fresh"));
        engine.apply_mcp_tool_filters();
        assert!(engine.chat.mcp_tools.iter().any(|t| t.original_name == "echo"));
        assert!(engine.chat.mcp_tools.iter().any(|t| t.original_name == "fresh"));
        assert!(!engine.chat.mcp_tools.iter().any(|t| t.original_name == "add"));

        match old_settings {
            Some(value) => std::env::set_var("WINC_COMPLETE_PANEL_SETTINGS", value),
            None => std::env::remove_var("WINC_COMPLETE_PANEL_SETTINGS"),
        }
        let _ = std::fs::remove_file(&settings_path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mcp_oauth_reauth_clears_token_marks_pending_and_clears_on_ready() {
        let _token_env_guard = crate::mcp_oauth::TOKEN_FILE_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "winc_complete_mcp_reauth_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
        let tokens_path = root.join("tokens.json");
        let oauth_url = "http://127.0.0.1:1/mcp";
        std::fs::write(
            root.join(".winc-complete/mcp.json"),
            serde_json::to_string(&json!({
                "mcpServers": {
                    "oauthmock": { "type": "http", "url": oauth_url, "oauth": {} }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            &tokens_path,
            serde_json::to_string(&json!({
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
        let old_tokens = std::env::var_os("WINC_COMPLETE_MCP_TOKENS");
        std::env::set_var("WINC_COMPLETE_MCP_TOKENS", &tokens_path);
        assert!(crate::mcp_oauth::has_token("oauthmock", oauth_url));

        let (rpc_tx, mut rpc_rx) = tokio::sync::mpsc::unbounded_channel();
        let (worker_tx, mut worker_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine = Engine::new(
            RpcSender::new(rpc_tx),
            FimClient::new().expect("fim client"),
            worker_tx,
        );
        engine.chat.open = true;
        engine.chat.settings_mode = true;
        engine.chat.settings_tab = crate::chat::SettingsTab::Agent;
        engine.workspace_root = Some(root.clone());
        engine.chat.mcp_configs = vec![McpServerConfig {
            name: "oauthmock".into(),
            url: Some(oauth_url.into()),
            transport: McpTransport::Http,
            oauth: Some(crate::mcp::McpOAuthConfig::default()),
            ..Default::default()
        }];
        let index = engine
            .mcp_entries()
            .iter()
            .position(|(name, _)| name == "oauthmock")
            .expect("oauthmock entry");
        assert!(engine.handle_mcp_browser_action(&format!("mcp_oauth_reauth:{index}")));
        assert!(engine.mcp_browser.oauth_pending.iter().any(|name| name == "oauthmock"));
        assert_eq!(
            engine.chat.session.notice.as_deref(),
            Some("Opening browser for OAuth authorization…")
        );
        assert!(!crate::mcp_oauth::has_token("oauthmock", oauth_url));

        let mut rendered = String::new();
        while let Ok(msg) = rpc_rx.try_recv() {
            if msg.get("method").and_then(Value::as_str) == Some("winc/render") {
                rendered = msg.to_string();
            }
        }
        assert!(rendered.contains("Authorizing…"), "{rendered}");
        assert!(rendered.contains("mcp_oauth_reauth:"), "{rendered}");

        let event = tokio::time::timeout(Duration::from_secs(10), worker_rx.recv())
            .await
            .expect("timed out waiting for McpReady")
            .expect("worker channel closed");
        let WorkerEvent::McpReady {
            generation,
            configs,
            connections,
            tools,
            prompts,
            failed,
        } = event
        else {
            panic!("unexpected worker event");
        };
        engine.chat_mcp_ready(generation, configs, connections, tools, prompts, failed);
        assert!(engine.mcp_browser.oauth_pending.is_empty());
        assert!(engine
            .chat
            .mcp_failed
            .iter()
            .any(|(name, _)| name == "oauthmock"));

        match old_tokens {
            Some(value) => std::env::set_var("WINC_COMPLETE_MCP_TOKENS", value),
            None => std::env::remove_var("WINC_COMPLETE_MCP_TOKENS"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }
