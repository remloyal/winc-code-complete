use super::*;

impl Engine {
    pub(in crate::host::chat_panel) fn start_mcp_prompt_turn(&mut self, input: &str) {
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
}
