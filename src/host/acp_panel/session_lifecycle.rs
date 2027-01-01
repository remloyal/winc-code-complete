use serde_json::Value;

use crate::acp::{auth_error, AcpError, AcpEvent, Incoming};
use crate::autocomplete::WorkerEvent;
use crate::host::agent_backend::active_driver;
use crate::chat::page;
use crate::i18n::UiLocale;
use crate::{log_debug, log_warn};

use super::{cleanup_terminals, Engine};

fn turn_has_tool_messages(messages: &[crate::chat::session::ChatMessage]) -> bool {
    messages
        .iter()
        .rev()
        .take_while(|message| message.role != "user")
        .any(|message| message.role == "tool" || !message.tool_calls.is_empty())
}

impl Engine {
    /// Starts a deferred `session/load` for a persisted conversation whose agent supports
    /// `session/load` but not `session/resume`. Local history is backed up before replay and
    /// restored on failure or when the agent replays no messages.
    fn acp_start_deferred_load(&mut self, seq: u64, session_id: String, cwd: String) {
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
        let previous_messages = self.chat.session.current().messages.clone();
        let previous_summary = self.chat.session.current().summary.clone();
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
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.reopen_backup = Some(crate::chat::AcpSessionBackup {
                session_id: rt.session_id.clone(),
                modes: rt.modes.clone(),
                config_options: rt.config_options.clone(),
                commands: rt.commands.clone(),
                usage: rt.usage.clone(),
                thought: rt.thought.clone(),
                messages: previous_messages,
                summary: previous_summary,
            });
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
            let result = crate::acp::session_load_with_dirs(
                &conn,
                &session_id,
                &cwd,
                &mcp_servers,
                &additional_directories,
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub fn chat_acp_event(&mut self, event: AcpEvent) {
        match event {
            AcpEvent::Initialized {
                seq,
                capabilities,
                auth_methods,
            } => {
                let is_prewarm = self.chat.acp_prewarm_seq == Some(seq);
                if seq == self.chat.stream_seq || is_prewarm {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        rt.capabilities = capabilities;
                        rt.auth_methods = auth_methods;
                    }
                    if is_prewarm {
                        self.sync_acp_view();
                        if self.chat.open {
                            self.render_chat_full();
                        }
                    }
                }
            }
            AcpEvent::DeferredLoad {
                seq,
                session_id,
                cwd,
            } => {
                if self.chat.acp_prewarm_seq != Some(seq) {
                    return;
                }
                if self.chat.acp_pending_prompt.is_some() {
                    log_debug!("acp deferred session/load skipped: prompt already queued");
                    self.chat.session.set_current_acp_session_id(None);
                    if !self.spawn_acp_session_setup(seq, None) {
                        self.chat.acp_prewarm_seq = None;
                    }
                } else {
                    self.acp_start_deferred_load(seq, session_id, cwd);
                }
            }
            AcpEvent::SessionReady {
                seq,
                session_id,
                capabilities,
                auth_methods,
                modes,
                config_options,
            } => {
                let is_prewarm = self.chat.acp_prewarm_seq == Some(seq);
                if seq == self.chat.stream_seq || is_prewarm {
                    log_debug!(
                        "acp session ready seq={} prewarm={} session={} modes={} configs={}",
                        seq,
                        is_prewarm,
                        session_id,
                        modes.as_ref().map_or(0, |m| m.available_modes.len()),
                        config_options.len()
                    );
                    if let Some(rt) = self.chat.acp.as_mut() {
                        rt.session_id = Some(session_id.clone());
                        rt.capabilities = capabilities;
                        rt.auth_methods = auth_methods;
                        rt.modes = modes;
                        rt.config_options = config_options;
                        rt.usage = None;
                    }
                    self.chat
                        .session
                        .set_current_acp_session_id(Some(session_id));
                    if is_prewarm {
                        self.chat.acp_prewarm_seq = None;
                    }
                    self.sync_acp_view();
                    if is_prewarm {
                        if let Some((pseq, pblocks)) = self.chat.acp_pending_prompt.take() {
                            if pseq == self.chat.stream_seq && self.chat.session.streaming {
                                self.chat.session.notice = None;
                                if self.send_acp_prompt_on_session(pseq, pblocks) {
                                    if self.chat.open {
                                        self.render_chat_full();
                                    }
                                    return;
                                }
                                let message = self.acp_text(
                                    "No ACP session is available.",
                                    "当前没有可用的 ACP 会话。",
                                );
                                self.finish_chat_error(message);
                                return;
                            }
                        }
                        self.chat.session.notice = None;
                    } else if self.chat.session.streaming {
                        self.chat.session.notice = None;
                    }
                    if self.chat.open {
                        self.render_chat_full();
                    }
                }
            }
            AcpEvent::PromptDone { seq, result } => self.acp_prompt_done(seq, result),
            AcpEvent::ControlDone { kind, result } => self.acp_control_done(kind, result),
            AcpEvent::ListDone { result, append } => self.acp_list_done(result, append),
            AcpEvent::Incoming { conn_id, incoming } => {
                let current = self.chat.acp.as_ref().map(|rt| rt.conn_id);
                if current != Some(conn_id) {
                    return;
                }
                match incoming {
                    Incoming::Notification { method, params } => {
                        self.acp_notification(&method, &params);
                    }
                    Incoming::Request { id, method, params } => {
                        self.acp_request(id, &method, &params);
                    }
                    Incoming::Closed => self.acp_closed(),
                }
            }
        }
    }

    fn acp_error_message(&self, err: &AcpError, stderr: &str) -> String {
        let base = match self.locale {
            UiLocale::En => format!("ACP agent error ({}): {}", err.code, err.message),
            UiLocale::Zh => format!("ACP agent 错误（{}）：{}", err.code, err.message),
        };
        let process_error = err.code == crate::acp::CLOSED || err.code == crate::acp::TIMEOUT;
        if !process_error && stderr.trim().is_empty() {
            return base;
        }
        let mut message = base;
        if process_error || !stderr.trim().is_empty() {
            let acp_config = self.active_acp_config();
            if let Some(command) = acp_config.acp_command_line() {
                let line = acp_config.acp_launch_line(&command).unwrap_or(command);
                message.push_str(&match self.locale {
                    UiLocale::En => format!("\nCommand: {line}"),
                    UiLocale::Zh => format!("\n命令：{line}"),
                });
            }
        }
        if !stderr.trim().is_empty() {
            message.push_str("\nstderr:\n");
            message.push_str(stderr.trim_end());
        }
        message
    }

    fn acp_current_turn_has_tools(&self) -> bool {
        turn_has_tool_messages(&self.chat.session.current().messages)
    }

    fn acp_auth_tools_ran_hint(&self) -> String {
        self.acp_text(
            "ACP agent requires sign-in — tools already ran in this turn; sign in, then resend your message.",
            "ACP agent 需要登录认证——本轮已有工具执行；请先登录，再重新发送消息。",
        )
    }

    /// Called when the Stop watchdog deadline passes while the turn is still in flight.
    pub(in crate::host) fn acp_stop_watchdog(&mut self) {
        if !self.chat.agent_mode
            || !self.active_acp_backend()
            || !self.chat.acp_prompt_in_flight
            || self.chat.acp.is_none()
        {
            return;
        }
        log_warn!("acp stop timed out; force restarting the agent");
        self.acp_force_restart_after_stop(
            "ACP agent did not stop — restarted.",
            "ACP agent 未响应停止——已重启。",
        );
    }

    /// Force-starts a fresh ACP connection/session after Stop failed, resuming the session id
    /// when the agent supports it.
    pub(in crate::host) fn acp_force_restart_after_stop(&mut self, en: &str, zh: &str) {
        self.chat.acp_prompt_in_flight = false;
        self.chat.acp_stop_sent_at = None;
        self.chat.acp_stop_deadline = None;
        self.acp_pause_queue();
        self.acp_capture_resume_candidate();
        let resume = self.chat.acp_resume_candidate.take();
        self.chat.session.stop_stream();
        self.chat_reset_acp();
        self.chat.acp_resume_candidate = resume;
        self.prewarm_acp();
        self.chat.session.notice = Some(self.acp_text(en, zh));
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn acp_prompt_done(&mut self, seq: u64, result: Result<Value, AcpError>) {
        if self.chat.acp_prompt_in_flight && self.chat.acp_prompt_seq == seq {
            self.chat.acp_prompt_in_flight = false;
            self.chat.acp_stop_sent_at = None;
            self.chat.acp_stop_deadline = None;
        }
        if self.chat.acp_prewarm_seq == Some(seq) {
            self.chat.acp_prewarm_seq = None;
            let pending = self.chat.acp_pending_prompt.take();
            if let Err(err) = result {
                log_warn!(
                    "acp session setup failed seq={} ({}): {}",
                    seq,
                    err.code,
                    err.message
                );
                let stderr = self
                    .chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.conn.error_output())
                    .unwrap_or_default();
                let message = self.acp_error_message(&err, &stderr);
                if !auth_error(&err) {
                    let resume = self.chat.acp_resume_candidate.take();
                    self.chat_reset_acp();
                    self.chat.acp_resume_candidate = resume;
                }
                if let Some((pseq, _)) = pending {
                    if pseq == self.chat.stream_seq && self.chat.session.streaming {
                        let attempted = self.chat.acp_prompt_blocks.take();
                        if auth_error(&err) {
                            let ran_tools = self.acp_current_turn_has_tools();
                            if self.chat.acp.is_some() && !ran_tools {
                                self.chat.acp_auth_retry = attempted;
                            }
                            self.chat.session.notice = Some(if ran_tools {
                                self.acp_auth_tools_ran_hint()
                            } else {
                                self.acp_auth_hint()
                            });
                        }
                        self.finish_chat_error(message);
                        return;
                    }
                }
                self.chat.session.notice = Some(if auth_error(&err) {
                    self.acp_auth_hint()
                } else {
                    message
                });
            }
            self.sync_acp_view();
            if self.chat.open {
                self.render_chat_full();
            }
            return;
        }
        if seq != self.chat.stream_seq || !self.chat.session.streaming {
            return;
        }
        self.chat.acp_permissions.clear();
        self.chat.acp_pref_queue.clear();
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.thought.clear();
        }
        self.sync_acp_view();
        match result {
            Ok(value) => {
                self.chat.acp_prompt_blocks = None;
                self.chat.acp_auth_retry = None;
                let stop = value
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn");
                let cancelled = stop == "cancelled";
                match stop {
                    "end_turn" => {
                        if self.chat.session.stream_buf.trim().is_empty() {
                            let message = self.acp_text(
                                "ACP agent returned an empty reply.",
                                "ACP agent 返回了空回复。",
                            );
                            self.chat.session.finish_stream(Err(message));
                        } else {
                            self.chat.session.finish_stream(Ok(String::new()));
                        }
                    }
                    "cancelled" => {
                        self.chat.session.stop_stream();
                        self.chat.session.notice = Some(self.acp_text("Stopped.", "已停止。"));
                    }
                    other => {
                        let message = match self.locale {
                            UiLocale::En => format!("ACP agent stopped: {other}"),
                            UiLocale::Zh => format!("ACP agent 已停止：{other}"),
                        };
                        self.chat.session.finish_stream(Err(message));
                    }
                }
                self.render_chat_full();
                active_driver(self).after_turn(self, cancelled);
            }
            Err(err) => {
                let attempted = self.chat.acp_prompt_blocks.take();
                let stderr = self
                    .chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.conn.error_output())
                    .unwrap_or_default();
                if err.code == crate::acp::CLOSED || err.code == crate::acp::TIMEOUT {
                    self.acp_capture_resume_candidate();
                    let resume = self.chat.acp_resume_candidate.take();
                    self.chat_reset_acp();
                    self.chat.acp_resume_candidate = resume;
                }
                if auth_error(&err) {
                    let ran_tools = self.acp_current_turn_has_tools();
                    if self.chat.acp.is_some() && !ran_tools {
                        self.chat.acp_auth_retry = attempted;
                    }
                    self.chat.session.notice = Some(if ran_tools {
                        self.acp_auth_tools_ran_hint()
                    } else {
                        self.acp_auth_hint()
                    });
                }
                let message = self.acp_error_message(&err, &stderr);
                self.finish_chat_error(message);
            }
        }
    }

    fn acp_control_failed(&mut self, action: &str, err: &AcpError) {
        log_warn!("acp {} failed ({}): {}", action, err.code, err.message);
        let detail = match self.locale {
            UiLocale::En => format!("ACP {action} failed ({}): {}", err.code, err.message),
            UiLocale::Zh => format!("ACP {action} 失败（{}）：{}", err.code, err.message),
        };
        let message = if auth_error(err) {
            match self.locale {
                UiLocale::En => format!("{} ({detail})", self.acp_auth_hint()),
                UiLocale::Zh => format!("{}（{detail}）", self.acp_auth_hint()),
            }
        } else {
            detail
        };
        self.chat.session.notice = Some(message);
    }

    fn acp_control_done(&mut self, kind: crate::acp::ControlKind, result: Result<Value, AcpError>) {
        use crate::acp::ControlKind;
        let mut start_prewarm = false;
        match kind {
            ControlKind::SetMode(mode_id) => match result {
                Ok(value) => {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        if let Some(modes) = crate::acp::session_modes(&value["modes"]) {
                            rt.modes = Some(modes);
                        }
                    }
                    self.acp_apply_mode_state(&mode_id);
                }
                Err(err) => self.acp_control_failed("set_mode", &err),
            },
            ControlKind::SetConfig { id, value } => {
                match result {
                Ok(result) => {
                    let updated = crate::acp::config_options(&result["configOptions"]);
                    if !updated.is_empty() {
                        self.acp_apply_config_options(updated);
                    } else if let Some(rt) = self.chat.acp.as_mut() {
                        let mut mirrored_mode = None;
                        if let Some(option) =
                            rt.config_options.iter_mut().find(|item| item.id == id)
                        {
                            match option.kind {
                                crate::acp::ConfigOptionKind::Boolean => {
                                    option.boolean_value = value.as_bool().unwrap_or(false);
                                    option.current_value = option.boolean_value.to_string();
                                }
                                crate::acp::ConfigOptionKind::Select => {
                                    if let Some(text) = value.as_str() {
                                        option.current_value = text.to_owned();
                                        let category = option.category.as_deref().unwrap_or("");
                                        let is_mode_option = category == "thought_level"
                                            || category == "mode"
                                            || option.id == "thought_level"
                                            || option.id == "mode";
                                        if is_mode_option {
                                            mirrored_mode = Some(text.to_owned());
                                        }
                                    }
                                }
                            }
                        }
                        if let (Some(modes), Some(mode_id)) = (rt.modes.as_mut(), mirrored_mode) {
                            if modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                                modes.current_mode_id = mode_id;
                            }
                        }
                    }
                    let remembered = self
                        .chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.config_options.iter().find(|option| option.id == id))
                        .filter(|option| option.category.as_deref() != Some("mode"))
                        .map(|_| match &value {
                            Value::Bool(flag) => flag.to_string(),
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        });
                    if let Some(text) = remembered {
                        self.remember_acp_option(&id, &text);
                    }
                }
                Err(err) => self.acp_control_failed("set_config_option", &err),
                }
                // Continue applying remembered options queued after a session reopen.
                self.acp_apply_next_pref();
            }
            ControlKind::Authenticate(method_id) => match result {
                Ok(_) => {
                    let retried = self
                        .chat
                        .acp_auth_retry
                        .take()
                        .is_some_and(|blocks| self.retry_acp_after_auth(blocks));
                    let message = match (self.locale, retried) {
                        (UiLocale::En, true) => format!(
                            "ACP authentication completed: {method_id} — retrying the last prompt…"
                        ),
                        (UiLocale::Zh, true) => {
                            format!("ACP 认证完成：{method_id} — 正在重试上一条消息…")
                        }
                        (UiLocale::En, false) => {
                            format!("ACP authentication completed: {method_id}")
                        }
                        (UiLocale::Zh, false) => format!("ACP 认证完成：{method_id}"),
                    };
                    self.chat.session.notice = Some(message);
                    if !retried {
                        start_prewarm = true;
                    }
                }
                Err(err) => self.acp_control_failed("authenticate", &err),
            },
            ControlKind::List { .. } => {}
            ControlKind::Load { session_id, .. } => {
                let deferred_seq = self.chat.acp_deferred_load_seq.take();
                let pending = if deferred_seq.is_some() {
                    self.chat.acp_pending_prompt.take()
                } else {
                    None
                };
                let fallback_messages = if deferred_seq.is_some() {
                    self.chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.reopen_backup.as_ref())
                        .and_then(|backup| {
                            (!backup.messages.is_empty())
                                .then(|| (backup.messages.clone(), backup.summary.clone()))
                        })
                } else {
                    None
                };
                let ok = result.is_ok();
                self.acp_reopen_done(session_id, result, true);
                if let Some(seq) = deferred_seq {
                    if ok {
                        if self.chat.session.current().messages.is_empty() {
                            if let Some((messages, summary)) = fallback_messages {
                                let conversation = self.chat.session.current_mut();
                                conversation.messages = messages;
                                conversation.summary = summary;
                                self.chat.session.save();
                            }
                        }
                        if let Some((pseq, pblocks)) = pending {
                            self.chat.stream_seq = pseq;
                            self.chat.session.begin_stream();
                            self.chat.acp_prompt_blocks = Some(pblocks.clone());
                            self.chat.session.notice = None;
                            if self.send_acp_prompt_on_session(pseq, pblocks) {
                                if self.chat.open {
                                    self.render_chat_full();
                                }
                            } else {
                                let message = self.acp_text(
                                    "No ACP session is available.",
                                    "当前没有可用的 ACP 会话。",
                                );
                                self.finish_chat_error(message);
                            }
                        }
                    } else {
                        // A stored session can no longer be loaded (for example the agent
                        // deleted it). Start a fresh session instead of retrying load forever.
                        self.chat.session.set_current_acp_session_id(None);
                        self.chat.acp_prewarm_seq = Some(seq);
                        self.chat.acp_resume_candidate = None;
                        if let Some((pseq, pblocks)) = pending {
                            self.chat.stream_seq = pseq;
                            self.chat.session.begin_stream();
                            self.chat.acp_prompt_blocks = Some(pblocks.clone());
                            self.chat.acp_pending_prompt = Some((pseq, pblocks));
                        }
                        if !self.spawn_acp_session_setup(seq, None) {
                            self.chat.acp_prewarm_seq = None;
                        }
                    }
                }
            }
            ControlKind::Resume { session_id, .. } => {
                self.acp_reopen_done(session_id, result, false);
            }
            ControlKind::Close(session_id) => match result {
                Ok(_) => {
                    let current =
                        self.chat.acp.as_ref().is_some_and(|rt| {
                            rt.session_id.as_deref() == Some(session_id.as_str())
                        });
                    if current {
                        self.acp_clear_current_session();
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => "Closed the active ACP session.".to_owned(),
                            UiLocale::Zh => "已关闭当前 ACP 会话。".to_owned(),
                        });
                    } else {
                        self.acp_set_notice("ACP session closed.", "已关闭 ACP 会话。");
                    }
                }
                Err(err) => self.acp_control_failed("close", &err),
            },
            ControlKind::Delete(session_id) => match result {
                Ok(_) => {
                    let current = self.chat.acp.as_mut().is_some_and(|rt| {
                        rt.sessions.retain(|item| item.id != session_id);
                        rt.session_id.as_deref() == Some(session_id.as_str())
                    });
                    if current {
                        self.acp_clear_current_session();
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => "Deleted the active ACP session.".to_owned(),
                            UiLocale::Zh => "已删除当前 ACP 会话。".to_owned(),
                        });
                    } else {
                        self.acp_set_notice("ACP session deleted.", "已删除 ACP 会话。");
                    }
                }
                Err(err) => self.acp_control_failed("delete", &err),
            },
            ControlKind::Fork { .. } => match result {
                Ok(value) => {
                    let resolved = value["sessionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                    if let Some(resolved) = resolved {
                        if let Some(rt) = self.chat.acp.as_mut() {
                            rt.session_id = Some(resolved.clone());
                            if let Some(modes) = crate::acp::session_modes(&value["modes"]) {
                                rt.modes = Some(modes);
                            }
                            let configs = crate::acp::config_options(&value["configOptions"]);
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
                        let options = self
                            .chat
                            .acp
                            .as_ref()
                            .map(|rt| rt.config_options.clone())
                            .unwrap_or_default();
                        self.acp_queue_remembered_prefs(&options);
                        self.acp_set_notice(
                            &format!("Forked ACP session: {resolved}"),
                            &format!("已派生 ACP 会话：{resolved}"),
                        );
                    } else {
                        self.chat.session.notice = Some(self.acp_text(
                            "ACP session/fork did not return a sessionId.",
                            "ACP session/fork 未返回 sessionId。",
                        ));
                    }
                }
                Err(err) => self.acp_control_failed("fork", &err),
            },
        }
        self.sync_acp_view();
        if self.chat.open {
            self.render_chat_full();
        }
        if start_prewarm {
            self.prewarm_acp();
        }
    }

    /// Applies a `session/load`/`session/resume` result, rolling back on failure.
    fn acp_reopen_done(&mut self, session_id: String, result: Result<Value, AcpError>, load: bool) {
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
                let mut restored_messages = None;
                let mut restored_summary = None;
                self.acp_clear_turn_state();
                if let Some(rt) = self.chat.acp.as_mut() {
                    if let Some(backup) = rt.reopen_backup.take() {
                        rt.session_id = backup.session_id;
                        rt.modes = backup.modes;
                        rt.config_options = backup.config_options;
                        rt.commands = backup.commands;
                        rt.usage = backup.usage;
                        rt.thought = backup.thought;
                        restored_messages = Some(backup.messages);
                        restored_summary = Some(backup.summary);
                    }
                }
                if let Some(messages) = restored_messages {
                    let conv = self.chat.session.current_mut();
                    conv.messages = messages;
                    conv.summary = restored_summary.flatten();
                    self.chat.session.save();
                }
                self.acp_control_failed(if load { "load" } else { "resume" }, &err);
            }
        }
    }

    /// Queues remembered config options that differ from a reopened session's options.
    fn acp_queue_remembered_prefs(&mut self, options: &[crate::acp::ConfigOption]) {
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
    fn acp_apply_next_pref(&mut self) {
        if self.chat.acp_pref_queue.is_empty() || self.chat.session.streaming {
            return;
        }
        let (id, value) = self.chat.acp_pref_queue.remove(0);
        if !self.acp_set_config_option(id, value) {
            self.chat.acp_pref_queue.clear();
        }
    }

    /// Clears the active session state after its `session/close`/`session/delete` succeeds.
    fn acp_clear_current_session(&mut self) {
        self.chat.session.set_current_acp_session_id(None);
        self.chat.acp_session_picker = None;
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

    fn acp_capture_resume_candidate(&mut self) {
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

    fn acp_list_done(
        &mut self,
        result: Result<(Vec<crate::acp::ListedSession>, Option<String>), AcpError>,
        append: bool,
    ) {
        match result {
            Ok((sessions, next)) => {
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
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Loaded {total} ACP session(s)."),
                    UiLocale::Zh => format!("已加载 {total} 个 ACP 会话。"),
                });
            }
            Err(err) => self.acp_control_failed("session/list", &err),
        }
        self.sync_acp_view();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Applies a `session/list` title to the current conversation when the user has not locked
    /// the title with a manual rename.
    fn acp_sync_listed_title(&mut self, session_id: &str) {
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

    fn acp_closed(&mut self) {
        self.acp_pause_queue();
        self.acp_lose_subagents();
        if let Some(owner) = self.chat.acp.as_ref().map(|rt| rt.conn_id) {
            cleanup_terminals(owner);
        }
        page::set_acp_view(None);
        self.acp_capture_resume_candidate();
        let resumed_next = self.chat.acp_resume_candidate.is_some();
        let was_prewarm = self.chat.acp_prewarm_seq.take().is_some();
        let Some(rt) = self.chat.acp.take() else {
            return;
        };
        let stderr = rt.conn.error_output();
        self.chat.acp_permissions.clear();
        self.chat.acp_pref_queue.clear();
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_pending_prompt = None;
        let stderr_text = stderr.trim();
        let detail = if stderr_text.is_empty() {
            self.acp_text("the agent closed its output", "agent 已关闭输出")
        } else {
            match self.locale {
                UiLocale::En => format!("agent exited:\n{stderr_text}"),
                UiLocale::Zh => format!("agent 已退出：\n{stderr_text}"),
            }
        };
        log_warn!("acp agent closed: {}", detail);
        if self.chat.session.streaming {
            let message = match self.locale {
                UiLocale::En => format!("ACP agent disconnected ({detail})."),
                UiLocale::Zh => format!("ACP agent 已断开（{detail}）。"),
            };
            self.finish_chat_error(message);
        } else if self.chat.open {
            if was_prewarm {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("ACP agent disconnected ({detail})."),
                    UiLocale::Zh => format!("ACP agent 已断开（{detail}）。"),
                });
            } else if resumed_next {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => {
                        "ACP agent disconnected — the next message will reconnect and resume the session."
                            .to_owned()
                    }
                    UiLocale::Zh => {
                        "ACP agent 已断开——发送下一条消息时会尝试重新连接并恢复会话。".to_owned()
                    }
                });
            }
            self.render_chat_full();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::turn_has_tool_messages;
    use crate::chat::session::{ChatMessage, ToolCall};

    #[test]
    fn detects_tool_activity_in_the_current_turn_only() {
        let user = ChatMessage::new("user", "hi");
        let mut assistant_tool = ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "call-1".into(),
                name: "tool".into(),
                arguments: "{}".into(),
            }],
        );
        assistant_tool.content.clear();
        let tool = ChatMessage::tool_result("call-1", "ok");
        assert!(!turn_has_tool_messages(std::slice::from_ref(&user)));
        assert!(turn_has_tool_messages(&[
            user.clone(),
            assistant_tool.clone()
        ]));
        assert!(turn_has_tool_messages(&[user.clone(), tool]));
        assert!(!turn_has_tool_messages(&[
            user,
            assistant_tool,
            ChatMessage::new("user", "next turn"),
        ]));
    }
}
