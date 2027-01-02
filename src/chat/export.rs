//! Markdown/JSON/HTML export helpers for chat conversations.

use serde_json::json;

use crate::chat::session::{Conversation, GoalPhase};

fn goal_phase_label(phase: GoalPhase) -> &'static str {
    match phase {
        GoalPhase::Active => "Active",
        GoalPhase::Paused => "Paused",
        GoalPhase::Blocked => "Blocked",
        GoalPhase::Complete => "Complete",
    }
}

pub fn conversation_markdown(conv: &Conversation) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", conv.title.trim()));
    if let Some(goal) = &conv.goal {
        let rounds = match goal.max_rounds {
            Some(max) => format!("{}/{}", goal.rounds, max),
            None => goal.rounds.to_string(),
        };
        out.push_str("## Goal\n\n");
        out.push_str(&format!("**Objective:** {}\n\n", goal.objective.trim()));
        out.push_str(&format!(
            "- Phase: {}\n- Rounds: {rounds}\n",
            goal_phase_label(goal.phase)
        ));
        if let Some(blocker) = goal
            .blocker
            .as_deref()
            .map(str::trim)
            .filter(|blocker| !blocker.is_empty())
        {
            out.push_str(&format!("- Blocker: {blocker}\n"));
        }
        out.push('\n');
    }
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
                match message.goal_round {
                    Some(round) => out.push_str(&format!("## Goal round {round}\n\n")),
                    None => out.push_str("## User\n\n"),
                }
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

const HTML_STYLE: &str = r#"
:root {
  color-scheme: light dark;
  --bg: #f7f8fa;
  --card: #ffffff;
  --fg: #1f2328;
  --muted: #57606a;
  --border: #d8dee4;
  --code-bg: #f0f2f5;
  --user-bg: #eef4ff;
  --tool-bg: #f6f3ff;
  --summary-bg: #fff8e6;
  --accent: #0969da;
}
@media (prefers-color-scheme: dark) {
  :root {
    --bg: #0d1117;
    --card: #161b22;
    --fg: #e6edf3;
    --muted: #8b949e;
    --border: #30363d;
    --code-bg: #21262d;
    --user-bg: #12233b;
    --tool-bg: #221b33;
    --summary-bg: #2b2416;
    --accent: #58a6ff;
  }
}
* { box-sizing: border-box; }
body { margin: 0; padding: 24px 16px; background: var(--bg); color: var(--fg);
  font: 15px/1.6 -apple-system, BlinkMacSystemFont, "Segoe UI", "Microsoft YaHei", sans-serif; }
.wrap { max-width: 900px; margin: 0 auto; }
.conv, .history-header { background: var(--card); border: 1px solid var(--border);
  border-radius: 10px; padding: 20px 24px; }
h1, h2, h4 { margin: 0 0 8px; line-height: 1.3; }
h1 { font-size: 1.5rem; }
h2 { font-size: 1.3rem; }
h4.md-heading { font-size: 1.05rem; margin: 10px 0 4px; }
.meta { color: var(--muted); font-size: 0.85rem; display: flex; gap: 10px; flex-wrap: wrap; }
.badge { border: 1px solid var(--border); border-radius: 999px; padding: 0 8px; color: var(--accent); }
.divider { border: 0; border-top: 1px solid var(--border); margin: 28px 0; }
.summary { background: var(--summary-bg); border: 1px solid var(--border);
  border-radius: 8px; padding: 12px 16px; margin: 16px 0; }
.summary-title, .tools-title { font-weight: 600; font-size: 0.85rem; color: var(--muted); margin-bottom: 6px; }
.msg { border: 1px solid var(--border); border-radius: 8px; padding: 12px 16px; margin-top: 12px; }
.msg.user { background: var(--user-bg); }
.msg.tool { background: var(--tool-bg); }
.role { font-size: 0.8rem; font-weight: 700; letter-spacing: 0.03em; color: var(--muted); text-transform: uppercase; }
.body { white-space: pre-wrap; overflow-wrap: anywhere; }
.body > :first-child { margin-top: 0; }
pre { background: var(--code-bg); border: 1px solid var(--border); border-radius: 6px;
  padding: 10px 12px; overflow: auto; margin: 8px 0; white-space: pre; }
code { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 0.9em; }
:not(pre) > code { background: var(--code-bg); border-radius: 4px; padding: 1px 4px; }
.tools { margin-top: 10px; }
.tool-call { border-top: 1px dashed var(--border); padding-top: 8px; margin-top: 8px; }
.tool-name { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; color: var(--accent); font-size: 0.9em; }
.tool-args { margin: 4px 0 0; font-size: 0.85em; }
.tool-id, .usage { color: var(--muted); font-size: 0.82rem; margin-top: 6px; }
.empty { color: var(--muted); padding: 16px 0; }
"#;

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_emphasis(escaped: &str) -> String {
    let mut out = String::new();
    let bytes = escaped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(end) = escaped[i + 2..].find("**") {
                out.push_str("<strong>");
                out.push_str(&escaped[i + 2..i + 2 + end]);
                out.push_str("</strong>");
                i += end + 4;
                continue;
            }
        }
        if (bytes[i] == b'*' || bytes[i] == b'_')
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            let marker = bytes[i] as char;
            if let Some(end) = escaped[i + 1..].find(marker) {
                let inner = &escaped[i + 1..i + 1 + end];
                if !inner.is_empty() && !inner.starts_with(' ') && !inner.ends_with(' ') {
                    out.push_str("<em>");
                    out.push_str(inner);
                    out.push_str("</em>");
                    i += end + 2;
                    continue;
                }
            }
        }
        let ch = escaped[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn render_inline(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(pos) = rest.find('`') {
        out.push_str(&render_emphasis(&escape_html(&rest[..pos])));
        let after = &rest[pos + 1..];
        if let Some(end) = after.find('`') {
            out.push_str("<code>");
            out.push_str(&escape_html(&after[..end]));
            out.push_str("</code>");
            rest = &after[end + 1..];
        } else {
            out.push_str("&#96;");
            rest = after;
        }
    }
    out.push_str(&render_emphasis(&escape_html(rest)));
    out
}

fn clean_language(lang: &str) -> String {
    let token = lang.split_whitespace().next().unwrap_or("");
    token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '#'))
        .collect()
}

/// Escapes all content before applying a small safe subset of Markdown.
fn render_markdown(text: &str) -> String {
    let mut out = String::new();
    let mut code_lines: Vec<String> = Vec::new();
    let mut code_lang = String::new();
    let mut in_code = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_code {
                out.push_str("<pre><code");
                if !code_lang.is_empty() {
                    out.push_str(&format!(" class=\"language-{}\"", escape_html(&code_lang)));
                }
                out.push('>');
                out.push_str(&escape_html(&code_lines.join("\n")));
                out.push_str("</code></pre>\n");
                code_lines.clear();
                code_lang.clear();
                in_code = false;
            } else {
                in_code = true;
                code_lang = clean_language(trimmed.trim_start_matches('`'));
            }
            continue;
        }
        if in_code {
            code_lines.push(line.to_owned());
            continue;
        }
        let heading = line.trim_start_matches(' ').trim_start_matches('\t');
        let hashes = heading.bytes().take_while(|b| *b == b'#').count();
        if (1..=3).contains(&hashes)
            && heading
                .as_bytes()
                .get(hashes)
                .is_some_and(|b| b.is_ascii_whitespace())
        {
            out.push_str("<h4 class=\"md-heading\">");
            out.push_str(&render_inline(heading[hashes..].trim_start()));
            out.push_str("</h4>\n");
        } else {
            out.push_str(&render_inline(line));
            out.push('\n');
        }
    }
    if in_code {
        out.push_str("<pre><code");
        if !code_lang.is_empty() {
            out.push_str(&format!(" class=\"language-{}\"", escape_html(&code_lang)));
        }
        out.push('>');
        out.push_str(&escape_html(&code_lines.join("\n")));
        out.push_str("</code></pre>\n");
    }
    out.trim_end().to_owned()
}

fn format_timestamp(millis: u64) -> Option<String> {
    if millis == 0 {
        return None;
    }
    let days = (millis / 86_400_000) as i64;
    let secs = (millis % 86_400_000) / 1000;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    Some(format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    ))
}

fn html_document(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{}</title>\n<style>{}</style>\n</head>\n<body>\n\
         <main class=\"wrap\">\n{}\n</main>\n</body>\n</html>\n",
        escape_html(title),
        HTML_STYLE,
        body
    )
}

