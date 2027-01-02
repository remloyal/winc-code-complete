use super::*;

impl Engine {
    pub(super) fn choose_history_file(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatChooseFile {
                    purpose: ChatChooseFilePurpose::ImportHistory,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/chooseFile",
            json!({
                "title": match self.locale {
                    UiLocale::En => "Import chat history JSON",
                    UiLocale::Zh => "导入聊天历史 JSON",
                },
                "extensions": ["json"],
                "multiple": false
            }),
        );
    }

    pub(super) fn branch_chat_at(&mut self, idx: usize) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return;
        }
        if self.chat.session.branch_from_message(idx).is_some() {
            self.chat_reset_acp();
            self.clear_acp_queue();
            self.clear_background_terminals();
            self.chat.agent_always_allow.clear();
            self.chat.history_mode = false;
            self.chat.settings_mode = false;
            self.set_chat_input("");
            self.render_chat_full();
            self.focus_chat_input();
        }
    }

    pub(super) fn show_rename_input(&mut self, conv_id: u64) {
        let Some(conv) = self
            .chat
            .session
            .conversations
            .iter()
            .find(|c| c.id == conv_id)
        else {
            return;
        };
        let current_title = conv.title.clone();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatRename { id: conv_id },
            },
        );
        let title = match self.locale {
            UiLocale::En => "Rename conversation",
            UiLocale::Zh => "重命名对话",
        };
        self.rpc.request(
            id,
            "winc/showInput",
            json!({ "title": title, "value": current_title }),
        );
    }

    /// Regenerates the last turn: works after a plain assistant reply, after an error with no
    /// assistant reply, and after partial tool calls (whole old tool batch is removed).
    pub(super) fn retry_last_turn(&mut self) {
        self.start_retry(None);
    }

    pub(super) fn retry_turn(&mut self, idx: usize) {
        self.start_retry(Some(idx));
    }

    fn start_retry(&mut self, assistant_idx: Option<usize>) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.acp_prompt_in_flight
            || self.chat.subagents_active()
        {
            return;
        }
        let Some(plan) = self.chat.session.plan_retry_turn(assistant_idx) else {
            return;
        };
        let acp_backend = crate::host::agent_backend::acp_backend_active(self);
        if !acp_backend
            && !self.validate_turn_model_support(plan.has_images, self.chat.work_mode.is_agent())
        {
            return;
        }
        let context = if plan.is_latest_user && self.chat.turn_expanded == plan.user_text {
            std::mem::take(&mut self.chat.turn_context)
        } else {
            Vec::new()
        };
        self.chat.session.apply_retry_turn_plan(&plan);
        self.chat.pending_route = None;
        self.chat.route_seq = self.chat.route_seq.wrapping_add(1);
        if acp_backend {
            // External ACP session still remembers the old exchange; start a fresh session so
            // the resent prompt isn't duplicated in the agent's context and truncated local
            // history matches the new session.
            self.prepare_acp_fresh_session_for_retry();
        }
        self.launch_prepared_turn(plan.user_text, context, None);
    }

    /// Loads a user message into the composer for editing. In ACP mode also resets the
    /// external session binding so sending the edited message does not replay it on top of
    /// the old (now-truncated) exchange in the external session.
    pub(in crate::host) fn edit_user_turn_for_composer(&mut self, idx: usize) -> Option<String> {
        if self.chat.session.streaming || self.chat.agent_turn_active || self.chat.acp_prompt_in_flight {
            return None;
        }
        let acp_backend = crate::host::agent_backend::acp_backend_active(self);
        let text = self.chat.session.edit_from_user(idx)?;
        if acp_backend {
            self.prepare_acp_fresh_session_for_retry();
        }
        Some(text)
    }
}
