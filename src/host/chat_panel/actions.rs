use super::*;
use crate::chat::routing::AcpRouteAgent;
use crate::host::agent_backend::ApprovalAction;

impl Engine {
    /// Drills into a command group (`/morph:`, `/goal`, `/dcp-` …), keeping the slash palette
    /// open with the next-level commands.
    pub(super) fn open_acp_command_group(&mut self, prefix: &str) {
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        if !(self.chat.work_mode.is_agent() && self.active_acp_backend())
        {
            return;
        }
        let lower = prefix.to_ascii_lowercase();
        let Some((has_command, colon_children, hyphen_children)) =
            self.chat.acp.as_ref().map(|rt| {
                let colon_needle = format!("{lower}:");
                let hyphen_needle = format!("{lower}-");
                let mut exact = false;
                let mut colon = false;
                let mut hyphen = false;
                for command in &rt.commands {
                    let name = command.name.to_ascii_lowercase();
                    exact |= name == lower;
                    colon |= name.starts_with(&colon_needle);
                    hyphen |= name.starts_with(&hyphen_needle);
                }
                (exact, colon, hyphen)
            })
        else {
            return;
        };
        if !colon_children && !hyphen_children {
            return;
        }
        let text = if has_command {
            format!("/{prefix}")
        } else if colon_children {
            format!("/{prefix}:")
        } else {
            format!("/{prefix}-")
        };
        self.chat.session.show_help = false;
        self.chat.session.draft = text.clone();
        self.chat.session.slash_selected = 0;
        self.chat.session.slash_closed = false;
        self.set_chat_input(&text);
        self.render_chat_full();
        self.focus_chat_input();
    }

    /// Applies a clickable argument choice from an enumerated ACP command hint, inserting the
    /// completed command into the composer without sending it.
    pub(super) fn apply_acp_argument_choice(&mut self, index: usize) {
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        if !(self.chat.work_mode.is_agent() && self.active_acp_backend())
        {
            return;
        }
        let draft = self.chat.session.draft.trim().to_owned();
        let Some(name) = draft
            .split_whitespace()
            .next()
            .and_then(|token| token.strip_prefix('/'))
        else {
            return;
        };
        let Some(command) = self.chat.acp.as_ref().and_then(|rt| {
            rt.commands
                .iter()
                .find(|command| command.name.eq_ignore_ascii_case(name))
                .cloned()
        }) else {
            return;
        };
        let Some(choice) = crate::acp::command_argument_choices(&command)
            .into_iter()
            .nth(index)
        else {
            return;
        };
        let text = format!("/{} {} ", command.name, choice);
        self.chat.session.show_help = false;
        self.chat.session.draft = text.clone();
        self.chat.session.slash_selected = 0;
        self.chat.session.slash_closed = false;
        self.set_chat_input(&text);
        self.render_chat_full();
        self.focus_chat_input();
    }

    /// Handles Up/Down/Tab/Enter/Escape forwarded by Winc while the slash palette is active.
    pub(super) fn handle_chat_input_key(&mut self, key: &str) {
        if !self.chat.open || self.chat.session.streaming {
            return;
        }
        let ids = page::slash_button_ids(&self.chat.session, self.locale);
        if ids.is_empty() {
            if key == "enter" {
                self.start_chat_turn();
            }
            return;
        }
        let last = ids.len() - 1;
        let at = self.chat.session.slash_selected.min(last);
        match key {
            "up" | "down" => {
                let next = if key == "up" {
                    if at == 0 {
                        last
                    } else {
                        at - 1
                    }
                } else if at == last {
                    0
                } else {
                    at + 1
                };
                self.chat.session.slash_selected = next;
                if self.chat.open {
                    self.rpc.notify(
                        "winc/update",
                        json!({
                            "page": page::PAGE_ID,
                            "id": "slash_panel",
                            "node": page::slash_panel_node(&self.chat.session, self.locale),
                        }),
                    );
                }
                self.reveal_chat_node(&ids[next]);
            }
            "tab" | "enter" => {
                let id = ids[at].clone();
                self.chat.session.slash_selected = 0;
                // Keyboard selection has no Winc click/activate pair, so do not let the
                // click-dedupe guard swallow this action or the next deliberate click.
                self.chat.last_action = None;
                self.handle_chat_action(&id);
                self.chat.last_action = None;
                self.focus_chat_input();
            }
            "escape" => {
                self.chat.session.slash_closed = true;
                self.chat.session.slash_selected = 0;
                self.render_chat_full();
                self.focus_chat_input();
            }
            _ => {}
        }
    }

