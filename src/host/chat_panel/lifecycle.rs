use super::*;

impl Engine {
    /// Appends streaming model reasoning (`WorkerEvent::ChatReasoning`) for the active turn.
    pub fn chat_reasoning_event(&mut self, seq: u64, text: String) {
        if seq != self.chat.stream_seq || !self.chat.session.streaming || text.is_empty() {
            return;
        }
        self.chat.stream_thought.push_str(&text);
        if self.chat.open {
            self.chat.dirty_full = true;
            if self.chat.flush_at.is_none() {
                self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
            }
        }
    }

    pub fn chat_worker_event(
        &mut self,
        seq: u64,
        delta: Option<String>,
        done: Option<Result<ChatTurnResult, String>>,
    ) {
        if seq != self.chat.stream_seq || !self.chat.session.streaming {
            return;
        }
        if let Some(text) = delta {
            self.chat.session.append_delta(&text);
            if self.chat.open {
                self.chat.dirty_stream = true;
                if self.chat.flush_at.is_none() {
                    self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
                }
            }
            return;
        }
        let Some(result) = done else {
            return;
        };
        self.chat.task = None;
        let turn_usage = match &result {
            Ok(turn) => turn.usage.clone(),
            Err(_) => None,
        };
        if let Some(usage) = &turn_usage {
            self.chat.session.record_usage(usage);
        }
        if self.chat.agent_turn_active {
            match result {
                Ok(turn) => {
                    let conv_id = self.chat.session.current().id;
                    let formatted = if turn.content.trim().is_empty() {
                        Err("Empty response from model".to_owned())
                    } else {
                        Ok(turn.content)
                    };
                    let ok = formatted.is_ok();
                    let before = self.chat.session.current().messages.len();
                    self.chat.session.finish_stream(formatted);
                    let thought = std::mem::take(&mut self.chat.stream_thought);
                    let duration = self
                        .chat
                        .turn_started_at
                        .take()
                        .map(|started| started.elapsed().as_millis() as u64);
                    self.chat.tool_batch_started_at = None;
                    if ok {
                        if self.chat.session.current().messages.len() > before {
                            self.chat.session.set_last_assistant_meta(&thought, duration);
                            if let Some(usage) = turn_usage {
                                self.chat.session.set_last_usage_with_model(
                                    usage,
                                    self.chat.stream_model.clone(),
                                );
                            }
                        }
                        if let Some(target) = self.chat.pending_apply_target.take() {
                            let msg_idx =
                                self.chat.session.current().messages.len().saturating_sub(1);
                            self.chat.apply_targets.insert((conv_id, msg_idx), target);
                        }
                    } else {
                        self.chat.pending_apply_target = None;
                    }
                    self.chat.agent_turn_active = false;
                    self.chat.pending_tool_calls.clear();
                    self.chat.agent_in_flight.clear();
                    self.chat.pending_approval = None;
                    self.chat.rig_turn = None;
                    self.render_chat_full();
                    if ok {
                        self.maybe_start_title_generation(conv_id);
                        self.maybe_continue_goal_turn();
                    }
                }
                Err(err) => {
                    let formatted = self.format_chat_error(&err);
                    self.finish_chat_error(formatted);
                }
            }
            return;
        }

        let conv_id = self.chat.session.current().id;
        let formatted = result
            .map(|turn| turn.content)
            .map_err(|e| self.format_chat_error(&e));
        let ok = formatted.is_ok();
        let before = self.chat.session.current().messages.len();
        self.chat.session.finish_stream(formatted);
        let thought = std::mem::take(&mut self.chat.stream_thought);
        let duration = self
            .chat
            .turn_started_at
            .take()
            .map(|started| started.elapsed().as_millis() as u64);
        self.chat.tool_batch_started_at = None;
        if ok {
            if self.chat.session.current().messages.len() > before {
                self.chat.session.set_last_assistant_meta(&thought, duration);
                if let Some(usage) = turn_usage {
                    self.chat
                        .session
                        .set_last_usage_with_model(usage, self.chat.stream_model.clone());
                }
            }
            if let Some(target) = self.chat.pending_apply_target.take() {
                let msg_idx = self.chat.session.current().messages.len().saturating_sub(1);
                self.chat.apply_targets.insert((conv_id, msg_idx), target);
            }
        } else {
            self.chat.pending_apply_target = None;
        }
        self.chat.rig_turn = None;
        self.render_chat_full();
        if ok {
            self.maybe_start_title_generation(conv_id);
        }
    }

