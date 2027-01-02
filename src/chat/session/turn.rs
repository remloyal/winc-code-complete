use super::persistence::unix_millis;
use super::*;

impl ChatSession {
    /// Goal attached to the active conversation, if any.
    pub fn current_goal(&self) -> Option<&GoalState> {
        self.current().goal.as_ref()
    }

    /// Updates the active conversation's goal (or clears it), refreshes timestamps and saves.
    pub fn set_goal(&mut self, goal: Option<GoalState>) {
        let now = unix_millis();
        let conv = self.current_mut();
        conv.goal = goal.map(|mut goal| {
            goal.updated_at = now;
            goal
        });
        conv.updated_at = now;
        self.save();
    }

    /// Marks the most recent user message as an automatic Goal round continuation.
    pub fn mark_last_user_goal_round(&mut self, round: u32) {
        let conv = self.current_mut();
        if let Some(msg) = conv
            .messages
            .iter_mut()
            .rev()
            .find(|msg| msg.role == "user")
        {
            msg.goal_round = Some(round);
            conv.updated_at = unix_millis();
        }
        self.save();
    }

    /// Updates the active conversation's pending Plan review and saves.
    pub fn set_pending_plan_review(&mut self, review: Option<PendingPlanReview>) {
        let conv = self.current_mut();
        conv.pending_plan_review = review;
        conv.updated_at = unix_millis();
        self.save();
    }

    /// Takes the active conversation's pending Plan review (if any) and saves.
    pub fn take_pending_plan_review(&mut self) -> Option<PendingPlanReview> {
        let review = self.current_mut().pending_plan_review.take();
        if review.is_some() {
            let conv = self.current_mut();
            conv.updated_at = unix_millis();
            self.save();
        }
        review
    }

    /// Moves the active tab's UI/stream state out, leaving empty defaults behind.
    pub fn take_ui_state(&mut self) -> SessionUiState {
        SessionUiState {
            draft: std::mem::take(&mut self.draft),
            attached: std::mem::take(&mut self.attached),
            attached_images: std::mem::take(&mut self.attached_images),
            streaming: std::mem::replace(&mut self.streaming, false),
            stream_buf: std::mem::take(&mut self.stream_buf),
            last_error: self.last_error.take(),
            notice: self.notice.take(),
            usage: std::mem::take(&mut self.usage),
            pending_delete: self.pending_delete.take(),
            show_help: std::mem::replace(&mut self.show_help, false),
            slash_selected: std::mem::take(&mut self.slash_selected),
            slash_closed: std::mem::replace(&mut self.slash_closed, false),
            slash_keys_declared: std::mem::replace(&mut self.slash_keys_declared, false),
        }
    }

    pub fn apply_ui_state(&mut self, state: SessionUiState) {
        self.draft = state.draft;
        self.attached = state.attached;
        self.attached_images = state.attached_images;
        self.streaming = state.streaming;
        self.stream_buf = state.stream_buf;
        self.last_error = state.last_error;
        self.notice = state.notice;
        self.usage = state.usage;
        self.pending_delete = state.pending_delete;
        self.show_help = state.show_help;
        self.slash_selected = state.slash_selected;
        self.slash_closed = state.slash_closed;
        self.slash_keys_declared = state.slash_keys_declared;
    }

    /// Attaches usage to the most recent assistant message (after a reply/tool call was pushed).
    #[cfg(test)]
    pub fn set_last_usage(&mut self, usage: TokenUsage) {
        self.set_last_usage_with_model(usage, None);
    }

    /// Same as `set_last_usage`, also recording the model that produced the reply.
    pub fn set_last_usage_with_model(&mut self, usage: TokenUsage, model: Option<String>) {
        let conv = self.current_mut();
        if let Some(msg) = conv
            .messages
            .last_mut()
            .filter(|msg| msg.role == "assistant")
        {
            msg.usage = Some(usage);
            if model.is_some() {
                msg.model = model;
            }
            conv.updated_at = unix_millis();
        }
        self.save();
    }

