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

    /// Removes the last plain assistant reply and asks the model again with the same history
    /// (and the attached context of that turn when still available).
    pub(super) fn retry_last_turn(&mut self) {
        let idx = self.chat.session.current().messages.len().checked_sub(1);
        if let Some(idx) = idx {
            self.retry_turn(idx);
        }
    }

    pub(super) fn retry_turn(&mut self, idx: usize) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return;
        }
        let Some(expanded) = self.chat.session.retry_from_assistant(idx) else {
            return;
        };
        let context = if self.chat.turn_expanded == expanded {
            std::mem::take(&mut self.chat.turn_context)
        } else {
            Vec::new()
        };
        self.chat.pending_apply_target = None;
        self.chat.turn_expanded = expanded;
        self.chat.turn_context = context;
        let cfg = ChatModelConfig::resolve(&self.config);
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        if self.chat.agent_mode {
            self.chat.agent_turn_active = true;
            self.chat.agent_steps = 0;
            self.chat.pending_tool_calls.clear();
            self.chat.agent_in_flight.clear();
            self.chat.pending_approval = None;
        } else {
            self.chat.agent_turn_active = false;
        }
        self.render_chat_full();
        self.dispatch_chat_model(seq, cfg);
    }
}