fn render_conversation(conv: &Conversation, heading: &str) -> String {
    let mut out = format!(
        "<section class=\"conv\">\n<{heading}>{}</{heading}>\n",
        escape_html(conv.title.trim())
    );
    let mut meta = vec![format!("Conversation #{}", conv.id)];
    if conv.pinned {
        meta.push("<span class=\"badge\">Pinned</span>".to_owned());
    }
    if let Some(time) = format_timestamp(conv.updated_at) {
        meta.push(time);
    }
    out.push_str(&format!(
        "<div class=\"meta\">{}</div>\n",
        meta.join("<span>·</span>")
    ));

    if let Some(goal) = &conv.goal {
        let rounds = match goal.max_rounds {
            Some(max) => format!("{}/{}", goal.rounds, max),
            None => goal.rounds.to_string(),
        };
        out.push_str("<aside class=\"summary goal\"><div class=\"summary-title\">Goal</div>\n");
        out.push_str(&format!(
            "<div class=\"body\"><div><strong>Objective:</strong> {}</div>\n",
            escape_html(goal.objective.trim())
        ));
        out.push_str(&format!(
            "<div>Phase: {} · Rounds: {}</div>\n",
            escape_html(goal_phase_label(goal.phase)),
            escape_html(&rounds)
        ));
        if let Some(blocker) = goal
            .blocker
            .as_deref()
            .map(str::trim)
            .filter(|blocker| !blocker.is_empty())
        {
            out.push_str(&format!(
                "<div>Blocker: {}</div>\n",
                escape_html(blocker)
            ));
        }
        out.push_str("</div></aside>\n");
    }

    if let Some(summary) = conv
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str("<aside class=\"summary\"><div class=\"summary-title\">Summary of earlier messages</div>\n");
        out.push_str("<div class=\"body\">");
        out.push_str(&render_markdown(summary));
        out.push_str("</div></aside>\n");
    }

    if conv.messages.is_empty() {
        out.push_str("<p class=\"empty\">No messages in this conversation.</p>\n");
    }
    for message in &conv.messages {
        let (class, label) = match message.role.as_str() {
            "user" => (
                "user",
                match message.goal_round {
                    Some(round) => format!("Goal round {round}"),
                    None => "User".to_owned(),
                },
            ),
            "assistant" => ("assistant", "Assistant".to_owned()),
            "tool" => ("tool", "Tool".to_owned()),
            other => ("other", other.to_owned()),
        };
        out.push_str(&format!(
            "<article class=\"msg msg-{class}\"><div class=\"role\">{}</div>\n",
            escape_html(&label)
        ));
        if class == "tool" {
            if let Some(id) = &message.tool_call_id {
                out.push_str(&format!(
                    "<div class=\"tool-id\">Tool call ID: {}</div>\n",
                    escape_html(id)
                ));
            }
        }
        if !message.content.trim().is_empty() {
            let rendered = if class == "tool" {
                format!(
                    "<pre><code>{}</code></pre>",
                    escape_html(message.content.trim_end())
                )
            } else {
                render_markdown(message.content.trim_end())
            };
            out.push_str(&format!("<div class=\"body\">{rendered}</div>\n"));
        }
        if class == "assistant" && !message.tool_calls.is_empty() {
            out.push_str("<div class=\"tools\"><div class=\"tools-title\">Tool calls</div>\n");
            for call in &message.tool_calls {
                out.push_str(&format!(
                    "<div class=\"tool-call\"><span class=\"tool-name\">{}</span>\n\
                     <pre class=\"tool-args\">{}</pre></div>\n",
                    escape_html(&call.name),
                    escape_html(&clip(&call.arguments.replace(['\r', '\n'], " "), 400))
                ));
            }
            out.push_str("</div>\n");
        }
        if let Some(usage) = &message.usage {
            let total = usage.prompt_tokens
                + usage.completion_tokens
                + usage.cache_hit_tokens
                + usage.cache_miss_tokens;
            if total > 0 {
                let mut line = format!(
                    "Tokens: {} in / {} out",
                    usage.prompt_tokens, usage.completion_tokens
                );
                if usage.cache_hit_tokens + usage.cache_miss_tokens > 0 {
                    line.push_str(&format!(
                        " · cache {} hit / {} miss",
                        usage.cache_hit_tokens, usage.cache_miss_tokens
                    ));
                }
                out.push_str(&format!(
                    "<div class=\"usage\">{}</div>\n",
                    escape_html(&line)
                ));
            }
        }
        out.push_str("</article>\n");
    }
    out.push_str("</section>\n");
    out
}

