use super::*;

use super::subagents::acp_subagents_card;

mod cards;
mod messages;
mod sections;
mod usage;

pub(crate) use usage::format_duration_ms;

use cards::{acp_compaction_card, background_terminals_card, goal_card, summary_card, todo_card};
use messages::{message_matches_search, push_messages};
use sections::{
    acp_thought_node, approval_card, edited_files_card, empty_state_nodes, pinned_messages_card,
    plan_review_card, streaming_node, streaming_thought_node,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn build_chat(
    session: &ChatSession,
    locale: UiLocale,
    work_mode: crate::chat::WorkMode,
    concise_chat: bool,
    pending_approval: Option<(&str, &str)>,
    pending_plan_review: Option<&str>,
    goal: Option<&crate::chat::session::GoalState>,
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
    stream_thought: &str,
) -> Value {
    let agent_mode = work_mode.is_agent();
    let current_model = model_label
        .split_once('/')
        .map(|(_, m)| m)
        .unwrap_or(model_label);
    let mut children = Vec::new();
    if let Some(goal) = goal {
        children.push(goal_card(goal, locale));
    }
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
    if let Some(card) = pinned_messages_card(&current.messages, locale) {
        children.push(card);
    }
    if current.messages.is_empty() && !session.streaming {
        children.extend(empty_state_nodes(session, work_mode, locale));
    }
    push_messages(
        &mut children,
        current,
        locale,
        concise_chat,
        &search_lower,
        current_model,
        pricing_overrides,
        tool_details_open,
    );
    if agent_mode && !concise_chat {
        if let Some(node) = acp_thought_node(locale, tool_details_open.contains("acp_thought")) {
            children.push(node);
        } else if let Some(node) = streaming_thought_node(
            locale,
            stream_thought,
            tool_details_open.contains("stream_thought"),
        ) {
            children.push(node);
        }
    }
    if let Some(node) = streaming_node(session, agent_mode, locale) {
        children.push(node);
    }
    if let Some(plan) = pending_plan_review {
        children.push(plan_review_card(plan, locale));
    }
    if let Some((summary, detail)) = pending_approval {
        children.push(approval_card(summary, detail, locale));
    }
    if let Some(card) = edited_files_card(edited_paths, locale) {
        children.push(card);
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

/// Builds only the chat message area node (`chat_root`), used for in-place updates while typing
/// in the in-conversation search box.
#[allow(clippy::too_many_arguments)]
pub fn chat_root_node(
    session: &ChatSession,
    locale: UiLocale,
    work_mode: crate::chat::WorkMode,
    concise_chat: bool,
    pending_approval: Option<(&str, &str)>,
    pending_plan_review: Option<&str>,
    goal: Option<&crate::chat::session::GoalState>,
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
        work_mode,
        concise_chat,
        pending_approval,
        pending_plan_review,
        goal,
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
        // Search-box updates keep the live thought out; the full render carries it.
        "",
    )
}
