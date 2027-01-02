use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};

use crate::chat::session::{GoalPhase, GoalState, ToolCall};
use crate::chat::tools;
use crate::chat::{AcpCompactionState, TodoItem, TodoStatus};
use crate::i18n::UiLocale;

use super::super::helpers::{bold_text, button, clip_chars, error_text, markdown, muted_text};
use super::super::format_duration_ms;

const DETAIL_CHUNK_MAX_CHARS: usize = 1500;
const DETAIL_CHUNK_MAX_BYTES: usize = 1800;
const DETAIL_MAX_CHUNKS: usize = 10;
/// Upper bound for reasoning display chunks (still comfortably below Winc's node limit of
/// 4096); real model output fits well within this range.
const THOUGHT_MAX_CHUNKS: usize = 2000;

fn chunked_nodes(text: &str, max_chunks: usize) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut buf = String::new();
    let mut buf_chars = 0usize;
    let mut total_chars = 0usize;
    for ch in text.chars() {
        if nodes.len() >= max_chunks {
            break;
        }
        if (buf_chars >= DETAIL_CHUNK_MAX_CHARS || buf.len() >= DETAIL_CHUNK_MAX_BYTES)
            && !buf.is_empty()
        {
            if nodes.len() >= max_chunks {
                break;
            }
            nodes.push(json!({ "type": "text", "mono": true, "text": std::mem::take(&mut buf) }));
            buf_chars = 0;
            if nodes.len() >= max_chunks {
                break;
            }
        }
        buf.push(ch);
        buf_chars += 1;
        total_chars += 1;
    }
    if !buf.is_empty() && nodes.len() < max_chunks {
        nodes.push(json!({ "type": "text", "mono": true, "text": buf }));
    }
    if text.chars().count() > total_chars {
        nodes.push(muted_text("… (truncated)"));
    }
    nodes
}

/// Renders long text as bounded `mono` `text` nodes (respecting Winc's per-node `text` limit
/// and keeping node count small). Appends a truncation marker when clipped.
pub(super) fn chunked_detail_nodes(text: &str) -> Vec<Value> {
    chunked_nodes(text, DETAIL_MAX_CHUNKS)
}

/// Renders model reasoning with a much higher chunk budget so stored thoughts are viewable.
pub(super) fn chunked_thought_nodes(text: &str) -> Vec<Value> {
    chunked_nodes(text, THOUGHT_MAX_CHUNKS)
}

pub(super) fn tool_call_card(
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
        "id": format!("tool_head:{detail_key}"),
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
                if let Some(links) = path_links_row(content) {
                    detail_children.push(links);
                }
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
            "maxHeight": 360,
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

fn path_links_row(content: &str) -> Option<Value> {
    let links = crate::host::path_links::extract_path_links(content, 4);
    if links.is_empty() {
        return None;
    }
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
    Some(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": row
    }))
}

fn tool_category(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "read_file" | "list_dir" | "grep_search" | "file_glob" | "get_diagnostics"
        | "get_symbols" | "find_references" | "search_codebase" | "read_terminal_output" => "read",
        "run_command" | "run_background_command" => "shell",
        "edit_file" | "create_file" | "apply_patch" | "delete_file" | "move_file"
        | "run_editor_command" | "send_editor_keys" => "edit",
        _ => "other",
    }
}

/// Builds a compact activity summary for a batch of tool calls (e.g. "read 2 · ran 1 command").
pub(super) fn tool_activity_summary(calls: &[ToolCall], locale: UiLocale) -> String {
    let (mut read, mut shell, mut edit, mut other) = (0usize, 0usize, 0usize, 0usize);
    for call in calls {
        match tool_category(&call.name) {
            "read" => read += 1,
            "shell" => shell += 1,
            "edit" => edit += 1,
            _ => other += 1,
        }
    }
    if read + shell + edit + other == 0 {
        return match locale {
            UiLocale::En => "no tool calls".to_owned(),
            UiLocale::Zh => "无工具调用".to_owned(),
        };
    }
    let mut parts = Vec::new();
    match locale {
        UiLocale::En => {
            if read > 0 {
                parts.push(format!("read {read}"));
            }
            if shell > 0 {
                parts.push(format!(
                    "ran {shell} command{}",
                    if shell == 1 { "" } else { "s" }
                ));
            }
            if edit > 0 {
                parts.push(format!("edited {edit} file{}", if edit == 1 { "" } else { "s" }));
            }
            if other > 0 || parts.is_empty() {
                parts.push(format!(
                    "called {other} tool{}",
                    if other == 1 { "" } else { "s" }
                ));
            }
            parts.join(" · ")
        }
        UiLocale::Zh => {
            if read > 0 {
                parts.push(format!("已查阅 {read} 项"));
            }
            if shell > 0 {
                parts.push(format!("已执行 {shell} 条命令"));
            }
            if edit > 0 {
                parts.push(format!("已修改 {edit} 个文件"));
            }
            if other > 0 || parts.is_empty() {
                parts.push(format!("调用 {other} 个工具"));
            }
            parts.join("，")
        }
    }
}