    /// Writes reasoning and/or elapsed work time to the most recent assistant message.
    pub fn set_last_assistant_meta(&mut self, thought: &str, duration_ms: Option<u64>) {
        let thought = thought.trim();
        if thought.is_empty() && duration_ms.is_none() {
            return;
        }
        let conv = self.current_mut();
        if let Some(msg) = conv
            .messages
            .last_mut()
            .filter(|msg| msg.role == "assistant")
        {
            if !thought.is_empty() {
                msg.thought = thought.to_owned();
            }
            if duration_ms.is_some() {
                msg.duration_ms = duration_ms;
            }
            conv.updated_at = unix_millis();
        }
        self.save();
    }

    /// Records elapsed time for a completed tool batch on the last assistant tool-call message.
    pub fn set_last_tool_calls_duration(&mut self, duration_ms: u64) {
        let conv = self.current_mut();
        if let Some(msg) = conv
            .messages
            .iter_mut()
            .rev()
            .find(|msg| msg.role == "assistant" && !msg.tool_calls.is_empty())
        {
            msg.duration_ms = Some(duration_ms);
            conv.updated_at = unix_millis();
        }
        self.save();
    }

    pub fn record_usage(&mut self, usage: &TokenUsage) {
        self.usage.prompt_tokens += usage.prompt_tokens;
        self.usage.completion_tokens += usage.completion_tokens;
        self.usage.cache_hit_tokens += usage.cache_hit_tokens;
        self.usage.cache_miss_tokens += usage.cache_miss_tokens;
        self.usage.cache_write_tokens += usage.cache_write_tokens;
    }

    pub fn attach_context(&mut self, item: ContextItem) {
        if self.attached.len() >= 6 {
            self.attached.remove(0);
        }
        self.attached.push(item);
        self.notice = None;
    }

    pub fn remove_attachment(&mut self, index: usize) {
        if index < self.attached.len() {
            self.attached.remove(index);
        }
    }

    pub fn attach_image(&mut self, image: ImageAttachment) -> Result<(), String> {
        if self.attached_images.len() >= crate::chat::image::MAX_IMAGES_PER_MESSAGE {
            return Err(format!(
                "at most {} images per message",
                crate::chat::image::MAX_IMAGES_PER_MESSAGE
            ));
        }
        if self
            .attached_images
            .iter()
            .any(|existing| existing.path.eq_ignore_ascii_case(&image.path))
        {
            return Ok(());
        }
        self.attached_images.push(image);
        self.notice = None;
        Ok(())
    }

    pub fn remove_image(&mut self, index: usize) {
        if index < self.attached_images.len() {
            self.attached_images.remove(index);
        }
    }

    /// Appends the user turn (expanding a built-in slash command), clears the draft and
    /// returns `(expanded_text, attached_context)` so the caller can assemble model messages.
    #[cfg(test)]
    pub fn prepare_user_turn(&mut self, input: &str) -> Option<(String, Vec<ContextItem>)> {
        self.prepare_user_turn_with_commands(input, &[])
    }

    /// Same as [`Self::prepare_user_turn`], also expanding workspace custom slash commands.
    pub fn prepare_user_turn_with_commands(
        &mut self,
        input: &str,
        custom: &[crate::chat::commands::CustomCommand],
    ) -> Option<(String, Vec<ContextItem>)> {
        self.prepare_user_turn_inner(input, Some(custom), false)
    }

    /// Records a user turn without expanding plugin slash commands (used for commands owned by
    /// an external ACP agent). ACP prompts may also be attachment-only (images or context).
    pub fn prepare_user_turn_raw(&mut self, input: &str) -> Option<(String, Vec<ContextItem>)> {
        self.prepare_user_turn_inner(input, None, true)
    }

