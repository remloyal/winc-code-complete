use super::*;

use crate::autocomplete::generate::TokenUsage;
use crate::chat::cost;
use crate::chat::hunks::hunk_label;
use crate::chat::session::{extract_first_code_block, ChatMessage, ToolCall};
use crate::chat::tools;
use crate::chat::{EditedFileKind, TodoStatus};

use super::images::message_images_node;
use super::subagents::acp_subagents_card;

const DETAIL_CHUNK_MAX_CHARS: usize = 1500;
const DETAIL_CHUNK_MAX_BYTES: usize = 1800;
const DETAIL_MAX_CHUNKS: usize = 10;

/// Renders long text as bounded `mono` `text` nodes (respecting Winc's per-node `text` limit
/// and keeping node count small). Appends a truncation marker when clipped.
fn chunked_detail_nodes(text: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut buf = String::new();
    let mut buf_chars = 0usize;
    let mut total_chars = 0usize;
    for ch in text.chars() {
        if nodes.len() >= DETAIL_MAX_CHUNKS {
            break;
        }
        if (buf_chars >= DETAIL_CHUNK_MAX_CHARS || buf.len() >= DETAIL_CHUNK_MAX_BYTES)
            && !buf.is_empty()
        {
            if nodes.len() >= DETAIL_MAX_CHUNKS {
                break;
            }
            nodes.push(json!({ "type": "text", "mono": true, "text": std::mem::take(&mut buf) }));
            buf_chars = 0;
            if nodes.len() >= DETAIL_MAX_CHUNKS {
                break;
            }
        }
        buf.push(ch);
        buf_chars += 1;
        total_chars += 1;
    }
    if !buf.is_empty() && nodes.len() < DETAIL_MAX_CHUNKS {
        nodes.push(json!({ "type": "text", "mono": true, "text": buf }));
    }
    if text.chars().count() > total_chars {
        nodes.push(muted_text("… (truncated)"));
    }
    nodes
}

fn tool_call_card(
    call: &ToolCall,
    result: Option<&str>,
    open: bool,
    detail_key: &str,
    locale: UiLocale,
) -> Value {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let summary = if args.is_object() {
        if tools::is_known_tool(&call.name) {
            tools::summarize_args(&call.name, &args)
        } else {
            // ACP tool calls carry their title in `name`; show a compact raw input preview.
            let raw = call.arguments.trim();
            if raw.is_empty() {
                String::new()
            } else {
                clip_chars(&raw.split_whitespace().collect::<Vec<_>>().join(" "), 100)
            }
        }
    } else {
        clip_chars(&call.arguments, 80)
    };
    let mut spans = vec![
        json!({ "text": "tool ", "dim": true }),
        json!({ "text": clip_chars(&call.name, 120), "bold": true }),
    ];
    if !summary.is_empty() {
        spans.push(json!({ "text": format!("  {}", clip_chars(&summary, 140)), "dim": true }));
    }
    let (details_label, hide_label, toggle_tip, args_label, result_label, running_label) =
        match locale {
            UiLocale::En => (
                "Details",
                "Hide",
                "Toggle tool arguments and result preview",
                "Arguments",
                "Result",
                "Running…",
            ),
            UiLocale::Zh => (
                "详情",
                "收起",
                "展开或收起工具参数与结果预览",
                "参数",
                "结果",
                "执行中…",
            ),
        };
    let action_id = format!("tool_detail:{detail_key}");
    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            { "type": "text", "spans": spans },
            button(
                &action_id,
                if open { hide_label } else { details_label },
                false,
                true,
                true,
                toggle_tip
            )
        ]
    })];

    if open {
        let pretty_args = if call.arguments.trim().is_empty() {
            "{}".to_owned()
        } else {
            serde_json::from_str::<Value>(&call.arguments)
                .ok()
                .and_then(|value| serde_json::to_string_pretty(&value).ok())
                .unwrap_or_else(|| call.arguments.clone())
        };
        let mut detail_children = vec![
            json!({
                "type": "text",
                "mono": true,
                "muted": true,
                "text": clip_chars(&format!("{} · {}", call.name, call.id), 180)
            }),
            muted_text(args_label),
        ];
        detail_children.extend(chunked_detail_nodes(&pretty_args));
        detail_children.push(muted_text(result_label));
        match result {
            Some(content) if !content.trim().is_empty() => {
                detail_children.extend(chunked_detail_nodes(content));
            }
            Some(_) => detail_children.push(muted_text(match locale {
                UiLocale::En => "(empty result)",
                UiLocale::Zh => "（空结果）",
            })),
            None => detail_children.push(muted_text(running_label)),
        }
        children.push(json!({
            "type": "box",
            "style": "surface",
            "gap": 4,
            "children": detail_children
        }));
    }

    json!({
        "type": "box",
        "style": "rail",
        "gap": 2,
        "children": children
    })
}

