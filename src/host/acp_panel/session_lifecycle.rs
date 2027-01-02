use std::time::Duration;

use serde_json::{json, Value};

use crate::acp::{auth_error, AcpError, AcpEvent, Incoming};
use crate::autocomplete::WorkerEvent;
use crate::chat::page;
use crate::i18n::UiLocale;
use crate::{log_debug, log_warn};

use super::{cleanup_terminals, Engine};

use super::permissions::cancel_permissions_for_conn;
use super::session_setup::{
    acp_session_error_unavailable, acp_session_status_unavailable, ACP_SESSION_NOT_FOUND_CODE,
};

mod control;
mod deferred;
mod ops;

/// Builds the `session/set_title` request params when the agent advertises the capability and
/// both the active session id and title are non-empty.
fn acp_session_set_title_request(
    capabilities: &crate::acp::Capabilities,
    session_id: Option<&str>,
    title: &str,
) -> Option<(&'static str, Value)> {
    let session_id = session_id?.trim();
    let title = title.trim();
    if session_id.is_empty() || title.is_empty() || !capabilities.title {
        return None;
    }
    Some((
        "session/set_title",
        json!({ "sessionId": session_id, "title": title }),
    ))
}

fn turn_has_tool_messages(messages: &[crate::chat::session::ChatMessage]) -> bool {
    messages
        .iter()
        .rev()
        .take_while(|message| message.role != "user")
        .any(|message| message.role == "tool" || !message.tool_calls.is_empty())
}