/// Self-contained HTML export of a single conversation.
pub fn conversation_html(conv: &Conversation) -> String {
    let title = conv.title.trim();
    let title = if title.is_empty() { "New chat" } else { title };
    html_document(title, &render_conversation(conv, "h1"))
}

/// Self-contained HTML export of multiple conversations in order.
pub fn history_html(conversations: &[Conversation]) -> String {
    if conversations.is_empty() {
        return html_document(
            "Winc Complete chat history",
            "<p class=\"empty\">No conversations</p>",
        );
    }
    let mut body = format!(
        "<header class=\"history-header\"><h1>Winc Complete chat history</h1>\n\
         <div class=\"meta\">{} conversation{}</div></header>\n",
        conversations.len(),
        if conversations.len() == 1 { "" } else { "s" }
    );
    for (index, conv) in conversations.iter().enumerate() {
        if index > 0 {
            body.push_str("<hr class=\"divider\">\n");
        }
        body.push_str(&render_conversation(conv, "h2"));
    }
    html_document("Winc Complete chat history", &body)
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
            title_locked: false,
            acp_session_id: None,
            agent_backend: None,
            acp_agent: None,
            delegated_tasks: Vec::new(),
            subagent_tasks: Vec::new(),
            subagent_sessions: Vec::new(),
            goal: None,
            pending_plan_review: None,
        }
    }

    #[test]
    fn renders_conversation_and_history_markdown() {
        let mut conv = sample();
        conv.messages.last_mut().unwrap().usage = Some(crate::autocomplete::generate::TokenUsage {
            cache_write_tokens: 0,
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

    #[test]
    fn html_escapes_xss_everywhere() {
        let mut conv = sample();
        conv.title = "<script>alert(1)</script> \"title\" & 'x'".into();
        conv.summary = Some("<img src=x onerror=alert(1)>".into());
        conv.messages[0].content = "<script>alert(1)</script>".into();
        conv.messages[3].content = "<b>raw</b> & \"quoted\"".into();
        conv.messages[3]
            .tool_calls
            .push(crate::chat::session::ToolCall {
                id: "c2".into(),
                name: "<script>".into(),
                arguments: "{\"x\":\"<script>alert(1)</script>\"}".into(),
            });
        conv.goal = Some(crate::chat::session::GoalState::new(
            "<script>goal()</script> & objective",
        ));
        let html = conversation_html(&conv);
        assert!(html.starts_with("<!DOCTYPE html>\n"), "{html}");
        assert!(html.contains("<meta charset=\"utf-8\">"), "{html}");
        assert!(html.contains("<style>"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(!html.contains("<img "), "{html}");
        assert!(!html.contains("<b>raw</b>"), "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{html}"
        );
        assert!(
            html.contains("&quot;title&quot; &amp; &#39;x&#39;"),
            "{html}"
        );
        assert!(
            html.contains("&lt;img src=x onerror=alert(1)&gt;"),
            "{html}"
        );
        assert!(
            html.contains("&lt;b&gt;raw&lt;/b&gt; &amp; &quot;quoted&quot;"),
            "{html}"
        );
        assert!(html.contains("Goal"), "{html}");
        assert!(
            html.contains("&lt;script&gt;goal()&lt;/script&gt; &amp; objective"),
            "{html}"
        );
    }

    #[test]
    fn exports_goal_state_and_goal_round_labels() {
        let mut conv = sample();
        let mut goal = crate::chat::session::GoalState::new("Ship the parser");
        goal.phase = GoalPhase::Paused;
        goal.rounds = 2;
        goal.max_rounds = Some(5);
        goal.blocker = Some("Waiting for <input>".into());
        conv.goal = Some(goal);
        conv.messages[0].goal_round = Some(2);

        let md = conversation_markdown(&conv);
        assert!(md.contains("## Goal\n\n**Objective:** Ship the parser"), "{md}");
        assert!(md.contains("- Phase: Paused"), "{md}");
        assert!(md.contains("- Rounds: 2/5"), "{md}");
        assert!(md.contains("- Blocker: Waiting for <input>"), "{md}");
        assert!(md.contains("## Goal round 2\n\n"), "{md}");

        let html = conversation_html(&conv);
        assert!(html.contains("class=\"summary goal\""), "{html}");
        assert!(html.contains("<strong>Objective:</strong> Ship the parser"), "{html}");
        assert!(html.contains("Phase: Paused · Rounds: 2/5"), "{html}");
        assert!(html.contains("Blocker: Waiting for &lt;input&gt;"), "{html}");
        assert!(html.contains("<div class=\"role\">Goal round 2</div>"), "{html}");

        let json = history_json(&[conv]).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let goal = &value["conversations"][0]["goal"];
        assert_eq!(goal["objective"], "Ship the parser");
        assert_eq!(goal["phase"], "paused");
        assert_eq!(goal["rounds"], 2);
        assert_eq!(goal["max_rounds"], 5);
        assert_eq!(value["conversations"][0]["messages"][0]["goal_round"], 2);
    }

    #[test]
    fn html_renders_code_blocks_inline_code_and_headings() {
        let mut conv = sample();
        conv.messages[0].content =
            "# Title\nUse `fn main()` and **bold** *italic*.\n\nLine two\n```rust\nlet x = 1 < 2;\n```\nDone".into();
        let html = conversation_html(&conv);
        assert!(
            html.contains("<h4 class=\"md-heading\">Title</h4>"),
            "{html}"
        );
        assert!(html.contains("<code>fn main()</code>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("<em>italic</em>"), "{html}");
        assert!(
            html.contains("<pre><code class=\"language-rust\">let x = 1 &lt; 2;</code></pre>"),
            "{html}"
        );
        assert!(html.contains("Line two"), "{html}");
        assert!(html.contains("Done"), "{html}");
        assert!(html.contains("white-space: pre-wrap"), "{html}");
    }

    #[test]
    fn html_includes_summary_tool_calls_and_usage() {
        let mut conv = sample();
        conv.pinned = true;
        conv.updated_at = 1_700_000_000_000;
        conv.messages.last_mut().unwrap().usage = Some(crate::autocomplete::generate::TokenUsage {
            cache_write_tokens: 0,
            prompt_tokens: 34,
            completion_tokens: 9,
            cache_hit_tokens: 16,
            cache_miss_tokens: 18,
        });
        let html = conversation_html(&conv);
        assert!(html.contains("Summary of earlier messages"), "{html}");
        assert!(html.contains("- Check lexer"), "{html}");
        assert!(html.contains("Tool calls"), "{html}");
        assert!(html.contains("read_file"), "{html}");
        assert!(html.contains("Tool call ID: call_1"), "{html}");
        assert!(html.contains("Tokens: 34 in / 9 out"), "{html}");
        assert!(html.contains("cache 16 hit / 18 miss"), "{html}");
        assert!(html.contains("Pinned"), "{html}");
        assert!(html.contains("2023-11-14"), "{html}");
    }

    #[test]
    fn html_history_multiple_empty_and_chinese() {
        let empty = history_html(&[]);
        assert!(empty.starts_with("<!DOCTYPE html>\n"), "{empty}");
        assert!(empty.contains("No conversations"), "{empty}");
        assert!(empty.contains("</html>"), "{empty}");

        let mut conv = sample();
        conv.title = "修复解析器 问题".into();
        conv.messages[0].content = "中文内容 & <标签>".into();
        assert!(conversation_html(&conv).contains("修复解析器 问题"));
        assert!(conversation_html(&conv).contains("中文内容 &amp; &lt;标签&gt;"));

        let history = history_html(&[conv.clone(), conv.clone()]);
        assert!(history.contains("<hr class=\"divider\">"), "{history}");
        assert!(history.contains("2 conversations"), "{history}");
        assert_eq!(history.matches("<section class=\"conv\">").count(), 2);

        let mut blank = conv;
        blank.messages.clear();
        let blank_html = conversation_html(&blank);
        assert!(
            blank_html.contains("No messages in this conversation."),
            "{blank_html}"
        );
        assert!(blank_html.contains("修复解析器 问题"), "{blank_html}");
    }
}
