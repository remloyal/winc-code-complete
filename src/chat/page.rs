//! Builds the Winc page node tree for the Chat/Agent panel and computes incremental
//! node updates while streaming. Pure functions — no I/O or RPC here.

use serde_json::{json, Value};

use crate::chat::session::{extract_first_code_block, ChatMessage, ChatSession, ToolCall};
use crate::chat::tools;
use crate::chat::EditedFile;
use crate::i18n::UiLocale;

pub const PAGE_ID: &str = "chat";
pub const INPUT_ID: &str = "input";
pub const HISTORY_SEARCH_ID: &str = "history_search";
pub const HISTORY_LIST_ID: &str = "history_list";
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

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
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
    agent_mode: bool,
    pending_approval: Option<(&str, &str)>,
    edited_paths: &[EditedFile],
) -> Vec<Value> {
    let head = build_header(session, model_label, locale, history_mode, agent_mode);
    let body = if history_mode {
        build_history(session, locale)
    } else {
        build_chat(session, locale, agent_mode, pending_approval, edited_paths)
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
    agent_mode: bool,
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
    let mode_label = match (agent_mode, locale) {
        (true, UiLocale::En) => "Mode: Agent",
        (false, UiLocale::En) => "Mode: Chat",
        (true, UiLocale::Zh) => "模式：Agent",
        (false, UiLocale::Zh) => "模式：Chat",
    };
    let mode_tip = match locale {
        UiLocale::En => "Switch between Chat and Agent (tool calling)",
        UiLocale::Zh => "在 Chat 与 Agent（工具调用）之间切换",
    };
    let mut row_children = vec![
        button("new", new_label, false, true, true, new_label),
        button("history", hist_label, false, true, true, hist_label),
        button("clear", clear_label, false, true, true, clear_label),
        button("mode", mode_label, agent_mode, !agent_mode, true, mode_tip),
        muted_text(model_label),
    ];
    let disabled = session.streaming;
    for child in &mut row_children[..4] {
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
    let search_placeholder = match locale {
        UiLocale::En => "Search conversations…",
        UiLocale::Zh => "搜索历史会话…",
    };
    let search = json!({
        "type": "input",
        "id": HISTORY_SEARCH_ID,
        "placeholder": search_placeholder,
        "value": session.history_query
    });
    json!({
        "type": "box",
        "gap": 4,
        "children": [search, history_list_node(session, locale)]
    })
}

pub fn history_list_node(session: &ChatSession, locale: UiLocale) -> Value {
    let mut children = Vec::new();
    let filtered: Vec<_> = session
        .conversations
        .iter()
        .filter(|conv| {
            crate::chat::session::conversation_matches_query(conv, &session.history_query)
        })
        .collect();
    if session.conversations.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "No conversations",
            UiLocale::Zh => "暂无历史会话",
        }));
    } else if filtered.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "No matching conversations",
            UiLocale::Zh => "没有匹配的会话",
        }));
    }
    let rename_label = match locale {
        UiLocale::En => "Rename",
        UiLocale::Zh => "重命名",
    };
    let delete_label = match locale {
        UiLocale::En => "Delete",
        UiLocale::Zh => "删除",
    };
    let confirm_label = match locale {
        UiLocale::En => "Confirm delete",
        UiLocale::Zh => "确认删除",
    };
    for conv in filtered {
        let marker = if conv.id == session.current().id {
            "● "
        } else {
            ""
        };
        let mut row = vec![button(
            &format!("conv:{}", conv.id),
            &format!("{marker}{}", conv.title),
            conv.id == session.current().id,
            conv.id != session.current().id,
            false,
            &conv.title,
        )];
        if session.pending_delete == Some(conv.id) {
            row.push(button(
                &format!("confirmdelconv:{}", conv.id),
                confirm_label,
                true,
                false,
                true,
                confirm_label,
            ));
        } else {
            row.push(button(
                &format!("rename:{}", conv.id),
                rename_label,
                false,
                true,
                true,
                rename_label,
            ));
            row.push(button(
                &format!("delconv:{}", conv.id),
                delete_label,
                false,
                true,
                true,
                delete_label,
            ));
        }
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": row
        }));
    }
    json!({
        "type": "box",
        "id": HISTORY_LIST_ID,
        "grow": true,
        "gap": 4,
        "children": children
    })
}