impl Engine {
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
                    let direct_prompt = self.chat.stream_seq == seq
                        && self.chat.session.streaming
                        && self.chat.acp_prompt_blocks.is_some();
                    if !direct_prompt {
                        return;
                    }
                    self.chat.acp_prewarm_seq = Some(seq);
                }
                if self.chat.acp_pending_prompt.is_none()
                    && self.chat.stream_seq == seq
                    && self.chat.session.streaming
                {
                    if let Some(blocks) = self.chat.acp_prompt_blocks.clone() {
                        self.chat.acp_pending_prompt = Some((seq, blocks));
                    }
                }
                self.acp_start_deferred_load(seq, session_id, cwd);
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
                        if self.chat.acp_send_after_stop.is_some()
                            && !self.chat.session.streaming
                        {
                            self.chat.session.notice = None;
                            self.acp_queue_after_turn(true);
                            return;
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
            AcpEvent::ListDone {
                result,
                append,
                quiet,
            } => self.acp_list_done(result, append, quiet),
            event @ (AcpEvent::StatusDone { .. }
            | AcpEvent::ProvidersListed { .. }
            | AcpEvent::ProviderChanged { .. }
            | AcpEvent::LogoutDone { .. }
            | AcpEvent::SessionOptionsDone { .. }
            | AcpEvent::ArchiveDone { .. }
            | AcpEvent::UnarchiveDone { .. }) => self.acp_extended_event(event),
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
        if !self.chat.work_mode.is_agent()
            || !self.active_acp_backend()
            || self.chat.acp.is_none()
        {
            return;
        }
        if self.chat.acp_prompt_in_flight {
            log_warn!("acp stop timed out; force restarting the agent");
            self.acp_force_restart_after_stop(
                "ACP agent did not stop — restarted.",
                "ACP agent 未响应停止——已重启。",
            );
            return;
        }
        // Stop was requested while no prompt was in flight (for example during session setup):
        // flush the queued "stop and send" message or keep it as an unsent queue item.
        if self.chat.acp_send_after_stop.is_some()
            && self.chat.acp_prewarm_seq.is_none()
            && !self.chat.session.streaming
        {
            let has_session = self
                .chat
                .acp
                .as_ref()
                .is_some_and(|rt| rt.session_id.is_some());
            if has_session {
                self.acp_queue_after_turn(true);
            } else {
                self.acp_pause_queue();
                self.render_chat_full();
            }
        }
    }

    /// Force-starts a fresh ACP connection/session after Stop failed, resuming the session id
    /// when the agent supports it.
    pub(in crate::host) fn acp_force_restart_after_stop(&mut self, en: &str, zh: &str) {
        self.chat.acp_prompt_in_flight = false;
        self.chat.acp_stop_sent_at = None;
        self.chat.acp_stop_deadline = None;
        let send_after_stop = self.chat.acp_send_after_stop.take();
        self.acp_pause_queue();
        self.acp_capture_resume_candidate();
        let resume = self.chat.acp_resume_candidate.take();
        self.chat.session.stop_stream();
        self.chat_reset_acp();
        self.chat.acp_resume_candidate = resume;
        self.chat.acp_send_after_stop = send_after_stop;
        self.prewarm_acp();
        if self.chat.acp_prewarm_seq.is_none() && self.chat.acp_send_after_stop.is_some() {
            self.acp_pause_queue();
        }
        self.chat.session.notice = Some(self.acp_text(en, zh));
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn acp_prompt_done(&mut self, seq: u64, result: Result<Value, AcpError>) {
        let stopping_for_queue = self.chat.acp_send_after_stop.is_some()
            && self.chat.acp_stop_sent_at.is_some()
            && self.chat.acp_prompt_seq == seq;
        if self.chat.acp_prompt_in_flight && self.chat.acp_prompt_seq == seq {
            self.chat.acp_prompt_in_flight = false;
            self.chat.acp_stop_sent_at = None;
            self.chat.acp_stop_deadline = None;
        }
        if stopping_for_queue {
            self.chat.acp_stop_sent_at = None;
            self.chat.acp_stop_deadline = None;
            self.chat.acp_prompt_in_flight = false;
            if result.is_ok() {
                if let Some(main_conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) {
                    cancel_permissions_for_conn(&mut self.chat.acp_permissions, &main_conn);
                }
                self.chat.session.notice = None;
                self.acp_queue_after_turn(true);
            } else {
                self.acp_pause_queue();
                self.chat.session.notice = Some(self.acp_text(
                    "Could not stop the current reply — queued message left unsent.",
                    "未能停止当前回复——排队消息已保留为未发送。",
                ));
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            return;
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
        if let Some(main_conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) {
            cancel_permissions_for_conn(&mut self.chat.acp_permissions, &main_conn);
        }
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
                            let before = self.chat.session.current().messages.len();
                            self.chat.session.finish_stream(Ok(String::new()));
                            if self.chat.session.current().messages.len() > before {
                                let duration = self
                                    .chat
                                    .turn_started_at
                                    .take()
                                    .map(|started| started.elapsed().as_millis() as u64);
                                self.chat.session.set_last_assistant_meta("", duration);
                            }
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
                self.chat.stream_thought.clear();
                self.chat.turn_started_at = None;
                self.chat.tool_batch_started_at = None;
                self.render_chat_full();
                self.acp_queue_after_turn(cancelled);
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
        cancel_permissions_for_conn(&mut self.chat.acp_permissions, &rt.conn);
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
    use super::{acp_session_set_title_request, turn_has_tool_messages};
    use crate::acp::Capabilities;
    use crate::chat::session::{ChatMessage, ToolCall};
    use serde_json::json;

    #[test]
    fn set_title_request_requires_capability_session_and_title() {
        let no_capability = Capabilities::default();
        assert!(acp_session_set_title_request(&no_capability, Some("s1"), "Title").is_none());
        let titled = Capabilities {
            title: true,
            ..Default::default()
        };
        assert!(acp_session_set_title_request(&titled, None, "Title").is_none());
        assert!(acp_session_set_title_request(&titled, Some(" "), "Title").is_none());
        assert!(acp_session_set_title_request(&titled, Some("s1"), "  ").is_none());
        let (method, params) =
            acp_session_set_title_request(&titled, Some(" s1 "), " Renamed ").unwrap();
        assert_eq!(method, "session/set_title");
        assert_eq!(params, json!({ "sessionId": "s1", "title": "Renamed" }));
    }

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