    fn prepare_user_turn_inner(
        &mut self,
        input: &str,
        custom: Option<&[crate::chat::commands::CustomCommand]>,
        allow_attachment_only: bool,
    ) -> Option<(String, Vec<ContextItem>)> {
        let raw = input.trim();
        let has_attachments = !self.attached_images.is_empty()
            || (allow_attachment_only && !self.attached.is_empty());
        if (raw.is_empty() && !has_attachments) || self.streaming {
            return None;
        }
        let expanded = match custom {
            Some(custom) => crate::chat::commands::expand_slash_command(raw, custom),
            None => raw.to_owned(),
        };
        let context = std::mem::take(&mut self.attached);
        let images = std::mem::take(&mut self.attached_images);
        let mut user_message = ChatMessage::new("user", expanded.clone());
        user_message.images = images;
        self.current_mut().messages.push(user_message);
        if self.current().messages.len() == 1 {
            self.current_mut().title = title_from_user_text(&expanded);
        }
        self.current_mut().updated_at = unix_millis();
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.show_help = false;
        self.slash_selected = 0;
        self.slash_closed = false;
        self.trim_messages();
        self.save();
        Some((expanded, context))
    }

    /// Computes how to regenerate a turn without mutating history yet.
    /// `assistant_idx = Some(i)` retries the turn of a specific plain assistant reply `i`;
    /// `assistant_idx = None` retries the last turn (also after an error or partial tool run
    /// where no plain assistant reply was stored).
    pub fn plan_retry_turn(&self, assistant_idx: Option<usize>) -> Option<RetryTurnPlan> {
        if self.streaming {
            return None;
        }
        let msgs = &self.current().messages;
        let is_plain_assistant = |i: usize| {
            msgs.get(i)
                .is_some_and(|m| m.role == "assistant" && m.tool_calls.is_empty())
        };
        let user_idx = match assistant_idx {
            Some(i) => {
                if !is_plain_assistant(i) {
                    return None;
                }
                msgs[..i].iter().rposition(|m| m.role == "user")?
            }
            None => msgs.iter().rposition(|m| m.role == "user")?,
        };
        let msg = msgs.get(user_idx)?;
        let is_latest_user = msgs[user_idx + 1..].iter().all(|m| m.role != "user");
        Some(RetryTurnPlan {
            user_idx,
            user_text: msg.content.clone(),
            has_images: !msg.images.is_empty(),
            is_latest_user,
        })
    }

    /// Applies a retry plan computed by `plan_retry_turn`: removes the entire old assistant
    /// turn (tool calls, tool results and final reply) and later messages, keeping the user
    /// message (and its attached images) as the last message so provider/rig requests are valid.
    pub fn apply_retry_turn_plan(&mut self, plan: &RetryTurnPlan) {
        let keep = plan.user_idx.saturating_add(1);
        let msgs = &mut self.current_mut().messages;
        if msgs.len() > keep {
            msgs.truncate(keep);
        }
        self.current_mut().updated_at = unix_millis();
        self.last_error = None;
        self.notice = None;
        self.trim_messages();
        self.save();
    }

    /// Truncates history at a user message `idx` and returns its text so the composer can load
    /// it for editing and resending.
    pub fn edit_from_user(&mut self, idx: usize) -> Option<String> {
        if self.streaming {
            return None;
        }
        let msgs = &mut self.current_mut().messages;
        let text = msgs.get(idx).filter(|m| m.role == "user")?.content.clone();
        let images = msgs.get(idx).map(|m| m.images.clone()).unwrap_or_default();
        msgs.truncate(idx);
        self.attached_images = images;
        self.current_mut().updated_at = unix_millis();
        self.last_error = None;
        self.notice = None;
        self.save();
        Some(text)
    }

    /// Appends an assistant message that requested tools and clears the streaming buffer.
    pub fn push_assistant_tool_calls(&mut self, content: String, tool_calls: Vec<ToolCall>) {
        self.current_mut()
            .messages
            .push(ChatMessage::assistant_tool_calls(content, tool_calls));
        self.current_mut().updated_at = unix_millis();
        self.stream_buf.clear();
        self.trim_messages();
        self.save();
    }