    pub(super) fn maybe_start_title_generation(&mut self, conv_id: u64) {
        if !self.config.auto_title {
            return;
        }
        if self.chat.work_mode.is_agent() && self.active_acp_backend() {
            return;
        }
        let Some((old_title, first_user)) = self
            .chat
            .session
            .conversations
            .iter()
            .find(|conv| conv.id == conv_id)
            .and_then(|conv| {
                let mut users = conv
                    .messages
                    .iter()
                    .filter(|message| message.role == "user");
                let first = users.next()?;
                if users.next().is_some() {
                    return None;
                }
                Some((conv.title.clone(), first.content.clone()))
            })
        else {
            return;
        };
        if old_title != crate::chat::session::title_from_user_text(&first_user) {
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
            return;
        }
        let messages = crate::chat::title::build_title_messages(&first_user);
        self.chat.title_generation = self.chat.title_generation.wrapping_add(1);
        let generation = self.chat.title_generation;
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatTitleGetSecret {
                            conversation_id: conv_id,
                            generation,
                            old_title,
                            cfg,
                            messages,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => {
                self.spawn_title_task(conv_id, generation, old_title, cfg, String::new(), messages)
            }
        }
    }

    pub(super) fn spawn_title_task(
        &mut self,
        conversation_id: u64,
        generation: u64,
        old_title: String,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = client
                .generate_title(&cfg, &key, &messages)
                .await
                .map_err(|e| format!("{}: {}", e.short_label(), e.detail()));
            let _ = tx.send(WorkerEvent::ChatTitle {
                tab_id,
                conversation_id,
                generation,
                old_title,
                result,
            });
        });
    }

    pub(in crate::host) fn chat_title_event(
        &mut self,
        conversation_id: u64,
        generation: u64,
        old_title: String,
        result: Result<String, String>,
    ) {
        if generation != self.chat.title_generation {
            return;
        }
        if let Ok(raw) = result {
            if let Some(title) = crate::chat::title::clean_title(&raw) {
                if self
                    .chat
                    .session
                    .set_generated_title(conversation_id, &old_title, &title)
                    && self.chat.open
                {
                    self.render_chat_full();
                }
            }
        }
    }

    pub fn chat_next_wake_deadline(&self) -> Option<Instant> {
        match (self.chat.flush_at, self.chat.acp_stop_deadline) {
            (Some(flush), Some(stop)) => Some(flush.min(stop)),
            (flush, stop) => flush.or(stop),
        }
    }

    pub fn chat_on_timer_tick(&mut self) {
        let now = Instant::now();
        if let Some(deadline) = self.chat.acp_stop_deadline {
            if now >= deadline {
                self.chat.acp_stop_deadline = None;
                self.acp_stop_watchdog();
            }
        }
        let Some(due) = self.chat.flush_at else {
            return;
        };
        if now < due {
            return;
        }
        self.chat.flush_at = None;
        self.flush_chat();
    }

    pub fn chat_on_settings_changed(&mut self) {
        self.chat.mcp_prompt_lookup = None;
        self.refresh_chat_commands();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(super) fn refresh_chat_commands(&mut self) {
        let loaded = commands::load_commands(self.workspace_root.as_deref());
        self.chat.session.custom_command_entries = loaded
            .iter()
            .map(|command| (command.name.clone(), command.description.clone()))
            .collect();
        self.chat.session.custom_commands =
            loaded.into_iter().map(|command| command.name).collect();
    }

    /// Summary and detail shown in the approval card, including queued ACP permissions.
    fn chat_approval_args(&self) -> Option<(String, String)> {
        if let Some(pending) = self.chat.acp_permissions.first() {
            let more = self.chat.acp_permissions.len() - 1;
            let summary = if more > 0 {
                match self.locale {
                    UiLocale::En => format!("{} (+{more} more pending)", pending.summary),
                    UiLocale::Zh => format!("{}（另有 {more} 个等待审批）", pending.summary),
                }
            } else {
                pending.summary.clone()
            };
            Some((summary, pending.detail.clone()))
        } else {
            self.chat.pending_approval.as_ref().map(|p| {
                let detail = self.agent_approval_details(&p.call.name, &p.args);
                (p.summary.clone(), detail)
            })
        }
    }

    pub(in crate::host) fn render_chat_full(&mut self) {
        if self.background_dispatch {
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        let label = if self.chat.work_mode.is_agent()
            && self.active_acp_backend()
        {
            format!("ACP · {}", self.active_acp_label())
        } else {
            format!("{}/{}", cfg.provider.as_str(), cfg.model)
        };
        let approval_args = self.chat_approval_args();
        let pending = approval_args
            .as_ref()
            .map(|(s, a)| (s.as_str(), a.as_str()));
        let approval_policy = if self.chat.work_mode.is_agent()
            && self.active_acp_backend()
        {
            None
        } else {
            Some(approval_policy_name(self.config.approval_policy))
        };
        let settings_draft = if self.chat.settings_mode {
            Some(&self.chat.settings_draft)
        } else {
            None
        };
        if !self.chat.settings_mode {
            self.chat.connection_test = None;
        }
        let connection_test = self.chat.connection_test.as_ref();
        let pricing_overrides = crate::chat::cost::load_pricing_overrides(
            self.workspace_root
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new("")),
        );
        let acp_menu = self.acp_menu_view();
        let mcp_servers = self.mcp_server_views();
        let acp_agent_mode =
            self.chat.work_mode.is_agent() && self.active_acp_backend();
        let logs_tab = self.chat.settings_mode && self.chat.settings_tab.is_diagnostics();
        if logs_tab && self.chat.log_view.is_none() {
            self.chat.log_view = Some(crate::logging::read_log_tail(LOG_VIEW_MAX_CHARS));
        }
        let log_path = crate::logging::log_file_path()
            .to_string_lossy()
            .into_owned();
        let log_text = if logs_tab {
            self.chat.log_view.as_deref()
        } else {
            None
        };
        let session_tabs = self.session_tab_views();
        let reasoning_levels = if acp_agent_mode {
            Vec::new()
        } else {
            self.active_reasoning_levels()
        };
        let reasoning_effort = self.chat.reasoning_effort.as_deref().filter(|effort| {
            reasoning_levels
                .iter()
                .any(|level| level.api_value == *effort)
        });
        let (quick_models, quick_model_index) = if acp_agent_mode {
            (Vec::new(), 0)
        } else {
            self.quick_model_state()
        };
        let close_confirm_title = self.chat.close_confirm.then(|| {
            let title = self.chat.session.current().title.trim();
            if title.is_empty() {
                "New chat".to_owned()
            } else {
                title.to_owned()
            }
        });
        let opts = page::ChatViewOptions {
            model_label: &label,
            locale: self.locale,
            history_mode: self.chat.history_mode,
            settings_mode: self.chat.settings_mode,
            work_mode: self.chat.work_mode,
            mode_menu_open: self.chat.mode_menu_open,
            acp_backend: self.active_acp_backend(),
            concise_chat: self.config.concise_chat,
            pending_approval: pending,
            pending_plan_review: self
                .chat
                .session
                .current()
                .pending_plan_review
                .as_ref()
                .map(|review| review.plan.as_str()),
            goal: self.chat.session.current().goal.as_ref(),
            tab_close_confirm: close_confirm_title.as_deref(),
            edited_paths: &self.chat.edited_paths,
            settings_draft,
            settings_tab: self.chat.settings_tab,
            session_tabs: &session_tabs,
            log_path: Some(&log_path),
            log_text,
            model_picker: self.chat.model_picker.as_ref(),
            acp_option_picker: self.chat.acp_option_picker.as_ref(),
            acp_session_picker: self.chat.acp_session_picker.as_ref(),
            acp_queue: &self.chat.acp_queue,
            acp_subagents: &self.chat.acp_subagents,
            acp_subagent_open: self.chat.acp_subagent_open,
            delegated_acp: &self.chat.delegated_acp,
            pending_route: self.chat.pending_route.as_ref(),
            has_overrides: self
                .panel_settings
                .as_ref()
                .is_some_and(|saved| !saved.is_empty()),
            api_key_present: self.api_key.is_some(),
            approval_policy,
            quick_models: &quick_models,
            quick_model_index,
            reasoning_levels: &reasoning_levels,
            reasoning_effort,
            stream_thought: &self.chat.stream_thought,
            connection_test,
            todo_items: &self.chat.todo_items,
            acp_compaction: self.chat.acp_compaction.as_ref(),
            background_terminals: &self.chat.background_terminals,
            background_terminal_exits: &self.chat.background_terminal_exits,
            mcp_servers: &mcp_servers,
            pricing_overrides: &pricing_overrides,
            acp_menu: Some(&acp_menu),
            workspace_root: self.workspace_root.as_deref(),
            context_window_override: self.config.context_window,
            tool_details_open: &self.chat.tool_details_open,
            mcp_browser: &self.mcp_browser,
            agent_subagent_tasks: &self.chat.subagent_tasks,
        };
        let nodes = page::build_nodes(&self.chat.session, &opts);
        self.sync_pictures_before_render();
        self.rpc.notify(
            "winc/render",
            json!({ "page": page::PAGE_ID, "nodes": nodes }),
        );
        self.sync_pictures_after_render();
        self.chat.session.slash_keys_declared =
            page::slash_keys_active(&self.chat.session, self.locale);
        self.chat.dirty_full = false;
        self.chat.dirty_stream = false;
        self.chat.flush_at = None;
    }

    /// Updates only the composer input node when slash keyboard keys become active/inactive.
    pub(super) fn sync_slash_input_keys(&mut self) {
        if !self.chat.open {
            return;
        }
        let active = page::slash_keys_active(&self.chat.session, self.locale);
        if active == self.chat.session.slash_keys_declared {
            return;
        }
        self.chat.session.slash_keys_declared = active;
        if self.background_dispatch {
            return;
        }
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::INPUT_ID,
                "node": page::composer_input_node(&self.chat.session, self.locale),
            }),
        );
    }

    /// Re-renders only the message list (`chat_root`) so typing in the search box does not
    /// replace or blur the focused input.
    pub(super) fn render_chat_root_update(&mut self) {
        if self.background_dispatch {
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        let label = if self.chat.work_mode.is_agent()
            && self.active_acp_backend()
        {
            format!("ACP · {}", self.active_acp_label())
        } else {
            format!("{}/{}", cfg.provider.as_str(), cfg.model)
        };
        let approval_args = self.chat_approval_args();
        let pending = approval_args
            .as_ref()
            .map(|(s, a)| (s.as_str(), a.as_str()));
        let pricing_overrides = crate::chat::cost::load_pricing_overrides(
            self.workspace_root
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new("")),
        );
        let node = page::chat_root_node(
            &self.chat.session,
            self.locale,
            self.chat.work_mode,
            self.config.concise_chat,
            pending,
            self.chat
                .session
                .current()
                .pending_plan_review
                .as_ref()
                .map(|review| review.plan.as_str()),
            self.chat.session.current().goal.as_ref(),
            &self.chat.edited_paths,
            &self.chat.todo_items,
            self.chat.acp_compaction.as_ref(),
            &self.chat.background_terminals,
            &self.chat.background_terminal_exits,
            &self.chat.acp_subagents,
            self.chat.acp_subagent_open,
            &label,
            &pricing_overrides,
            &self.chat.tool_details_open,
        );
        self.sync_pictures_before_render();
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::CHAT_ROOT_ID,
                "node": node
            }),
        );
        self.sync_pictures_after_render();
    }

    pub(super) fn flush_chat(&mut self) {
        if self.chat.dirty_full {
            self.render_chat_full();
            return;
        }
        if self.chat.dirty_stream && self.chat.session.streaming && self.chat.open {
            self.rpc.notify(
                "winc/update",
                json!({
                    "page": page::PAGE_ID,
                    "id": page::STREAM_NODE_ID,
                    "node": page::stream_markdown_node(&self.chat.session.stream_buf)
                }),
            );
        }
        self.chat.dirty_stream = false;
    }

    pub(in crate::host) fn set_chat_input(&self, value: &str) {
        self.rpc.notify(
            "winc/setInput",
            json!({ "page": page::PAGE_ID, "id": page::INPUT_ID, "value": value }),
        );
    }

    pub(super) fn set_page_input(&self, id: &str, value: &str) {
        if !self.chat.open || !self.chat.settings_mode {
            return;
        }
        self.rpc.notify(
            "winc/setInput",
            json!({ "page": page::PAGE_ID, "id": id, "value": value }),
        );
    }

    /// Winc keeps the current text of existing page input ids across renders. After the plugin
    /// changes the draft programmatically (metadata backfill, reset, row/profile removal), push
    /// the draft values back into any visible input fields so they do not display stale text.
    pub(super) fn sync_settings_inputs(&self) {
        if !self.chat.open || !self.chat.settings_mode {
            return;
        }
        let draft = &self.chat.settings_draft;
        for (p_index, profile) in draft.profiles.iter().enumerate() {
            self.set_page_input(&format!("prof:{p_index}:name"), &profile.name);
            self.set_page_input(&format!("prof:{p_index}:base_url"), &profile.base_url);
            for (m_index, model) in profile.models.iter().enumerate() {
                self.set_page_input(&format!("model:{p_index}:{m_index}:id"), &model.id);
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:name"),
                    &model.display_name,
                );
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:ctx"),
                    &model.context_window.to_string(),
                );
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:max"),
                    &model.max_output_tokens.to_string(),
                );
                for (level_index, level) in model.reasoning_levels.iter().enumerate() {
                    self.set_page_input(
                        &format!("model:{p_index}:{m_index}:api:{level_index}"),
                        &level.api_value,
                    );
                }
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:params"),
                    &crate::chat::panel_settings::format_tag_list(&model.supported_parameters),
                );
            }
        }
        for (id, value) in [
            ("set_rules_file", draft.rules_file.as_str()),
            ("set_acp_command", draft.acp_command.as_str()),
            ("set_acp_init_command", draft.acp_init_command.as_str()),
            ("set_acp_system_prompt", draft.acp_system_prompt.as_str()),
            ("set_prompt_cache_key", draft.prompt_cache_key.as_str()),
            ("set_embedding_model", draft.embedding_model.as_str()),
            ("set_embedding_base_url", draft.embedding_base_url.as_str()),
            ("set_config_file", draft.config_file.as_str()),
            ("set_debounce_ms", draft.debounce_ms.as_str()),
            ("set_candidates", draft.candidates.as_str()),
            ("set_context_window", draft.context_window.as_str()),
            ("set_disabled_languages", draft.disabled_languages.as_str()),
            ("set_always_allow_tools", draft.always_allow_tools.as_str()),
        ] {
            self.set_page_input(id, value);
        }
        for (index, agent) in draft.routing.agents.iter().enumerate() {
            self.set_page_input(
                &format!("routing_agent_label:{index}"),
                agent.label.as_deref().unwrap_or(""),
            );
            self.set_page_input(
                &format!("routing_agent_roles:{index}"),
                &crate::chat::routing::join_roles(&agent.roles),
            );
            self.set_page_input(
                &format!("routing_agent_command:{index}"),
                agent.command.as_deref().unwrap_or(""),
            );
            self.set_page_input(
                &format!("routing_agent_init:{index}"),
                agent.init_command.as_deref().unwrap_or(""),
            );
            self.set_page_input(
                &format!("routing_agent_model:{index}"),
                agent.model.as_deref().unwrap_or(""),
            );
            self.set_page_input(
                &format!("routing_agent_mode:{index}"),
                agent.mode.as_deref().unwrap_or(""),
            );
            let options_text = if agent.config_options.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&agent.config_options).unwrap_or_default()
            };
            self.set_page_input(&format!("routing_agent_options:{index}"), &options_text);
        }
    }

    pub(in crate::host) fn focus_chat_input(&mut self) {
        self.focus_page_input(page::INPUT_ID);
    }

    pub(super) fn focus_page_input(&mut self, input_id: &str) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            id,
            "winc/focus",
            json!({ "page": page::PAGE_ID, "id": input_id, "at": "end" }),
        );
    }

    pub(super) fn show_chat_page(&mut self, focus: bool) {
        if self.chat.open {
            return;
        }
        if !self.capabilities.show_page_supported {
            // Winc 0.4.0 has no `winc/showPage`: the action still attaches context / starts the
            // turn, but the user has to open the panel from the tab bar button.
            self.rpc.show_notice(match self.locale {
                UiLocale::En => "Open the panel with the chat button on the tab bar.",
                UiLocale::Zh => "请点击标签栏的对话按钮打开面板。",
            });
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatShowPage,
            },
        );
        self.rpc.request(
            id,
            "winc/showPage",
            json!({ "page": page::PAGE_ID, "focus": focus }),
        );
    }
}
