use super::*;

impl Engine {
    pub(super) fn start_mcp_prompt_turn(&mut self, input: &str) {
        if let Some(pending) = &self.chat.mcp_prompt_lookup {
            if pending.created.elapsed() < Duration::from_secs(30) {
                return;
            }
            self.chat.mcp_prompt_lookup = None;
        }
        let Some((server, name, rest)) = crate::chat::parse_mcp_prompt_command(input) else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Usage: /mcp:<server>:<name> [key=value ...] [text]".to_owned(),
                UiLocale::Zh => "用法：/mcp:<服务器>:<名称> [key=value ...] [文本]".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        let prompt = self
            .chat
            .mcp_prompts
            .iter()
            .find(|(prompt_server, prompt)| prompt_server == server && prompt.name == name)
            .map(|(_, prompt)| prompt.clone());
        let connection = self
            .chat
            .mcp_connections
            .iter()
            .find(|(server_name, _)| server_name == server)
            .map(|(_, connection)| connection.clone());
        let (Some(prompt), Some(connection)) = (prompt, connection) else {
            let connected = self
                .chat
                .mcp_connections
                .iter()
                .any(|(server_name, _)| server_name == server);
            self.chat.session.notice = Some(match (connected, self.locale) {
                (true, UiLocale::En) => format!("Unknown MCP prompt: {server}/{name}"),
                (true, UiLocale::Zh) => format!("未知的 MCP 提示词：{server}/{name}"),
                (false, UiLocale::En) => format!("MCP server `{server}` is not connected."),
                (false, UiLocale::Zh) => format!("MCP 服务器 `{server}` 未连接。"),
            });
            self.render_chat_full();
            return;
        };
        let parsed = parse_mcp_prompt_arguments(rest, &prompt);
        let missing: Vec<&str> = prompt
            .arguments
            .iter()
            .filter(|arg| {
                arg.required
                    && !parsed.arguments.get(&arg.name).is_some_and(|value| {
                        value.as_str().is_some_and(|text| !text.trim().is_empty())
                    })
            })
            .map(|arg| arg.name.as_str())
            .collect();
        if !missing.is_empty() {
            let usage_args = prompt
                .arguments
                .iter()
                .map(|arg| {
                    if arg.required {
                        format!("{}=<value>", arg.name)
                    } else {
                        format!("[{}=<value>]", arg.name)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let usage = if usage_args.is_empty() {
                format!("/mcp:{server}:{name}")
            } else {
                format!("/mcp:{server}:{name} {usage_args}")
            };
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "Missing required MCP prompt argument(s): {}. Usage: {usage}",
                    missing.join(", ")
                ),
                UiLocale::Zh => format!(
                    "缺少必需的 MCP 提示词参数：{}。用法：{usage}",
                    missing.join(", ")
                ),
            });
            self.render_chat_full();
            return;
        }
        let draft = input.trim().to_owned();
        self.chat.mcp_prompt_lookup = Some(crate::chat::PendingMcpPrompt {
            original_rest: rest.to_owned(),
            draft,
            server: server.to_owned(),
            name: name.to_owned(),
            extra: parsed.extra.clone(),
            created: Instant::now(),
        });
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Rendering MCP prompt {server}/{name}…"),
            UiLocale::Zh => format!("正在渲染 MCP 提示词 {server}/{name}…"),
        });
        self.render_chat_full();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let original_rest = rest.to_owned();
        let prompt_name = name.to_owned();
        let arguments = Value::Object(parsed.arguments);
        tokio::task::spawn_blocking(move || {
            let result = connection.get_prompt(&prompt_name, arguments);
            let _ = tx.send(WorkerEvent::McpPromptReady {
                tab_id,
                original_rest,
                result,
            });
        });
    }

    pub(in crate::host) fn chat_mcp_prompt_event(
        &mut self,
        original_rest: String,
        result: Result<String, String>,
    ) {
        if !self
            .chat
            .mcp_prompt_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.original_rest == original_rest)
        {
            return;
        }
        let Some(lookup) = self.chat.mcp_prompt_lookup.take() else {
            return;
        };
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        match result {
            Ok(text) => {
                let mut prompt_text = text.trim().to_owned();
                if prompt_text.is_empty() {
                    prompt_text = match self.locale {
                        UiLocale::En => "(empty MCP prompt result)".to_owned(),
                        UiLocale::Zh => "（MCP 提示词返回空结果）".to_owned(),
                    };
                }
                if !lookup.extra.trim().is_empty() {
                    prompt_text.push_str("\n\n");
                    prompt_text.push_str(lookup.extra.trim());
                }
                self.chat.session.notice = None;
                self.begin_chat_turn(prompt_text, Vec::new());
            }
            Err(err) => {
                self.chat.session.draft = lookup.draft.clone();
                self.set_chat_input(&lookup.draft);
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => {
                        format!("MCP prompt {}/{}: {err}", lookup.server, lookup.name)
                    }
                    UiLocale::Zh => {
                        format!("MCP 提示词 {}/{}：{err}", lookup.server, lookup.name)
                    }
                });
                self.render_chat_full();
            }
        }
    }

    pub(in crate::host) fn refresh_mcp(&mut self) {
        self.stop_mcp();
        let Some(root) = self.workspace_root.clone() else {
            self.chat.mcp_configs.clear();
            self.chat.mcp_failed.clear();
            return;
        };
        self.chat.mcp_generation = self.chat.mcp_generation.wrapping_add(1);
        let generation = self.chat.mcp_generation;
        let disabled = self.chat.mcp_disabled.clone();
        let tx = self.worker_tx.clone();
        tokio::task::spawn_blocking(move || {
            let configs = match crate::mcp::load_configs(&root) {
                Ok(configs) => configs,
                Err(err) => {
                    crate::log_warn!("mcp config: {}", err);
                    Vec::new()
                }
            };
            let (connections, tools, failed) = if configs.is_empty() {
                (Vec::new(), Vec::new(), Vec::new())
            } else {
                let (connections, tools, failed) =
                    crate::mcp::connect_servers_report(&configs, &root, &disabled);
                (connections, tools, failed)
            };
            let mut prompts = Vec::new();
            for (server, connection) in &connections {
                if let Ok(list) = connection.list_prompts() {
                    for prompt in list {
                        prompts.push((server.clone(), prompt));
                    }
                }
            }
            let _ = tx.send(WorkerEvent::McpReady {
                generation,
                configs,
                connections,
                tools,
                prompts,
                failed,
            });
        });
    }

    pub(in crate::host) fn stop_mcp(&mut self) {
        self.chat.mcp_generation = self.chat.mcp_generation.wrapping_add(1);
        self.mcp_poll_at = None;
        self.chat.mcp_refresh_notice = false;
        self.chat.mcp_tools.clear();
        self.chat.mcp_prompts.clear();
        self.chat.mcp_prompt_lookup = None;
        self.mcp_browser.request_seq = self.mcp_browser.request_seq.wrapping_add(1);
        self.mcp_browser.read_seq = self.mcp_browser.read_seq.wrapping_add(1);
        self.mcp_browser.pending_servers.clear();
        self.mcp_browser.loading = false;
        self.mcp_browser.resources.clear();
        self.mcp_browser.prompts.clear();
        self.mcp_browser.detail_title = None;
        self.mcp_browser.detail_text = None;
        self.mcp_browser.detail_uri = None;
        self.mcp_browser.error = None;
        page::set_mcp_prompts(Vec::new());
        for (_, connection) in self.chat.mcp_connections.drain(..) {
            connection.stop();
        }
    }

    /// Entries shown in the MCP settings section in order: the built-in `winc` server (when a
    /// workspace is open and no user server uses that name) followed by configured servers.
    pub(super) fn mcp_entries(&self) -> Vec<(String, Option<crate::mcp::McpServerConfig>)> {
        let mut entries = Vec::new();
        if let Some(root) = self.workspace_root.as_deref() {
            let has_user_winc = self
                .chat
                .mcp_configs
                .iter()
                .any(|config| config.name == crate::workspace_mcp::SERVER_NAME);
            if !has_user_winc {
                let extra: Vec<std::path::PathBuf> = self
                    .workspace_folders
                    .iter()
                    .filter(|folder| folder.is_dir())
                    .cloned()
                    .collect();
                if let Some(config) = crate::mcp::builtin_winc_server_config(root, &extra) {
                    entries.push((config.name.clone(), Some(config)));
                }
            }
        }
        for config in &self.chat.mcp_configs {
            entries.push((config.name.clone(), Some(config.clone())));
        }
        entries
    }

    pub(super) fn mcp_server_views(&self) -> Vec<page::McpServerView> {
        let entries = self.mcp_entries();
        entries
            .into_iter()
            .map(|(name, config)| {
                let enabled = !self.chat.mcp_disabled.iter().any(|off| off == &name);
                let connected = self
                    .chat
                    .mcp_connections
                    .iter()
                    .any(|(server, _)| server == &name);
                let tools = self
                    .chat
                    .mcp_tools
                    .iter()
                    .filter(|tool| tool.server == name)
                    .count();
                let prompts = self
                    .chat
                    .mcp_prompts
                    .iter()
                    .filter(|(server, _)| server == &name)
                    .count();
                let failed = self
                    .chat
                    .mcp_failed
                    .iter()
                    .find(|(server, _)| server == &name)
                    .map(|(_, error)| error.clone());
                let (status, detail) = if !enabled {
                    ("disabled".to_owned(), String::new())
                } else if let Some(error) = failed {
                    ("failed".to_owned(), error)
                } else if connected {
                    ("connected".to_owned(), String::new())
                } else {
                    ("not_connected".to_owned(), String::new())
                };
                let transport = config
                    .as_ref()
                    .map(|config| match config.transport {
                        crate::mcp::McpTransport::Stdio => "stdio".to_owned(),
                        crate::mcp::McpTransport::Http => "http".to_owned(),
                        crate::mcp::McpTransport::Sse => "sse".to_owned(),
                    })
                    .unwrap_or_else(|| "stdio".to_owned());
                let endpoint = config
                    .as_ref()
                    .map(|config| config.endpoint_label().to_owned())
                    .unwrap_or_default();
                page::McpServerView {
                    name: name.clone(),
                    tools,
                    prompts,
                    transport,
                    endpoint,
                    enabled,
                    status,
                    detail,
                }
            })
            .collect()
    }

    pub(super) fn persist_mcp_disabled(&mut self) {
        let mut saved = self.panel_settings.clone().unwrap_or_default();
        saved.mcp_disabled =
            (!self.chat.mcp_disabled.is_empty()).then(|| self.chat.mcp_disabled.clone());
        let result = if saved.is_empty() {
            crate::chat::panel_settings::remove_stored().map(|_| None)
        } else {
            saved.clone().save().map(|_| Some(saved))
        };
        match result {
            Ok(saved) => self.panel_settings = saved,
            Err(err) => {
                self.chat.session.last_error = Some(format!("settings save failed: {err}"));
            }
        }
    }

    pub(super) fn mcp_toggle_server(&mut self, index: usize, enabled: bool) {
        let entries = self.mcp_entries();
        let Some((name, _)) = entries.get(index) else {
            return;
        };
        let name = name.clone();
        self.chat.mcp_disabled.retain(|off| off != &name);
        if !enabled {
            self.chat.mcp_disabled.push(name.clone());
        }
        self.persist_mcp_disabled();
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!(
                "MCP server {name} {}.",
                if enabled { "enabled" } else { "disabled" }
            ),
            UiLocale::Zh => format!(
                "MCP 服务器 {name} 已{}。",
                if enabled { "启用" } else { "禁用" }
            ),
        });
        if self.active_acp_backend() && self.chat.acp.is_some() {
            let note = match self.locale {
                UiLocale::En => "MCP servers changed — reopen the ACP session to apply.",
                UiLocale::Zh => "MCP 服务器已变更——重新打开 ACP 会话后生效。",
            };
            let current = self.chat.session.notice.take().unwrap_or_default();
            self.chat.session.notice = Some(format!("{current}\n{note}"));
        }
        self.refresh_mcp();
        self.render_chat_full();
    }

    pub(super) fn mcp_edit_config(&mut self) {
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let preferred = root.join(".winc-complete").join("mcp.json");
        let fallback = root.join(".mcp.json");
        let path = if preferred.is_file() {
            preferred
        } else if fallback.is_file() {
            fallback
        } else {
            let made = preferred
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| {
                    std::fs::write(
                        &preferred,
                        "{\n  \"mcpServers\": {\n  }\n}\n",
                    )
                });
            if let Err(err) = made {
                self.chat.session.last_error = Some(match self.locale {
                    UiLocale::En => format!("Could not create mcp.json: {err}"),
                    UiLocale::Zh => format!("无法创建 mcp.json：{err}"),
                });
                self.render_chat_full();
                return;
            }
            preferred
        };
        self.rpc.notify(
            "winc/openFile",
            json!({
                "path": path.to_string_lossy().replace('\\', "/"),
                "line": 1,
                "view": "text"
            }),
        );
    }

    pub(in crate::host) fn poll_mcp_changes(&mut self) {
        let changed = self.chat.mcp_connections.iter().any(|(_, connection)| {
            connection.take_tools_changed() || connection.take_resources_changed()
        });
        if changed {
            log_debug!("mcp list_changed notification; reconnecting servers");
            self.refresh_mcp();
            return;
        }
        if !self.chat.mcp_connections.is_empty() {
            self.mcp_poll_at = Some(Instant::now() + Duration::from_secs(2));
        }
    }

    pub(in crate::host) fn chat_mcp_ready(
        &mut self,
        generation: u64,
        configs: Vec<crate::mcp::McpServerConfig>,
        connections: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)>,
        tools: Vec<crate::mcp::McpTool>,
        prompts: Vec<(String, crate::mcp::McpPrompt)>,
        failed: Vec<(String, String)>,
    ) {
        if generation != self.chat.mcp_generation {
            for (_, connection) in connections {
                connection.stop();
            }
            return;
        }
        let servers = connections.len();
        let tool_count = tools.len();
        let prompt_count = prompts.len();
        self.chat.mcp_configs = configs;
        self.chat.mcp_failed = failed;
        self.chat.mcp_connections = connections;
        self.chat.mcp_tools = tools;
        self.chat.mcp_prompts = prompts;
        page::set_mcp_prompts(self.chat.mcp_prompts.clone());
        self.mcp_poll_at = (!self.chat.mcp_connections.is_empty())
            .then(|| Instant::now() + Duration::from_secs(2));
        log_debug!(
            "mcp ready: {} servers, {} tools, {} prompts",
            servers,
            tool_count,
            prompt_count
        );
        let refresh_notice = self.chat.mcp_refresh_notice;
        self.chat.mcp_refresh_notice = false;
        if refresh_notice {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "MCP refreshed: {servers} server(s), {tool_count} tool(s), {prompt_count} prompt(s)."
                ),
                UiLocale::Zh => format!(
                    "MCP 已刷新：{servers} 个服务器、{tool_count} 个工具、{prompt_count} 个提示词。"
                ),
            });
        }
        if self.mcp_browser.open && self.chat.settings_mode {
            self.refresh_mcp_browser();
        }
        if self.chat.open && (self.chat.settings_mode || refresh_notice) {
            self.render_chat_full();
        }
    }

    pub(super) fn execute_mcp_tool(&mut self, call: ToolCall, args: Value) {
        let Some(tool) = self
            .chat
            .mcp_tools
            .iter()
            .find(|tool| tool.exposed_name == call.name)
            .cloned()
        else {
            self.append_agent_tool_result(
                &call.id,
                &format!("Error: unknown MCP tool {}", call.name),
            );
            self.process_next_tool_call();
            return;
        };
        let Some(connection) = self
            .chat
            .mcp_connections
            .iter()
            .find(|(name, _)| name == &tool.server)
            .map(|(_, connection)| connection.clone())
        else {
            self.append_agent_tool_result(
                &call.id,
                &format!("Error: MCP server '{}' is not connected.", tool.server),
            );
            self.process_next_tool_call();
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let call_id = call.id.clone();
        let seq = self.chat.stream_seq;
        let original_name = tool.original_name.clone();
        tokio::task::spawn_blocking(move || {
            let result = connection
                .call_tool(&original_name, args)
                .and_then(|value| crate::mcp::format_tool_result(&value));
            let _ = tx.send(WorkerEvent::McpCall {
                tab_id,
                seq,
                call_id,
                result,
            });
        });
    }

    pub(in crate::host) fn chat_mcp_call_event(&mut self, seq: u64, call_id: String, result: Result<String, String>) {
        if !self.is_current_tool_call(seq, &call_id) {
            return;
        }
        let connection_lost = result.as_ref().err().is_some_and(|err| {
            let lower = err.to_ascii_lowercase();
            lower.contains("closed")
                || lower.contains("disconnected")
                || lower.contains("ended")
                || lower.contains("stopped")
                || lower.contains("timed out")
        });
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call_id, &text);
        if connection_lost {
            log_warn!("mcp connection lost during tool call; reconnecting");
            self.refresh_mcp();
        }
        self.process_next_tool_call();
    }
}