    /// Appends a tool result message for `tool_call_id`.
    pub fn push_tool_result(&mut self, tool_call_id: &str, content: &str) {
        self.current_mut()
            .messages
            .push(ChatMessage::tool_result(tool_call_id, content));
        self.current_mut().updated_at = unix_millis();
        self.trim_messages();
        self.save();
    }

    pub fn begin_stream(&mut self) {
        self.streaming = true;
        self.stream_buf.clear();
        self.last_error = None;
    }

    pub fn append_delta(&mut self, text: &str) {
        if !self.streaming {
            return;
        }
        self.stream_buf.push_str(text);
    }

    pub fn finish_stream(&mut self, result: Result<String, String>) {
        self.streaming = false;
        match result {
            Ok(text) => {
                let reply = if text.trim().is_empty() {
                    std::mem::take(&mut self.stream_buf)
                } else {
                    text
                };
                if reply.trim().is_empty() {
                    self.last_error = Some("Empty response from model".to_owned());
                } else {
                    self.current_mut()
                        .messages
                        .push(ChatMessage::new("assistant", reply));
                    self.current_mut().updated_at = unix_millis();
                }
            }
            Err(err) => {
                self.last_error = Some(err);
            }
        }
        self.stream_buf.clear();
        self.trim_messages();
        self.save();
    }

    /// Stops streaming; keeps any partial text already received.
    pub fn stop_stream(&mut self) -> bool {
        if !self.streaming {
            return false;
        }
        let partial = std::mem::take(&mut self.stream_buf);
        self.streaming = false;
        if !partial.trim().is_empty() {
            self.current_mut()
                .messages
                .push(ChatMessage::new("assistant", partial));
        }
        self.save();
        true
    }
}

/// Non-destructive description of a retry regeneration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryTurnPlan {
    pub user_idx: usize,
    pub user_text: String,
    pub has_images: bool,
    pub is_latest_user: bool,
}

/// Trims stored history to at most `max_messages` without ever separating an assistant
/// tool-call message from its `tool` results. Whole oldest turns (from one user message up to
/// the next) are dropped first; if one single turn exceeds the budget, oldest complete tool
/// batches are removed from just after that user message.
pub(super) fn trim_stored_messages(messages: &mut Vec<ChatMessage>, max_messages: usize) {
    let max_messages = max_messages.max(2);
    while messages.len() > max_messages {
        let mut users = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| m.role == "user")
            .map(|(i, _)| i);
        let _first = users.next();
        if let Some(second_user) = users.next().filter(|idx| *idx > 0) {
            messages.drain(0..second_user);
            continue;
        }
        // Single user turn (or leading non-user prefix) is larger than the cap: drop the
        // oldest complete non-user block after the leading user message.
        let start = usize::from(messages.first().is_some_and(|m| m.role == "user"));
        if start >= messages.len().saturating_sub(1) {
            break;
        }
        let mut end = start + 1;
        while end < messages.len() && messages[end].role == "tool" {
            end += 1;
        }
        messages.drain(start..end);
    }
}

/// Rough token estimate: 4 chars per token rounded up, at least 1 for non-empty text.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.chars().count().div_ceil(4).max(1)
}

