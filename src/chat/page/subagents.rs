use super::*;

use crate::chat::AcpSubagentEntry;

fn subagent_status_label(status: &str, locale: UiLocale) -> String {
    match (status, locale) {
        ("in_progress", UiLocale::En) => "Running".to_owned(),
        ("in_progress", UiLocale::Zh) => "运行中".to_owned(),
        ("pending", UiLocale::En) => "Waiting for approval".to_owned(),
        ("pending", UiLocale::Zh) => "等待批准".to_owned(),
        ("completed", UiLocale::En) => "Completed".to_owned(),
        ("completed", UiLocale::Zh) => "已完成".to_owned(),
        ("cancelled", UiLocale::En) => "Cancelled".to_owned(),
        ("cancelled", UiLocale::Zh) => "已取消".to_owned(),
        ("failed", UiLocale::En) => "Failed".to_owned(),
        ("failed", UiLocale::Zh) => "失败".to_owned(),
        (_, UiLocale::En) => "Unknown".to_owned(),
        (_, UiLocale::Zh) => "状态未知".to_owned(),
    }
}

/// Inline cards for subagent child sessions started by the active ACP agent.
pub(super) fn acp_subagents_card(
    subagents: &[AcpSubagent],
    open: Option<usize>,
    locale: UiLocale,
) -> Option<Value> {
    if subagents.is_empty() {
        return None;
    }
    let mut cards = Vec::new();
    for (index, sub) in subagents.iter().enumerate() {
        let name = clip_chars(&sub.name(), 80);
        let status = subagent_status_label(&sub.status, locale);
        let mut header = vec![bold_text(&name), muted_text(&status)];
        if sub.can_stop() {
            let stop = match locale {
                UiLocale::En => "Stop",
                UiLocale::Zh => "停止",
            };
            header.push(button(
                &format!("acp_subagent_stop:{index}"),
                stop,
                false,
                true,
                true,
                stop,
            ));
        }
        let expanded = open == Some(index);
        let toggle = match (expanded, locale) {
            (true, UiLocale::En) => "Hide",
            (true, UiLocale::Zh) => "收起",
            (false, UiLocale::En) => "View",
            (false, UiLocale::Zh) => "查看",
        };
        header.push(button(
            &format!("acp_subagent_toggle:{index}"),
            toggle,
            false,
            true,
            true,
            toggle,
        ));
        let mut card_children = vec![json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": header
        })];
        if let Some(description) = sub
            .description
            .as_deref()
            .map(str::trim)
            .filter(|description| !description.is_empty() && *description != name)
        {
            card_children.push(muted_text(&clip_chars(description, 200)));
        }
        if let Some(error) = sub
            .error
            .as_deref()
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            card_children.push(error_text(&clip_chars(error, 400)));
        }
        if sub.active() {
            if let Some(step) = sub.latest_step() {
                card_children.push(muted_text(&clip_chars(&format!("↳ {step}"), 180)));
            }
        }
        if expanded {
            let mut entries = Vec::new();
            if sub.entries.is_empty() {
                entries.push(muted_text(match locale {
                    UiLocale::En => "No subagent output yet.",
                    UiLocale::Zh => "子代理暂无输出。",
                }));
            }
            let start = sub.entries.len().saturating_sub(60);
            for entry in &sub.entries[start..] {
                match entry {
                    AcpSubagentEntry::Message { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(json!({
                                "type": "text",
                                "text": clip_chars(text, 1200)
                            }));
                        }
                    }
                    AcpSubagentEntry::Thought { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(muted_text(&format!("💭 {}", clip_chars(text, 1000))));
                        }
                    }
                    AcpSubagentEntry::Tool { title, status, .. } => {
                        let line = if status.is_empty() {
                            title.clone()
                        } else {
                            format!("{title} · {status}")
                        };
                        entries.push(muted_text(&format!("🔧 {}", clip_chars(&line, 180))));
                    }
                    AcpSubagentEntry::Answer { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(json!({
                                "type": "text",
                                "text": clip_chars(&format!("→ {text}"), 1200)
                            }));
                        }
                    }
                    AcpSubagentEntry::Received { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(muted_text(&format!("↳ {}", clip_chars(text, 1200))));
                        }
                    }
                }
            }
            card_children.push(json!({
                "type": "box",
                "gap": 2,
                "children": entries
            }));
        }
        cards.push(json!({
            "type": "box",
            "id": format!("acp_subagent:{index}"),
            "style": "surface",
            "gap": 4,
            "children": card_children
        }));
    }
    Some(json!({
        "type": "box",
        "id": "acp_subagents_card",
        "gap": 4,
        "children": cards
    }))
}