    pub(super) fn acp_can_queue(&self) -> bool {
        self.chat.work_mode.is_agent()
            && self.active_acp_backend()
            && (self.chat.acp.is_some() || self.chat.acp_prewarm_seq.is_some())
    }

    /// Queues the current composer content while an ACP turn is running. Image-only and
    /// context-only follow-ups are allowed, matching ACP prompt blocks.
    pub(in crate::host) fn enqueue_acp_followup(&mut self) {
        let text = self.chat.session.draft.trim().to_owned();
        let context = std::mem::take(&mut self.chat.session.attached);
        let images = std::mem::take(&mut self.chat.session.attached_images);
        if text.is_empty() && context.is_empty() && images.is_empty() {
            return;
        }
        self.chat.session.draft.clear();
        self.chat.acp_queue_next_id = self.chat.acp_queue_next_id.wrapping_add(1).max(1);
        let id = self.chat.acp_queue_next_id;
        self.chat.acp_queue.push(crate::chat::AcpQueuedMessage {
            id,
            text,
            context,
            images,
            paused: false,
        });
        self.set_chat_input("");
        self.render_chat_full();
        self.focus_chat_input();
    }

    /// Removes a queued message and sends it through the normal composer path when idle.
    pub(super) fn send_acp_queued_message(&mut self, id: u64) -> bool {
        let Some(index) = self
            .chat
            .acp_queue
            .iter()
            .position(|item| item.id == id)
        else {
            return false;
        };
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return false;
        }
        let item = self.chat.acp_queue.remove(index);
        let text = item.text;
        self.chat.session.draft = text.clone();
        self.chat.session.attached = item.context;
        self.chat.session.attached_images = item.images;
        self.chat.session.notice = None;
        self.start_chat_turn();
        if self.chat.session.draft.trim() == text.trim() && !self.chat.session.streaming {
            let context = std::mem::take(&mut self.chat.session.attached);
            let images = std::mem::take(&mut self.chat.session.attached_images);
            self.chat.session.draft.clear();
            self.chat.acp_queue.insert(
                index,
                crate::chat::AcpQueuedMessage {
                    id,
                    text,
                    context,
                    images,
                    paused: true,
                },
            );
            self.set_chat_input("");
            self.render_chat_full();
            return false;
        }
        true
    }

    pub(super) fn clear_acp_queue(&mut self) {
        self.chat.acp_queue.clear();
        self.chat.acp_send_after_stop = None;
    }

    pub(in crate::host) fn acp_pause_queue(&mut self) {
        for item in &mut self.chat.acp_queue {
            item.paused = true;
        }
        self.chat.acp_send_after_stop = None;
    }

    /// Sends the next queued message after a turn ends, or pauses the queue after Stop/error.
    pub(in crate::host) fn acp_queue_after_turn(&mut self, cancelled: bool) {
        let explicit = self.chat.acp_send_after_stop.take();
        if explicit.is_some() {
            for item in &mut self.chat.acp_queue {
                item.paused = false;
            }
        } else if cancelled {
            self.acp_pause_queue();
            self.render_chat_full();
            return;
        }
        let target = explicit.or_else(|| {
            self.chat
                .acp_queue
                .iter()
                .find(|item| !item.paused)
                .map(|item| item.id)
        });
        if let Some(id) = target {
            if self.send_acp_queued_message(id) {
                return;
            }
        }
        self.render_chat_full();
    }

    pub(super) fn acp_queue_remove(&mut self, id: u64) {
        self.chat.acp_queue.retain(|item| item.id != id);
        if self.chat.acp_send_after_stop == Some(id) {
            self.chat.acp_send_after_stop = None;
        }
        self.render_chat_full();
    }

    pub(super) fn acp_queue_stop_send(&mut self, id: u64) {
        if !self.chat.acp_queue.iter().any(|item| item.id == id) {
            return;
        }
        if self.chat.session.streaming {
            if !self.acp_can_queue() {
                return;
            }
            self.cancel_active_turn();
            self.chat.acp_send_after_stop = Some(id);
            for item in &mut self.chat.acp_queue {
                item.paused = false;
            }
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Stopping the current reply…".to_owned(),
                UiLocale::Zh => "正在停止当前回复…".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        self.acp_queue_send_now(id);
    }

    pub(super) fn acp_queue_send_now(&mut self, id: u64) {
        if !self.chat.acp_queue.iter().any(|item| item.id == id) {
            return;
        }
        if self.chat.session.streaming {
            self.acp_queue_stop_send(id);
            return;
        }
        for item in &mut self.chat.acp_queue {
            item.paused = false;
        }
        if !self.send_acp_queued_message(id) {
            self.render_chat_full();
        }
    }

    pub(super) fn apply_mention_suggestion(&mut self, index: usize) {
        if self.chat.session.streaming {
            return;
        }
        let draft = self.chat.session.draft.clone();
        let cursor = draft.chars().count();
        let Some((start, end, suggestions)) =
            mentions::mention_suggestions(self.workspace_root.as_deref(), &draft, cursor)
        else {
            return;
        };
        let Some(suggestion) = suggestions.get(index) else {
            return;
        };
        let chars: Vec<char> = draft.chars().collect();
        let start = start.min(chars.len());
        let end = end.min(chars.len()).max(start);
        let mut text = String::with_capacity(draft.len() + 16);
        text.extend(chars[..start].iter());
        text.push_str(&suggestion.insert);
        if !suggestion.insert.ends_with(':') && !suggestion.insert.ends_with(' ') {
            text.push(' ');
        }
        text.extend(chars[end..].iter());
        self.chat.session.show_help = false;
        self.chat.session.draft = text.clone();
        self.set_chat_input(&text);
        self.render_chat_full();
        self.focus_chat_input();
    }

    pub(super) fn handle_chat_action(&mut self, id: &str) {
        // `send`/`stop`/`tool_allow`/`tool_allow_all`/`tool_deny` are already guarded against
        // duplicates by their own state (streaming flag / pending approval), so rapid repeated
        // clicks stay valid; other actions are deduped because Winc may emit click+activate pairs.
        let dedupe = !matches!(
            id,
            "send"
                | "stop"
                | "tool_allow"
                | "tool_allow_all"
                | "tool_deny"
                | "test_connection"
                | "route_use"
                | "route_use_default"
                | "plan_approve"
                | "plan_keep"
        );
        if dedupe && self.chat_action_recent(id) {
            return;
        }
        if id != "mode" && !id.starts_with("mode_set:") {
            self.chat.mode_menu_open = false;
        }
        if matches!(
            id,
            "clear" | "history" | "settings" | "new" | "session_tab_new"
        ) || id.starts_with("session_tab:")
            || id.starts_with("conv:")
        {
            self.chat.acp_option_picker = None;
            self.chat.acp_session_picker = None;
        }
        let busy = self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.session.current().pending_plan_review.is_some()
            || self.chat.subagents_active();
        match id {
            "find" => {
                if self.chat.history_mode || self.chat.settings_mode {
                    return;
                }
                let state = page::chat_search();
                let open = !state.open;
                page::set_chat_search(open, if open { state.query } else { String::new() });
                self.render_chat_full();
                if open {
                    self.focus_page_input("chat_search");
                }
            }
            "find_close" => {
                page::set_chat_search(false, String::new());
                self.render_chat_full();
            }
            "new" => {
                self.open_new_chat_tab(self.chat.work_mode, false);
            }
            "session_tab_new" => {
                self.open_new_chat_tab(self.chat.work_mode, false);
            }
            "clear" => {
                if busy {
                    return;
                }
                self.chat_reset_acp();
                self.clear_acp_queue();
                self.chat.session.clear_current();
                self.clear_background_terminals();
                self.chat.agent_always_allow.clear();
                self.chat.history_mode = false;
                self.chat.settings_mode = false;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                page::set_chat_search(false, String::new());
                self.set_chat_input("");
                self.render_chat_full();
                self.prewarm_acp();
            }
            "history" => {
                if busy {
                    return;
                }
                self.chat.settings_mode = false;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.history_mode = !self.chat.history_mode;
                if self.chat.history_mode {
                    self.chat.session.history_limit = 8;
                } else {
                    self.chat.session.history_query.clear();
                }
                self.render_chat_full();
            }
            "settings" => {
                if busy {
                    return;
                }
                if self.chat.settings_mode {
                    self.chat.settings_mode = false;
                    self.chat.log_view = None;
                    self.chat.session.notice = None;
                } else {
                    self.chat.settings_mode = true;
                    self.chat.history_mode = false;
                    self.chat.settings_tab = crate::chat::SettingsTab::Model;
                    self.chat.log_view = None;
                    self.chat.settings_draft = SettingsDraft::from_config_with_saved(
                        &self.config,
                        self.panel_settings.as_ref(),
                    );
                    self.chat.connection_test = None;
                    self.chat.connection_test_seq = self.chat.connection_test_seq.wrapping_add(1);
                    self.chat.session.notice = None;
                    self.chat.session.last_error = None;
                }
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.render_chat_full();
            }
            "test_connection" => self.start_connection_test(),
            "settings_back" => {
                self.chat.settings_mode = false;
                self.chat.log_view = None;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.session.notice = None;
                self.render_chat_full();
            }
            "logs_refresh" => {
                self.chat.log_view = Some(crate::logging::read_log_tail(LOG_VIEW_MAX_CHARS));
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Logs refreshed.".to_owned(),
                    UiLocale::Zh => "日志已刷新。".to_owned(),
                });
                self.render_chat_full();
            }
            "logs_clear" => {
                let message = match crate::logging::clear_log_file() {
                    Ok(()) => {
                        self.chat.log_view = Some(String::new());
                        match self.locale {
                            UiLocale::En => "Log file cleared.".to_owned(),
                            UiLocale::Zh => "日志文件已清空。".to_owned(),
                        }
                    }
                    Err(err) => match self.locale {
                        UiLocale::En => format!("Could not clear logs: {err}"),
                        UiLocale::Zh => format!("清空日志失败：{err}"),
                    },
                };
                self.chat.session.notice = Some(message);
                self.render_chat_full();
            }
            "save_settings" => self.save_panel_settings(),
            "reset_settings" => self.reset_panel_settings(),
            "api_key_help" => {
                self.rpc.show_notice(match self.locale {
                    UiLocale::En => {
                        "Set API keys in Settings → Plugins → Winc Complete. Keys are stored in the system credential store, not on the panel."
                    }
                    UiLocale::Zh => {
                        "请在 设置 → 插件 → Winc Complete 中填写 API Key；密钥仅保存在系统凭据库，不会写入页面设置。"
                    }
                });
            }
            "history_more" => {
                if !busy {
                    self.chat.session.history_limit =
                        self.chat.session.history_limit.saturating_add(20);
                    self.render_chat_full();
                }
            }
            "export" | "export_all_md" | "export_json" | "export_all_html" => {
                if !busy {
                    self.start_chat_export(id);
                }
            }
            "import_history" => {
                if !busy {
                    self.choose_history_file();
                }
            }
            "todo_clear" => {
                self.chat.todo_items.clear();
                self.chat.acp_plans.clear();
                self.render_chat_full();
            }
            "mcp_refresh" => {
                self.refresh_mcp();
                self.chat.mcp_refresh_notice = true;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Refreshing MCP servers…".to_owned(),
                    UiLocale::Zh => "正在刷新 MCP 服务器…".to_owned(),
                });
                self.render_chat_full();
            }
            "mcp_edit_config" => self.mcp_edit_config(),
            "mode" => {
                if busy {
                    return;
                }
                self.chat.mode_menu_open = !self.chat.mode_menu_open;
                self.render_chat_full();
            }
            id if id.starts_with("mode_set:") => {
                if busy {
                    return;
                }
                self.chat.mode_menu_open = false;
                let next = crate::chat::WorkMode::parse(
                    id.strip_prefix("mode_set:").unwrap_or(""),
                );
                self.apply_work_mode_choice(next);
            }
            "attach" => {
                if !busy {
                    self.request_chat_editor(ChatEditorPurpose::Attach);
                }
            }
            "attach_open" => {
                if !busy {
                    self.attach_open_files();
                }
            }
            "attach_image" => {
                if !busy {
                    self.choose_image_file();
                }
            }
            "open_terminal" => {
                if !busy {
                    self.open_winc_terminal();
                }
            }
            "send" => self.start_chat_turn(),
            "acp_cmd_cancel" => {
                self.chat.session.draft.clear();
                self.set_chat_input("");
                self.render_chat_full();
                self.focus_chat_input();
            }
            "retry" => self.retry_last_turn(),
            "stop" => self.stop_chat_stream(),
            "tool_allow" => {
                self.answer_approval_action(ApprovalAction::AllowOnce);
            }
            "tool_allow_all" => {
                self.answer_approval_action(ApprovalAction::AllowAlways);
            }
            "tool_deny" => {
                self.answer_approval_action(ApprovalAction::Deny);
            }
            "agent_keep" => self.review_agent_changes(true),
            "agent_reject" => self.review_agent_changes(false),
            "plan_approve" => self.approve_plan_review(),
            "plan_keep" => self.keep_planning(),
            "goal_pause" => self.pause_goal_action(),
            "goal_resume" => self.resume_goal(),
            "goal_clear" => self.clear_goal(),
            "acp_thought_toggle" | "stream_thought_toggle" => {
                let key = id.strip_suffix("_toggle").unwrap_or(id);
                let opened = if self.chat.tool_details_open.remove(key) {
                    false
                } else {
                    self.chat.tool_details_open.insert(key.to_owned());
                    true
                };
                self.render_chat_full();
                if opened {
                    self.reveal_chat_node(key);
                }
            }
            _ => {
                if self.handle_review_action(id)
                    || self.handle_local_slash_action(id)
                    || self.handle_delegation_action(id)
                    || self.handle_mcp_browser_action(id)
                    || self.handle_subagent_action(id)
                {
                    return;
                }
                if id == "prompt_caching_toggle" {
                    if self.chat.settings_mode {
                        self.chat.settings_draft.prompt_caching =
                            !self.chat.settings_draft.prompt_caching;
                        self.chat.connection_test = None;
                        self.render_chat_full();
                    }
                } else if id == "routing_agent_add" {
                    if self.chat.settings_mode {
                        self.chat
                            .settings_draft
                            .routing
                            .agents
                            .push(AcpRouteAgent::new("claude"));
                        self.chat.connection_test = None;
                        self.render_chat_full();
                        self.sync_settings_inputs();
                    }
                } else if let Some(rest) = id.strip_prefix("routing_agent_remove:") {
                    if self.chat.settings_mode {
                        if let Ok(index) = rest.parse::<usize>() {
                            if index < self.chat.settings_draft.routing.agents.len() {
                                let removed = self.chat.settings_draft.routing.agents.remove(index);
                                if removed.is_default {
                                    for agent in &mut self.chat.settings_draft.routing.agents {
                                        agent.is_default = false;
                                    }
                                }
                                self.chat.connection_test = None;
                                self.render_chat_full();
                                self.sync_settings_inputs();
                            }
                        }
                    }
                } else if id == "route_use" {
                    self.route_accept_suggestion(true);
                } else if id == "route_use_default" {
                    self.route_accept_suggestion(false);
                } else if let Some(tab_str) = id.strip_prefix("session_tab_close:") {
                    if let Ok(tab_id) = tab_str.parse::<u64>() {
                        self.request_close_tab(tab_id);
                    }
                } else if id == "tab_close_confirm" {
                    self.chat.close_confirm = false;
                    let tab_id = self.active_tab_id;
                    self.close_tab(tab_id);
                } else if id == "tab_close_cancel" {
                    self.chat.close_confirm = false;
                    self.render_chat_full();
                } else if let Some(tab_str) = id.strip_prefix("session_tab:") {
                    if let Ok(tab_id) = tab_str.parse::<u64>() {
                        self.switch_tab(tab_id);
                    }
                } else if let Some(id_str) = id.strip_prefix("term_show:") {
                    if let Ok(terminal_id) = id_str.parse::<u64>() {
                        self.background_terminal_control(
                            terminal_id,
                            BackgroundTerminalAction::Show,
                        );
                    }
                } else if let Some(id_str) = id.strip_prefix("term_kill:") {
                    if let Ok(terminal_id) = id_str.parse::<u64>() {
                        self.background_terminal_control(
                            terminal_id,
                            BackgroundTerminalAction::Kill,
                        );
                    }
                } else if let Some(id_str) = id.strip_prefix("term_close:") {
                    if let Ok(terminal_id) = id_str.parse::<u64>() {
                        self.background_terminal_control(
                            terminal_id,
                            BackgroundTerminalAction::Close,
                        );
                    }
                } else if let Some(idx_str) = id.strip_prefix("apply:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.start_apply_code(idx);
                    }
                } else if let Some(idx_str) = id.strip_prefix("diff:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.show_edited_diff(idx);
                    }
                } else if let Some(rest) = id.strip_prefix("undohunk:") {
                    if let Some((file_idx, hunk_idx)) = rest.split_once(':') {
                        if let (Ok(file_idx), Ok(hunk_idx)) =
                            (file_idx.parse::<usize>(), hunk_idx.parse::<usize>())
                        {
                            self.undo_agent_hunk(file_idx, hunk_idx);
                        }
                    }
                } else if let Some(rest) = id.strip_prefix("redohunk:") {
                    if let Some((file_idx, hunk_idx)) = rest.split_once(':') {
                        if let (Ok(file_idx), Ok(hunk_idx)) =
                            (file_idx.parse::<usize>(), hunk_idx.parse::<usize>())
                        {
                            self.redo_agent_hunk(file_idx, hunk_idx);
                        }
                    }
                } else if let Some(i_str) = id.strip_prefix("rmctx:") {
                    if let Ok(i) = i_str.parse::<usize>() {
                        self.chat.session.remove_attachment(i);
                        self.render_chat_full();
                    }
                } else if let Some(i_str) = id.strip_prefix("rmimg:") {
                    if let Ok(i) = i_str.parse::<usize>() {
                        self.chat.session.remove_image(i);
                        self.render_chat_full();
                    }
                } else if let Some(rest) = id.strip_prefix("openpath:") {
                    let mut parts = rest.splitn(3, ':');
                    if let (Some(line), Some(column), Some(path)) =
                        (parts.next(), parts.next(), parts.next())
                    {
                        if let (Ok(line), Ok(column)) = (line.parse::<u64>(), column.parse::<u64>())
                        {
                            self.rpc.notify(
                                "winc/openFile",
                                json!({
                                    "path": path,
                                    "line": line.max(1),
                                    "column": column.max(1),
                                    "view": "text"
                                }),
                            );
                        }
                    }
                } else if id == "prof_add" {
                    self.profile_add();
                } else if let Some(rest) = id.strip_prefix("prof_del:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.profile_delete(index);
                    }
                } else if let Some(rest) = id.strip_prefix("prof_activate:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.profile_activate(index);
                    }
                } else if let Some(rest) = id.strip_prefix("model_add:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.profile_model_add(index);
                    }
                } else if let Some(rest) = id.strip_prefix("model_del:") {
                    let mut parts = rest.splitn(2, ':');
                    if let (Some(p), Some(m)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.profile_model_delete(p, m);
                    }
                } else if let Some(rest) = id.strip_prefix("reasoning_add:") {
                    let mut parts = rest.splitn(2, ':');
                    if let (Some(p), Some(m)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.reasoning_level_add(p, m);
                    }
                } else if let Some(rest) = id.strip_prefix("reasoning_del:") {
                    let mut parts = rest.splitn(3, ':');
                    if let (Some(p), Some(m), Some(l)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.reasoning_level_delete(p, m, l);
                    }
                } else if let Some(rest) = id.strip_prefix("fetch_models:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.start_fetch_profile_models(index);
                    }
                } else if id == "model_picker_select_all" {
                    self.model_picker_toggle_all();
                } else if id == "model_picker_cancel" {
                    self.chat.model_picker = None;
                    self.chat.session.notice = None;
                    self.render_chat_full();
                } else if id == "model_picker_apply" {
                    self.apply_profile_model_picker();
                } else if let Some(config_id) = id.strip_prefix("acp_config_pick:") {
                    self.open_acp_option_picker(config_id);
                } else if id == "acp_option_cancel" {
                    self.chat.acp_option_picker = None;
                    self.render_chat_full();
                } else if let Some(index) = id.strip_prefix("acp_option_pick:") {
                    self.pick_acp_option(index);
                } else if id == "acp_session_cancel" {
                    self.chat.acp_session_picker = None;
                    self.render_chat_full();
                } else if let Some(index) = id.strip_prefix("acp_session_pick:") {
                    self.pick_acp_session(index);
                } else if id == "acp_session_refresh" {
                    self.refresh_acp_sessions();
                } else if id == "acp_session_more" {
                    self.load_more_acp_sessions();
                } else if let Some(tab_str) = id.strip_prefix("settings_tab:") {
                    if let Some(tab) = tab_str
                        .parse::<usize>()
                        .ok()
                        .and_then(crate::chat::SettingsTab::from_index)
                    {
                        self.chat.settings_tab = tab;
                        if tab.is_diagnostics() {
                            self.chat.log_view =
                                Some(crate::logging::read_log_tail(LOG_VIEW_MAX_CHARS));
                        }
                        self.render_chat_full();
                    }
                } else if let Some(name) = id.strip_prefix("insertcmd:") {
                    // Selecting any command only inserts it into the composer; sending stays an
                    // explicit action so arguments can be edited and no-arg commands can be reviewed.
                    let text = format!("/{name} ");
                    self.chat.session.show_help = false;
                    self.chat.session.draft = text.clone();
                    self.chat.session.slash_selected = 0;
                    self.chat.session.slash_closed = false;
                    self.set_chat_input(&text);
                    self.render_chat_full();
                    self.focus_chat_input();
                } else if let Some(prefix) = id.strip_prefix("acp_cmd_group:") {
                    if !busy {
                        self.open_acp_command_group(prefix);
                    }
                } else if let Some(index) = id.strip_prefix("acp_arg:") {
                    if !busy {
                        if let Ok(index) = index.parse::<usize>() {
                            self.apply_acp_argument_choice(index);
                        }
                    }
                } else if let Some(rest) = id.strip_prefix("acp_queue_remove:") {
                    if let Ok(item_id) = rest.parse::<u64>() {
                        self.acp_queue_remove(item_id);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_queue_stop_send:") {
                    if let Ok(item_id) = rest.parse::<u64>() {
                        self.acp_queue_stop_send(item_id);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_queue_send:") {
                    if let Ok(item_id) = rest.parse::<u64>() {
                        self.acp_queue_send_now(item_id);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_subagent_toggle:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.acp_subagent_toggle(index);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_subagent_stop:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.acp_subagent_stop(index);
                    }
                } else if let Some(idx_str) = id.strip_prefix("mention:") {
                    if let Ok(index) = idx_str.parse::<usize>() {
                        self.apply_mention_suggestion(index);
                    }
                } else if id == "help_close" {
                    self.chat.session.show_help = false;
                    self.render_chat_full();
                } else if let Some(conv_str) = id.strip_prefix("pinconv:") {
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.chat.session.toggle_pin_conversation(conv_id);
                        self.render_chat_full();
                    }
                } else if let Some(idx_str) = id.strip_prefix("pinmsg:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.chat.session.toggle_pin_message(idx);
                        self.render_chat_full();
                    }
                } else if let Some(idx_str) = id.strip_prefix("branch:") {
                    if !busy {
                        if let Ok(idx) = idx_str.parse::<usize>() {
                            self.branch_chat_at(idx);
                        }
                    }
                } else if let Some(idx_str) = id.strip_prefix("retry:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.retry_turn(idx);
                    }
                } else if let Some(idx_str) = id.strip_prefix("edit:") {
                    if !busy {
                        if let Ok(idx) = idx_str.parse::<usize>() {
                            if let Some(text) = self.edit_user_turn_for_composer(idx) {
                                self.chat.pending_apply_target = None;
                                self.chat.session.draft = text.clone();
                                self.set_chat_input(&text);
                                self.render_chat_full();
                                self.focus_chat_input();
                            }
                        }
                    }
                } else if let Some(conv_str) = id.strip_prefix("conv:") {
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.open_conversation_tab(conv_id);
                    }
                } else if let Some(conv_str) = id.strip_prefix("delconv:") {
                    if busy {
                        return;
                    }
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.chat.session.pending_delete = Some(conv_id);
                        self.render_chat_full();
                    }
                } else if let Some(conv_str) = id.strip_prefix("confirmdelconv:") {
                    if busy {
                        return;
                    }
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        if let Some(tab_id) = self.tab_id_for_conversation(conv_id) {
                            self.close_tab(tab_id);
                        }
                        self.chat.session.delete_conversation(conv_id);
                        self.chat.session.history_query.clear();
                        self.render_chat_full();
                    }
                } else if let Some(conv_str) = id.strip_prefix("rename:") {
                    if busy {
                        return;
                    }
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.show_rename_input(conv_id);
                    }
                }
            }
        }
    }

    /// Applies a work-mode selection from the mode menu, resetting per-mode turn state when changed.
    fn apply_work_mode_choice(&mut self, next: crate::chat::WorkMode) {
        if next == self.chat.work_mode {
            self.render_chat_full();
            return;
        }
        if self.active_acp_backend()
            && matches!(
                next,
                crate::chat::WorkMode::Plan | crate::chat::WorkMode::Goal
            )
        {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "Plan and Goal modes are only available for the default Agent backend."
                        .to_owned()
                }
                UiLocale::Zh => {
                    "Plan 和 Goal 模式仅适用于默认 Agent 后端。".to_owned()
                }
            });
            self.render_chat_full();
            return;
        }
        self.chat_reset_acp();
        self.clear_acp_queue();
        self.chat.work_mode = next;
        self.save_tabs_state();
        self.clear_background_terminals();
        self.chat.agent_always_allow.clear();
        self.chat.session.last_error = None;
        self.chat.session.notice = None;
        self.render_chat_full();
        if matches!(next, crate::chat::WorkMode::Agent) && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Approves the pending plan: switches to Agent mode and resumes the turn with execution.
    pub(super) fn approve_plan_review(&mut self) {
        let Some(review) = self.chat.session.take_pending_plan_review() else {
            return;
        };
        self.chat.work_mode = crate::chat::WorkMode::Agent;
        self.save_tabs_state();
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => "Plan approved — switched to Agent mode.".to_owned(),
            UiLocale::Zh => "计划已批准，已切换到 Agent 模式。".to_owned(),
        });
        // Detach the Plan rig worker before returning the tool result so it cannot continue with
        // stale Plan tool schemas; the restarted rig turn below uses Agent tools.
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        self.chat.rig_turn = None;
        self.append_agent_tool_result(
            &review.call_id,
            "Plan approved. You may now execute the plan.",
        );
        self.process_next_tool_call();
        self.restart_rig_turn_for_mode();
        self.render_chat_full();
    }

    /// Pauses the active conversation's goal; returns true when it transitioned to Paused.
    pub(in crate::host) fn pause_active_goal(&mut self) -> bool {
        let Some(mut goal) = self.chat.session.current_goal().cloned() else {
            return false;
        };
        if !goal.is_active() {
            return false;
        }
        goal.phase = GoalPhase::Paused;
        self.chat.session.set_goal(Some(goal));
        true
    }

    pub(super) fn pause_goal_action(&mut self) {
        if self.pause_active_goal() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Goal paused.".to_owned(),
                UiLocale::Zh => "目标已暂停。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    /// Resumes the current goal, switching to Goal mode and continuing when idle.
    pub(super) fn resume_goal(&mut self) {
        let Some(mut goal) = self.chat.session.current_goal().cloned() else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "No goal set. Use /goal <objective>.".to_owned(),
                UiLocale::Zh => "尚未设置目标。使用 /goal <目标> 创建。".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        if goal.phase == GoalPhase::Complete {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Goal is already complete.".to_owned(),
                UiLocale::Zh => "目标已完成。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        if let Some(max) = goal.max_rounds {
            if goal.rounds >= max {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!(
                        "Goal has reached its round limit ({}/{}). Use /goal max <N>, /goal max off, or /goal clear to continue.",
                        goal.rounds, max
                    ),
                    UiLocale::Zh => format!(
                        "目标已达到轮次上限（{}/{}）。请使用 /goal max <N>、/goal max off 或 /goal clear 后继续。",
                        goal.rounds, max
                    ),
                });
                self.render_chat_full();
                return;
            }
        }
        goal.phase = GoalPhase::Active;
        goal.blocker = None;
        self.chat.session.set_goal(Some(goal));
        if !self.chat.work_mode.is_goal() {
            self.chat.work_mode = crate::chat::WorkMode::Goal;
            self.save_tabs_state();
        }
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => "Goal resumed.".to_owned(),
            UiLocale::Zh => "目标已恢复。".to_owned(),
        });
        self.render_chat_full();
        self.maybe_continue_goal_turn();
    }

    pub(super) fn clear_goal(&mut self) {
        let cleared = self.chat.session.current_goal().is_some();
        self.chat.session.set_goal(None);
        self.chat.session.notice = Some(if cleared {
            match self.locale {
                UiLocale::En => "Goal cleared.".to_owned(),
                UiLocale::Zh => "目标已清除。".to_owned(),
            }
        } else {
            match self.locale {
                UiLocale::En => "No goal set. Use /goal <objective>.".to_owned(),
                UiLocale::Zh => "尚未设置目标。使用 /goal <目标> 创建。".to_owned(),
            }
        });
        self.render_chat_full();
    }

    /// Keeps planning: returns the pending plan to the model for revision.
    pub(super) fn keep_planning(&mut self) {
        let Some(review) = self.chat.session.take_pending_plan_review() else {
            return;
        };
        let live_turn = self.chat.session.streaming && self.chat.agent_turn_active;
        self.append_agent_tool_result(
            &review.call_id,
            "User asked to keep planning before execution. Revise the plan and call exit_plan_mode again.",
        );
        self.process_next_tool_call();
        if !live_turn {
            // Restored Plan review after restart: no live worker is awaiting the tool result.
            self.restart_rig_turn_for_mode();
        }
        self.render_chat_full();
    }

    pub(super) fn chat_action_recent(&mut self, id: &str) -> bool {
        let now = Instant::now();
        if let Some((prev, at)) = &self.chat.last_action {
            if prev == id && now.duration_since(*at) < Duration::from_millis(200) {
                return true;
            }
        }
        self.chat.last_action = Some((id.to_owned(), now));
        false
    }
}