fn tool_call_card(call: &ToolCall) -> Value {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let summary = if args.is_object() {
        if tools::is_known_tool(&call.name) {
            tools::summarize_args(&call.name, &args)
        } else {
            // ACP tool calls carry their title in `name`; the raw input is shown in the approval
            // card or tool result instead of duplicating the title.
            String::new()
        }
    } else {
        clip_chars(&call.arguments, 80)
    };
    let mut spans = vec![
        json!({ "text": "tool ", "dim": true }),
        json!({ "text": clip_chars(&call.name, 120), "bold": true }),
    ];
    if !summary.is_empty() {
        spans.push(json!({ "text": format!("  {summary}"), "dim": true }));
    }
    json!({
        "type": "box",
        "style": "rail",
        "gap": 2,
        "children": [
            {
                "type": "text",
                "spans": spans
            }
        ]
    })
}

fn tool_result_card(name: &str, content: &str) -> Value {
    let preview = clip_chars(content.trim_end(), 1200);
    json!({
        "type": "box",
        "style": "rail",
        "gap": 2,
        "children": [
            {
                "type": "text",
                "spans": [
                    { "text": "result ", "dim": true },
                    { "text": name, "bold": true }
                ]
            },
            { "type": "text", "mono": true, "muted": true, "text": preview }
        ]
    })
}

fn tool_name_for(messages: &[ChatMessage], tool_call_id: &str) -> String {
    for message in messages.iter().rev() {
        if let Some(name) = message
            .tool_calls
            .iter()
            .find(|c| c.id == tool_call_id)
            .map(|c| c.name.clone())
        {
            return name;
        }
    }
    "tool".to_owned()
}

