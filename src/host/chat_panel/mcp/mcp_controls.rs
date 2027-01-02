use super::*;

fn quote_mcp_prompt_value(value: &str) -> String {
    if value.is_empty() || value.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        format!("\"{}\"", value.replace('"', "'"))
    } else {
        value.to_owned()
    }
}

/// Builds the `/mcp:<server>:<name> key=value ... ` command from a prompt draft.
pub(super) fn build_mcp_prompt_command(
    draft: &crate::chat::mcp_browse::McpPromptDraft,
) -> Result<String, String> {
    let missing: Vec<&str> = draft
        .args
        .iter()
        .filter(|arg| arg.required && arg.value.trim().is_empty())
        .map(|arg| arg.name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(missing.join(", "));
    }
    let command = crate::chat::mcp_prompt_command(&draft.server, &draft.prompt.name)
        .ok_or_else(|| "invalid prompt name".to_owned())?;
    let mut parts = vec![command];
    for arg in &draft.args {
        if !arg.value.trim().is_empty() {
            parts.push(format!(
                "{}={}",
                arg.name,
                quote_mcp_prompt_value(arg.value.trim())
            ));
        }
    }
    Ok(format!("{} ", parts.join(" ")))
}

impl Engine {
    /// Recomputes exposed MCP tools from `mcp_all_tools` and saved per-tool disables.
    pub(super) fn apply_mcp_tool_filters(&mut self) {
        let disabled = self
            .panel_settings
            .as_ref()
            .and_then(|saved| saved.mcp_disabled_tools.as_ref());
        self.chat.mcp_tools = self
            .chat
            .mcp_all_tools
            .iter()
            .filter(|tool| {
                let key = mcp_disabled_tool_key(&tool.server, &tool.original_name);
                !disabled.is_some_and(|off| off.iter().any(|entry| entry == &key))
            })
            .cloned()
            .collect();
    }

    pub(super) fn persist_mcp_disabled_tools(&mut self, disabled: Vec<String>) {
        let mut saved = self.panel_settings.clone().unwrap_or_default();
        saved.mcp_disabled_tools = (!disabled.is_empty()).then_some(disabled);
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
        self.apply_mcp_tool_filters();
    }

    /// Toggles one tool using indices from `mcp_server_views().tool_names`.
    pub(super) fn mcp_toggle_tool(&mut self, server_idx: usize, tool_idx: usize) {
        let Some((server, _)) = self.mcp_entries().get(server_idx).cloned() else {
            return;
        };
        let Some((tool_name, _)) = self
            .chat
            .mcp_all_tools
            .iter()
            .filter(|tool| tool.server == server)
            .map(|tool| (tool.original_name.clone(), true))
            .nth(tool_idx)
        else {
            return;
        };
        let key = mcp_disabled_tool_key(&server, &tool_name);
        let mut disabled = self
            .panel_settings
            .as_ref()
            .and_then(|saved| saved.mcp_disabled_tools.clone())
            .unwrap_or_default();
        let enabled = if let Some(pos) = disabled.iter().position(|entry| entry == &key) {
            disabled.remove(pos);
            true
        } else {
            disabled.push(key);
            false
        };
        self.persist_mcp_disabled_tools(disabled);
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!(
                "MCP tool {server}/{tool_name} {}.",
                if enabled { "enabled" } else { "disabled" }
            ),
            UiLocale::Zh => format!(
                "MCP 工具 {server}/{tool_name} 已{}。",
                if enabled { "启用" } else { "禁用" }
            ),
        });
        self.render_chat_full();
    }

    /// Clears the cached OAuth token for a server and reconnects.
    pub(super) fn mcp_oauth_clear(&mut self, server_idx: usize) {
        let Some((name, config)) = self.mcp_entries().get(server_idx).cloned() else {
            return;
        };
        let Some(config) = config.filter(|c| c.oauth.is_some()) else {
            return;
        };
        let Some(url) = config.url.clone() else {
            return;
        };
        match crate::mcp_oauth::clear_token(&name, &url) {
            Ok(()) => {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Cleared OAuth token for {name}."),
                    UiLocale::Zh => format!("已清除 {name} 的 OAuth 授权令牌。"),
                });
                self.refresh_mcp();
            }
            Err(err) => {
                self.chat.session.last_error =
                    Some(format!("clear OAuth token for {name}: {err}"));
            }
        }
        self.render_chat_full();
    }

    /// Clears the cached OAuth token, marks the server pending, and reconnects to start the
    /// interactive OAuth flow again.
    pub(super) fn mcp_oauth_reauth(&mut self, server_idx: usize) {
        let Some((name, config)) = self.mcp_entries().get(server_idx).cloned() else {
            return;
        };
        let Some(config) = config.filter(|c| c.oauth.is_some()) else {
            return;
        };
        let Some(url) = config.url.clone() else {
            return;
        };
        if let Err(err) = crate::mcp_oauth::clear_token(&name, &url) {
            self.chat.session.last_error =
                Some(format!("clear OAuth token for {name}: {err}"));
            self.render_chat_full();
            return;
        }
        if !self
            .mcp_browser
            .oauth_pending
            .iter()
            .any(|pending| pending == &name)
        {
            self.mcp_browser.oauth_pending.push(name);
        }
        self.chat.session.last_error = None;
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => "Opening browser for OAuth authorization…".to_owned(),
            UiLocale::Zh => "正在打开浏览器进行 OAuth 授权…".to_owned(),
        });
        self.refresh_mcp();
        self.render_chat_full();
    }

    /// Inserts the composed `/mcp` prompt command for the active prompt draft.
    pub(super) fn insert_mcp_prompt_draft(&mut self) {
        let Some(draft) = self.mcp_browser.prompt_draft.clone() else {
            return;
        };
        let input = match build_mcp_prompt_command(&draft) {
            Ok(input) => input,
            Err(missing) => {
                self.mcp_browser.prompt_error = Some(match self.locale {
                    UiLocale::En => format!("Missing required argument(s): {missing}"),
                    UiLocale::Zh => format!("缺少必需参数：{missing}"),
                });
                self.render_chat_full();
                return;
            }
        };
        let label = format!("{}/{}", draft.server, draft.prompt.name);
        self.chat.session.draft = input.clone();
        self.chat.session.show_help = false;
        self.chat.session.slash_selected = 0;
        self.chat.session.slash_closed = false;
        self.set_chat_input(&input);
        self.chat.settings_mode = false;
        self.chat.history_mode = false;
        self.chat.log_view = None;
        self.mcp_browser.prompt_draft = None;
        self.mcp_browser.prompt_error = None;
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("{label} ready — press Enter to send."),
            UiLocale::Zh => format!("{label} 已填入，按 Enter 发送。"),
        });
        self.render_chat_full();
        self.focus_chat_input();
        self.show_chat_page(true);
    }

    /// Handles text inputs for MCP prompt argument fields and the resource URI field.
    pub(in crate::host) fn handle_mcp_prompt_input(&mut self, id: &str, value: &str) -> bool {
        let Some(key) = id.strip_prefix("mcp_prompt_arg:") else {
            return false;
        };
        if key == "resource_uri" {
            self.mcp_browser.uri_input = value.to_owned();
            return true;
        }
        let Ok(index) = key.parse::<usize>() else {
            return false;
        };
        let Some(draft) = self.mcp_browser.prompt_draft.as_mut() else {
            return false;
        };
        let Some(arg) = draft.args.get_mut(index) else {
            return false;
        };
        arg.value = value.to_owned();
        self.mcp_browser.prompt_error = None;
        true
    }
}
