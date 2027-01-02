use super::*;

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
    let resource_templates = if connection.has_capability("resources") {
        // Optional MCP method: ignore servers that do not advertise templates.
        connection.list_resource_templates().unwrap_or_default()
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
        "resourceTemplates": serde_json::to_value(&resource_templates)
            .unwrap_or_else(|_| Value::Array(Vec::new())),
        "prompts": serde_json::to_value(&prompts).unwrap_or_else(|_| Value::Array(Vec::new())),
    }))
}

impl Engine {
    pub(super) fn refresh_mcp_browser(&mut self) {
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
        self.read_mcp_browser_uri(&item.server, &item.uri);
    }

    pub(super) fn read_mcp_browser_uri(&mut self, server: &str, uri: &str) {
        let Some(connection) = self
            .chat
            .mcp_connections
            .iter()
            .find(|(name, _)| name == server)
            .map(|(_, connection)| connection.clone())
        else {
            self.mcp_browser.error = Some(match self.locale {
                UiLocale::En => format!("MCP server `{server}` is not connected."),
                UiLocale::Zh => format!("MCP 服务器 `{server}` 未连接。"),
            });
            return;
        };
        let server = server.to_owned();
        let uri = uri.trim().to_owned();
        if uri.is_empty() {
            return;
        }
        self.mcp_browser.read_seq = self.mcp_browser.read_seq.wrapping_add(1);
        let read_id = self.mcp_browser.read_seq;
        self.mcp_browser.error = None;
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::task::spawn_blocking(move || {
            let result = connection.read_resource_content(&uri).map(|content| {
                let images: Vec<Value> = content
                    .image_attachments()
                    .iter()
                    .filter_map(|attachment| serde_json::to_value(attachment).ok())
                    .collect();
                let subscribed = match connection.subscribe_resource(&uri) {
                    Ok(()) => true,
                    Err(err) => {
                        log_debug!("mcp subscribe_resource `{uri}` unsupported: {err}");
                        false
                    }
                };
                json!({
                    "uri": uri,
                    "text": content.text,
                    "images": images,
                    "subscribed": subscribed
                })
            });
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
        self.mcp_browser.prompt_draft = None;
        self.mcp_browser.prompt_error = None;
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
                self.mcp_browser.resource_templates
                    .retain(|(name, _)| name != &server);
                self.mcp_browser.prompts.retain(|(name, _)| name != &server);
                match result {
                    Ok(value) => {
                        if let Some(templates) = value.get("resourceTemplates") {
                            if let Ok(templates) = serde_json::from_value::<
                                Vec<crate::mcp::McpResourceTemplate>,
                            >(templates.clone())
                            {
                                for template in templates {
                                    self.mcp_browser
                                        .resource_templates
                                        .push((server.clone(), template));
                                }
                            }
                        }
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
                            (!uri.is_empty()).then_some(uri.clone());
                        self.mcp_browser.detail_images = value
                            .get("images")
                            .and_then(Value::as_array)
                            .and_then(|items| {
                                serde_json::from_value::<Vec<crate::chat::image::ImageAttachment>>(
                                    Value::Array(items.clone()),
                                )
                                .ok()
                            })
                            .unwrap_or_default();
                        if value.get("subscribed").and_then(Value::as_bool) == Some(true)
                            && !uri.is_empty()
                            && !self.mcp_browser.is_subscribed(&server, &uri)
                        {
                            self.mcp_browser.subscribed.push((server.clone(), uri));
                        }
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
                    && self.mcp_browser.resource_templates.is_empty()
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
                let images = self.mcp_browser.detail_images.clone();
                let mut attached_images = 0;
                let mut limit_hit = false;
                for image in images {
                    match self.chat.session.attach_image(image) {
                        Ok(()) => attached_images += 1,
                        Err(_) => {
                            limit_hit = true;
                            break;
                        }
                    }
                }
                let had_text = text.is_some();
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
                }
                if had_text || attached_images > 0 {
                    self.chat.settings_mode = false;
                    self.chat.history_mode = false;
                    self.chat.log_view = None;
                    self.chat.session.notice = Some(if limit_hit {
                        match self.locale {
                            UiLocale::En => format!(
                                "Attached MCP resource with {attached_images} image(s); at most {} images per message.",
                                crate::chat::image::MAX_IMAGES_PER_MESSAGE
                            ),
                            UiLocale::Zh => format!(
                                "已附加 MCP 资源与 {attached_images} 张图片；每条消息最多 {} 张图片。",
                                crate::chat::image::MAX_IMAGES_PER_MESSAGE
                            ),
                        }
                    } else {
                        match (self.locale, attached_images) {
                            (UiLocale::En, 0) => "Attached MCP resource to chat context.".to_owned(),
                            (UiLocale::Zh, 0) => "已将 MCP 资源附加到对话上下文。".to_owned(),
                            (UiLocale::En, n) => format!("Attached MCP resource with {n} image(s) to chat context."),
                            (UiLocale::Zh, n) => format!("已将 MCP 资源与 {n} 张图片附加到对话上下文。"),
                        }
                    });
                    self.render_chat_full();
                }
                true
            }
            "mcp_browse_read_uri" => {
                let uri = self.mcp_browser.uri_input.trim().to_owned();
                if uri.is_empty() {
                    self.mcp_browser.error = Some(match self.locale {
                        UiLocale::En => "Enter a resource URI to read.".to_owned(),
                        UiLocale::Zh => "请输入要读取的资源 URI。".to_owned(),
                    });
                    self.render_chat_full();
                    return true;
                }
                let server = self
                    .mcp_browser
                    .server
                    .clone()
                    .or_else(|| {
                        self.mcp_browser
                            .resources
                            .iter()
                            .find(|item| item.uri == uri)
                            .map(|item| item.server.clone())
                    })
                    .or_else(|| {
                        self.chat
                            .mcp_connections
                            .iter()
                            .find(|(_, conn)| conn.has_capability("resources"))
                            .or_else(|| self.chat.mcp_connections.first())
                            .map(|(name, _)| name.clone())
                    });
                let Some(server) = server else {
                    self.mcp_browser.error = Some(match self.locale {
                        UiLocale::En => "No MCP server is connected.".to_owned(),
                        UiLocale::Zh => "没有已连接的 MCP 服务器。".to_owned(),
                    });
                    self.render_chat_full();
                    return true;
                };
                self.read_mcp_browser_uri(&server, &uri);
                self.render_chat_full();
                true
            }
            "mcp_browse_prompt_insert" => {
                self.insert_mcp_prompt_draft();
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
                    .strip_prefix("mcp_browse_template:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    let Some((server, template)) = self.mcp_browser.resource_templates.get(index)
                    else {
                        return true;
                    };
                    self.mcp_browser.uri_input = template.uri_template.clone();
                    self.mcp_browser.detail_title =
                        Some(format!("{server} · {}", template.name));
                    self.mcp_browser.detail_text = Some(match self.locale {
                        UiLocale::En => format!(
                            "URI template: {}\nFill in any variables and press Read.",
                            template.uri_template
                        ),
                        UiLocale::Zh => format!(
                            "URI 模板：{}\n替换变量后点击“读取”。",
                            template.uri_template
                        ),
                    });
                    self.mcp_browser.detail_uri = None;
                    self.mcp_browser.detail_images.clear();
                    self.mcp_browser.prompt_draft = None;
                    self.mcp_browser.prompt_error = None;
                    self.mcp_browser.error = None;
                    self.render_chat_full();
                    return true;
                }
                if let Some(index) = id
                    .strip_prefix("mcp_browse_prompt:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    if let Some((server, prompt)) = self.mcp_browser.prompts.get(index).cloned() {
                        if !prompt.arguments.is_empty() {
                            self.mcp_browser.prompt_draft =
                                Some(crate::chat::mcp_browse::McpPromptDraft {
                                    server,
                                    args: prompt
                                        .arguments
                                        .iter()
                                        .map(|arg| crate::chat::mcp_browse::McpPromptArgDraft {
                                            name: arg.name.clone(),
                                            description: arg.description.clone(),
                                            required: arg.required,
                                            value: String::new(),
                                        })
                                        .collect(),
                                    prompt,
                                });
                            self.mcp_browser.prompt_error = None;
                            self.mcp_browser.error = None;
                            self.render_chat_full();
                        } else {
                            self.use_mcp_browser_prompt(index);
                        }
                    }
                    return true;
                }
                if let Some(rest) = id.strip_prefix("mcp_tool_toggle:") {
                    let mut parts = rest.splitn(2, ':');
                    if let (Some(server_idx), Some(tool_idx)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.mcp_toggle_tool(server_idx, tool_idx);
                    }
                    return true;
                }
                if let Some(server_idx) = id
                    .strip_prefix("mcp_oauth_clear:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.mcp_oauth_clear(server_idx);
                    return true;
                }
                if let Some(server_idx) = id
                    .strip_prefix("mcp_oauth_reauth:")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    self.mcp_oauth_reauth(server_idx);
                    return true;
                }
                false
            }
        }
    }
}
