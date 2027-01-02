use super::*;

impl Engine {
    /// Clears the current ACP session binding and prompt/queue state so a retry starts a fresh
    /// `session/new` on the existing connection without duplicating context in the agent.
    pub(in crate::host) fn prepare_acp_fresh_session_for_retry(&mut self) {
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.session_id = None;
            rt.modes = None;
            rt.usage = None;
            rt.thought.clear();
            rt.reopen_backup = None;
        }
        self.acp_clear_turn_state();
        self.chat.acp_deferred_load_seq = None;
        self.chat.acp_resume_candidate = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_subagents.clear();
        self.chat.acp_subagent_open = None;
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.todo_items.clear();
        self.chat.acp_queue.clear();
        self.chat.acp_send_after_stop = None;
        self.chat.session.set_current_acp_session_id(None);
        self.chat.session.save();
        self.sync_acp_view();
    }

    /// Clears the active session state after its `session/close`/`session/delete` succeeds.
    pub(in crate::host) fn acp_clear_current_session(&mut self) {
        self.chat.session.set_current_acp_session_id(None);
        self.chat.acp_session_picker = None;
        self.chat.acp_menu_state = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.session_id = None;
            rt.modes = None;
            rt.config_options.clear();
            rt.commands.clear();
            rt.thought.clear();
            rt.usage = None;
            rt.reopen_backup = None;
        }
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.acp_deferred_load_seq = None;
        self.chat.acp_resume_candidate = None;
        self.acp_clear_turn_state();
    }

    pub(super) fn acp_capture_resume_candidate(&mut self) {
        let Some(rt) = self.chat.acp.as_ref() else {
            return;
        };
        let Some(session_id) = rt
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            return;
        };
        self.chat.acp_resume_candidate = Some(crate::chat::AcpResumeCandidate {
            session_id,
            modes: rt.modes.clone(),
            config_options: rt.config_options.clone(),
            auth_methods: rt.auth_methods.clone(),
        });
    }

    pub(super) fn acp_list_done(
        &mut self,
        result: Result<(Vec<crate::acp::ListedSession>, Option<String>), AcpError>,
        append: bool,
        quiet: bool,
    ) {
        match result {
            Ok((mut sessions, next)) => {
                if !self.chat.acp_include_archived_sessions {
                    sessions.retain(|session| !session.archived);
                }
                log_debug!(
                    "acp session/list: {} session(s), next={:?}",
                    sessions.len(),
                    next
                );
                if let Some(rt) = self.chat.acp.as_mut() {
                    if append {
                        for session in sessions {
                            if let Some(existing) =
                                rt.sessions.iter_mut().find(|item| item.id == session.id)
                            {
                                *existing = session;
                            } else {
                                rt.sessions.push(session);
                            }
                        }
                    } else {
                        rt.sessions = sessions;
                    }
                    rt.sessions_next = next;
                }
                let total = self.chat.acp.as_ref().map_or(0, |rt| rt.sessions.len());
                if let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone()) {
                    self.acp_sync_listed_title(&session_id);
                }
                if !quiet {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => format!("Loaded {total} ACP session(s)."),
                        UiLocale::Zh => format!("已加载 {total} 个 ACP 会话。"),
                    });
                }
            }
            Err(err) => {
                if quiet {
                    log_debug!("acp session/list refresh failed ({}): {}", err.code, err.message);
                } else {
                    self.acp_control_failed("session/list", &err);
                }
            }
        }
        self.sync_acp_view();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Applies a `session/list` title to the current conversation when the user has not locked
    /// the title with a manual rename.
    pub(super) fn acp_sync_listed_title(&mut self, session_id: &str) {
        let title = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| rt.sessions.iter().find(|item| item.id == session_id))
            .and_then(|item| item.title.clone());
        if let Some(title) = title {
            let conv_id = self.chat.session.current().id;
            self.chat.session.set_session_title(conv_id, &title);
        }
    }

    /// Sends `session/set_title` for the active ACP session on a background thread when the
    /// agent advertises `sessionCapabilities.title`. No-op without an active session or title.
    pub(in crate::host) fn acp_sync_session_title(&mut self, title: &str) {
        let Some((conn, session_id, capabilities)) = self.chat.acp.as_ref().and_then(|rt| {
            rt.session_id.as_ref().map(|session_id| {
                (
                    rt.conn.clone(),
                    session_id.clone(),
                    rt.capabilities.clone(),
                )
            })
        }) else {
            return;
        };
        let Some((method, params)) =
            acp_session_set_title_request(&capabilities, Some(&session_id), title)
        else {
            return;
        };
        log_debug!(
            "acp session/set_title start session={} title_chars={}",
            session_id,
            title.trim().chars().count()
        );
        std::thread::spawn(move || {
            match conn.request_timeout(method, params, Duration::from_secs(10)) {
                Ok(_) => log_debug!("acp session/set_title ok session={}", session_id),
                Err(err) => log_warn!(
                    "acp session/set_title failed ({}): {}",
                    err.code,
                    err.message
                ),
            }
        });
    }

    /// Handles `winc/terminalExited` for the terminal opened by terminal-based ACP sign-in.
    /// A zero exit code retries the prompt that previously failed with an auth error.
    pub(in crate::host) fn acp_terminal_exited(
        &mut self,
        terminal_id: u64,
        code: Option<i64>,
        signal: Option<&str>,
    ) -> bool {
        if self.chat.acp_auth_terminal != Some(terminal_id) {
            return false;
        }
        self.chat.acp_auth_terminal = None;
        let succeeded = code == Some(0) && signal.is_none();
        if succeeded {
            log_debug!("acp terminal auth completed: terminal={}", terminal_id);
            let retried = self
                .chat
                .acp_auth_retry
                .take()
                .is_some_and(|blocks| self.retry_acp_after_auth(blocks));
            let message = match (self.locale, retried) {
                (UiLocale::En, true) => {
                    "ACP sign-in completed — retrying the last prompt…".to_owned()
                }
                (UiLocale::Zh, true) => "ACP 登录完成——正在重试上一条消息…".to_owned(),
                (UiLocale::En, false) => "ACP sign-in completed.".to_owned(),
                (UiLocale::Zh, false) => "ACP 登录完成。".to_owned(),
            };
            self.chat.session.notice = Some(message);
            if !retried {
                self.prewarm_acp();
            }
        } else {
            let detail = if let Some(code) = code {
                format!("exit code {code}")
            } else if let Some(signal) = signal {
                format!("signal {signal}")
            } else {
                "closed".to_owned()
            };
            log_warn!(
                "acp terminal auth ended without success: terminal={} {}",
                terminal_id,
                detail
            );
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "ACP terminal sign-in ended without success ({detail}). You can sign in again from + → Sign in to ACP agent."
                ),
                UiLocale::Zh => format!(
                    "ACP 终端登录未成功（{detail}）。可以再次点击右上角 + → ACP 登录认证。"
                ),
            });
        }
        if self.chat.open {
            self.render_chat_full();
        }
        true
    }
}
