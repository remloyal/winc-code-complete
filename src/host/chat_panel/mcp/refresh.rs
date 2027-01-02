use super::*;

impl Engine {
    pub(in crate::host) fn refresh_mcp(&mut self) {
        self.stop_mcp();
        let Some(root) = self.workspace_root.clone() else {
            self.chat.mcp_configs.clear();
            self.chat.mcp_failed.clear();
            self.mcp_browser.oauth_pending.clear();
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
        self.mcp_browser.resource_templates.clear();
        self.mcp_browser.prompts.clear();
        self.mcp_browser.detail_title = None;
        self.mcp_browser.detail_text = None;
        self.mcp_browser.detail_uri = None;
        self.mcp_browser.detail_images.clear();
        self.mcp_browser.prompt_draft = None;
        self.mcp_browser.prompt_error = None;
        self.mcp_browser.subscribed.clear();
        self.chat.mcp_all_tools.clear();
        self.mcp_browser.error = None;
        page::set_mcp_prompts(Vec::new());
        for (_, connection) in self.chat.mcp_connections.drain(..) {
            connection.stop();
        }
    }

    pub(in crate::host) fn poll_mcp_changes(&mut self) {
        let mut updated = Vec::new();
        let changed = self.chat.mcp_connections.iter().any(|(_, connection)| {
            updated.extend(connection.take_updated_resources());
            connection.take_tools_changed() || connection.take_resources_changed()
        });
        if changed {
            log_debug!("mcp list_changed notification; reconnecting servers");
            self.refresh_mcp();
            return;
        }
        if !updated.is_empty() && self.mcp_browser.open && self.chat.settings_mode {
            let targets: Vec<(String, String)> = updated
                .iter()
                .filter_map(|uri| {
                    self.mcp_browser
                        .resources
                        .iter()
                        .find(|item| item.uri == *uri)
                        .map(|item| (item.server.clone(), item.uri.clone()))
                })
                .collect();
            if let Some((server, uri)) = targets.first() {
                log_debug!("mcp resources/updated: re-reading {server} {uri}");
                self.read_mcp_browser_uri(server, uri);
                self.render_chat_full();
            } else if self
                .mcp_browser
                .detail_uri
                .as_deref()
                .is_some_and(|uri| updated.iter().any(|u| u == uri))
            {
                if let Some(server) = self.mcp_browser.server.clone().or_else(|| {
                    self.chat
                        .mcp_connections
                        .iter()
                        .find(|(_, conn)| conn.has_capability("resources"))
                        .map(|(name, _)| name.clone())
                }) {
                    let uri = self.mcp_browser.detail_uri.clone().unwrap_or_default();
                    self.read_mcp_browser_uri(&server, &uri);
                    self.render_chat_full();
                }
            }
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
        let prompt_count = prompts.len();
        self.mcp_browser.oauth_pending.clear();
        self.chat.mcp_configs = configs;
        self.chat.mcp_failed = failed;
        self.chat.mcp_connections = connections;
        self.chat.mcp_all_tools = tools;
        self.apply_mcp_tool_filters();
        let tool_count = self.chat.mcp_tools.len();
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
}
