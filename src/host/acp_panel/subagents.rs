use serde_json::{json, Value};
use tokio::time::Instant;

use crate::acp::{update, Update};
use crate::chat::CHAT_FLUSH_INTERVAL;
use crate::log_debug;

use super::Engine;

impl Engine {
    /// Registers or updates a subagent child session reported by `subagent_update`.
    pub(super) fn acp_report_subagent(
        &mut self,
        report: crate::acp::SubagentReport,
        parent_session: Option<String>,
    ) {
        let replaying = self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.reopen_backup.is_some());
        let turn = self.chat.stream_seq;
        let at = match self
            .chat
            .acp_subagents
            .iter()
            .position(|sub| sub.session_id == report.session)
        {
            Some(at) => at,
            None => {
                self.chat.acp_subagents.push(crate::chat::AcpSubagent {
                    session_id: report.session,
                    parent_session: parent_session.filter(|parent| !parent.is_empty()),
                    status: "unknown".to_owned(),
                    turn,
                    ..Default::default()
                });
                self.chat.acp_subagents.len() - 1
            }
        };
        let ended_session = {
            let sub = &mut self.chat.acp_subagents[at];
            if let Some(title) = report.title {
                sub.title = title;
            }
            if let Some(description) = report.description {
                sub.description = description;
            }
            if let Some(cwd) = report.cwd {
                sub.cwd = cwd;
            }
            if let Some(cancel) = report.cancel {
                sub.can_cancel = cancel && !replaying;
            }
            if let Some((status, error)) = report.work {
                sub.status = if replaying && matches!(status.as_str(), "in_progress" | "pending") {
                    "unknown".to_owned()
                } else {
                    status
                };
                sub.error = error;
            }
            if replaying && sub.active() {
                sub.status = "unknown".to_owned();
                sub.can_cancel = false;
            }
            matches!(sub.status.as_str(), "failed" | "cancelled")
                .then(|| sub.session_id.clone())
        };
        if let Some(session_id) = ended_session {
            self.acp_cancel_subagent_permission(&session_id);
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Applies updates that arrive on a subagent child session to its inline card log.
    pub(super) fn acp_apply_subagent_update(&mut self, index: usize, update_value: &Value) {
        if index >= self.chat.acp_subagents.len() {
            return;
        }
        let message_id = update_value
            .get("messageId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let session_update = update_value
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("");
        log_debug!(
            "acp subagent update index={} kind={} status={}",
            index,
            session_update,
            update_value
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
        );
        match update(update_value) {
            Update::Message(text) => {
                if text.is_empty() {
                    return;
                }
                if let Some(sub) = self.chat.acp_subagents.get_mut(index) {
                    sub.push_message(message_id, &text);
                }
                self.acp_schedule_subagent_render();
            }
            Update::Thought(text) => {
                if text.is_empty() {
                    return;
                }
                if let Some(sub) = self.chat.acp_subagents.get_mut(index) {
                    sub.push_thought(message_id, &text);
                }
                self.acp_schedule_subagent_render();
            }
            Update::Tool(report) => {
                if let Some(sub) = self.chat.acp_subagents.get_mut(index) {
                    sub.push_tool(&report);
                }
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Directed {
                id,
                sender,
                text,
                more,
                ..
            } => {
                let Some(sub) = self.chat.acp_subagents.get_mut(index) else {
                    return;
                };
                let from_child = sender.as_deref() == Some(sub.session_id.as_str());
                if !text.is_empty() {
                    sub.push_directed(&id, &text, more, from_child);
                }
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Subagent(report) => {
                let parent_session = self
                    .chat
                    .acp_subagents
                    .get(index)
                    .map(|sub| sub.session_id.clone());
                self.acp_report_subagent(report, parent_session);
            }
            _ => {}
        }
    }

    fn acp_schedule_subagent_render(&mut self) {
        if self.chat.open && !self.background_dispatch {
            self.chat.dirty_full = true;
            if self.chat.flush_at.is_none() {
                self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
            }
        }
    }

    /// Answers pending permission requests that belong to the given child session as cancelled.
    fn acp_cancel_subagent_permission(&mut self, session_id: &str) {
        let mut kept = Vec::new();
        let mut cancelled = Vec::new();
        for pending in self.chat.acp_permissions.drain(..) {
            if pending.session_id.as_deref() == Some(session_id) {
                cancelled.push(pending);
            } else {
                kept.push(pending);
            }
        }
        self.chat.acp_permissions = kept;
        for pending in cancelled {
            pending.conn.respond(
                &pending.request_id,
                Ok(json!({ "outcome": { "outcome": "cancelled" } })),
            );
        }
    }

    /// Marks active subagents unknown after the ACP connection is lost.
    pub(super) fn acp_lose_subagents(&mut self) {
        for sub in &mut self.chat.acp_subagents {
            sub.session_id.clear();
            sub.can_cancel = false;
            if sub.active() {
                sub.status = "unknown".to_owned();
            }
        }
    }

    /// Expands or collapses a subagent's inline log card.
    pub(in crate::host) fn acp_subagent_toggle(&mut self, index: usize) {
        if index >= self.chat.acp_subagents.len() {
            return;
        }
        self.chat.acp_subagent_open = if self.chat.acp_subagent_open == Some(index) {
            None
        } else {
            Some(index)
        };
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Stops one subagent child session without cancelling the main session.
    pub(in crate::host) fn acp_subagent_stop(&mut self, index: usize) {
        let Some(sub) = self.chat.acp_subagents.get(index) else {
            return;
        };
        if !sub.can_stop() || sub.session_id.is_empty() {
            return;
        }
        let session_id = sub.session_id.clone();
        self.acp_cancel_subagent_permission(&session_id);
        if let Some(rt) = &self.chat.acp {
            rt.conn
                .notify("session/cancel", json!({ "sessionId": session_id }));
            log_debug!("acp subagent cancel: {}", session_id);
        }
        self.chat.session.notice = Some(self.acp_text("Stopping subagent…", "正在停止子代理…"));
        if self.chat.open {
            self.render_chat_full();
        }
    }
}
