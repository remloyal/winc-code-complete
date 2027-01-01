use super::*;

use crate::chat::DelegatedAcpTask;

fn delegation_status_label(status: &str, locale: UiLocale) -> String {
    match (status, locale) {
        ("running", UiLocale::En) => "Running".to_owned(),
        ("running", UiLocale::Zh) => "运行中".to_owned(),
        ("done", UiLocale::En) => "Done".to_owned(),
        ("done", UiLocale::Zh) => "已完成".to_owned(),
        ("error", UiLocale::En) => "Failed".to_owned(),
        ("error", UiLocale::Zh) => "失败".to_owned(),
        ("cancelled", UiLocale::En) => "Cancelled".to_owned(),
        ("cancelled", UiLocale::Zh) => "已取消".to_owned(),
        (other, _) => other.to_owned(),
    }
}

/// Inline card for delegated ACP tasks tracked by the host.
pub fn delegation_card(tasks: &[DelegatedAcpTask], locale: UiLocale) -> Value {
    if tasks.is_empty() {
        return json!({
            "type": "box",
            "id": "delegation_card",
            "children": []
        });
    }
    let header = match locale {
        UiLocale::En => format!("Delegated ACP tasks ({})", tasks.len()),
        UiLocale::Zh => format!("委派的 ACP 任务（{}）", tasks.len()),
    };
    let mut children = vec![muted_text(&header)];
    let start = tasks.len().saturating_sub(8);
    for task in &tasks[start..] {
        let status = delegation_status_label(&task.status, locale);
        let mut title = format!("{status} · {}", task.agent);
        if let Some(role) = task
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
        {
            title.push_str(&format!(" · {role}"));
        }
        let task_text = clip_chars(task.task.trim(), 100);
        if !task_text.is_empty() {
            title.push_str(&format!(" · {task_text}"));
        }
        let mut row_children = vec![bold_text(&title)];
        let text = task.text.trim();
        if !text.is_empty() {
            row_children.push(notice_text(&clip_chars(text, 240)));
        }
        if let Some(error) = task
            .error
            .as_deref()
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            row_children.push(error_text(&clip_chars(error, 240)));
        }
        children.push(json!({
            "type": "box",
            "id": format!("delegation_task:{}", task.id),
            "gap": 2,
            "children": row_children
        }));
    }
    json!({
        "type": "box",
        "id": "delegation_card",
        "style": "surface",
        "gap": 4,
        "children": children
    })
}