/// Matches `session::MAX_CONTEXT_CHARS` used when building `<code>` context blocks.
const MAX_MCP_CONTEXT_CHARS: usize = 12_000;

fn fetch_mcp_browser_list(
    connection: &crate::mcp::McpConnection,
) -> Result<serde_json::Value, String> {
    let resources = if connection.has_capability("resources") {
        connection.list_resources()?
    } else {
        Vec::new()
    };
    let prompts = if connection.has_capability("prompts") {
        connection.list_prompts()?
    } else {
        Vec::new()
    };
    let resources_json: Vec<Value> = resources
        .iter()
        .map(|r| {
            json!({
                "uri": r.uri,
                "name": r.name,
                "description": r.description,
                "mimeType": r.mime_type,
            })
        })
        .collect();
    Ok(json!({
        "resources": resources_json,
        "prompts": serde_json::to_value(&prompts).unwrap_or_else(|_| Value::Array(Vec::new())),
    }))
}

impl Engine {
    fn refresh_mcp_browser(&mut self) {
        let servers: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)> = self
            .chat
            .mcp_connections
            .iter()
            .filter(|(name, _)| !self.chat.mcp_disabled.iter().any(|off| off == name))
            .map(|(name, connection)| (name.clone(), connection.clone()))
            .collect();
        self.mcp_browser.request_seq = self.mcp_browser.request_seq.wrapping_add(1);
        self.mcp_browser.error = None;
        self.mcp_browser.pending_servers = servers.iter().map(|(name, _)| name.clone()).collect();
        self.mcp_browser.loading = !servers.is_empty();
        if servers.is_empty() {
            return;
        }
        let request_id = self.mcp_browser.request_seq;
        let tab_id = self.active_tab_id;
        let tx = self.worker_tx.clone();
        for (server_name, connection) in servers {
            let tx = tx.clone();
            tokio::task::spawn_blocking(move || {
                let result = fetch_mcp_browser_list(&connection);
                let _ = tx.send(WorkerEvent::McpBrowserLoaded {
                    tab_id,
                    request_id,
                    server: server_name,
                    kind: "list".to_owned(),
                    result,
                });
            });
        }
    }

    fn read_mcp_browser_resource(&mut self, index: usize) {
        let Some(item) = self.mcp_browser.resources.get(index).cloned() else {
            return;
        };
        let Some(connection) = self
            .chat
            .mcp_connections
            .iter()
            .find(|(name, _)| name == &item.server)
            .map(|(_, connection)| connection.clone())
        else {
            self.mcp_browser.error = Some(match self.locale {
                UiLocale::En => format!("MCP server `{}` is not connected.", item.server),
                UiLocale::Zh => format!("MCP 服务器 `{}` 未连接。", item.server),
            });
            return;
        };
        self.mcp_browser.read_seq = self.mcp_browser.read_seq.wrapping_add(1);
        let read_id = self.mcp_browser.read_seq;
        self.mcp_browser.error = None;
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let server = item.server;
        let uri = item.uri;
        tokio::task::spawn_blocking(move || {
            let result = connection
                .read_resource(&uri)
                .map(|text| json!({ "uri": uri, "text": text }));
            let _ = tx.send(WorkerEvent::McpBrowserLoaded {
                tab_id,
                request_id: read_id,
                server,
                kind: "read".to_owned(),
                result,
            });
        });
    }

    fn use_mcp_browser_prompt(&mut self, index: usize) {
        let Some((server, prompt)) = self.mcp_browser.prompts.get(index).cloned() else {
            return;
        };
        let Some(command) = crate::chat::mcp_prompt_command(&server, &prompt.name) else {
            self.mcp_browser.error = Some(match self.locale {
                UiLocale::En => format!(
                    "Prompt `{server}/{}` cannot be used as a /mcp command (names with spaces or `:` are unsupported).",
                    prompt.name
                ),
                UiLocale::Zh => format!(
                    "提示词 `{server}/{}` 无法作为 /mcp 命令使用（名称含空格或 `:` 时不受支持）。",
                    prompt.name
                ),
            });
            self.render_chat_full();
            return;
        };
        let input = format!("{command} ");
        self.chat.session.draft = input.clone();
        self.chat.session.show_help = false;
        self.chat.session.slash_selected = 0;
        self.chat.session.slash_closed = false;
        self.set_chat_input(&input);
        self.chat.settings_mode = false;
        self.chat.history_mode = false;
        self.chat.log_view = None;
        self.mcp_browser.error = None;
        self.chat.session.notice = Some(if prompt.arguments.is_empty() {
            match self.locale {
                UiLocale::En => {
                    format!("{server}/{} ready — press Enter to send.", prompt.name)
                }
                UiLocale::Zh => format!("{server}/{} 已填入，按 Enter 发送。", prompt.name),
            }
        } else {
            let args = prompt
                .arguments
                .iter()
                .map(|arg| {
                    if arg.required {
                        format!("{}=<value>", arg.name)
                    } else {
                        format!("[{}=<value>]", arg.name)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            match self.locale {
                UiLocale::En => format!(
                    "{server}/{} arguments: {args} — fill values (or press Enter for optional-only prompts).",
                    prompt.name
                ),
                UiLocale::Zh => format!(
                    "{server}/{} 参数：{args} — 请补全参数值后按 Enter 发送。",
                    prompt.name
                ),
            }
        });
        self.render_chat_full();
        self.focus_chat_input();
        self.show_chat_page(true);
    }

    pub(in crate::host) fn mcp_browser_loaded(
        &mut self,
        request_id: u64,
        server: String,
        kind: String,
        result: Result<serde_json::Value, String>,
    ) {
        match kind.as_str() {
            "list" => {
                if request_id != self.mcp_browser.request_seq {
                    return;
                }
                self.mcp_browser.pending_servers.retain(|name| name != &server);
                self.mcp_browser.resources.retain(|item| item.server != server);
                self.mcp_browser.prompts.retain(|(name, _)| name != &server);
                match result {
                    Ok(value) => {
                        if let Some(items) = value.get("resources").and_then(Value::as_array) {
                            for item in items {
                                let Some(uri) = item
                                    .get("uri")
                                    .and_then(Value::as_str)
                                    .filter(|uri| !uri.is_empty())
                                else {
                                    continue;
                                };
                                let name = item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|name| !name.is_empty())
                                    .unwrap_or(uri);
                                self.mcp_browser.resources.push(
                                    crate::chat::mcp_browse::McpResourceItem {
                                        server: server.clone(),
                                        uri: uri.to_owned(),
                                        name: name.to_owned(),
                                        description: item
                                            .get("description")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_owned(),
                                        mime_type: item
                                            .get("mimeType")
                                            .or_else(|| item.get("mime_type"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_owned(),
                                    },
                                );
                            }
                        }
                        if let Some(prompts) = value.get("prompts") {
                            if let Ok(prompts) =
                                serde_json::from_value::<Vec<crate::mcp::McpPrompt>>(prompts.clone())
                            {
                                for prompt in prompts {
                                    self.mcp_browser.prompts.push((server.clone(), prompt));
                                }
                            }
                        }
                    }
                    Err(err) => {
                        let line = format!("{server}: {err}");
                        let error = self
                            .mcp_browser
                            .error
                            .get_or_insert_with(String::new);
                        if !error.is_empty() {
                            error.push('\n');
                        }
                        error.push_str(&line);
                    }
                }
                self.mcp_browser.loading = !self.mcp_browser.pending_servers.is_empty();
                self.render_chat_full();
            }
            "read" => {
                if request_id != self.mcp_browser.read_seq {
                    return;
                }
                match result {
                    Ok(value) => {
                        let text = value
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let uri = value
                            .get("uri")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let label = self
                            .mcp_browser
                            .resources
                            .iter()
                            .find(|item| {
                                item.server == server && (item.uri == uri || uri.is_empty())
                            })
                            .map(|item| {
                                if item.name.is_empty() {
                                    item.uri.clone()
                                } else {
                                    item.name.clone()
                                }
                            })
                            .unwrap_or_else(|| uri.clone());
                        self.mcp_browser.detail_title = Some(if label.is_empty() {
                            server.clone()
                        } else {
                            format!("{server} · {label}")
                        });
                        self.mcp_browser.detail_text = Some(text);
                        self.mcp_browser.detail_uri =
                            (!uri.is_empty()).then_some(uri);
                        self.mcp_browser.error = None;
                    }
                    Err(err) => {
                        self.mcp_browser.error = Some(err);
                    }
                }
                self.render_chat_full();
            }
            _ => {}
        }
    }

    pub(in crate::host) fn handle_mcp_browser_action(&mut self, id: &str) -> bool {
        match id {
            "mcp_browse_toggle" => {
                self.mcp_browser.open = !self.mcp_browser.open;
                if self.mcp_browser.open
                    && !self.mcp_browser.loading
                    && self.mcp_browser.resources.is_empty()
                    && self.mcp_browser.prompts.is_empty()
                {
                    self.refresh_mcp_browser();
                    self.render_chat_full();
                    return true;
                }
                self.render_chat_full();
                true
            }
            "mcp_browse_refresh" => {
                self.refresh_mcp_browser();
                self.render_chat_full();
                true
            }
            "mcp_browse_attach" => {
                let text = self
                    .mcp_browser
                    .detail_text
                    .clone()
                    .map(|text| text.trim().to_owned())
                    .filter(|text| !text.is_empty());
                if let Some(text) = text {
                    let code: String = text.chars().take(MAX_MCP_CONTEXT_CHARS).collect();
                    let label = self
                        .mcp_browser
                        .detail_uri
                        .clone()
                        .filter(|uri| !uri.trim().is_empty())
                        .unwrap_or_else(|| "mcp-resource".to_owned());
                    self.chat.session.attach_context(ContextItem {
                        label,
                        code,
                        target: None,
                    });
                    self.chat.settings_mode = false;
                    self.chat.history_mode = false;
                    self.chat.log_view = None;
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Attached MCP resource to chat context.".to_owned(),
                        UiLocale::Zh => "已将 MCP 资源附加到对话上下文。".to_owned(),
                    });
                    self.render_chat_full();
                }
                true
            }
            "mcp_browse_server_all" => {
                self.mcp_browser.server = None;
                self.render_chat_full();
                true
            }
            _ => {
                if let Some(server) = id.strip_prefix("mcp_browse_server:") {
                    self.mcp_browser.server =
                        (!server.is_empty()).then(|| server.to_owned());
                    self.render_chat_full();
                    return true;
                }
                if let Some(index) = id
                    .strip_prefix("mcp_browse_res:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.read_mcp_browser_resource(index);
                    self.render_chat_full();
                    return true;
                }
                if let Some(index) = id
                    .strip_prefix("mcp_browse_prompt:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.use_mcp_browser_prompt(index);
                    return true;
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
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

        // Using a prompt fills /mcp:<server>:<name> into the composer and returns to chat.
        engine.chat.settings_mode = true;
        assert!(engine.handle_mcp_browser_action("mcp_browse_prompt:0"));
        assert!(!engine.chat.settings_mode);
        assert_eq!(engine.chat.session.draft, "/mcp:mock:greet ");
        let mut input_value = None;
        while let Ok(msg) = rpc_rx.try_recv() {
            if msg.get("method").and_then(Value::as_str) == Some("winc/setInput") {
                input_value = msg
                    .pointer("/params/value")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
        }
        assert_eq!(input_value.as_deref(), Some("/mcp:mock:greet "));
        assert!(engine
            .chat
            .session
            .notice
            .as_deref()
            .unwrap_or("")
            .contains("who=<value>"));

        connection.stop();
        server.abort();
    }
}
