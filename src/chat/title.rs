//! Helpers for generating a short conversation title with the chat model.

use crate::chat::session::ChatMessage;

const MAX_INPUT_CHARS: usize = 1500;
const MAX_TITLE_CHARS: usize = 60;

const TITLE_SYSTEM_PROMPT: &str =
    "Generate a concise conversation title of 3-8 words (at most 40-60 characters) in the same \
     language as the user's message. Reply with only the title: no quotes, markdown, or trailing \
     punctuation.";

/// Builds the system+user messages asking the model for a short conversation title.
pub fn build_title_messages(first_user: &str) -> Vec<ChatMessage> {
    let excerpt: String = first_user.trim().chars().take(MAX_INPUT_CHARS).collect();
    vec![
        ChatMessage::new("system", TITLE_SYSTEM_PROMPT),
        ChatMessage::new(
            "user",
            format!(
                "Create a short title for this conversation based on the first user message:\n\n{excerpt}"
            ),
        ),
    ]
}

/// Cleans a generated title: first non-empty line, strip surrounding quotes/backticks/markdown heading/`Title:` prefix, collapse whitespace, trim trailing punctuation, cap to 60 chars; None if empty.
pub fn clean_title(raw: &str) -> Option<String> {
    let mut text = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    loop {
        let before = text;
        text = text.trim();
        if text != before {
            continue;
        }

        let without_heading = text.trim_start_matches('#').trim_start();
        if without_heading != text {
            text = without_heading;
            continue;
        }
        if let Some(rest) = text.strip_prefix("**") {
            text = rest.trim_start();
            continue;
        }
        if let Some(rest) = text.strip_suffix("**") {
            text = rest.trim_end();
            continue;
        }
        if let Some(rest) = strip_title_prefix(text) {
            text = rest;
            continue;
        }
        if let Some(inner) = strip_quote_wrapper(text) {
            text = inner;
            continue;
        }

        let without_punctuation = trim_trailing_punctuation(text);
        if without_punctuation != text {
            text = without_punctuation;
            continue;
        }
        let without_quotes = trim_trailing_quotes(text);
        if without_quotes != text {
            text = without_quotes;
            continue;
        }
        break;
    }

    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = collapsed.chars().take(MAX_TITLE_CHARS).collect();
    let cleaned = capped.trim_end();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

fn strip_title_prefix(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    let keyword = ["title", "标题"]
        .into_iter()
        .find(|keyword| lower.starts_with(keyword))?;
    let rest = &text[keyword.len()..];
    let rest = rest.trim_start_matches('*').trim_start();
    let rest = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：'))?;
    Some(rest.trim_start())
}

fn strip_quote_wrapper(text: &str) -> Option<&str> {
    if text.chars().count() < 2 {
        return None;
    }
    let first = text.chars().next()?;
    let last = text.chars().next_back()?;
    let closing = match first {
        '"' => '"',
        '\'' => '\'',
        '`' => '`',
        '“' => '”',
        '‘' => '’',
        _ => return None,
    };
    if last != closing {
        return None;
    }
    Some(&text[first.len_utf8()..text.len() - last.len_utf8()])
}

fn trim_trailing_punctuation(text: &str) -> &str {
    text.trim_end().trim_end_matches(|ch: char| {
        matches!(
            ch,
            '.' | '。' | '!' | '！' | '?' | '？' | ':' | '：' | ';' | '；' | ',' | '，'
        )
    })
}

fn trim_trailing_quotes(text: &str) -> &str {
    text.trim_end().trim_end_matches(is_quote)
}

fn is_quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '`' | '“' | '”' | '‘' | '’')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_messages_with_truncated_first_user_text() {
        let messages = build_title_messages(&format!("  {}  ", "x".repeat(5000)));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].role, "system");
        assert!(messages[0].content.contains("same language"));
        assert!(messages[0].content.contains("only the title"));
        assert_eq!(messages[1].role, "user");
        let excerpt = messages[1].content.rsplit("\n\n").next().unwrap();
        assert_eq!(excerpt.chars().count(), 1500);
        assert!(excerpt.chars().all(|c| c == 'x'));

        let short = build_title_messages("fix the login bug");
        assert!(short[1].content.contains("fix the login bug"));
    }

    #[test]
    fn cleans_quotes_markdown_and_prefixes() {
        assert_eq!(
            clean_title("\"Fix login bug.\""),
            Some("Fix login bug".to_owned())
        );
        assert_eq!(
            clean_title("“修复登录问题？”"),
            Some("修复登录问题".to_owned())
        );
        assert_eq!(
            clean_title("**Title:** `Update docs!`"),
            Some("Update docs".to_owned())
        );
        assert_eq!(
            clean_title("## 标题：优化代码性能。"),
            Some("优化代码性能".to_owned())
        );
        assert_eq!(
            clean_title("Title: \"Refactor parser\"."),
            Some("Refactor parser".to_owned())
        );
    }

    #[test]
    fn uses_first_non_empty_line_and_collapses_whitespace() {
        assert_eq!(
            clean_title("\n  \n  Fix   login\tbug.  \nSecond line"),
            Some("Fix login bug".to_owned())
        );
    }

    #[test]
    fn caps_title_length_and_returns_none_for_empty() {
        let ascii = clean_title(&"a".repeat(100)).unwrap();
        assert_eq!(ascii.chars().count(), 60);
        let unicode = clean_title(&"中".repeat(80)).unwrap();
        assert_eq!(unicode.chars().count(), 60);
        assert!(unicode.chars().all(|c| c == '中'));
        assert_eq!(clean_title("  \n\t "), None);
        assert_eq!(clean_title("\"\""), None);
    }
}