/// Trims the oldest non-system history groups until the estimated token count fits
/// `max_tokens`. All system messages (including compaction summaries) and the last user
/// message with everything after it are always kept; assistant tool-call messages stay
/// grouped with their tool results, and orphan tool messages before the protected suffix
/// are skipped.
pub fn trim_messages_to_budget(messages: &mut Vec<ChatMessage>, max_tokens: usize) {
    if messages.is_empty() {
        return;
    }
    let mut remaining: usize = messages
        .iter()
        .map(|msg| estimate_tokens(&msg.content))
        .sum();
    if remaining <= max_tokens {
        return;
    }

    // Protect the last user message and following messages; otherwise the last assistant.
    let protected_start = messages
        .iter()
        .rposition(|msg| msg.role == "user")
        .or_else(|| messages.iter().rposition(|msg| msg.role == "assistant"))
        .unwrap_or(messages.len());

    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut orphan_tools: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < protected_start {
        let msg = &messages[i];
        if msg.role == "system" {
            i += 1;
            continue;
        }
        if msg.role == "tool" {
            orphan_tools.push(i);
            i += 1;
            continue;
        }
        if msg.role == "assistant" && !msg.tool_calls.is_empty() {
            let ids: Vec<&str> = msg.tool_calls.iter().map(|call| call.id.as_str()).collect();
            let mut group = vec![i];
            let mut j = i + 1;
            while j < protected_start && messages[j].role == "tool" {
                let attached = messages[j]
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| ids.contains(&id));
                if attached {
                    group.push(j);
                } else {
                    orphan_tools.push(j);
                }
                j += 1;
            }
            groups.push(group);
            i = j;
            continue;
        }
        groups.push(vec![i]);
        i += 1;
    }

    let mut dropped = vec![false; messages.len()];
    for &idx in &orphan_tools {
        dropped[idx] = true;
        remaining = remaining.saturating_sub(estimate_tokens(&messages[idx].content));
    }
    for group in &groups {
        if remaining <= max_tokens {
            break;
        }
        for &idx in group {
            dropped[idx] = true;
            remaining = remaining.saturating_sub(estimate_tokens(&messages[idx].content));
        }
    }
    if dropped.iter().any(|value| *value) {
        let mut idx = 0;
        messages.retain(|_| {
            let keep = !dropped[idx];
            idx += 1;
            keep
        });
    }
}

/// Drops tool calls without a matching tool result and orphan tool results, so an
/// interrupted agent turn (Stop / error mid-loop) never breaks the next model request.
pub(super) fn sanitize_tool_history(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let msg = &messages[i];
        if msg.role == "assistant" && !msg.tool_calls.is_empty() {
            let mut j = i + 1;
            let mut resolved: Vec<String> = Vec::new();
            while j < messages.len() && messages[j].role == "tool" {
                if let Some(id) = &messages[j].tool_call_id {
                    if msg.tool_calls.iter().any(|c| &c.id == id) && !resolved.contains(id) {
                        resolved.push(id.clone());
                    }
                }
                j += 1;
            }
            let kept_calls: Vec<ToolCall> = msg
                .tool_calls
                .iter()
                .filter(|c| resolved.contains(&c.id))
                .cloned()
                .collect();
            if !kept_calls.is_empty() {
                out.push(ChatMessage::assistant_tool_calls(
                    msg.content.clone(),
                    kept_calls,
                ));
                let mut emitted: Vec<String> = Vec::new();
                for tool in &messages[i + 1..j] {
                    let Some(id) = &tool.tool_call_id else {
                        continue;
                    };
                    if resolved.contains(id) && !emitted.contains(id) {
                        emitted.push(id.clone());
                        out.push(tool.clone());
                    }
                }
            } else if !msg.content.trim().is_empty() {
                out.push(ChatMessage::new("assistant", msg.content.clone()));
            }
            i = j;
            continue;
        }
        if msg.role == "tool" {
            i += 1;
            continue;
        }
        out.push(msg.clone());
        i += 1;
    }
    out
}

#[cfg(test)]
pub fn expand_slash_command(input: &str) -> String {
    crate::chat::commands::expand_slash_command(input, &[])
}

/// Extracts the first fenced code block's body from markdown, or `None` when absent.
pub fn extract_first_code_block(markdown: &str) -> Option<String> {
    let start = markdown.find("```")?;
    let after_open = &markdown[start + 3..];
    // Strip the optional info string on the first line.
    let body = match after_open.find('\n') {
        Some(nl) => &after_open[nl + 1..],
        None => "",
    };
    let end = body.find("\n```").or_else(|| body.find("```"))?;
    let code = body[..end].trim_end_matches(['\r', '\n']);
    if code.trim().is_empty() {
        None
    } else {
        Some(code.to_owned())
    }
}