fn build_chat(
    session: &ChatSession,
    locale: UiLocale,
    agent_mode: bool,
    pending_approval: Option<(&str, &str)>,
    edited_paths: &[EditedFile],
) -> Value {
    let mut children = Vec::new();
    let current = session.current();
    if current.messages.is_empty() && !session.streaming {
        children.push(muted_text(match (agent_mode, locale) {
            (false, UiLocale::En) => {
                "Ask about your code. Commands: /explain /fix /test /doc /refactor /clear"
            }
            (false, UiLocale::Zh) => {
                "向模型提问代码问题。可用命令：/explain /fix /test /doc /refactor /clear"
            }
            (true, UiLocale::En) => {
                "Agent mode: the model can inspect and edit workspace files. Writes and commands need your approval."
            }
            (true, UiLocale::Zh) => {
                "Agent 模式：模型可读取和修改工作区文件；写文件与运行命令需你批准。"
            }
        }));
        if !session.custom_commands.is_empty() && !agent_mode {
            let names = session
                .custom_commands
                .iter()
                .map(|name| format!("/{name}"))
                .collect::<Vec<_>>()
                .join(" ");
            let text = match locale {
                UiLocale::En => format!("Custom commands: {names}"),
                UiLocale::Zh => format!("自定义命令：{names}"),
            };
            children.push(muted_text(&text));
        }
    }

    let edit_label = match locale {
        UiLocale::En => "Edit",
        UiLocale::Zh => "编辑",
    };
    let edit_tip = match locale {
        UiLocale::En => "Load this message into the input to edit and resend",
        UiLocale::Zh => "载入输入框以编辑并重发",
    };
    let retry_msg_label = match locale {
        UiLocale::En => "Retry",
        UiLocale::Zh => "重试",
    };
    let retry_msg_tip = match locale {
        UiLocale::En => "Regenerate from this reply",
        UiLocale::Zh => "从这条回复重新生成",
    };

    for (idx, msg) in current.messages.iter().enumerate() {
        match msg.role.as_str() {
            "user" => {
                children.push(json!({
                    "type": "box",
                    "style": "surface",
                    "gap": 4,
                    "children": [
                        {
                            "type": "box",
                            "direction": "row",
                            "gap": 4,
                            "children": [
                                muted_text(match locale {
                                    UiLocale::En => "You",
                                    UiLocale::Zh => "你",
                                }),
                                button(&format!("edit:{idx}"), edit_label, false, true, true, edit_tip)
                            ]
                        },
                        markdown(&format!("u{idx}"), &msg.content)
                    ]
                }));
            }
            "tool" => {
                let name = msg
                    .tool_call_id
                    .as_deref()
                    .map(|id| tool_name_for(&current.messages, id))
                    .unwrap_or_else(|| "tool".to_owned());
                children.push(tool_result_card(&name, &msg.content));
            }
            _ => {
                let mut header = vec![muted_text("Winc Complete")];
                if msg.tool_calls.is_empty() && !msg.content.trim().is_empty() {
                    header.push(button(
                        &format!("retry:{idx}"),
                        retry_msg_label,
                        false,
                        true,
                        true,
                        retry_msg_tip,
                    ));
                }
                let mut inner = vec![json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": header
                })];
                if !msg.content.trim().is_empty() {
                    inner.push(markdown(&format!("msg_{idx}"), &msg.content));
                }
                for call in &msg.tool_calls {
                    inner.push(tool_call_card(call));
                }
                if msg.tool_calls.is_empty() && extract_first_code_block(&msg.content).is_some() {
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
        let label = match (agent_mode, locale) {
            (true, UiLocale::En) => "Agent running…",
            (true, UiLocale::Zh) => "智能体运行中…",
            (false, UiLocale::En) => "Winc Complete (streaming…)",
            (false, UiLocale::Zh) => "Winc Complete（生成中…）",
        };
        let initial = if session.stream_buf.trim().is_empty() {
            "…"
        } else {
            session.stream_buf.as_str()
        };
        children.push(json!({
            "type": "box",
            "gap": 4,
            "children": [
                muted_text(label),
                stream_markdown_node(initial)
            ]
        }));
    }

    if let Some((summary, detail)) = pending_approval {
        let (title, allow_label, always_label, deny_label) = match locale {
            UiLocale::En => ("Allow tool call:", "Allow once", "Always allow", "Deny"),
            UiLocale::Zh => ("允许执行工具：", "允许一次", "总是允许", "拒绝"),
        };
        let always_tip = match locale {
            UiLocale::En => "Always allow this tool in this conversation",
            UiLocale::Zh => "本对话内始终允许这个工具",
        };
        children.push(json!({
            "type": "box",
            "style": "card",
            "gap": 8,
            "children": [
                {
                    "type": "text",
                    "spans": [
                        { "text": title, "bold": true },
                        { "text": format!(" {summary}") }
                    ]
                },
                { "type": "code", "text": clip_chars(detail, 1800) },
                {
                    "type": "box",
                    "direction": "row",
                    "gap": 6,
                    "children": [
                        button("tool_allow", allow_label, true, false, false, allow_label),
                        button("tool_allow_all", always_label, false, false, false, always_tip),
                        button("tool_deny", deny_label, false, true, false, deny_label)
                    ]
                }
            ]
        }));
    }

    if !edited_paths.is_empty() {
        let title = match locale {
            UiLocale::En => "Modified files (pending review)",
            UiLocale::Zh => "已修改的文件（待确认）",
        };
        let keep_label = match locale {
            UiLocale::En => "Keep changes",
            UiLocale::Zh => "保留修改",
        };
        let reject_label = match locale {
            UiLocale::En => "Undo changes",
            UiLocale::Zh => "撤销修改",
        };
        let diff_label = match locale {
            UiLocale::En => "Diff",
            UiLocale::Zh => "差异",
        };
        let mut inner = vec![muted_text(title)];
        for (i, file) in edited_paths.iter().enumerate() {
            inner.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": clip_chars(&file.display, 120) },
                    button(&format!("diff:{i}"), diff_label, false, true, true, diff_label)
                ]
            }));
        }
        inner.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 8,
            "children": [
                button("agent_keep", keep_label, true, false, false, keep_label),
                button("agent_reject", reject_label, false, true, false, reject_label)
            ]
        }));
        children.push(json!({
            "type": "box",
            "style": "card",
            "gap": 4,
            "children": inner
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
                    button(&format!("rmctx:{i}"), "×", false, true, true, match locale {
                        UiLocale::En => "Remove",
                        UiLocale::Zh => "移除",
                    })
                ]
            }));
        }
        children.push(json!({ "type": "box", "gap": 2, "children": chips }));
    }

    let mut command_list = "/explain /fix /test /doc /refactor /clear".to_owned();
    if !session.custom_commands.is_empty() {
        let extra = session
            .custom_commands
            .iter()
            .take(4)
            .map(|name| format!("/{name}"))
            .collect::<Vec<_>>()
            .join(" ");
        command_list.push(' ');
        command_list.push_str(&extra);
        if session.custom_commands.len() > 4 {
            command_list.push_str(" …");
        }
    }
    let placeholder = match locale {
        UiLocale::En => format!("Message… (Enter to send, Shift+Enter newline; {command_list})"),
        UiLocale::Zh => format!("输入消息…（Enter 发送，Shift+Enter 换行；{command_list}）"),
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
    actions.push(button(
        "attach_open",
        match locale {
            UiLocale::En => "Attach files",
            UiLocale::Zh => "附加打开文件",
        },
        false,
        true,
        true,
        match locale {
            UiLocale::En => "Attach all currently open editor files as context",
            UiLocale::Zh => "将当前打开的所有编辑器文件作为上下文",
        },
    ));
    let can_retry = !session.streaming
        && session.last_error.is_none()
        && session
            .current()
            .messages
            .last()
            .is_some_and(|m| m.role == "assistant" && m.tool_calls.is_empty());
    if can_retry {
        actions.push(button(
            "retry",
            match locale {
                UiLocale::En => "Regenerate",
                UiLocale::Zh => "重新生成",
            },
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Regenerate the last reply",
                UiLocale::Zh => "重新生成上一条回复",
            },
        ));
    }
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
            match locale {
                UiLocale::En => "Stop generating",
                UiLocale::Zh => "停止生成",
            },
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
            match locale {
                UiLocale::En => "Send message",
                UiLocale::Zh => "发送消息",
            },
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
    if session.usage.prompt_tokens + session.usage.completion_tokens > 0 {
        let label = match locale {
            UiLocale::En => format!(
                "Tokens: {} in / {} out",
                session.usage.prompt_tokens, session.usage.completion_tokens
            ),
            UiLocale::Zh => format!(
                "Token：输入 {} / 输出 {}",
                session.usage.prompt_tokens, session.usage.completion_tokens
            ),
        };
        children.push(muted_text(&label));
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

    fn sample_session() -> ChatSession {
        let mut s = ChatSession::load(std::env::temp_dir().join("winc_complete_page_test.json"));
        s.current_mut().messages.clear();
        s.current_mut()
            .messages
            .push(ChatMessage::new("user", "hello"));
        s.current_mut()
            .messages
            .push(ChatMessage::new("assistant", "```python\nreturn 1\n```"));
        s
    }

    #[test]
    fn builds_tree_with_messages_attachments_and_buttons() {
        let mut s = sample_session();
        s.attach_context(ContextItem {
            label: "a.py:1".into(),
            code: "return 1".into(),
            target: None,
        });
        s.draft = "next".into();
        let nodes = build_nodes(
            &s,
            "deepseek/deepseek-flash",
            UiLocale::En,
            false,
            false,
            None,
            &[],
        );
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("\"markdown\""));
        assert!(text.contains("apply:1"));
        assert!(text.contains("rmctx:0"));
        assert!(text.contains("\"id\":\"input\""));
        assert!(text.contains("\"submit\":\"enter\""));
        assert!(text.contains("\"minLines\":5"));
        assert!(text.contains("\"value\":\"next\""));
        assert!(text.contains("\"id\":\"mode\""));
        assert!(text.contains("\"id\":\"retry\""));
        assert!(!text.contains("\"id\":\"stop\""));

        s.streaming = true;
        let nodes = build_nodes(&s, "m", UiLocale::Zh, false, false, None, &[]);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("\"id\":\"stop\""));
        assert!(!text.contains("\"id\":\"retry\""));

        let hist = build_nodes(&s, "m", UiLocale::En, true, false, None, &[]);
        let hist_text = serde_json::to_string(&hist).unwrap();
        assert!(hist_text.contains("conv:"));
    }

    #[test]
    fn builds_agent_tool_cards_approval_and_review() {
        let mut s = sample_session();
        s.current_mut()
            .messages
            .push(ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCall {
                    id: "call_1".into(),
                    name: "edit_file".into(),
                    arguments: r#"{"path":"src/a.rs","old_string":"a","new_string":"b"}"#.into(),
                }],
            ));
        s.current_mut()
            .messages
            .push(ChatMessage::tool_result("call_1", "Edited src/a.rs"));
        let edited = vec![EditedFile {
            abs: "C:/repo/src/a.rs".into(),
            display: "src/a.rs".into(),
            before: Some("fn a() {}".into()),
            after: "fn a() { return 1; }".into(),
        }];
        let nodes = build_nodes(
            &s,
            "deepseek/deepseek-chat",
            UiLocale::En,
            false,
            true,
            Some(("edit src/a.rs", "{\n  \"path\": \"src/a.rs\"\n}")),
            &edited,
        );
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("Mode: Agent"), "text: {text}");
        assert!(text.contains("edit_file"));
        assert!(text.contains("result"));
        assert!(text.contains("tool_allow"));
        assert!(text.contains("tool_allow_all"));
        assert!(text.contains("tool_deny"));
        assert!(text.contains("agent_keep"));
        assert!(text.contains("agent_reject"));
        assert!(text.contains("diff:0"));
        assert!(text.contains("src/a.rs"));
    }
}
