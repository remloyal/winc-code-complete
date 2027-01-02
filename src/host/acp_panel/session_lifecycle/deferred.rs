use super::*;

impl Engine {
    /// Starts a deferred `session/load` for a persisted conversation whose agent supports
    /// `session/load` but not `session/resume`. Local history is backed up before replay and
    /// restored on failure or when the agent replays no messages.
    pub(super) fn acp_start_deferred_load(&mut self, seq: u64, session_id: String, cwd: String) {
        let Some((conn, capabilities)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.capabilities.clone()))
        else {
            return;
        };
        if !capabilities.load {
            log_warn!("deferred session/load requested but agent does not advertise loadSession");
            self.chat.session.set_current_acp_session_id(None);
            self.chat.acp_resume_candidate = None;
            self.chat.acp_deferred_load_seq = None;
            self.chat.acp_prewarm_seq = Some(seq);
            if !self.spawn_acp_session_setup(seq, None) {
                self.chat.acp_prewarm_seq = None;
            }
            return;
        }
        let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
        let additional_directories = if capabilities.additional_directories {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let system_prompt = self.acp_system_prompt_settings();
        let backup = crate::chat::AcpSessionBackup {
            session_id: self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone()),
            conv_acp_session_id: self.chat.session.current().acp_session_id.clone(),
            modes: self
                .chat
                .acp
                .as_ref()
                .and_then(|rt| rt.modes.clone()),
            config_options: self
                .chat
                .acp
                .as_ref()
                .map(|rt| rt.config_options.clone())
                .unwrap_or_default(),
            commands: self
                .chat
                .acp
                .as_ref()
                .map(|rt| rt.commands.clone())
                .unwrap_or_default(),
            usage: self.chat.acp.as_ref().and_then(|rt| rt.usage.clone()),
            thought: self
                .chat
                .acp
                .as_ref()
                .map(|rt| rt.thought.clone())
                .unwrap_or_default(),
            messages: self.chat.session.current().messages.clone(),
            summary: self.chat.session.current().summary.clone(),
            acp_subagents: self.chat.acp_subagents.clone(),
            acp_subagent_open: self.chat.acp_subagent_open,
            todo_items: self.chat.todo_items.clone(),
            acp_plans: self.chat.acp_plans.clone(),
            acp_compaction: self.chat.acp_compaction.clone(),
        };
        {
            let conversation = self.chat.session.current_mut();
            conversation.messages.clear();
            conversation.summary = None;
        }
        self.chat.session.last_error = None;
        self.chat.session.notice = Some(self.acp_text(
            "Restoring ACP session from saved conversation…",
            "正在从已保存对话恢复 ACP 会话…",
        ));
        self.chat.acp_subagents.clear();
        self.chat.acp_subagent_open = None;
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.reopen_backup = Some(backup);
            rt.session_id = Some(session_id.clone());
            rt.modes = None;
            rt.config_options.clear();
            rt.usage = None;
            rt.thought.clear();
        }
        self.chat.acp_deferred_load_seq = Some(seq);
        self.chat.acp_prewarm_seq = Some(seq);
        self.sync_acp_view();
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Load {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
        };
        std::thread::spawn(move || {
            let result = if acp_session_status_unavailable(&conn, &session_id, &capabilities) {
                log_debug!(
                    "acp session/status reports stored session {} unavailable; starting a new session",
                    session_id
                );
                Err(AcpError::new(
                    ACP_SESSION_NOT_FOUND_CODE,
                    "The stored ACP session is no longer available.",
                ))
            } else {
                let params = crate::acp::with_system_prompt(
                    crate::acp::session_load_params_with_dirs(
                        &session_id,
                        &cwd,
                        &mcp_servers,
                        &additional_directories,
                    ),
                    &capabilities,
                    &system_prompt.0,
                    &system_prompt.1,
                );
                conn.request("session/load", params)
            };
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Applies a `session/load`/`session/resume` result, rolling back on failure.
    pub(super) fn acp_reopen_done(
        &mut self,
        session_id: String,
        result: Result<Value, AcpError>,
        load: bool,
        quiet_unavailable: bool,
    ) {
        match result {
            Ok(value) => {
                let resolved = value["sessionId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned)
                    .unwrap_or(session_id);
                let modes = crate::acp::session_modes(&value["modes"]);
                let configs = crate::acp::config_options(&value["configOptions"]);
                // Flush any replayed assistant message received while session/load was in flight.
                if self.chat.session.streaming && !self.chat.session.stream_buf.trim().is_empty() {
                    self.chat.session.finish_stream(Ok(String::new()));
                }
                self.acp_clear_turn_state();
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.session_id = Some(resolved.clone());
                    if let Some(modes) = modes {
                        rt.modes = Some(modes);
                    }
                    if !configs.is_empty() {
                        rt.config_options = configs;
                    }
                    rt.usage = None;
                    rt.thought.clear();
                    rt.reopen_backup = None;
                }
                self.chat
                    .session
                    .set_current_acp_session_id(Some(resolved.clone()));
                self.acp_sync_listed_title(&resolved);
                let options = self
                    .chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.config_options.clone())
                    .unwrap_or_default();
                self.acp_queue_remembered_prefs(&options);
                if load {
                    self.acp_set_notice("ACP session loaded.", "已加载 ACP 会话。");
                } else {
                    self.acp_set_notice("ACP session resumed.", "已恢复 ACP 会话。");
                }
            }
            Err(err) => {
                let backup = self
                    .chat
                    .acp
                    .as_mut()
                    .and_then(|rt| rt.reopen_backup.take());
                self.acp_clear_turn_state();
                if let Some(backup) = backup {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        rt.session_id = backup.session_id;
                        rt.modes = backup.modes;
                        rt.config_options = backup.config_options;
                        rt.commands = backup.commands;
                        rt.usage = backup.usage;
                        rt.thought = backup.thought;
                    }
                    self.chat.acp_subagents = backup.acp_subagents;
                    self.chat.acp_subagent_open = backup.acp_subagent_open;
                    self.chat.todo_items = backup.todo_items;
                    self.chat.acp_plans = backup.acp_plans;
                    self.chat.acp_compaction = backup.acp_compaction;
                    let conv = self.chat.session.current_mut();
                    conv.messages = backup.messages;
                    conv.summary = backup.summary;
                    conv.acp_session_id = backup.conv_acp_session_id;
                    self.chat.session.save();
                }
                if quiet_unavailable && acp_session_error_unavailable(&err) {
                    log_debug!(
                        "acp session {} skipped for unavailable stored session {}: {}",
                        if load { "load" } else { "resume" },
                        session_id,
                        err.message
                    );
                } else {
                    self.acp_control_failed(if load { "load" } else { "resume" }, &err);
                }
            }
        }
    }

    /// Queues remembered config options that differ from a reopened session's options.
    pub(super) fn acp_queue_remembered_prefs(&mut self, options: &[crate::acp::ConfigOption]) {
        self.chat.acp_pref_queue.clear();
        let prefs = self.acp_prefs_for_active_agent();
        if prefs.is_empty() {
            return;
        }
        for (id, wanted) in prefs {
            let Some(option) = options.iter().find(|item| item.id == id) else {
                continue;
            };
            if option.category.as_deref() == Some("mode") {
                continue;
            }
            let value = match option.kind {
                crate::acp::ConfigOptionKind::Boolean => {
                    let Ok(flag) = wanted.parse::<bool>() else {
                        continue;
                    };
                    if option.boolean_value == flag {
                        continue;
                    }
                    Value::Bool(flag)
                }
                crate::acp::ConfigOptionKind::Select => {
                    if option.current_value == wanted
                        || !option.options.iter().any(|choice| choice.value == wanted)
                    {
                        continue;
                    }
                    Value::String(wanted)
                }
            };
            self.chat.acp_pref_queue.push((id, value));
        }
        self.acp_apply_next_pref();
    }

    /// Sends the next queued config option; each response advances the queue.
    pub(super) fn acp_apply_next_pref(&mut self) {
        if self.chat.acp_pref_queue.is_empty() || self.chat.session.streaming {
            return;
        }
        let (id, value) = self.chat.acp_pref_queue.remove(0);
        if !self.acp_set_config_option(id, value) {
            self.chat.acp_pref_queue.clear();
        }
    }
}
