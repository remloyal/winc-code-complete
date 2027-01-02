use super::*;

impl Engine {
    pub(in crate::host) fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.wrapping_add(1);
        id
    }

    /// Restores the saved open-tab layout after the plugin history has loaded. Tabs whose
    /// conversation no longer exists are dropped; an empty/invalid state keeps the default tab.
    pub(in crate::host) fn restore_tabs_state(&mut self) {
        let path = crate::chat::session::tabs_state_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(state) = serde_json::from_str::<StoredTabsState>(&text) else {
            log_warn!("ignoring invalid tab state file {}", path.display());
            return;
        };
        let mut valid: Vec<StoredTabState> = Vec::new();
        for tab in state.tabs {
            if tab.id == 0
                || valid
                    .iter()
                    .any(|existing| existing.id == tab.id || existing.conversation_id == tab.conversation_id)
            {
                continue;
            }
            if self
                .chat
                .session
                .conversations
                .iter()
                .any(|conversation| conversation.id == tab.conversation_id)
            {
                valid.push(tab);
            }
        }
        if valid.is_empty() {
            return;
        }
        let active_index = valid
            .iter()
            .position(|tab| tab.id == state.active_tab_id)
            .unwrap_or(valid.len() - 1);
        let active_id = valid[active_index].id;
        let active_conversation = valid[active_index].conversation_id;
        let active_mode = valid[active_index].work_mode;
        let active_draft = valid[active_index].draft.clone();
        let active_attached = valid[active_index]
            .attached
            .iter()
            .cloned()
            .map(StoredContextItem::into_item)
            .collect();
        let active_images = valid[active_index].attached_images.clone();
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState {
                draft: active_draft,
                attached: active_attached,
                attached_images: active_images,
                ..Default::default()
            });
        if !self.chat.session.activate_conversation(active_conversation) {
            return;
        }
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.work_mode = active_mode;
        self.active_tab_id = active_id;
        self.restore_delegated_tasks_for_conversation();
        self.restore_subagent_tasks_for_conversation();
        self.tab_order = valid.iter().map(|tab| tab.id).collect();
        self.tabs = valid
            .into_iter()
            .filter(|tab| tab.id != active_id)
            .map(|tab| OpenTab {
                id: tab.id,
                conversation_id: tab.conversation_id,
                tab: crate::chat::TabState {
                    work_mode: tab.work_mode,
                    ..Default::default()
                },
                ui: crate::chat::session::SessionUiState {
                    draft: tab.draft,
                    attached: tab
                        .attached
                        .into_iter()
                        .map(StoredContextItem::into_item)
                        .collect(),
                    attached_images: tab.attached_images,
                    ..Default::default()
                },
            })
            .collect();
        self.next_tab_id = self
            .tab_order
            .iter()
            .copied()
            .max()
            .unwrap_or(1)
            .wrapping_add(1)
            .max(2);
        log_debug!(
            "restored {} open tab(s), active={}",
            self.tab_order.len(),
            self.active_tab_id
        );
    }

    /// Persists the ordered open tabs, active tab and per-tab Chat/Agent mode.
    pub(crate) fn save_tabs_state(&self) {
        let mut tabs = Vec::new();
        for id in &self.tab_order {
            if *id == self.active_tab_id {
                tabs.push(StoredTabState {
                    id: *id,
                    conversation_id: self.chat.session.active_conversation_id(),
                    work_mode: self.chat.work_mode,
                    draft: self.chat.session.draft.clone(),
                    attached: self
                        .chat
                        .session
                        .attached
                        .iter()
                        .map(StoredContextItem::from_item)
                        .collect(),
                    attached_images: self.chat.session.attached_images.clone(),
                });
            } else if let Some(tab) = self.tabs.iter().find(|tab| tab.id == *id) {
                tabs.push(StoredTabState {
                    id: tab.id,
                    conversation_id: tab.conversation_id,
                    work_mode: tab.tab.work_mode,
                    draft: tab.ui.draft.clone(),
                    attached: tab
                        .ui
                        .attached
                        .iter()
                        .map(StoredContextItem::from_item)
                        .collect(),
                    attached_images: tab.ui.attached_images.clone(),
                });
            }
        }
        if tabs.is_empty() {
            return;
        }
        let state = StoredTabsState {
            tabs,
            active_tab_id: self.active_tab_id,
        };
        let path = crate::chat::session::tabs_state_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string(&state) {
            Ok(text) => {
                if let Err(err) = std::fs::write(&path, text) {
                    log_warn!("failed to save tab state {}: {}", path.display(), err);
                }
            }
            Err(err) => log_warn!("failed to serialize tab state: {}", err),
        }
    }

    pub(in crate::host) fn conversation_title(&self, conversation_id: u64) -> String {
        self.chat
            .session
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .map(|conversation| conversation.title.clone())
            .unwrap_or_else(|| "New chat".to_owned())
    }

    pub(in crate::host) fn capture_active_tab(&mut self) -> OpenTab {
        let id = self.active_tab_id;
        let conversation_id = self.chat.session.active_conversation_id();
        let ui = self.chat.session.take_ui_state();
        let tab = std::mem::take(&mut self.chat.tab);
        OpenTab {
            id,
            conversation_id,
            tab,
            ui,
        }
    }

    pub(in crate::host) fn load_active_tab(&mut self, tab: OpenTab) {
        self.chat.tab = tab.tab;
        self.chat.session.apply_ui_state(tab.ui);
        if !self.chat.session.activate_conversation(tab.conversation_id) {
            if self.chat.session.conversations.is_empty() {
                self.chat.session.push_empty_conversation();
            }
            self.chat.session.active = self
                .chat
                .session
                .active
                .min(self.chat.session.conversations.len().saturating_sub(1));
        }
        self.active_tab_id = tab.id;
        self.restore_delegated_tasks_for_conversation();
        self.restore_subagent_tasks_for_conversation();
    }

    pub(crate) fn tab_id_for_conversation(&self, conversation_id: u64) -> Option<u64> {
        if self.chat.session.active_conversation_id() == conversation_id {
            return Some(self.active_tab_id);
        }
        self.tabs
            .iter()
            .find(|tab| tab.conversation_id == conversation_id)
            .map(|tab| tab.id)
    }

    /// Finds the tab that owns a Winc terminal id (background command, terminal context or
    /// terminal-based ACP sign-in).
    pub(in crate::host) fn tab_id_owning_terminal(&self, terminal_id: u64) -> Option<u64> {
        let owns = |tab: &crate::chat::TabState| {
            tab.winc_terminal_id == Some(terminal_id)
                || tab.acp_auth_terminal == Some(terminal_id)
                || tab
                    .background_terminals
                    .iter()
                    .any(|(id, _)| *id == terminal_id)
        };
        if owns(&self.chat.tab) {
            Some(self.active_tab_id)
        } else {
            self.tabs
                .iter()
                .find(|tab| owns(&tab.tab))
                .map(|tab| tab.id)
        }
    }

    /// Applies `winc/terminalExited` to the owning tab, including terminal ACP sign-in retry.
    pub(crate) fn handle_winc_terminal_exited(
        &mut self,
        terminal_id: u64,
        code: Option<i64>,
        signal: Option<&str>,
    ) {
        if self.chat.winc_terminal_id == Some(terminal_id) {
            self.chat.winc_terminal_id = None;
            self.terminal_poll_at = None;
        }
        if self
            .chat
            .background_terminals
            .iter()
            .any(|(id, _)| *id == terminal_id)
        {
            let label = if let Some(code) = code {
                format!("exit {code}")
            } else if let Some(signal) = signal {
                format!("signal {signal}")
            } else {
                "exited".to_owned()
            };
            self.chat
                .background_terminal_exits
                .insert(terminal_id, label);
        }
        self.acp_terminal_exited(terminal_id, code, signal);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(in crate::host) fn current_tab_is_reusable(&self) -> bool {
        self.chat.session.current().messages.is_empty()
            && !self.chat.session.streaming
            && !self.chat.agent_turn_active
            && self.chat.acp.is_none()
            && self.chat.session.draft.trim().is_empty()
            && self.chat.session.attached.is_empty()
            && self.chat.session.attached_images.is_empty()
    }

    pub(in crate::host) fn clear_ui_modes(&mut self) {
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        self.chat.model_picker = None;
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.pending_models_profile = None;
        self.chat.connection_test = None;
        self.chat.log_view = None;
        self.chat.session.pending_delete = None;
        page::set_chat_search(false, String::new());
    }

    /// Agent backend effective for the active conversation (per-conversation override or global).
    pub(crate) fn active_agent_backend(&self) -> crate::config::AgentBackend {
        self.chat
            .session
            .current()
            .agent_backend
            .as_deref()
            .map(crate::config::AgentBackend::parse)
            .unwrap_or(self.config.agent_backend)
    }

    pub(crate) fn active_acp_backend(&self) -> bool {
        self.active_agent_backend() == crate::config::AgentBackend::Acp
    }

    /// ACP preset effective for the active conversation (per-conversation override or global).
    pub(crate) fn active_acp_agent(&self) -> String {
        self.chat
            .session
            .current()
            .acp_agent
            .as_deref()
            .map(crate::config::normalize_acp_agent_preset)
            .unwrap_or_else(|| crate::config::normalize_acp_agent_preset(&self.config.acp_agent))
    }

    /// Global plugin config with the active conversation's backend/ACP preset applied.
    pub(crate) fn active_acp_config(&self) -> PluginConfig {
        let mut config = self.config.clone();
        config.agent_backend = self.active_agent_backend();
        config.acp_agent = self.active_acp_agent();
        config
    }

    pub(crate) fn active_acp_label(&self) -> String {
        self.active_acp_config().acp_label()
    }

    pub(crate) fn active_acp_command_line(&self) -> Option<String> {
        self.active_acp_config().acp_command_line()
    }

    pub(in crate::host) fn active_agent_choice(&self) -> (crate::config::AgentBackend, String) {
        (self.active_agent_backend(), self.active_acp_agent())
    }

    pub(crate) fn set_active_agent_choice(
        &mut self,
        backend: crate::config::AgentBackend,
        acp_agent: &str,
    ) {
        let backend_name = match backend {
            crate::config::AgentBackend::Rig => "rig",
            crate::config::AgentBackend::Acp => "acp",
        };
        self.chat.session.set_current_agent_choice(
            Some(backend_name.to_owned()),
            Some(crate::config::normalize_acp_agent_preset(acp_agent)),
        );
    }

    /// Snapshots the current global agent defaults onto existing conversations so a later
    /// default change only affects new/selected conversations instead of unifying every tab.
    pub(crate) fn freeze_conversation_agents(&mut self, skip_conversation_id: Option<u64>) {
        let backend_name = match self.config.agent_backend {
            crate::config::AgentBackend::Rig => "rig",
            crate::config::AgentBackend::Acp => "acp",
        };
        let acp_agent = crate::config::normalize_acp_agent_preset(&self.config.acp_agent);
        let mut changed = false;
        for conversation in &mut self.chat.session.conversations {
            if skip_conversation_id == Some(conversation.id) {
                continue;
            }
            if conversation.agent_backend.is_none() {
                conversation.agent_backend = Some(backend_name.to_owned());
                changed = true;
            }
            if conversation.acp_agent.is_none() {
                conversation.acp_agent = Some(acp_agent.clone());
                changed = true;
            }
        }
        if changed {
            self.chat.session.save();
        }
    }

    pub(crate) fn session_tab_views(&self) -> Vec<page::SessionTabView> {
        let tab_title = |id: u64, title: String| {
            if title.trim() == "New chat" {
                format!("New chat #{id}")
            } else {
                title
            }
        };
        self.tab_order
            .iter()
            .filter_map(|id| {
                if *id == self.active_tab_id {
                    Some(page::SessionTabView {
                        id: *id,
                        title: tab_title(*id, self.chat.session.current().title.clone()),
                        active: true,
                        streaming: self.chat.session.streaming
                            || self.chat.agent_turn_active
                            || self.chat.acp_prewarm_seq.is_some(),
                        attention: self.chat.pending_approval.is_some()
                            || !self.chat.acp_permissions.is_empty(),
                    })
                } else {
                    self.tabs
                        .iter()
                        .find(|tab| tab.id == *id)
                        .map(|tab| page::SessionTabView {
                            id: *id,
                            title: tab_title(*id, self.conversation_title(tab.conversation_id)),
                            active: false,
                            streaming: tab.ui.streaming
                                || tab.tab.agent_turn_active
                                || tab.tab.acp_prewarm_seq.is_some(),
                            attention: tab.tab.pending_approval.is_some()
                                || !tab.tab.acp_permissions.is_empty(),
                        })
                }
            })
            .collect()
    }

    /// Switches the active session tab, preserving each tab's conversation, ACP process and
    /// in-flight streaming state.
    pub(crate) fn switch_tab(&mut self, tab_id: u64) {
        if tab_id == self.active_tab_id {
            return;
        }
        let Some(pos) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        let mut old = self.capture_active_tab();
        old.tab.close_confirm = false;
        let target = self.tabs.remove(pos);
        self.tabs.push(old);
        self.load_active_tab(target);
        self.chat.close_confirm = false;
        self.clear_ui_modes();
        self.chat.session.save();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.work_mode.is_agent() && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Routes an async event to `tab_id`, temporarily swapping a background tab into place when
    /// needed so existing handlers keep working; UI rendering stays suppressed while background.
    pub(crate) fn with_tab_event<F>(&mut self, tab_id: u64, render_after: bool, f: F) -> bool
    where
        F: FnOnce(&mut Self),
    {
        if tab_id == self.active_tab_id {
            f(self);
            return true;
        }
        let Some(pos) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return false;
        };
        let old_id = self.active_tab_id;
        let old_conv = self.chat.session.active_conversation_id();
        let old_ui = self.chat.session.take_ui_state();
        let old_tab = std::mem::take(&mut self.chat.tab);
        let target = self.tabs.remove(pos);
        self.chat.tab = target.tab;
        self.chat.session.apply_ui_state(target.ui);
        self.chat
            .session
            .activate_conversation(target.conversation_id);
        self.active_tab_id = target.id;
        let previous_background = self.background_dispatch;
        self.background_dispatch = true;
        f(self);
        let new_ui = self.chat.session.take_ui_state();
        let new_tab = std::mem::take(&mut self.chat.tab);
        self.tabs.push(OpenTab {
            id: target.id,
            conversation_id: target.conversation_id,
            tab: new_tab,
            ui: new_ui,
        });
        self.chat.session.apply_ui_state(old_ui);
        if !self.chat.session.activate_conversation(old_conv) {
            self.chat.session.active = self
                .chat
                .session
                .active
                .min(self.chat.session.conversations.len().saturating_sub(1));
        }
        self.chat.tab = old_tab;
        self.active_tab_id = old_id;
        self.background_dispatch = previous_background;
        self.sync_acp_view();
        if render_after && self.chat.open && !previous_background {
            self.render_chat_full();
        }
        true
    }

    pub(in crate::host) fn reuse_current_tab(
        &mut self,
        work_mode: crate::chat::WorkMode,
        title_reset: bool,
        agent_choice: Option<(crate::config::AgentBackend, String)>,
    ) {
        self.chat.abort_detached_tools();
        self.chat_reset_acp();
        self.clear_background_terminals();
        self.chat.agent_always_allow.clear();
        let usage = TokenUsage::default();
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState {
                usage,
                ..Default::default()
            });
        if title_reset {
            let conv = self.chat.session.current_mut();
            conv.title = "New chat".to_owned();
            conv.summary = None;
            conv.acp_session_id = None;
        }
        if let Some((backend, acp_agent)) = agent_choice {
            self.set_active_agent_choice(backend, &acp_agent);
        }
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.work_mode = work_mode;
        self.clear_ui_modes();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.work_mode.is_agent() && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Creates a new session tab with a fresh conversation. When `reuse_empty` is true, a
    /// completely untouched empty tab is reset instead (used by backend switching).
    pub(crate) fn open_new_chat_tab(&mut self, work_mode: crate::chat::WorkMode, reuse_empty: bool) {
        self.open_new_chat_tab_with_agent(work_mode, reuse_empty, None);
    }

    /// Like `open_new_chat_tab`, optionally applying an explicit agent backend/ACP preset to
    /// the new/reset conversation. Other tabs keep their own ACP agent and running session.
    pub(crate) fn open_new_chat_tab_with_agent(
        &mut self,
        work_mode: crate::chat::WorkMode,
        reuse_empty: bool,
        agent_choice: Option<(crate::config::AgentBackend, String)>,
    ) {
        let inherited = agent_choice.unwrap_or_else(|| self.active_agent_choice());
        if reuse_empty && self.current_tab_is_reusable() {
            self.reuse_current_tab(work_mode, true, Some(inherited));
            return;
        }
        let old = self.capture_active_tab();
        self.tabs.push(old);
        self.chat.session.new_conversation();
        self.set_active_agent_choice(inherited.0, &inherited.1);
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState::default());
        let id = self.alloc_tab_id();
        self.active_tab_id = id;
        self.tab_order.push(id);
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.work_mode = work_mode;
        self.clear_ui_modes();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.work_mode.is_agent() && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Opens a saved conversation in a tab (reusing an empty active tab when possible).
    pub(crate) fn open_conversation_tab(&mut self, conversation_id: u64) {
        if !self
            .chat
            .session
            .conversations
            .iter()
            .any(|conversation| conversation.id == conversation_id)
        {
            return;
        }
        if let Some(tab_id) = self.tab_id_for_conversation(conversation_id) {
            if tab_id == self.active_tab_id {
                self.clear_ui_modes();
                self.render_chat_full();
                if self.chat.open {
                    self.focus_chat_input();
                }
            } else {
                self.switch_tab(tab_id);
            }
            return;
        }
        let work_mode = self.chat.work_mode;
        if self.current_tab_is_reusable() {
            self.chat_reset_acp();
            self.clear_background_terminals();
            self.chat.agent_always_allow.clear();
            self.chat
                .session
                .apply_ui_state(crate::chat::session::SessionUiState::default());
            self.chat.session.activate_conversation(conversation_id);
            self.chat.tab = crate::chat::TabState::default();
            self.chat.tab.work_mode = work_mode;
            self.restore_delegated_tasks_for_conversation();
        self.restore_subagent_tasks_for_conversation();
            self.clear_ui_modes();
            self.save_tabs_state();
            self.sync_acp_view();
            self.render_chat_full();
            if self.chat.work_mode.is_agent() && self.active_acp_backend() {
                self.prewarm_acp();
            }
            return;
        }
        let old = self.capture_active_tab();
        self.tabs.push(old);
        let id = self.alloc_tab_id();
        self.active_tab_id = id;
        self.tab_order.push(id);
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.work_mode = work_mode;
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState::default());
        self.chat.session.activate_conversation(conversation_id);
        self.restore_delegated_tasks_for_conversation();
        self.restore_subagent_tasks_for_conversation();
        self.clear_ui_modes();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.work_mode.is_agent() && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    pub(in crate::host) fn stop_inactive_tab_resources(&mut self, tab: &mut OpenTab) {
        tab.tab.abort_detached_tools();
        if let Some(task) = tab.tab.task.take() {
            task.abort();
        }
        if let Some(acp) = tab.tab.acp.take() {
            crate::host::acp_panel::cleanup_terminals(acp.conn_id);
            acp.conn.stop(acp.session_id);
        }
        crate::host::agent_backend::cleanup_delegated_tab_state(&mut tab.tab);
        tab.tab.acp_permissions.clear();
        tab.tab.acp_pref_queue.clear();
        tab.tab.rig_turn = None;
        tab.tab.acp_resume_candidate = None;
        tab.tab.acp_prompt_blocks = None;
        tab.tab.acp_auth_retry = None;
        tab.tab.acp_prewarm_seq = None;
        tab.tab.acp_pending_prompt = None;
        tab.tab.acp_prompt_in_flight = false;
        tab.tab.acp_stop_sent_at = None;
        tab.tab.acp_stop_deadline = None;
        tab.tab.todo_items.clear();
        tab.tab.acp_plans.clear();
        tab.tab.acp_compaction = None;
        tab.tab.acp_deferred_load_seq = None;
        tab.ui.streaming = false;
        tab.ui.stream_buf.clear();
        let mut ids: Vec<u64> = tab
            .tab
            .background_terminals
            .drain(..)
            .map(|(id, _)| id)
            .collect();
        if let Some(id) = tab.tab.acp_auth_terminal.take() {
            ids.push(id);
        }
        tab.tab.background_terminal_exits.clear();
        for id in ids {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
    }

    pub(in crate::host) fn reset_active_tab_for_discard(&mut self) {
        self.chat.abort_detached_tools();
        self.cancel_delegated_acp_tasks();
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        if let Some(acp) = self.chat.acp.take() {
            crate::host::acp_panel::cleanup_terminals(acp.conn_id);
            acp.conn.stop(acp.session_id);
        }
        self.chat.acp_permissions.clear();
        self.chat.acp_pref_queue.clear();
        self.chat.close_confirm = false;
        self.chat.acp_resume_candidate = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_prewarm_seq = None;
        self.chat.acp_pending_prompt = None;
        self.chat.acp_prompt_in_flight = false;
        self.chat.acp_stop_sent_at = None;
        self.chat.acp_stop_deadline = None;
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.acp_deferred_load_seq = None;
        self.chat.agent_turn_active = false;
        self.chat.pending_approval = None;
        self.chat.agent_in_flight.clear();
        self.chat.pending_tool_calls.clear();
        self.chat.rig_turn = None;
        let mut ids: Vec<u64> = self
            .chat
            .background_terminals
            .drain(..)
            .map(|(id, _)| id)
            .collect();
        if let Some(id) = self.chat.acp_auth_terminal.take() {
            ids.push(id);
        }
        self.chat.background_terminal_exits.clear();
        for id in ids {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState::default());
        self.chat.tab = crate::chat::TabState::default();
        self.page_reset_acp_view();
    }

    pub(in crate::host) fn page_reset_acp_view(&mut self) {
        page::set_acp_view(None);
    }

    fn tab_state_has_active_work(tab: &crate::chat::TabState) -> bool {
        !tab.acp_queue.is_empty()
            || tab.acp_send_after_stop.is_some()
            || tab.acp_prewarm_seq.is_some()
            || tab.acp_prompt_in_flight
            || tab.agent_turn_active
            || tab.pending_approval.is_some()
            || !tab.acp_permissions.is_empty()
            || !tab.delegated_acp_handles.is_empty()
            || tab.acp_subagents.iter().any(crate::chat::AcpSubagent::active)
    }

    fn tab_has_active_work(&self, tab_id: u64) -> bool {
        if tab_id == self.active_tab_id {
            self.chat.session.streaming || Self::tab_state_has_active_work(&self.chat.tab)
        } else {
            self.tabs
                .iter()
                .find(|tab| tab.id == tab_id)
                .is_some_and(|tab| {
                    tab.ui.streaming || Self::tab_state_has_active_work(&tab.tab)
                })
        }
    }

    /// Closes a tab directly, or asks for confirmation when it still has running work.
    pub(crate) fn request_close_tab(&mut self, tab_id: u64) {
        if !self.tab_order.contains(&tab_id) {
            return;
        }
        if self.tab_has_active_work(tab_id) {
            if tab_id != self.active_tab_id {
                self.switch_tab(tab_id);
            }
            self.chat.close_confirm = true;
            self.render_chat_full();
            return;
        }
        self.close_tab(tab_id);
    }

    pub(crate) fn close_tab(&mut self, tab_id: u64) {
        if !self.tab_order.contains(&tab_id) {
            return;
        }
        self.chat.close_confirm = false;
        let Some(position) = self.tab_order.iter().position(|id| *id == tab_id) else {
            return;
        };
        if tab_id == self.active_tab_id {
            let work_mode = self.chat.work_mode;
            self.reset_active_tab_for_discard();
            self.pending.retain(|_, entry| entry.tab_id != tab_id);
            self.tab_order.remove(position);
            if self.tab_order.is_empty() {
                let new_id = self.alloc_tab_id();
                self.chat.session.apply_ui_state(Default::default());
                self.chat
                    .session
                    .activate_conversation(self.chat.session.current().id);
                self.chat.session.new_conversation();
                self.active_tab_id = new_id;
                self.tab_order.push(new_id);
                self.chat.tab = crate::chat::TabState::default();
                self.chat.tab.work_mode = work_mode;
            } else {
                let next_position = position.min(self.tab_order.len().saturating_sub(1));
                let next_id = self.tab_order[next_position];
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == next_id) {
                    let target = self.tabs.remove(index);
                    self.load_active_tab(target);
                }
            }
            self.save_tabs_state();
            self.sync_acp_view();
            self.render_chat_full();
            if self.chat.open && !self.chat.history_mode && !self.chat.settings_mode {
                self.focus_chat_input();
            }
            if !self.chat.history_mode
                && !self.chat.settings_mode
                && self.chat.work_mode.is_agent()
                && self.active_acp_backend()
            {
                self.prewarm_acp();
            }
        } else if let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) {
            let mut tab = self.tabs.remove(index);
            self.stop_inactive_tab_resources(&mut tab);
            self.pending.retain(|_, entry| entry.tab_id != tab_id);
            self.tab_order.retain(|id| *id != tab_id);
            self.save_tabs_state();
            self.render_chat_full();
        }
    }

    pub(crate) fn reset_all_acp(&mut self) {
        self.chat_reset_acp();
        self.chat.acp_queue.clear();
        self.chat.acp_send_after_stop = None;
        let mut owners = Vec::new();
        let mut auth_terminals = Vec::new();
        for tab in &mut self.tabs {
            tab.tab.acp_queue.clear();
            tab.tab.acp_send_after_stop = None;
            if let Some(task) = tab.tab.task.take() {
                task.abort();
            }
            if let Some(acp) = tab.tab.acp.take() {
                owners.push(acp.conn_id);
                acp.conn.stop(acp.session_id);
            }
            crate::host::agent_backend::cleanup_delegated_tab_state(&mut tab.tab);
            tab.tab.acp_permissions.clear();
            tab.tab.acp_pref_queue.clear();
            tab.tab.acp_resume_candidate = None;
            tab.tab.acp_prompt_blocks = None;
            tab.tab.acp_auth_retry = None;
            tab.tab.acp_prewarm_seq = None;
            tab.tab.acp_pending_prompt = None;
            tab.tab.acp_prompt_in_flight = false;
            tab.tab.acp_stop_sent_at = None;
            tab.tab.acp_stop_deadline = None;
            if let Some(id) = tab.tab.acp_auth_terminal.take() {
                auth_terminals.push(id);
            }
            tab.tab.todo_items.clear();
            tab.tab.acp_plans.clear();
            tab.tab.acp_compaction = None;
            tab.tab.acp_subagents.clear();
            tab.tab.acp_subagent_open = None;
            tab.tab.acp_deferred_load_seq = None;
            tab.tab.stream_seq = tab.tab.stream_seq.wrapping_add(1);
            tab.tab.agent_turn_active = false;
            tab.tab.pending_approval = None;
            tab.tab.agent_in_flight.clear();
            tab.tab.pending_tool_calls.clear();
            tab.ui.streaming = false;
            tab.ui.stream_buf.clear();
        }
        for owner in owners {
            crate::host::acp_panel::cleanup_terminals(owner);
        }
        for id in auth_terminals {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
    }

    pub(crate) fn clear_all_background_terminals(&mut self) {
        self.clear_background_terminals();
        let mut remaining = Vec::new();
        for tab in &mut self.tabs {
            let ids: Vec<u64> = tab
                .tab
                .background_terminals
                .drain(..)
                .map(|(id, _)| id)
                .collect();
            tab.tab.background_terminal_exits.clear();
            remaining.extend(ids);
        }
        for id in remaining {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
    }

    pub(crate) fn shutdown_all_tabs(&mut self) {
        self.chat.abort_detached_tools();
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        self.clear_all_background_terminals();
        self.chat_reset_acp();
        let mut owners = Vec::new();
        let mut auth_terminals = Vec::new();
        for tab in &mut self.tabs {
            tab.tab.abort_detached_tools();
            if let Some(task) = tab.tab.task.take() {
                task.abort();
            }
            if let Some(acp) = tab.tab.acp.take() {
                owners.push(acp.conn_id);
                acp.conn.stop(acp.session_id);
            }
            if let Some(id) = tab.tab.acp_auth_terminal.take() {
                auth_terminals.push(id);
            }
            crate::host::agent_backend::cleanup_delegated_tab_state(&mut tab.tab);
            tab.tab.acp_permissions.clear();
            tab.tab.acp_pref_queue.clear();
            tab.tab.acp_pending_prompt = None;
        }
        for owner in owners {
            crate::host::acp_panel::cleanup_terminals(owner);
        }
        for id in auth_terminals {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_tab_state_reads_legacy_agent_mode_and_saves_work_mode() {
        let legacy: StoredTabsState = serde_json::from_str(
            r#"{"tabs":[{"id":1,"conversation_id":1,"agent_mode":true}],"active_tab_id":1}"#,
        )
        .unwrap();
        assert_eq!(legacy.tabs[0].work_mode, crate::chat::WorkMode::Agent);
        let legacy_false: StoredTabsState = serde_json::from_str(
            r#"{"tabs":[{"id":1,"conversation_id":1,"agent_mode":false}],"active_tab_id":1}"#,
        )
        .unwrap();
        assert_eq!(legacy_false.tabs[0].work_mode, crate::chat::WorkMode::Chat);

        let saved = serde_json::to_string(&StoredTabState {
            id: 1,
            conversation_id: 1,
            work_mode: crate::chat::WorkMode::Plan,
            ..Default::default()
        })
        .unwrap();
        assert!(saved.contains("\"work_mode\":\"plan\""), "{saved}");
        assert!(!saved.contains("agent_mode"), "{saved}");
    }
}
