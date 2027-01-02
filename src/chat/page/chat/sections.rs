use serde_json::{json, Value};

use crate::chat::hunks::hunk_label;
use crate::chat::session::{ChatMessage, ChatSession};
use crate::chat::{EditedFile, EditedFileKind};
use crate::i18n::UiLocale;

use super::super::helpers::{button, clip_chars, markdown, muted_text};
use super::super::{acp_view, stream_markdown_node};
use super::cards::chunked_thought_nodes;

pub(super) fn pinned_messages_card(
    messages: &[ChatMessage],
    locale: UiLocale,
) -> Option<Value> {
    let pinned_messages: Vec<(usize, &ChatMessage)> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.pinned)
        .collect();
    if pinned_messages.is_empty() {
        return None;
    }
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
    Some(json!({
        "type": "box",
        "id": "pinned_card",
        "style": "card",
        "gap": 4,
        "children": rows
    }))
}

pub(super) fn empty_state_nodes(
    session: &ChatSession,
    work_mode: crate::chat::WorkMode,
    locale: UiLocale,
) -> Vec<Value> {
    let hint = match (
        work_mode.is_plan(),
        work_mode.is_goal(),
        work_mode.is_agent(),
        locale,
    ) {
        (true, _, _, UiLocale::En) => {
            "Plan mode: explore read-only and present a plan before editing."
        }
        (true, _, _, UiLocale::Zh) => {
            "Plan 模式：只读探索，在修改前提交计划供审阅。"
        }
        (false, true, _, UiLocale::En) => {
            "Goal mode: type an objective (or use /goal <objective>); the agent continues autonomously until the goal is complete or paused."
        }
        (false, true, _, UiLocale::Zh) => {
            "Goal 模式：输入目标（或使用 /goal <目标>）；智能体会自动持续推进，直到目标完成或暂停。"
        }
        (false, false, false, UiLocale::En) => {
            "Ask about your code. Commands: /explain /fix /test /doc /refactor /compact /clear"
        }
        (false, false, false, UiLocale::Zh) => {
            "向模型提问代码问题。可用命令：/explain /fix /test /doc /refactor /compact /clear"
        }
        (false, false, true, UiLocale::En) => {
            "Agent mode: the model can inspect and edit workspace files. Writes and commands need your approval."
        }
        (false, false, true, UiLocale::Zh) => {
            "Agent 模式：模型可读取和修改工作区文件；写文件与运行命令需你批准。"
        }
    };
    let mut children = vec![muted_text(hint)];
    if !session.custom_commands.is_empty() && !work_mode.is_agent() {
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
    children
}

pub(super) fn acp_thought_node(locale: UiLocale, open: bool) -> Option<Value> {
    let view = acp_view()?;
    let thought = view.thought.trim();
    if thought.is_empty() {
        return None;
    }
    let (label, show_label, hide_label, toggle_tip) = match locale {
        UiLocale::En => (
            "Thinking…",
            "Show",
            "Hide",
            "Show or hide the agent's thinking",
        ),
        UiLocale::Zh => ("思考中…", "展开", "收起", "展开或收起思考过程"),
    };
    let header = json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            muted_text(label),
            button(
                "acp_thought_toggle",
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
            "gap": 2,
            "maxHeight": 260,
            "children": chunked_thought_nodes(thought)
        })
    } else {
        muted_text(&clip_chars(&thought.replace(['\r', '\n'], " "), 120))
    };
    Some(json!({
        "type": "box",
        "id": "acp_thought",
        "gap": 2,
        "children": [
            header,
            body
        ]
    }))
}

pub(super) fn streaming_thought_node(
    locale: UiLocale,
    thought: &str,
    open: bool,
) -> Option<Value> {
    let thought = thought.trim();
    if thought.is_empty() {
        return None;
    }
    let (label, show_label, hide_label, toggle_tip) = match locale {
        UiLocale::En => ("Thinking…", "Show", "Hide", "Show or hide the model's thinking"),
        UiLocale::Zh => ("思考中…", "展开", "收起", "展开或收起思考过程"),
    };
    let header = json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            muted_text(label),
            button(
                "stream_thought_toggle",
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
            "maxHeight": 260,
            "children": chunked_thought_nodes(thought)
        })
    } else {
        muted_text(&clip_chars(&thought.replace(['\r', '\n'], " "), 120))
    };
    Some(json!({
        "type": "box",
        "id": "stream_thought",
        "gap": 2,
        "children": [header, body]
    }))
}

pub(super) fn streaming_node(
    session: &ChatSession,
    agent_mode: bool,
    locale: UiLocale,
) -> Option<Value> {
    if !session.streaming {
        return None;
    }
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
    Some(json!({
        "type": "box",
        "gap": 4,
        "children": [
            muted_text(label),
            stream_markdown_node(initial)
        ]
    }))
}

pub(super) fn plan_review_card(plan: &str, locale: UiLocale) -> Value {
    let (title, approve_label, keep_label, approve_tip, keep_tip, hint) = match locale {
        UiLocale::En => (
            "Plan review",
            "Approve & execute",
            "Keep planning",
            "Approve the plan and switch to Agent mode to execute it",
            "Ask the model to keep refining the plan",
            "Approving switches to Agent mode and starts executing the plan.",
        ),
        UiLocale::Zh => (
            "计划审阅",
            "批准并执行",
            "继续规划",
            "批准计划并切换到 Agent 模式执行",
            "让模型继续完善计划",
            "批准后将切换到 Agent 模式并开始执行计划。",
        ),
    };
    json!({
        "type": "box",
        "id": "plan_review_card",
        "style": "card",
        "gap": 8,
        "children": [
            {
                "type": "text",
                "spans": [{ "text": title, "bold": true }]
            },
            markdown("plan_review_plan", plan),
            muted_text(hint),
            {
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button("plan_approve", approve_label, true, false, false, approve_tip),
                    button("plan_keep", keep_label, false, true, false, keep_tip)
                ]
            }
        ]
    })
}

pub(super) fn approval_card(summary: &str, detail: &str, locale: UiLocale) -> Value {
    let (title, allow_label, always_label, deny_label) = match locale {
        UiLocale::En => ("Allow tool call:", "Allow once", "Always allow", "Deny"),
        UiLocale::Zh => ("允许执行工具：", "允许一次", "总是允许", "拒绝"),
    };
    let always_tip = match locale {
        UiLocale::En => "Always allow this tool in this conversation",
        UiLocale::Zh => "本对话内始终允许这个工具",
    };
    json!({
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
    })
}

pub(super) fn edited_files_card(
    edited_paths: &[EditedFile],
    locale: UiLocale,
) -> Option<Value> {
    if edited_paths.is_empty() {
        return None;
    }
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
    Some(json!({
        "type": "box",
        "style": "card",
        "gap": 4,
        "children": inner
    }))
}
