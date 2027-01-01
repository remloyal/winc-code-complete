use super::*;

use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn format_relative_time(updated_at_ms: u64, now_ms: u64, locale: UiLocale) -> String {
    let diff = now_ms.saturating_sub(updated_at_ms) / 1000;
    if updated_at_ms == 0 || diff < 60 {
        return match locale {
            UiLocale::En => "just now".to_owned(),
            UiLocale::Zh => "刚刚".to_owned(),
        };
    }
    let (value, unit) = if diff < 3600 {
        (diff / 60, 0)
    } else if diff < 86_400 {
        (diff / 3600, 1)
    } else if diff < 30 * 86_400 {
        (diff / 86_400, 2)
    } else if diff < 365 * 86_400 {
        ((diff / 86_400 / 30).max(1), 3)
    } else {
        ((diff / (365 * 86_400)).max(1), 4)
    };
    match (locale, unit) {
        (UiLocale::En, 0) => format!("{value}m ago"),
        (UiLocale::En, 1) => format!("{value}h ago"),
        (UiLocale::En, 2) => format!("{value}d ago"),
        (UiLocale::En, 3) => format!("{value}mo ago"),
        (UiLocale::En, _) => format!("{value}y ago"),
        (UiLocale::Zh, 0) => format!("{value} 分钟前"),
        (UiLocale::Zh, 1) => format!("{value} 小时前"),
        (UiLocale::Zh, 2) => format!("{value} 天前"),
        (UiLocale::Zh, 3) => format!("{value} 个月前"),
        (UiLocale::Zh, _) => format!("{value} 年前"),
    }
}

pub(super) fn build_history(session: &ChatSession, locale: UiLocale) -> Value {
    let search_placeholder = match locale {
        UiLocale::En => "Search conversations…",
        UiLocale::Zh => "搜索会话…",
    };
    let search = json!({
        "type": "input",
        "id": HISTORY_SEARCH_ID,
        "placeholder": search_placeholder,
        "value": session.history_query
    });
    let export_md = match locale {
        UiLocale::En => "Export all (Markdown)",
        UiLocale::Zh => "导出全部（Markdown）",
    };
    let export_json = match locale {
        UiLocale::En => "Export JSON",
        UiLocale::Zh => "导出 JSON",
    };
    let export_html = match locale {
        UiLocale::En => "Export all (HTML)",
        UiLocale::Zh => "导出全部（HTML）",
    };
    let import_json = match locale {
        UiLocale::En => "Import JSON",
        UiLocale::Zh => "导入 JSON",
    };
    let export_row = json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button("export_all_md", export_md, false, true, true, export_md),
            button("export_json", export_json, false, true, true, export_json),
            button("export_all_html", export_html, false, true, true, export_html),
            button("import_history", import_json, false, true, true, import_json)
        ]
    });
    json!({
        "type": "box",
        "gap": 6,
        "children": [search, export_row, history_list_node(session, locale)]
    })
}

fn conversation_preview(conv: &crate::chat::session::Conversation, locale: UiLocale) -> String {
    let content = conv
        .messages
        .iter()
        .rev()
        .find(|message| !message.content.trim().is_empty())
        .map(|message| {
            message
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
    match content {
        Some(text) => clip_chars(&text, 60),
        None => match locale {
            UiLocale::En => "No messages yet".to_owned(),
            UiLocale::Zh => "暂无消息".to_owned(),
        },
    }
}

pub fn history_list_node(session: &ChatSession, locale: UiLocale) -> Value {
    let mut children = Vec::new();
    let mut filtered: Vec<_> = session
        .conversations
        .iter()
        .filter(|conv| {
            crate::chat::session::conversation_matches_query(conv, &session.history_query)
        })
        .collect();
    filtered.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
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
    let pin_label = match locale {
        UiLocale::En => "Pin",
        UiLocale::Zh => "置顶",
    };
    let unpin_label = match locale {
        UiLocale::En => "Unpin",
        UiLocale::Zh => "取消置顶",
    };
    let now = now_ms();
    let total = filtered.len();
    let limit = session.history_limit.max(1);
    for conv in filtered.into_iter().take(limit) {
        let current = conv.id == session.current().id;
        let marker = if current { "● " } else { "" };
        let pin_marker = if conv.pinned { "📌 " } else { "" };
        let title = conv.title.clone();
        let preview = conversation_preview(conv, locale);
        let time = format_relative_time(conv.updated_at, now, locale);
        let mut actions = Vec::new();
        actions.push(button(
            &format!("pinconv:{}", conv.id),
            if conv.pinned { unpin_label } else { pin_label },
            false,
            true,
            true,
            if conv.pinned { unpin_label } else { pin_label },
        ));
        if session.pending_delete == Some(conv.id) {
            actions.push(button(
                &format!("confirmdelconv:{}", conv.id),
                confirm_label,
                true,
                false,
                true,
                confirm_label,
            ));
        } else {
            actions.push(button(
                &format!("rename:{}", conv.id),
                rename_label,
                false,
                true,
                true,
                rename_label,
            ));
            actions.push(button(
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
            "style": "surface",
            "gap": 3,
            "children": [
                {
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        button(
                            &format!("conv:{}", conv.id),
                            &format!("{marker}{pin_marker}{title}"),
                            current,
                            !current,
                            true,
                            &title,
                        ),
                        { "type": "box", "grow": true, "children": [] },
                        muted_text(&time)
                    ]
                },
                muted_text(&preview),
                { "type": "box", "direction": "row", "gap": 4, "children": actions }
            ]
        }));
    }
    if total > limit {
        let remaining = total - limit;
        let more_label = match locale {
            UiLocale::En => format!("More ({remaining})"),
            UiLocale::Zh => format!("更多（{remaining}）"),
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button("history_more", &more_label, false, true, true, &more_label),
                muted_text(&format!("{limit} / {total}"))
            ]
        }));
    }
    json!({
        "type": "box",
        "id": HISTORY_LIST_ID,
        "grow": true,
        "gap": 6,
        "children": children
    })
}

