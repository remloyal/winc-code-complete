use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::chat::cost;
use crate::chat::cost::ModelPrice;
use crate::chat::session::{extract_first_code_block, ChatMessage, Conversation};
use crate::i18n::UiLocale;

use super::super::helpers::{button, clip_chars, markdown, muted_text};
use super::super::images::message_images_node;
use super::cards::{chunked_thought_nodes, tool_call_card, tool_group_card, tool_result_card};
use super::super::format_duration_ms;
use super::usage::{has_usage, usage_label};

fn thought_block(
    thought: &str,
    open: bool,
    head_id: &str,
    action_id: &str,
    locale: UiLocale,
) -> Value {
    let (label, show_label, hide_label, toggle_tip) = match locale {
        UiLocale::En => (
            "Thought",
            "Show",
            "Hide",
            "Show or hide this thought",
        ),
        UiLocale::Zh => ("思考", "展开", "收起", "展开或收起思考内容"),
    };
    let thought = thought.trim();
    let header = json!({
        "type": "box",
        "id": head_id,
        "direction": "row",
        "gap": 6,
        "children": [
            muted_text(label),
            button(
                action_id,
                if open { hide_label } else { show_label },
                false,
                true,
                true,
                toggle_tip
            )
        ]
    });
    let body = if open {
        json!({
            "type": "box",
            "style": "surface",
            "gap": 4,
            "maxHeight": 240,
            "children": chunked_thought_nodes(thought)
        })
    } else {
        muted_text(&clip_chars(&thought.replace(['\r', '\n'], " "), 120))
    };
    json!({
        "type": "box",
        "gap": 2,
        "children": [header, body]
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

#[allow(clippy::too_many_arguments)]
pub(super) fn push_messages(
    children: &mut Vec<Value>,
    current: &Conversation,
    locale: UiLocale,
    concise_chat: bool,
    search_lower: &str,
    current_model: &str,
    pricing_overrides: &HashMap<String, ModelPrice>,
    tool_details_open: &HashSet<String>,
) {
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
    let tool_call_ids: HashSet<&str> = current
        .messages
        .iter()
        .flat_map(|message| message.tool_calls.iter().map(|call| call.id.as_str()))
        .collect();
    for (idx, msg) in current.messages.iter().enumerate() {
        if !search_lower.is_empty() && !message_matches_search(msg, search_lower) {
            continue;
        }
        match msg.role.as_str() {
            "user" => {
                if let Some(round) = msg.goal_round {
                    let label = match locale {
                        UiLocale::En => format!("Goal round {round} — auto-continuation"),
                        UiLocale::Zh => format!("目标第 {round} 轮 — 自动续跑"),
                    };
                    children.push(json!({
                        "type": "box",
                        "id": format!("goal_round:{idx}"),
                        "style": "surface",
                        "gap": 2,
                        "children": [json!({
                            "type": "box",
                            "direction": "row",
                            "gap": 4,
                            "children": [muted_text(&label)]
                        })]
                    }));
                    continue;
                }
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
                let paired = msg
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| tool_call_ids.contains(id));
                if paired && search_lower.is_empty() {
                    // Paired results are folded into their tool-call details; keep only images.
                    if let Some(images) = message_images_node(&msg.images, None, locale) {
                        children.push(json!({ "type": "box", "gap": 4, "children": [images] }));
                    }
                    continue;
                }
                let name = msg
                    .tool_call_id
                    .as_deref()
                    .map(|id| tool_name_for(&current.messages, id))
                    .unwrap_or_else(|| "tool".to_owned());
                let result_key = format!("{}:{}:result", current.id, idx);
                // Search hits show the matching body directly; orphan results stay collapsed.
                let show_body = !search_lower.is_empty();
                let mut tool_nodes = vec![tool_result_card(
                    &name,
                    &msg.content,
                    show_body || tool_details_open.contains(&result_key),
                    &result_key,
                    locale,
                )];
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
                if msg.tool_calls.is_empty() {
                    if let Some(ms) = msg.duration_ms {
                        let label = match locale {
                            UiLocale::En => format!("Worked {}", format_duration_ms(ms, locale)),
                            UiLocale::Zh => format!("已工作 {}", format_duration_ms(ms, locale)),
                        };
                        header.push(muted_text(&label));
                    }
                }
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
                if !concise_chat && !msg.thought.trim().is_empty() {
                    let key = format!("{}:{}", current.id, idx);
                    inner.push(thought_block(
                        &msg.thought,
                        tool_details_open.contains(&format!("thought:{key}")),
                        &format!("thought_head:{key}"),
                        &format!("thought_toggle:{key}"),
                        locale,
                    ));
                }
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
                if !msg.tool_calls.is_empty() {
                    let group_key = format!("{}:{}:group", current.id, idx);
                    let detail_prefix = format!("{}:{}", current.id, idx);
                    // Keep active (unfinished) tool batches expanded; collapse once all resolve.
                    let pending = msg
                        .tool_calls
                        .iter()
                        .any(|call| !tool_results.contains_key(call.id.as_str()));
                    inner.push(tool_group_card(
                        &msg.tool_calls,
                        &tool_results,
                        tool_details_open.contains(&group_key) || pending,
                        &group_key,
                        tool_details_open,
                        &detail_prefix,
                        msg.duration_ms,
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
}

pub(super) fn message_matches_search(message: &ChatMessage, query_lower: &str) -> bool {
    if message.content.to_lowercase().contains(query_lower) {
        return true;
    }
    message.tool_calls.iter().any(|call| {
        call.name.to_lowercase().contains(query_lower)
            || call.arguments.to_lowercase().contains(query_lower)
    })
}
