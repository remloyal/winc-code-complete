use super::turn::sanitize_tool_history;
use super::*;

impl ChatSession {
    /// Builds the model message list: system prompt + recent history (skipping leading
    /// orphaned tool results and repairing incomplete tool-call sequences) with `context`
    /// embedded into the newest user message.
    pub fn build_model_messages(
        &self,
        system: &str,
        max_messages: usize,
        context: &[ContextItem],
        expanded: &str,
    ) -> Vec<ChatMessage> {
        let history = sanitize_tool_history(&self.current().messages);
        let mut start = history.len().saturating_sub(max_messages.max(1));
        while start < history.len() && history[start].role == "tool" {
            start += 1;
        }
        let mut out = Vec::with_capacity(history.len() - start + 2);
        out.push(ChatMessage::new("system", system));
        if let Some(summary) = self
            .current()
            .summary
            .as_deref()
            .filter(|summary| !summary.trim().is_empty())
        {
            out.push(ChatMessage::new(
                "system",
                format!("Summary of earlier conversation (compacted):\n{summary}"),
            ));
        }
        for message in &history[start..] {
            out.push(message.clone());
        }
        if !context.is_empty() {
            let idx = out
                .iter()
                .rposition(|m| m.role == "user" && m.content == expanded)
                .or_else(|| out.iter().rposition(|m| m.role == "user"));
            if let Some(idx) = idx {
                out[idx].content = build_user_content(expanded, context);
            }
        }
        out
    }
}

fn build_user_content(instruction: &str, context: &[ContextItem]) -> String {
    if context.is_empty() {
        return instruction.to_owned();
    }
    let mut out = String::new();
    for item in context {
        let code: String = item.code.chars().take(MAX_CONTEXT_CHARS).collect();
        out.push_str("<code label=\"");
        out.push_str(&escape_attr(&item.label));
        out.push_str("\">\n");
        out.push_str(&code);
        out.push_str("\n</code>\n");
    }
    out.push('\n');
    out.push_str(instruction);
    out
}

fn escape_attr(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

