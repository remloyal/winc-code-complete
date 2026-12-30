//! Builds the Winc page node tree for the Chat panel and computes incremental
//! node updates while streaming. Pure functions — no I/O or RPC here.

use serde_json::{json, Value};

use crate::chat::session::{extract_first_code_block, ChatSession};
use crate::i18n::UiLocale;

pub const PAGE_ID: &str = "chat";
pub const INPUT_ID: &str = "input";
pub const STREAM_NODE_ID: &str = "stream_md";
pub const CHAT_ROOT_ID: &str = "chat_root";
const MAX_MARKDOWN_BYTES: usize = 200 * 1024;

fn clip(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn button(
    id: &str,
    label: &str,
    primary: bool,
    subtle: bool,
    compact: bool,
    tooltip: &str,
) -> Value {
    json!({
        "type": "button",
        "id": id,
        "text": label,
        "primary": primary,
        "subtle": subtle,
        "compact": compact,
        "tooltip": tooltip
    })
}

fn muted_text(text: &str) -> Value {
    json!({ "type": "text", "muted": true, "text": text })
}

fn markdown(id: &str, source: &str) -> Value {
    json!({
        "type": "markdown",
        "id": id,
        "source": clip(source, MAX_MARKDOWN_BYTES)
    })
}

pub fn stream_markdown_node(source: &str) -> Value {
    markdown(STREAM_NODE_ID, source)
}

pub fn build_nodes(
    session: &ChatSession,
    model_label: &str,
    locale: UiLocale,
    history_mode: bool,
) -> Vec<Value> {
    let head = build_header(session, model_label, locale, history_mode);
    let body = if history_mode {
        build_history(session, locale)
    } else {
        build_chat(session, locale)
    };
    let bottom = build_bottom(session, locale);

    vec![json!({
        "type": "box",
        "id": "view",
        "grow": true,
        "gap": 8,
        "children": [head, body, bottom]
    })]
}

fn build_header(
    session: &ChatSession,
    model_label: &str,
    locale: UiLocale,
    history_mode: bool,
) -> Value {
    let new_label = match locale {
        UiLocale::En => "New",
        UiLocale::Zh => "新对话",
    };
    let hist_label = match locale {
        UiLocale::En => {
            if history_mode {
                "Back"
            } else {
                "History"
            }
        }
        UiLocale::Zh => {
            if history_mode {
                "返回"
            } else {
                "历史"
            }
        }
    };
    let clear_label = match locale {
        UiLocale::En => "Clear",
        UiLocale::Zh => "清空",
    };
    let mut row_children = vec![
        button("new", new_label, false, true, true, new_label),
        button("history", hist_label, false, true, true, hist_label),
        button("clear", clear_label, false, true, true, clear_label),
        muted_text(model_label),
    ];
    let disabled = session.streaming;
    for child in &mut row_children[..3] {
        child["disabled"] = json!(disabled);
    }
    json!({
        "type": "box",
        "gap": 6,
        "children": [
            { "type": "box", "direction": "row", "gap": 4, "children": row_children },
            { "type": "separator", "bleed": true }
        ]
    })
}

fn build_history(session: &ChatSession, locale: UiLocale) -> Value {
    let mut children = Vec::new();
    if session.conversations.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "No conversations",
            UiLocale::Zh => "暂无历史会话",
        }));
    }
    for conv in &session.conversations {
        let marker = if conv.id == session.current().id {
            "● "
        } else {
            ""
        };
        children.push(button(
            &format!("conv:{}", conv.id),
            &format!("{marker}{}", conv.title),
            conv.id == session.current().id,
            conv.id != session.current().id,
            false,
            &conv.title,
        ));
    }
    json!({
        "type": "box",
        "id": "history_list",
        "grow": true,
        "gap": 4,
        "children": children
    })
}