/// Suggestion/confirmation card shown when a default-agent turn may be routed to an ACP agent.
pub fn route_suggest_card(
    pending: Option<&crate::chat::PendingRoute>,
    locale: UiLocale,
) -> Value {
    let empty = json!({
        "type": "box",
        "id": "route_suggest_card",
        "children": []
    });
    let Some(pending) = pending else {
        return empty;
    };
    if pending.evaluating {
        return json!({
            "type": "box",
            "id": "route_suggest_card",
            "style": "card",
            "gap": 4,
            "children": [muted_text(match locale {
                UiLocale::En => "Choosing an ACP agent for this task…",
                UiLocale::Zh => "正在为该任务选择 ACP Agent…",
            })]
        });
    }
    let Some(suggestion) = &pending.suggestion else {
        return empty;
    };
    let title = match locale {
        UiLocale::En => "Route this task to an ACP agent?",
        UiLocale::Zh => "把这个任务交给 ACP Agent？",
    };
    let target = match suggestion
        .role
        .as_deref()
        .map(str::trim)
        .filter(|role| !role.is_empty())
    {
        Some(role) => format!("{} · {role}", suggestion.label),
        None => suggestion.label.clone(),
    };
    let mut children = vec![json!({
        "type": "text",
        "spans": [
            { "text": title, "bold": true },
            { "text": format!(" {target}") }
        ]
    })];
    let reason = suggestion.reason.trim();
    if !reason.is_empty() {
        children.push(muted_text(&clip_chars(reason, 200)));
    }
    let use_label = match locale {
        UiLocale::En => format!("Use {}", clip_chars(&suggestion.label, 32)),
        UiLocale::Zh => format!("使用 {}", clip_chars(&suggestion.label, 32)),
    };
    let default_label = match locale {
        UiLocale::En => "Use default agent",
        UiLocale::Zh => "使用默认 Agent",
    };
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button("route_use", &use_label, true, false, false, match locale {
                UiLocale::En => "Delegate this turn to the suggested ACP agent",
                UiLocale::Zh => "将本轮委派给建议的 ACP Agent",
            }),
            button("route_use_default", default_label, false, true, false, match locale {
                UiLocale::En => "Keep this turn on the default agent",
                UiLocale::Zh => "本轮继续使用默认 Agent",
            })
        ]
    }));
    json!({
        "type": "box",
        "id": "route_suggest_card",
        "style": "card",
        "gap": 4,
        "children": children
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, agent: &str, status: &str) -> DelegatedAcpTask {
        DelegatedAcpTask {
            id,
            agent: agent.to_owned(),
            role: None,
            task: String::new(),
            status: status.to_owned(),
            text: String::new(),
            error: None,
        }
    }

    #[test]
    fn empty_delegation_card_is_stable() {
        let card = delegation_card(&[], UiLocale::En);
        assert_eq!(card["type"], "box");
        assert_eq!(card["id"], "delegation_card");
        assert_eq!(card["children"].as_array().map(Vec::len), Some(0));
        assert!(card.get("style").is_none());
        let zh = delegation_card(&[], UiLocale::Zh);
        assert_eq!(zh["id"], "delegation_card");
        assert_eq!(zh["children"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn delegation_card_renders_en_tasks() {
        let mut running = task(1, "codex", "running");
        running.role = Some("reviewer".into());
        running.task = "Check the renderer".into();
        running.text = "Looking at page nodes\nAll good".into();
        let mut failed = task(2, "claude", "error");
        failed.error = Some("boom".into());
        let mut done = task(3, "gemini", "done");
        done.text = "Finished summary".into();
        let unknown = task(4, "custom", "paused");
        let tasks = vec![running, failed, done, unknown];

        let card = delegation_card(&tasks, UiLocale::En);
        assert_eq!(card["type"], "box");
        assert_eq!(card["id"], "delegation_card");
        assert_eq!(card["style"], "surface");
        assert_eq!(card["gap"], 4);
        let children = card["children"].as_array().unwrap();
        assert_eq!(children.len(), 5);
        assert_eq!(children[0]["text"], "Delegated ACP tasks (4)");
        assert_eq!(children[0]["muted"], true);

        let row = &children[1];
        assert_eq!(row["id"], "delegation_task:1");
        let row_children = row["children"].as_array().unwrap();
        let title = row_children[0]["spans"][0]["text"].as_str().unwrap();
        assert_eq!(title, "Running · codex · reviewer · Check the renderer");
        assert_eq!(row_children[1]["muted"], true);
        assert_eq!(row_children[1]["text"], "Looking at page nodes\nAll good");

        let failed_row = &children[2];
        let failed_children = failed_row["children"].as_array().unwrap();
        assert_eq!(
            failed_children[0]["spans"][0]["text"],
            "Failed · claude"
        );
        assert_eq!(failed_children[1]["tone"], "error");
        assert_eq!(failed_children[1]["text"], "boom");

        assert_eq!(
            children[3]["children"][0]["spans"][0]["text"],
            "Done · gemini"
        );
        assert_eq!(children[3]["children"][1]["text"], "Finished summary");
        assert_eq!(
            children[4]["children"][0]["spans"][0]["text"],
            "paused · custom"
        );
    }

    #[test]
    fn delegation_card_renders_zh_tasks() {
        let mut running = task(7, "codex", "running");
        running.role = Some("实现".into());
        running.task = "整理页面节点".into();
        running.text = "正在检查组件".into();
        let mut done = task(8, "claude", "done");
        done.text = "已完成".into();
        let mut failed = task(9, "qwen", "error");
        failed.error = Some("超时".into());
        let cancelled = task(10, "gemini", "cancelled");
        let tasks = vec![running, done, failed, cancelled];

        let card = delegation_card(&tasks, UiLocale::Zh);
        let children = card["children"].as_array().unwrap();
        assert_eq!(children[0]["text"], "委派的 ACP 任务（4）");
        assert_eq!(
            children[1]["children"][0]["spans"][0]["text"],
            "运行中 · codex · 实现 · 整理页面节点"
        );
        assert_eq!(children[1]["children"][1]["text"], "正在检查组件");
        assert_eq!(
            children[2]["children"][0]["spans"][0]["text"],
            "已完成 · claude"
        );
        assert_eq!(children[2]["children"][1]["text"], "已完成");
        assert_eq!(
            children[3]["children"][0]["spans"][0]["text"],
            "失败 · qwen"
        );
        assert_eq!(children[3]["children"][1]["text"], "超时");
        assert_eq!(
            children[4]["children"][0]["spans"][0]["text"],
            "已取消 · gemini"
        );
    }

    #[test]
    fn route_suggest_card_shows_suggestion_evaluating_and_empty_states() {
        let pending = crate::chat::PendingRoute {
            seq: 1,
            expanded: "Please review this patch".into(),
            context: Vec::new(),
            turn_target: None,
            suggestion: Some(crate::chat::routing::RouteSuggestion {
                agent: "Reviewer".into(),
                label: "Reviewer".into(),
                role: Some("review".into()),
                reason: "Matches configured role: review".into(),
            }),
            evaluating: false,
        };
        let card = route_suggest_card(Some(&pending), UiLocale::En);
        assert_eq!(card["id"], "route_suggest_card");
        let text = card.to_string();
        assert!(text.contains("Route this task to an ACP agent?"), "{text}");
        assert!(text.contains("Reviewer · review"), "{text}");
        assert!(text.contains("Matches configured role: review"), "{text}");
        let children = card["children"].as_array().unwrap();
        let buttons = children.last().unwrap()["children"].as_array().unwrap();
        assert_eq!(buttons[0]["id"], "route_use");
        assert_eq!(buttons[1]["id"], "route_use_default");
        assert_eq!(buttons[0]["primary"], true);

        let evaluating = crate::chat::PendingRoute {
            evaluating: true,
            ..pending.clone()
        };
        let busy = route_suggest_card(Some(&evaluating), UiLocale::Zh);
        assert!(busy.to_string().contains("正在为该任务选择 ACP Agent"), "{busy}");
        assert!(!busy.to_string().contains("route_use"));

        let empty = route_suggest_card(None, UiLocale::En);
        assert_eq!(empty["id"], "route_suggest_card");
        assert_eq!(empty["children"], json!([]));
    }
}
