use super::*;

mod mcp_browser;
mod mcp_controls;
mod prompt;
mod refresh;
#[cfg(test)]
mod tests;

fn mcp_disabled_tool_key(server: &str, tool: &str) -> String {
    format!("{server}::{tool}")
}

impl Engine {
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
        let disabled_tools = self
            .panel_settings
            .as_ref()
            .and_then(|saved| saved.mcp_disabled_tools.as_ref());
        entries
            .into_iter()
            .map(|(name, config)| {
                let enabled = !self.chat.mcp_disabled.iter().any(|off| off == &name);
                let connected = self
                    .chat
                    .mcp_connections
                    .iter()
                    .any(|(server, _)| server == &name);
                // Stable order: mcp_all_tools order for this server.
                let tool_names: Vec<(String, bool)> = self
                    .chat
                    .mcp_all_tools
                    .iter()
                    .filter(|tool| tool.server == name)
                    .map(|tool| {
                        let key = mcp_disabled_tool_key(&tool.server, &tool.original_name);
                        (
                            tool.original_name.clone(),
                            !disabled_tools.is_some_and(|off| off.iter().any(|k| k == &key)),
                        )
                    })
                    .collect();
                let tools = tool_names.iter().filter(|(_, on)| *on).count();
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
                let oauth = config.as_ref().is_some_and(|c| c.oauth.is_some());
                let authorized = config
                    .as_ref()
                    .filter(|c| c.oauth.is_some())
                    .and_then(|c| c.url.as_deref())
                    .is_some_and(|url| crate::mcp_oauth::has_token(&name, url));
                page::McpServerView {
                    name: name.clone(),
                    tools,
                    prompts,
                    transport,
                    endpoint,
                    enabled,
                    status,
                    detail,
                    tool_names,
                    oauth,
                    authorized,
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