fn build_chat(session: &ChatSession, locale: UiLocale) -> Value {
    let mut children = Vec::new();
    let current = session.current();
    if current.messages.is_empty() && !session.streaming {
        children.push(muted_text(match locale {
            UiLocale::En => {
                "Ask about your code. Commands: /explain /fix /test /doc /refactor /clear"
            }
            UiLocale::Zh => {
                "向模型提问代码问题。可用命令：/explain /fix /test /doc /refactor /clear"
            }
        }));
    }

    for (idx, msg) in current.messages.iter().enumerate() {
        match msg.role.as_str() {
            "user" => {
                children.push(json!({
                    "type": "box",
                    "style": "surface",
                    "gap": 4,
                    "children": [
                        muted_text(match locale {
                            UiLocale::En => "You",
                            UiLocale::Zh => "你",
                        }),
                        markdown(&format!("u{idx}"), &msg.content)
                    ]
                }));
            }
            _ => {
                let mut inner = vec![
                    muted_text("Winc Complete"),
                    markdown(&format!("msg_{idx}"), &msg.content),
                ];
                if extract_first_code_block(&msg.content).is_some() {
                    let apply_label = match locale {
                        UiLocale::En => "Apply code",
                        UiLocale::Zh => "应用代码",
                    };
                    inner.push(json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": [
                            button(&format!("apply:{idx}"), apply_label, false, true, true, apply_label)
                        ]
                    }));
                }
                children.push(json!({
                    "type": "box",
                    "gap": 4,
                    "children": inner
                }));
            }
        }
    }

    if session.streaming {
        let initial = if session.stream_buf.trim().is_empty() {
            "…"
        } else {
            session.stream_buf.as_str()
        };
        children.push(json!({
            "type": "box",
            "gap": 4,
            "children": [
                muted_text(match locale {
                    UiLocale::En => "Winc Complete (streaming…)",
                    UiLocale::Zh => "Winc Complete（生成中…）",
                }),
                stream_markdown_node(initial)
            ]
        }));
    }

    json!({
        "type": "box",
        "id": CHAT_ROOT_ID,
        "grow": true,
        "anchor": "end",
        "gap": 10,
        "children": children
    })
}

fn build_bottom(session: &ChatSession, locale: UiLocale) -> Value {
    let mut children = Vec::new();

    if !session.attached.is_empty() {
        let mut chips = Vec::new();
        for (i, item) in session.attached.iter().enumerate() {
            chips.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": truncate_label(&item.label, 60) },
                    button(&format!("rmctx:{i}"), "×", false, true, true, "Remove")
                ]
            }));
        }
        children.push(json!({ "type": "box", "gap": 2, "children": chips }));
    }

    let placeholder = match locale {
        UiLocale::En => "Message… (Enter to send, Shift+Enter newline; /explain /fix /test)",
        UiLocale::Zh => "输入消息…（Enter 发送，Shift+Enter 换行；/explain /fix /test）",
    };
    children.push(json!({
        "type": "input",
        "id": INPUT_ID,
        "multiline": true,
        "minLines": 5,
        "submit": "enter",
        "placeholder": placeholder,
        "value": session.draft
    }));

    let mut actions = vec![button(
        "attach",
        match locale {
            UiLocale::En => "Attach selection",
            UiLocale::Zh => "附加选区",
        },
        false,
        true,
        true,
        match locale {
            UiLocale::En => "Attach current editor selection (or file) as context",
            UiLocale::Zh => "将当前编辑器选区（无选区时为文件内容）作为上下文",
        },
    )];
    if session.streaming {
        actions.push(button(
            "stop",
            match locale {
                UiLocale::En => "Stop",
                UiLocale::Zh => "停止",
            },
            true,
            false,
            true,
            "Stop generating",
        ));
    } else {
        actions.push(button(
            "send",
            match locale {
                UiLocale::En => "Send",
                UiLocale::Zh => "发送",
            },
            true,
            false,
            true,
            "Send message",
        ));
    }
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": actions
    }));

    if let Some(err) = &session.last_error {
        children.push(json!({
            "type": "text",
            "tone": "error",
            "text": truncate_label(err, 400)
        }));
    }
    if let Some(notice) = &session.notice {
        children.push(muted_text(&truncate_label(notice, 200)));
    }

    json!({ "type": "box", "gap": 4, "children": children })
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let single_line = text.replace(['\r', '\n'], " ");
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    let mut out: String = single_line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::session::ContextItem;

    #[test]
    fn builds_tree_with_messages_attachments_and_buttons() {
        let mut s = ChatSession::load(std::env::temp_dir().join("winc_complete_page_test.json"));
        s.current_mut()
            .messages
            .push(crate::chat::session::ChatMessage::new("user", "hello"));
        s.current_mut()
            .messages
            .push(crate::chat::session::ChatMessage::new(
                "assistant",
                "```python\nreturn 1\n```",
            ));
        s.attach_context(ContextItem {
            label: "a.py:1".into(),
            code: "return 1".into(),
            target: None,
        });
        s.draft = "next".into();
        let nodes = build_nodes(&s, "deepseek/deepseek-flash", UiLocale::En, false);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("\"markdown\""));
        assert!(text.contains("apply:1"));
        assert!(text.contains("rmctx:0"));
        assert!(text.contains("\"id\":\"input\""));
        assert!(text.contains("\"submit\":\"enter\""));
        assert!(text.contains("\"value\":\"next\""));
        assert!(!text.contains("\"id\":\"stop\""));

        s.streaming = true;
        let nodes = build_nodes(&s, "m", UiLocale::Zh, false);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("\"id\":\"stop\""));

        let hist = build_nodes(&s, "m", UiLocale::En, true);
        let hist_text = serde_json::to_string(&hist).unwrap();
        assert!(hist_text.contains("conv:"));
    }
}