fn tool_result_card(name: &str, content: &str) -> Value {
    let preview = clip_chars(content.trim_end(), 1200);
    let mut children = vec![
        json!({
            "type": "text",
            "spans": [
                { "text": "result ", "dim": true },
                { "text": name, "bold": true }
            ]
        }),
        json!({ "type": "text", "mono": true, "muted": true, "text": preview }),
    ];
    let links = crate::host::path_links::extract_path_links(content, 4);
    if !links.is_empty() {
        let mut row = vec![muted_text("Open:")];
        for link in links {
            let id = format!("openpath:{}:{}:{}", link.line, link.column, link.path);
            row.push(button(
                &id,
                &clip_chars(&link.label, 80),
                false,
                true,
                true,
                &link.label,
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
        "style": "rail",
        "gap": 2,
        "children": children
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

pub(super) fn todo_card(items: &[TodoItem], locale: UiLocale) -> Option<Value> {
    if items.is_empty() {
        return None;
    }
    let done = items
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    let title = match locale {
        UiLocale::En => "Todo",
        UiLocale::Zh => "待办",
    };
    let clear_label = match locale {
        UiLocale::En => "Clear",
        UiLocale::Zh => "清除",
    };
    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            bold_text(&format!("{title} {done}/{}", items.len())),
            { "type": "box", "grow": true, "children": [] },
            button("todo_clear", clear_label, false, true, true, clear_label)
        ]
    })];
    for item in items {
        let symbol = match item.status {
            TodoStatus::Completed => "✓",
            TodoStatus::InProgress => "◐",
            TodoStatus::Pending => "○",
        };
        children.push(json!({
            "type": "text",
            "spans": [
                {
                    "text": symbol,
                    "bold": item.status == TodoStatus::InProgress,
                    "dim": item.status == TodoStatus::Completed
                },
                {
                    "text": format!(" {}", item.text),
                    "bold": item.status == TodoStatus::InProgress,
                    "dim": item.status == TodoStatus::Completed
                }
            ]
        }));
    }
    Some(json!({
        "type": "box",
        "id": "todo_card",
        "style": "surface",
        "gap": 3,
        "children": children
    }))
}

pub(super) fn acp_compaction_card(
    state: Option<&AcpCompactionState>,
    locale: UiLocale,
) -> Option<Value> {
    let state = state?;
    let status = state.status.trim().to_ascii_lowercase();
    if state.compaction_id.is_empty() && status.is_empty() {
        return None;
    }
    if status == "completed"
        && state.summary.trim().is_empty()
        && state.error.trim().is_empty()
    {
        return None;
    }
    let label = match (status.as_str(), locale) {
        ("in_progress", UiLocale::En) => "compacting",
        ("in_progress", UiLocale::Zh) => "压缩中",
        ("completed", UiLocale::En) => "compacted",
        ("completed", UiLocale::Zh) => "已压缩",
        ("failed", UiLocale::En) => "compaction failed",
        ("failed", UiLocale::Zh) => "压缩失败",
        ("cancelled", UiLocale::En) => "compaction cancelled",
        ("cancelled", UiLocale::Zh) => "压缩已取消",
        ("", UiLocale::En) => "compaction",
        ("", UiLocale::Zh) => "压缩",
        (other, _) => other,
    };
    let title = match locale {
        UiLocale::En => format!("Context: {label}"),
        UiLocale::Zh => format!("上下文：{label}"),
    };
    let mut children = vec![bold_text(&title)];
    if !state.summary.trim().is_empty() {
        children.push(muted_text(&clip_chars(state.summary.trim(), 600)));
    }
    if !state.error.trim().is_empty() {
        children.push(error_text(state.error.trim()));
    }
    Some(json!({
        "type": "box",
        "id": "acp_compaction_card",
        "style": "surface",
        "gap": 2,
        "children": children
    }))
}

pub(super) fn background_terminals_card(
    terminals: &[(u64, String)],
    exits: &HashMap<u64, String>,
    locale: UiLocale,
) -> Option<Value> {
    if terminals.is_empty() {
        return None;
    }
    let title = match locale {
        UiLocale::En => "Background commands",
        UiLocale::Zh => "后台命令",
    };
    let show_label = match locale {
        UiLocale::En => "Show",
        UiLocale::Zh => "显示",
    };
    let kill_label = match locale {
        UiLocale::En => "Kill",
        UiLocale::Zh => "终止",
    };
    let close_label = match locale {
        UiLocale::En => "Close",
        UiLocale::Zh => "关闭",
    };
    let mut children = vec![bold_text(&format!("{title} ({})", terminals.len()))];
    for (id, command) in terminals.iter().take(8) {
        let status = exits
            .get(id)
            .map(|exit| format!(" ({exit})"))
            .unwrap_or_default();
        children.push(json!({
            "type": "text",
            "mono": true,
            "muted": true,
            "text": clip_chars(&format!("#{id} {command}{status}"), 180)
        }));
        let show_tip = match locale {
            UiLocale::En => format!("Show terminal #{id}"),
            UiLocale::Zh => format!("显示终端 #{id}"),
        };
        let kill_tip = match locale {
            UiLocale::En => format!("Kill the process in terminal #{id}"),
            UiLocale::Zh => format!("终止终端 #{id} 中的进程"),
        };
        let close_tip = match locale {
            UiLocale::En => format!("Close terminal #{id} and remove it from this list"),
            UiLocale::Zh => format!("关闭终端 #{id} 并从列表中移除"),
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button(
                    &format!("term_show:{id}"),
                    show_label,
                    false,
                    true,
                    true,
                    &show_tip
                ),
                button(
                    &format!("term_kill:{id}"),
                    kill_label,
                    false,
                    true,
                    true,
                    &kill_tip
                ),
                button(
                    &format!("term_close:{id}"),
                    close_label,
                    false,
                    true,
                    true,
                    &close_tip
                )
            ]
        }));
    }
    Some(json!({
        "type": "box",
        "id": "background_terminals_card",
        "style": "surface",
        "gap": 4,
        "children": children
    }))
}

