//! Markdown/JSON export helpers for chat conversations.

use serde_json::json;

use crate::chat::session::Conversation;

pub fn conversation_markdown(conv: &Conversation) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", conv.title.trim()));
    if let Some(summary) = conv
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
    {
        out.push_str("## Summary of earlier messages\n\n");
        out.push_str(summary);
        out.push_str("\n\n");
    }
    for message in &conv.messages {
        match message.role.as_str() {
            "user" => {
                out.push_str("## User\n\n");
                out.push_str(message.content.trim_end());
                out.push_str("\n\n");
            }
            "assistant" => {
                out.push_str("## Assistant\n\n");
                if !message.content.trim().is_empty() {
                    out.push_str(message.content.trim_end());
                    out.push_str("\n\n");
                }
                for call in &message.tool_calls {
                    out.push_str(&format!(
                        "> Tool call `{}`: `{}`\n\n",
                        call.name,
                        clip(&call.arguments.replace(['\r', '\n'], " "), 400)
                    ));
                }
                if let Some(usage) = &message.usage {
                    let total = usage.prompt_tokens
                        + usage.completion_tokens
                        + usage.cache_hit_tokens
                        + usage.cache_miss_tokens;
                    if total > 0 {
                        out.push_str(&format!(
                            "> Tokens: {} in / {} out",
                            usage.prompt_tokens, usage.completion_tokens
                        ));
                        if usage.cache_hit_tokens + usage.cache_miss_tokens > 0 {
                            out.push_str(&format!(
                                " · cache {} hit / {} miss",
                                usage.cache_hit_tokens, usage.cache_miss_tokens
                            ));
                        }
                        out.push_str("\n\n");
                    }
                }
            }
            "tool" => {
                out.push_str("### Tool result\n\n```text\n");
                out.push_str(message.content.trim_end());
                out.push_str("\n```\n\n");
            }
            other => {
                out.push_str(&format!("## {other}\n\n"));
                out.push_str(message.content.trim_end());
                out.push_str("\n\n");
            }
        }
    }
    out.trim_end().to_owned() + "\n"
}

pub fn history_markdown(conversations: &[Conversation]) -> String {
    let mut out = String::from("# Winc Complete chat history\n\n");
    for (index, conv) in conversations.iter().enumerate() {
        if index > 0 {
            out.push_str("\n---\n\n");
        }
        out.push_str(&conversation_markdown(conv));
    }
    out
}

pub fn history_json(conversations: &[Conversation]) -> Result<String, String> {
    serde_json::to_string_pretty(&json!({ "conversations": conversations }))
        .map_err(|err| err.to_string())
}

/// Safe ASCII filename slug for a conversation title.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        if out.len() >= 24 {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
        } else if (ch.is_whitespace() || ch == '-' || ch == '_')
            && !out.is_empty()
            && !out.ends_with('-')
        {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() {
        "chat".to_owned()
    } else {
        out
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::session::ChatMessage;

    fn sample() -> Conversation {
        Conversation {
            id: 1,
            title: "Fix parser bug".into(),
            messages: vec![
                ChatMessage::new("user", "Fix the parser bug"),
                ChatMessage::assistant_tool_calls(
                    "",
                    vec![crate::chat::session::ToolCall {
                        id: "call_1".into(),
                        name: "read_file".into(),
                        arguments: r#"{"path":"src/parser.rs"}"#.into(),
                    }],
                ),
                ChatMessage::tool_result("call_1", "fn parse() {}"),
                ChatMessage::new("assistant", "Fixed the parser."),
            ],
            updated_at: 123,
            summary: Some("Earlier user requests:\n- Check lexer".into()),
            pinned: false,
        }
    }

    #[test]
    fn renders_conversation_and_history_markdown() {
        let mut conv = sample();
        conv.messages.last_mut().unwrap().usage = Some(crate::autocomplete::generate::TokenUsage {
            prompt_tokens: 34,
            completion_tokens: 9,
            cache_hit_tokens: 16,
            cache_miss_tokens: 18,
        });
        let md = conversation_markdown(&conv);
        assert!(md.starts_with("# Fix parser bug\n"), "{md}");
        assert!(md.contains("## Summary of earlier messages"), "{md}");
        assert!(md.contains("- Check lexer"), "{md}");
        assert!(md.contains("## User\n\nFix the parser bug"), "{md}");
        assert!(md.contains("> Tool call `read_file`"), "{md}");
        assert!(md.contains("```text\nfn parse() {}\n```"), "{md}");
        assert!(md.contains("## Assistant\n\nFixed the parser."), "{md}");
        assert!(
            md.contains("> Tokens: 34 in / 9 out · cache 16 hit / 18 miss"),
            "{md}"
        );

        let history = history_markdown(&[conv.clone(), conv]);
        assert!(history.contains("\n---\n"), "{history}");
    }

    #[test]
    fn exports_json_and_sanitizes_slugs() {
        let conv = sample();
        let text = history_json(&[conv]).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["conversations"][0]["title"], "Fix parser bug");
        assert_eq!(
            value["conversations"][0]["summary"],
            "Earlier user requests:\n- Check lexer"
        );
        assert_eq!(slug("Fix parser bug!"), "fix-parser-bug");
        assert_eq!(slug("修复登录页面"), "chat");
        assert_eq!(slug("  "), "chat");
    }
}
