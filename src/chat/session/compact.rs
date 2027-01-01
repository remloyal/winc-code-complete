use super::history::clip_chars;
use super::persistence::unix_millis;
use super::*;

impl ChatSession {
    /// Compacts older messages into a local summary, keeping the last `keep_user_turns`
    /// user turns (and all of their replies/tool messages). Returns `(summarized, kept)`.
    pub fn compact_current(&mut self, keep_user_turns: usize) -> Option<(usize, usize)> {
        if self.streaming {
            return None;
        }
        let user_indices: Vec<usize> = self
            .current()
            .messages
            .iter()
            .enumerate()
            .filter_map(|(idx, msg)| (msg.role == "user").then_some(idx))
            .collect();
        let keep = keep_user_turns.max(1);
        if user_indices.len() <= keep {
            return None;
        }
        let split = user_indices[user_indices.len() - keep];
        if split == 0 {
            return None;
        }
        let older: Vec<ChatMessage> = self.current().messages[..split].to_vec();
        let summary = summarize_messages(&older);
        let combined = match self
            .current()
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|prev| !prev.is_empty())
        {
            Some(prev) => format!("{prev}\n{summary}"),
            None => summary,
        };
        let combined = clip_summary(&combined, MAX_SUMMARY_CHARS);
        let conv = self.current_mut();
        conv.messages.drain(..split);
        conv.summary = Some(combined);
        conv.updated_at = unix_millis();
        self.last_error = None;
        self.notice = None;
        self.save();
        let kept = self.current().messages.len();
        Some((split, kept))
    }

    /// Compacts automatically when the current conversation grows too large.
    pub fn auto_compact_if_needed(&mut self) -> Option<(usize, usize)> {
        if self.streaming {
            return None;
        }
        let messages = &self.current().messages;
        let chars: usize = messages.iter().map(|m| m.content.len()).sum();
        if messages.len() <= AUTO_COMPACT_MESSAGES && chars <= AUTO_COMPACT_CHARS {
            return None;
        }
        self.compact_current(4)
    }
}

/// Case-insensitive match of a conversation title or any message content against `query`.
/// Builds a short local summary from compacted messages (user requests and tools used).
fn summarize_messages(messages: &[ChatMessage]) -> String {
    let mut user_lines: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    for message in messages {
        match message.role.as_str() {
            "user" => {
                let line = message
                    .content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !line.is_empty() {
                    let clipped = clip_chars(&line, 140);
                    if user_lines.last() != Some(&clipped) {
                        user_lines.push(clipped);
                    }
                }
            }
            "assistant" => {
                for call in &message.tool_calls {
                    if !tools.contains(&call.name) {
                        tools.push(call.name.clone());
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    if !user_lines.is_empty() {
        let show_from = user_lines.len().saturating_sub(12);
        out.push_str("Earlier user requests:\n");
        if show_from > 0 {
            out.push_str(&format!("- ({} earlier requests omitted)\n", show_from));
        }
        for line in &user_lines[show_from..] {
            out.push_str(&format!("- {line}\n"));
        }
    }
    if !tools.is_empty() {
        out.push_str(&format!("Tools used earlier: {}\n", tools.join(", ")));
    }
    if out.trim().is_empty() {
        out.push_str("(Earlier messages omitted)\n");
    }
    out.trim_end().to_owned()
}

fn clip_summary(summary: &str, max_chars: usize) -> String {
    if summary.chars().count() <= max_chars {
        return summary.to_owned();
    }
    let mut out: String = summary.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