/// Renders a collapsible group of tool calls with a one-line activity summary.
#[allow(clippy::too_many_arguments)]
pub(super) fn tool_group_card(
    calls: &[ToolCall],
    tool_results: &HashMap<&str, &str>,
    open: bool,
    group_key: &str,
    tool_details_open: &HashSet<String>,
    detail_prefix: &str,
    duration_ms: Option<u64>,
    locale: UiLocale,
) -> Value {
    let (show_label, hide_label, toggle_tip) = match locale {
        UiLocale::En => ("Show", "Hide", "Show or hide these tool operations"),
        UiLocale::Zh => ("展开", "收起", "展开或收起这些工具操作"),
    };
    let action_id = format!("tool_group:{group_key}");
    let mut summary = tool_activity_summary(calls, locale);
    if let Some(ms) = duration_ms {
        summary.push_str(" · ");
        summary.push_str(&format_duration_ms(ms, locale));
    }
    let mut children = vec![json!({
        "type": "box",
        "id": format!("tool_group_head:{group_key}"),
        "direction": "row",
        "gap": 6,
        "children": [
            muted_text(&summary),
            button(
                &action_id,
                if open { hide_label } else { show_label },
                false,
                true,
                true,
                toggle_tip
            )
        ]
    })];
    if open {
        for (call_idx, call) in calls.iter().enumerate() {
            let key = format!("{detail_prefix}:{call_idx}");
            let result = tool_results.get(call.id.as_str()).copied();
            children.push(tool_call_card(
                call,
                result,
                tool_details_open.contains(&key),
                &key,
                locale,
            ));
        }
    }
    json!({
        "type": "box",
        "gap": 2,
        "children": children
    })
}

/// Renders an unpaired or search-matched tool result as a collapsed card.
pub(super) fn tool_result_card(
    name: &str,
    content: &str,
    open: bool,
    detail_key: &str,
    locale: UiLocale,
) -> Value {
    let (details_label, hide_label, toggle_tip) = match locale {
        UiLocale::En => ("Details", "Hide", "Toggle tool result preview"),
        UiLocale::Zh => ("详情", "收起", "展开或收起工具结果预览"),
    };
    let action_id = format!("tool_result:{detail_key}");
    let mut children = vec![json!({
        "type": "box",
        "id": format!("tool_result_head:{detail_key}"),
        "direction": "row",
        "gap": 6,
        "children": [
            {
                "type": "text",
                "spans": [
                    { "text": "result ", "dim": true },
                    { "text": name, "bold": true }
                ]
            },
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
        let preview = clip_chars(content.trim_end(), 1200);
        let mut detail_children =
            vec![json!({ "type": "text", "mono": true, "muted": true, "text": preview })];
        if let Some(links) = path_links_row(content) {
            detail_children.push(links);
        }
        children.push(json!({
            "type": "box",
            "style": "surface",
            "gap": 4,
            "maxHeight": 320,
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
pub(super) fn goal_card(goal: &GoalState, locale: UiLocale) -> Value {
    let (
        title,
        phase_label,
        round_label,
        blocker_prefix,
        pause_label,
        pause_tip,
        resume_label,
        resume_tip,
        clear_label,
        clear_tip,
    ) = match locale {
        UiLocale::En => (
            "Goal",
            format!(
                "Phase: {}",
                match goal.phase {
                    GoalPhase::Active => "Active",
                    GoalPhase::Paused => "Paused",
                    GoalPhase::Blocked => "Blocked",
                    GoalPhase::Complete => "Complete",
                }
            ),
            match goal.max_rounds {
                Some(max) => format!("Round {}/{}", goal.rounds, max),
                None => format!("Round {}", goal.rounds),
            },
            "Blocked: ",
            "Pause",
            "Pause the goal after the current round",
            "Resume",
            "Resume the goal and continue autonomously",
            "Clear",
            "Clear the persisted goal",
        ),
        UiLocale::Zh => (
            "目标",
            format!(
                "阶段：{}",
                match goal.phase {
                    GoalPhase::Active => "进行中",
                    GoalPhase::Paused => "已暂停",
                    GoalPhase::Blocked => "已阻塞",
                    GoalPhase::Complete => "已完成",
                }
            ),
            match goal.max_rounds {
                Some(max) => format!("轮次 {}/{}", goal.rounds, max),
                None => format!("轮次 {}", goal.rounds),
            },
            "阻塞：",
            "暂停",
            "暂停目标",
            "继续",
            "恢复目标并自动继续",
            "清除",
            "清除目标",
        ),
    };
    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            bold_text(title),
            muted_text(&phase_label),
            muted_text(&round_label)
        ]
    })];
    let objective = goal.objective.trim();
    if !objective.is_empty() {
        children.push(markdown("goal_objective", &clip_chars(objective, 2000)));
    }
    if let Some(reason) = goal
        .blocker
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
    {
        children.push(muted_text(&clip_chars(
            &format!("{blocker_prefix}{reason}"),
            400,
        )));
    }
    let mut buttons = Vec::new();
    if goal.phase == GoalPhase::Active {
        buttons.push(button(
            "goal_pause",
            pause_label,
            false,
            true,
            true,
            pause_tip,
        ));
    }
    if matches!(goal.phase, GoalPhase::Paused | GoalPhase::Blocked)
        && goal.max_rounds.is_none_or(|max| goal.rounds < max)
    {
        buttons.push(button(
            "goal_resume",
            resume_label,
            false,
            true,
            true,
            resume_tip,
        ));
    }
    buttons.push(button(
        "goal_clear",
        clear_label,
        false,
        true,
        true,
        clear_tip,
    ));
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": buttons
    }));
    json!({
        "type": "box",
        "id": "goal_card",
        "style": "card",
        "gap": 6,
        "children": children
    })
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
