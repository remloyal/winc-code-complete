use super::*;

impl Engine {
    /// Re-sends the ACP prompt that failed with an auth error once sign-in succeeds.
    pub(in crate::host) fn retry_acp_after_auth(&mut self, blocks: Vec<Value>) -> bool {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || !self.chat.work_mode.is_agent()
            || !self.active_acp_backend()
        {
            self.chat.acp_auth_retry = Some(blocks);
            return false;
        }
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        self.chat.agent_turn_active = false;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.acp_permissions.clear();
        self.chat.acp_pref_queue.clear();
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        log_debug!("acp auth retry seq={}", seq);
        self.start_acp_prompt(seq, blocks)
    }

    pub(super) fn acp_setup_failed(&mut self, is_prompt: bool, message: String) {
        if is_prompt {
            self.chat.acp_prompt_blocks = None;
            self.chat.acp_pending_prompt = None;
            self.finish_chat_error(message);
        } else {
            self.chat.acp_prewarm_seq = None;
            let pending = self.chat.acp_pending_prompt.take();
            self.acp_pause_queue();
            if pending.is_some_and(|(pseq, _)| {
                pseq == self.chat.stream_seq && self.chat.session.streaming
            }) {
                self.finish_chat_error(message);
                return;
            }
            self.chat.session.notice = Some(message);
            if self.chat.open {
                self.render_chat_full();
            }
        }
    }

    pub(in crate::host) fn send_acp_prompt_on_session(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
        let Some((session_id, conn, capabilities)) = self.chat.acp.as_ref().and_then(|rt| {
            rt.session_id
                .as_ref()
                .map(|session_id| (session_id.clone(), rt.conn.clone(), rt.capabilities.clone()))
        }) else {
            return false;
        };
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.thought.clear();
        }
        self.sync_acp_view();
        let blocks = filter_acp_prompt_blocks(blocks, &capabilities);
        self.chat.acp_prompt_in_flight = true;
        self.chat.acp_prompt_seq = seq;
        self.chat.acp_stop_sent_at = None;
        self.chat.acp_stop_deadline = None;
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let result = conn.request(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": blocks }),
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::PromptDone { seq, result },
            });
        });
        true
    }

    /// Connects to the configured ACP agent and creates a session before the first prompt so
    /// model/mode/configOptions are available in the composer.
    pub(in crate::host) fn prewarm_acp(&mut self) {
        if !(self.chat.work_mode.is_agent() && self.active_acp_backend()) {
            return;
        }
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.acp_prewarm_seq.is_some()
        {
            return;
        }
        if self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.session_id.is_some())
            || (self.active_acp_command_line().is_none()
                && self.active_acp_agent() == "custom")
        {
            return;
        }
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        log_debug!("acp prewarm start seq={}", seq);
        self.chat.acp_prewarm_seq = Some(seq);
        if !self.spawn_acp_session_setup(seq, None) {
            self.chat.acp_prewarm_seq = None;
        }
    }

    /// Sends a prompt to the ACP agent, starting it (and a new session) on first use.
    pub(in crate::host) fn start_acp_prompt(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
        self.chat.acp_prompt_blocks = Some(blocks.clone());
        self.chat.acp_auth_retry = None;
        if self.chat.acp_prewarm_seq.is_some() {
            self.chat.acp_pending_prompt = Some((seq, blocks));
            self.chat.session.notice =
                Some(self.acp_text("Connecting to the ACP agent…", "正在连接 ACP agent…"));
            self.render_chat_full();
            return true;
        }
        if self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.session_id.is_some())
        {
            if self.send_acp_prompt_on_session(seq, blocks) {
                return true;
            }
            self.chat.acp_prompt_blocks = None;
            let message =
                self.acp_text("No ACP session is available.", "当前没有可用的 ACP 会话。");
            self.finish_chat_error(message);
            return false;
        }
        let started = self.spawn_acp_session_setup(seq, Some(blocks));
        if started {
            self.chat.acp_prompt_in_flight = true;
            self.chat.acp_prompt_seq = seq;
            self.chat.acp_stop_sent_at = None;
            self.chat.acp_stop_deadline = None;
        }
        started
    }

    /// Builds a resume candidate from the ACP session id persisted on the current conversation,
    /// used when reopening a history conversation or after a plugin restart.
    pub(super) fn stored_resume_candidate(&self) -> Option<crate::chat::AcpResumeCandidate> {
        let session_id = self
            .chat
            .session
            .current()
            .acp_session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())?
            .to_owned();
        Some(crate::chat::AcpResumeCandidate {
            session_id,
            modes: None,
            config_options: Vec::new(),
            auth_methods: self
                .chat
                .acp
                .as_ref()
                .map(|rt| rt.auth_methods.clone())
                .unwrap_or_default(),
        })
    }
}
