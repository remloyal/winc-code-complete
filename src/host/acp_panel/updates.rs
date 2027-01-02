use serde_json::Value;
use tokio::time::Instant;

use crate::acp::{update, Update};
use crate::chat::session::{ChatMessage, ToolCall};
use crate::chat::tools;
use crate::chat::CHAT_FLUSH_INTERVAL;
use crate::i18n::UiLocale;
use crate::{log_debug, log_warn};

use super::{terminals::format_tool_content, Engine};

impl Engine {
    pub(super) fn acp_notification(&mut self, method: &str, params: &Value) {
        if method == "$/cancel_request" {
            if let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) {
                self.acp_cancel_request(&conn, params);
            }
            return;
        }
        if method == "quota/status_update" {
            let text = crate::acp::quota_status_text(params);
            if !text.trim().is_empty() {
                self.chat.acp_quota_status_text = Some(text);
                log_debug!("acp quota/status_update cached");
            }
            return;
        }
        if method != "session/update" {
            return;
        }
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(rt) = self.chat.acp.as_ref() else {
            return;
        };
        let mut subagent_index = None;
        match &rt.session_id {
            Some(current) if !session.is_empty() && current != session => {
                subagent_index = self
                    .chat
                    .acp_subagents
                    .iter()
                    .position(|sub| !sub.session_id.is_empty() && sub.session_id == session);
                if subagent_index.is_none() {
                    return;
                }
            }
            None if !session.is_empty() => {
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.session_id = Some(session.to_owned());
                }
            }
            _ => {}
        }
        let Some(update_value) = params.get("update") else {
            return;
        };
        if let Some(index) = subagent_index {
            self.acp_apply_subagent_update(index, update_value);
            return;
        }
        match update(update_value) {
            Update::Message(text) => {
                let replaying = self
                    .chat
                    .acp
                    .as_ref()
                    .is_some_and(|rt| rt.reopen_backup.is_some());
                if (!self.chat.session.streaming && !replaying) || text.is_empty() {
                    return;
                }
                if !self.chat.session.streaming {
                    self.chat.session.begin_stream();
                }
                self.chat.session.append_delta(&text);
                if self.chat.open {
                    self.chat.dirty_stream = true;
                    if self.chat.flush_at.is_none() {
                        self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
                    }
                }
            }
            Update::Image(image) => {
                self.acp_record_message_image(image, false);
            }
            Update::UserImage(image) => {
                self.acp_record_message_image(image, true);
            }
            Update::UserMessage(text) => {
                if text.is_empty() {
                    return;
                }
                let replaying = self
                    .chat
                    .acp
                    .as_ref()
                    .is_some_and(|rt| rt.reopen_backup.is_some());
                if !replaying
                    && self
                        .chat
                        .session
                        .current()
                        .messages
                        .last()
                        .is_some_and(|message| message.role == "user" && message.content == text)
                {
                    return;
                }
                if replaying {
                    if let Some(last) = self
                        .chat
                        .session
                        .current_mut()
                        .messages
                        .last_mut()
                        .filter(|message| message.role == "user")
                    {
                        last.content.push_str(&text);
                    } else {
                        self.chat
                            .session
                            .current_mut()
                            .messages
                            .push(ChatMessage::new("user", text));
                    }
                } else {
                    self.chat
                        .session
                        .current_mut()
                        .messages
                        .push(ChatMessage::new("user", text));
                }
                self.chat.session.save();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Tool(report) => self.acp_record_tool(&report),
            Update::Plan(entries) => {
                self.chat.acp_plans.clear();
                self.chat.acp_plans.push(("default".to_owned(), entries));
                self.rebuild_acp_plan_todos();
                self.render_chat_full();
            }
            Update::PlanEntries { plan_id, entries } => {
                let plan_id = if plan_id.trim().is_empty() {
                    "default".to_owned()
                } else {
                    plan_id.trim().to_owned()
                };
                if let Some(existing) = self
                    .chat
                    .acp_plans
                    .iter_mut()
                    .find(|(existing_id, _)| existing_id == &plan_id)
                {
                    existing.1 = entries;
                } else {
                    self.chat.acp_plans.push((plan_id, entries));
                }
                self.rebuild_acp_plan_todos();
                self.render_chat_full();
            }
            Update::PlanRemoved(plan_id) => {
                let plan_id = if plan_id.trim().is_empty() {
                    "default"
                } else {
                    plan_id.trim()
                };
                self.chat
                    .acp_plans
                    .retain(|(existing_id, _)| existing_id != plan_id);
                self.rebuild_acp_plan_todos();
                self.render_chat_full();
            }
            Update::Notice { severity, title } => {
                log_debug!("acp notice ({}): {}", severity, title);
                self.chat.session.notice = Some(title);
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Compaction {
                id,
                status,
                summary,
                error,
            } => {
                let existing = self.chat.acp_compaction.take();
                let mut state = existing
                    .filter(|state| {
                        id.is_empty()
                            || state.compaction_id == id
                            || state.compaction_id.is_empty()
                    })
                    .unwrap_or_default();
                if !id.is_empty() {
                    state.compaction_id = id;
                }
                state.status = status.clone();
                if let Some(summary) = summary {
                    state.summary = summary.unwrap_or_default();
                }
                if let Some(error) = error {
                    state.error = error.unwrap_or_default();
                }
                let message = match status.to_ascii_lowercase().as_str() {
                    "in_progress" => self.acp_text("Compacting context…", "正在压缩上下文…"),
                    "completed" => self.acp_text("Context compacted.", "上下文已压缩。"),
                    "failed" => {
                        let detail = state.error.trim();
                        if detail.is_empty() {
                            self.acp_text("Context compaction failed.", "上下文压缩失败。")
                        } else {
                            match self.locale {
                                UiLocale::En => format!("Context compaction failed: {detail}"),
                                UiLocale::Zh => format!("上下文压缩失败：{detail}"),
                            }
                        }
                    }
                    "cancelled" => self.acp_text("Context compaction cancelled.", "上下文压缩已取消。"),
                    other => format!("ACP compaction: {other}"),
                };
                self.chat.acp_compaction = Some(state);
                self.chat.session.notice = Some(message);
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::CompactionSummary { id, text } => {
                let existing = self.chat.acp_compaction.take();
                let mut state = existing
                    .filter(|state| {
                        id.is_empty()
                            || state.compaction_id == id
                            || state.compaction_id.is_empty()
                    })
                    .unwrap_or_default();
                if !id.is_empty() {
                    state.compaction_id = id;
                }
                if state.status.is_empty() {
                    state.status = "in_progress".to_owned();
                }
                state.summary.push_str(&text);
                self.chat.acp_compaction = Some(state);
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Thought(text) => {
                if text.is_empty() {
                    return;
                }
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.thought.push_str(&text);
                }
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Commands(commands) => {
                log_debug!(
                    "acp available commands: {} ({:?})",
                    commands.len(),
                    commands
                        .iter()
                        .map(|command| command.name.as_str())
                        .collect::<Vec<_>>()
                );
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.commands = commands;
                }
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::ConfigOptions(options) => {
                if options.is_empty() {
                    return;
                }
                log_debug!(
                    "acp config options: {:?}",
                    options
                        .iter()
                        .map(|option| (option.id.as_str(), option.current_value.as_str()))
                        .collect::<Vec<_>>()
                );
                self.acp_apply_config_options(options);
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Mode(mode_id) => {
                log_debug!("acp current mode: {}", mode_id);
                self.acp_apply_mode_state(&mode_id);
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::Usage(usage) => {
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.usage = Some(usage);
                }
                self.sync_acp_view();
                if self.chat.open {
                    self.render_chat_full();
                }
            }
            Update::SessionInfo { title, updated } => {
                self.acp_apply_session_info(title, updated);
            }
            Update::Subagent(report) => {
                self.acp_report_subagent(report);
            }
            // Directed session messages are handled on the child session that receives them.
            Update::Directed { .. } => {}
            Update::Ignored => {}
        }
    }

    /// Rebuilds the visible todo card from all ACP plan entries in order.
    fn rebuild_acp_plan_todos(&mut self) {
        let mut items = Vec::new();
        for (_, entries) in &self.chat.acp_plans {
            for (content, status) in entries {
                let text: String = content.trim().chars().take(160).collect();
                if text.is_empty() {
                    continue;
                }
                items.push(crate::chat::TodoItem {
                    text,
                    status: match status.as_str() {
                        "completed" => crate::chat::TodoStatus::Completed,
                        "in_progress" | "in-progress" => crate::chat::TodoStatus::InProgress,
                        _ => crate::chat::TodoStatus::Pending,
                    },
                });
            }
        }
        self.chat.todo_items = items;
    }

    /// Applies `session_info_update` (experimental): updates the session-list entry and, when the user has not
    /// manually renamed the conversation, the active conversation title (shown on the tab).
    fn acp_apply_session_info(
        &mut self,
        title: Option<String>,
        updated: Option<String>,
    ) -> bool {
        let mut changed = false;
        let mut title_applied = None;
        if let Some(rt) = self.chat.acp.as_mut() {
            let session_id = rt.session_id.clone().unwrap_or_default();
            if let Some(entry) = rt
                .sessions
                .iter_mut()
                .find(|entry| entry.id == session_id)
            {
                if let Some(title) = &title {
                    if entry.title.as_deref() != Some(title.as_str()) {
                        entry.title = Some(title.clone());
                        changed = true;
                    }
                }
                if let Some(updated) = &updated {
                    if entry.updated.as_deref() != Some(updated.as_str()) {
                        entry.updated = Some(updated.clone());
                        changed = true;
                    }
                }
            }
            if let Some(title) = title {
                title_applied = Some(title);
            }
        }
        if let Some(title) = title_applied {
            let conv_id = self.chat.session.current().id;
            if self.chat.session.set_session_title(conv_id, &title) {
                changed = true;
            }
        }
        if changed {
            self.sync_acp_view();
            if self.chat.open {
                self.render_chat_full();
            }
        }
        changed
    }

    fn acp_record_tool(&mut self, report: &crate::acp::ToolReport) {
        if report.id.is_empty() {
            return;
        }
        let id = report.id.clone();
        let title = report
            .title
            .clone()
            .or_else(|| report.target.clone())
            .or_else(|| report.kind.clone())
            .unwrap_or_else(|| "tool".to_owned());
        let known = self
            .chat
            .session
            .current()
            .messages
            .iter()
            .any(|message| message.tool_calls.iter().any(|call| call.id == id));
        if !known {
            self.chat
                .session
                .current_mut()
                .messages
                .push(ChatMessage::assistant_tool_calls(
                    "",
                    vec![ToolCall {
                        id: id.clone(),
                        name: title,
                        arguments: report.input.clone().unwrap_or_default(),
                    }],
                ));
            self.chat.session.save();
        }
        let mut parts = Vec::new();
        if let Some(status) = report
            .status
            .as_deref()
            .filter(|status| !status.trim().is_empty())
        {
            parts.push(format!("status: {status}"));
        }
        if let Some(items) = &report.content {
            parts.extend(format_tool_content(items));
        }
        let text = parts.join("\n");
        let tool_images: Vec<crate::chat::image::ImageAttachment> = report
            .images
            .iter()
            .filter_map(|image| {
                crate::chat::image::ImageAttachment::from_base64(
                    &image.mime,
                    &image.data,
                    Some("tool image"),
                )
                .map_err(|err| log_warn!("acp tool image skipped: {}", err))
                .ok()
            })
            .collect();
        if !text.trim().is_empty() || !tool_images.is_empty() {
            let clipped = tools::truncate_output(&text, tools::MAX_TOOL_RESULT_CHARS);
            let has_tool_message = {
                let messages = &self.chat.session.current().messages;
                messages.iter().any(|message| {
                    message.role == "tool"
                        && message.tool_call_id.as_deref() == Some(id.as_str())
                })
            };
            if !has_tool_message {
                self.chat.session.push_tool_result(&id, &clipped);
            }
            let messages = &mut self.chat.session.current_mut().messages;
            if let Some(existing) = messages.iter_mut().rev().find(|message| {
                message.role == "tool" && message.tool_call_id.as_deref() == Some(id.as_str())
            }) {
                let mut changed = false;
                if !text.trim().is_empty() && existing.content != clipped {
                    existing.content = clipped;
                    changed = true;
                }
                for image in tool_images {
                    if !existing
                        .images
                        .iter()
                        .any(|known| known.path == image.path)
                    {
                        existing.images.push(image);
                        changed = true;
                    }
                }
                if changed {
                    self.chat.session.save();
                }
            }
        }
        self.render_chat_full();
    }

    fn acp_record_message_image(&mut self, image: crate::acp::ImageData, user: bool) {
        let replaying = self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.reopen_backup.is_some());
        if user && !replaying {
            return;
        }
        let role = if user { "user" } else { "assistant" };
        let attachment = match crate::chat::image::ImageAttachment::from_base64(
            &image.mime,
            &image.data,
            Some(if user { "user image" } else { "agent image" }),
        ) {
            Ok(attachment) => attachment,
            Err(err) => {
                log_warn!("acp message image skipped: {}", err);
                return;
            }
        };
        let mut appended = false;
        if user {
            if let Some(last) = self
                .chat
                .session
                .current_mut()
                .messages
                .last_mut()
                .filter(|message| message.role == role)
            {
                if !last.images.iter().any(|known| known.path == attachment.path) {
                    last.images.push(attachment.clone());
                }
                appended = true;
            }
        }
        if !appended {
            let mut message = ChatMessage::new(role, "");
            message.images.push(attachment);
            self.chat.session.current_mut().messages.push(message);
        }
        self.chat.session.save();
        if self.chat.open {
            self.render_chat_full();
        }
    }

}