pub(super) fn summary_card(summary: &str, locale: UiLocale) -> Value {
    let title = match locale {
        UiLocale::En => "Conversation summary",
        UiLocale::Zh => "历史摘要",
    };
    json!({
        "type": "box",
        "id": "summary_card",
        "style": "surface",
        "gap": 2,
        "children": [
            bold_text(title),
            muted_text(&clip_chars(summary, 320))
        ]
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_chat(
    session: &ChatSession,
    locale: UiLocale,
    agent_mode: bool,
    concise_chat: bool,
    pending_approval: Option<(&str, &str)>,
    edited_paths: &[EditedFile],
    todo_items: &[TodoItem],
    acp_compaction: Option<&AcpCompactionState>,
    background_terminals: &[(u64, String)],
    background_terminal_exits: &HashMap<u64, String>,
    acp_subagents: &[AcpSubagent],
    acp_subagent_open: Option<usize>,
    model_label: &str,
    pricing_overrides: &HashMap<String, ModelPrice>,
    tool_details_open: &std::collections::HashSet<String>,
) -> Value {
    let current_model = model_label
        .split_once('/')
        .map(|(_, m)| m)
        .unwrap_or(model_label);
    let mut children = Vec::new();
    if let Some(card) = todo_card(todo_items, locale) {
        children.push(card);
    }
    if let Some(card) = acp_compaction_card(acp_compaction, locale) {
        children.push(card);
    }
    if let Some(card) = acp_subagents_card(acp_subagents, acp_subagent_open, locale) {
        children.push(card);
    }
    if let Some(card) =
        background_terminals_card(background_terminals, background_terminal_exits, locale)
    {
        children.push(card);
    }
    let current = session.current();
    let search = chat_search();
    let search_query = search.query.trim().to_owned();
    let search_lower = search_query.to_lowercase();
    let matching_count = (!search_lower.is_empty()).then(|| {
        current
            .messages
            .iter()
            .filter(|message| message_matches_search(message, &search_lower))
            .count()
    });
    if let Some(count) = matching_count {
        let note = if count == 0 {
            match locale {
                UiLocale::En => format!("No messages match \"{search_query}\"."),
                UiLocale::Zh => format!("没有匹配“{search_query}”的消息。"),
            }
        } else {
            match locale {
                UiLocale::En => {
                    format!("Showing {count} matching messages for \"{search_query}\".")
                }
                UiLocale::Zh => format!("显示 {count} 条匹配“{search_query}”的消息。"),
            }
        };
        children.push(muted_text(&note));
    }
    if let Some(summary) = current
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
    {
        children.push(summary_card(summary, locale));
    }
    let pinned_messages: Vec<(usize, &ChatMessage)> = current
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.pinned)
        .collect();
    if !pinned_messages.is_empty() {
        let pin_title = match locale {
            UiLocale::En => "Pinned messages",
            UiLocale::Zh => "置顶消息",
        };
        let unpin_label = match locale {
            UiLocale::En => "Unpin",
            UiLocale::Zh => "取消置顶",
        };
        let mut rows = vec![muted_text(pin_title)];
        for (idx, message) in pinned_messages.iter().take(6) {
            let role = match message.role.as_str() {
                "user" => match locale {
                    UiLocale::En => "You",
                    UiLocale::Zh => "你",
                },
                _ => "Winc Complete",
            };
            let preview = message
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            rows.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    muted_text(&format!("📌 {role}: {}", clip_chars(&preview, 60))),
                    button(
                        &format!("pinmsg:{idx}"),
                        unpin_label,
                        false,
                        true,
                        true,
                        unpin_label
                    )
                ]
            }));
        }
        children.push(json!({
            "type": "box",
            "id": "pinned_card",
            "style": "card",
            "gap": 4,
            "children": rows
        }));
    }
    if current.messages.is_empty() && !session.streaming {
        children.push(muted_text(match (agent_mode, locale) {
            (false, UiLocale::En) => {
                "Ask about your code. Commands: /explain /fix /test /doc /refactor /compact /clear"
            }
            (false, UiLocale::Zh) => {
                "向模型提问代码问题。可用命令：/explain /fix /test /doc /refactor /compact /clear"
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
    let pin_msg_label = match locale {
        UiLocale::En => "Pin",
        UiLocale::Zh => "置顶",
    };
    let unpin_msg_label = match locale {
        UiLocale::En => "Unpin",
        UiLocale::Zh => "取消置顶",
    };
    let branch_label = match locale {
        UiLocale::En => "Branch",
        UiLocale::Zh => "分支",
    };
    let branch_tip = match locale {
        UiLocale::En => "Start a new conversation from this message",
        UiLocale::Zh => "从这条消息创建新对话分支",
    };

    let tool_results: HashMap<&str, &str> = current
        .messages
        .iter()
        .filter(|message| message.role == "tool")
        .filter_map(|message| {
            message
                .tool_call_id
                .as_deref()
                .map(|id| (id, message.content.as_str()))
        })
        .collect();
    for (idx, msg) in current.messages.iter().enumerate() {
        if !search_lower.is_empty() && !message_matches_search(msg, &search_lower) {
            continue;
        }
        match msg.role.as_str() {
            "user" => {
                let mut user_inner = vec![json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        muted_text(match locale {
                            UiLocale::En => "You",
                            UiLocale::Zh => "你",
                        }),
                        button(&format!("edit:{idx}"), edit_label, false, true, true, edit_tip),
                        button(
                            &format!("pinmsg:{idx}"),
                            if msg.pinned { unpin_msg_label } else { pin_msg_label },
                            false,
                            true,
                            true,
                            if msg.pinned { unpin_msg_label } else { pin_msg_label }
                        ),
                        button(
                            &format!("branch:{idx}"),
                            branch_label,
                            false,
                            true,
                            true,
                            branch_tip
                        )
                    ]
                })];
                if !msg.content.trim().is_empty() {
                    user_inner.push(markdown(&format!("u{idx}"), &msg.content));
                }
                if let Some(images) = message_images_node(&msg.images, Some(96), locale) {
                    user_inner.push(images);
                }
                children.push(json!({
                    "type": "box",
                    "style": "surface",
                    "gap": 4,
                    "children": user_inner
                }));
            }
            "tool" => {
                if concise_chat {
                    continue;
                }
                let name = msg
                    .tool_call_id
                    .as_deref()
                    .map(|id| tool_name_for(&current.messages, id))
                    .unwrap_or_else(|| "tool".to_owned());
                let mut tool_nodes = vec![tool_result_card(&name, &msg.content)];
                if let Some(images) = message_images_node(&msg.images, None, locale) {
                    tool_nodes.push(images);
                }
                children.push(json!({ "type": "box", "gap": 4, "children": tool_nodes }));
            }
            _ => {
                if concise_chat && msg.content.trim().is_empty() && !msg.tool_calls.is_empty() {
                    // Concise mode still exposes compact tool rows + Details toggle so users can
                    // inspect arguments/results on demand (collapsed by default).
                    let mut tool_inner = Vec::new();
                    for (call_idx, call) in msg.tool_calls.iter().enumerate() {
                        let key = format!("{}:{}:{}", current.id, idx, call_idx);
                        let result = tool_results.get(call.id.as_str()).copied();
                        tool_inner.push(tool_call_card(
                            call,
                            result,
                            tool_details_open.contains(&key),
                            &key,
                            locale,
                        ));
                    }
                    children.push(json!({ "type": "box", "gap": 4, "children": tool_inner }));
                    continue;
                }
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
                header.push(button(
                    &format!("pinmsg:{idx}"),
                    if msg.pinned {
                        unpin_msg_label
                    } else {
                        pin_msg_label
                    },
                    false,
                    true,
                    true,
                    if msg.pinned {
                        unpin_msg_label
                    } else {
                        pin_msg_label
                    },
                ));
                header.push(button(
                    &format!("branch:{idx}"),
                    branch_label,
                    false,
                    true,
                    true,
                    branch_tip,
                ));
                let mut inner = vec![json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": header
                })];
                if !msg.content.trim().is_empty() {
                    inner.push(markdown(&format!("msg_{idx}"), &msg.content));
                }
                if let Some(images) = message_images_node(&msg.images, None, locale) {
                    inner.push(images);
                }
                if let Some(usage) = &msg.usage {
                    if has_usage(usage) {
                        let mut line = usage_label(usage, locale);
                        let model = msg
                            .model
                            .as_deref()
                            .filter(|model| !model.trim().is_empty())
                            .unwrap_or(current_model);
                        if let Some(price) = cost::price_for(model, pricing_overrides) {
                            let estimated = cost::estimate_cost_usd(&price, usage);
                            line.push_str(&match locale {
                                UiLocale::En => {
                                    format!(" · est. {}", cost::format_cost_usd(estimated))
                                }
                                UiLocale::Zh => {
                                    format!(" · 约 {}", cost::format_cost_usd(estimated))
                                }
                            });
                        }
                        inner.push(muted_text(&line));
                    }
                }
                for (call_idx, call) in msg.tool_calls.iter().enumerate() {
                    let key = format!("{}:{}:{}", current.id, idx, call_idx);
                    let result = tool_results.get(call.id.as_str()).copied();
                    inner.push(tool_call_card(
                        call,
                        result,
                        tool_details_open.contains(&key),
                        &key,
                        locale,
                    ));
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

    if agent_mode && !concise_chat {
        if let Some(view) = acp_view() {
            let thought = view.thought.trim();
            if !thought.is_empty() {
                let label = match locale {
                    UiLocale::En => "Thinking…",
                    UiLocale::Zh => "思考中…",
                };
                children.push(json!({
                    "type": "box",
                    "id": "acp_thought",
                    "gap": 2,
                    "children": [
                        muted_text(label),
                        muted_text(&clip_chars(thought, 2000))
                    ]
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
            "id": "approval_card",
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
        let undo_hunk_label = match locale {
            UiLocale::En => "Undo hunk",
            UiLocale::Zh => "撤销此块",
        };
        let undo_hunk_tip = match locale {
            UiLocale::En => "Revert just this hunk in the staged file",
            UiLocale::Zh => "只撤销暂存文件中的这一块修改",
        };
        let redo_hunk_label = match locale {
            UiLocale::En => "Redo hunk",
            UiLocale::Zh => "恢复此块",
        };
        let redo_hunk_tip = match locale {
            UiLocale::En => "Reapply this hunk in the staged file",
            UiLocale::Zh => "重新应用暂存文件中的这一块修改",
        };
        let undo_file_label = match locale {
            UiLocale::En => "Undo",
            UiLocale::Zh => "撤销",
        };
        let undo_file_tip = match locale {
            UiLocale::En => "Revert changes to this file only",
            UiLocale::Zh => "只撤销此文件的修改",
        };
        let mut inner = vec![muted_text(title)];
        for (i, file) in edited_paths.iter().enumerate() {
            let label = match &file.kind {
                EditedFileKind::Deleted => match locale {
                    UiLocale::En => format!("Deleted · {}", file.display),
                    UiLocale::Zh => format!("已删除 · {}", file.display),
                },
                EditedFileKind::Moved { from_display, .. } => match locale {
                    UiLocale::En => format!("Moved {from_display} -> {}", file.display),
                    UiLocale::Zh => format!("移动 {from_display} -> {}", file.display),
                },
                EditedFileKind::Added => match locale {
                    UiLocale::En => format!("Added · {}", file.display),
                    UiLocale::Zh => format!("新增 · {}", file.display),
                },
                EditedFileKind::Modified => file.display.clone(),
            };
            inner.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": clip_chars(&label, 140) },
                    button(&format!("diff:{i}"), diff_label, false, true, true, diff_label),
                    button(
                        &format!("edit_undo_file:{i}"),
                        undo_file_label,
                        false,
                        true,
                        true,
                        undo_file_tip
                    )
                ]
            }));
            if matches!(file.kind, EditedFileKind::Modified | EditedFileKind::Added) {
                for (hunk_idx, hunk) in file.hunks.iter().enumerate().take(12) {
                    let (label, action_id, action_label, action_tip) = if hunk.active {
                        (
                            hunk_label(hunk),
                            format!("undohunk:{i}:{hunk_idx}"),
                            undo_hunk_label,
                            undo_hunk_tip,
                        )
                    } else {
                        (
                            format!("↺ {}", hunk_label(hunk)),
                            format!("redohunk:{i}:{hunk_idx}"),
                            redo_hunk_label,
                            redo_hunk_tip,
                        )
                    };
                    inner.push(json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": [
                            {
                                "type": "text",
                                "mono": true,
                                "muted": true,
                                "text": clip_chars(&label, 72)
                            },
                            button(
                                &action_id,
                                action_label,
                                false,
                                true,
                                true,
                                action_tip
                            )
                        ]
                    }));
                }
                if file.hunks.len() > 12 {
                    inner.push(muted_text(&format!(
                        "+{} more hunks",
                        file.hunks.len() - 12
                    )));
                }
            }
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

    let mut root_node = json!({
        "type": "box",
        "id": CHAT_ROOT_ID,
        "grow": true,
        "anchor": "end",
        "gap": 10,
        "children": children
    });
    if image_previews() {
        root_node["drop"] = json!(true);
    }
    root_node
}

fn message_matches_search(message: &ChatMessage, query_lower: &str) -> bool {
    if message.content.to_lowercase().contains(query_lower) {
        return true;
    }
    message.tool_calls.iter().any(|call| {
        call.name.to_lowercase().contains(query_lower)
            || call.arguments.to_lowercase().contains(query_lower)
    })
}

/// Builds only the chat message area node (`chat_root`), used for in-place updates while typing
/// in the in-conversation search box.
#[allow(clippy::too_many_arguments)]
pub fn chat_root_node(
    session: &ChatSession,
    locale: UiLocale,
    agent_mode: bool,
    concise_chat: bool,
    pending_approval: Option<(&str, &str)>,
    edited_paths: &[EditedFile],
    todo_items: &[TodoItem],
    acp_compaction: Option<&AcpCompactionState>,
    background_terminals: &[(u64, String)],
    background_terminal_exits: &HashMap<u64, String>,
    acp_subagents: &[AcpSubagent],
    acp_subagent_open: Option<usize>,
    model_label: &str,
    pricing_overrides: &HashMap<String, ModelPrice>,
    tool_details_open: &std::collections::HashSet<String>,
) -> Value {
    build_chat(
        session,
        locale,
        agent_mode,
        concise_chat,
        pending_approval,
        edited_paths,
        todo_items,
        acp_compaction,
        background_terminals,
        background_terminal_exits,
        acp_subagents,
        acp_subagent_open,
        model_label,
        pricing_overrides,
        tool_details_open,
    )
}


fn has_usage(usage: &TokenUsage) -> bool {
    usage.prompt_tokens
        + usage.completion_tokens
        + usage.cache_hit_tokens
        + usage.cache_miss_tokens
        + usage.cache_write_tokens
        > 0
}

/// Per-message token usage line shown under an assistant reply.
fn usage_label(usage: &TokenUsage, locale: UiLocale) -> String {
    let base = match locale {
        UiLocale::En => format!(
            "Tokens: {} in / {} out",
            usage.prompt_tokens, usage.completion_tokens
        ),
        UiLocale::Zh => format!(
            "Token：输入 {} / 输出 {}",
            usage.prompt_tokens, usage.completion_tokens
        ),
    };
    let has_cache = usage.cache_hit_tokens
        + usage.cache_miss_tokens
        + usage.cache_write_tokens
        > 0;
    if !has_cache {
        return base;
    }
    match locale {
        UiLocale::En => {
            let mut line = format!(
                "{base} · cache {} hit / {} miss",
                usage.cache_hit_tokens, usage.cache_miss_tokens
            );
            if usage.cache_write_tokens > 0 {
                line.push_str(&format!(" / {} write", usage.cache_write_tokens));
            }
            line
        }
        UiLocale::Zh => {
            let mut line = format!(
                "{base} · 缓存命中 {} / 未命中 {}",
                usage.cache_hit_tokens, usage.cache_miss_tokens
            );
            if usage.cache_write_tokens > 0 {
                line.push_str(&format!(" / 写入 {}", usage.cache_write_tokens));
            }
            line
        }
    }
}

