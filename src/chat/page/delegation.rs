use super::*;

use crate::chat::DelegatedAcpTask;

const MAX_RECENT_TASKS: usize = 8;
const MAX_DETAIL_STEPS: usize = 25;
const MAX_PROMPT_CHARS: usize = 2000;
const MAX_THOUGHT_CHARS: usize = 1500;
const MAX_ANSWER_CHARS: usize = 8000;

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

fn delegation_task_buttons(task: &DelegatedAcpTask, locale: UiLocale) -> Value {
    let mut buttons = vec![button(
        &format!("deleg_detail:{}", task.id),
        match (task.expanded, locale) {
            (true, UiLocale::En) => "Collapse",
            (true, UiLocale::Zh) => "收起",
            (false, UiLocale::En) => "Expand",
            (false, UiLocale::Zh) => "展开",
        },
        false,
        true,
        true,
        match locale {
            UiLocale::En => "Show or hide the prompt, thought, steps and full output",
            UiLocale::Zh => "展开或收起任务内容、思考过程、步骤与完整输出",
        },
    )];
    if task.status == "running" {
        buttons.push(button(
            &format!("deleg_cancel:{}", task.id),
            match locale {
                UiLocale::En => "Cancel",
                UiLocale::Zh => "取消",
            },
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Cancel only this delegated task",
                UiLocale::Zh => "仅取消这个委派任务，不影响其他任务",
            },
        ));
    }
    json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": buttons
    })
}

fn delegation_detail_children(task: &DelegatedAcpTask, locale: UiLocale) -> Vec<Value> {
    let mut children = Vec::new();
    let prompt = task.task.trim();
    if !prompt.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "Prompt",
            UiLocale::Zh => "任务内容",
        }));
        children.push(markdown(
            &format!("deleg_prompt:{}", task.id),
            &clip_chars(prompt, MAX_PROMPT_CHARS),
        ));
    }
    let thought = task.thought.trim();
    if !thought.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "Thought",
            UiLocale::Zh => "思考",
        }));
        children.push(markdown(
            &format!("deleg_thought:{}", task.id),
            &clip_chars(thought, MAX_THOUGHT_CHARS),
        ));
    }
    if !task.steps.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "Steps",
            UiLocale::Zh => "步骤",
        }));
        let start = task.steps.len().saturating_sub(MAX_DETAIL_STEPS);
        for step in &task.steps[start..] {
            let line = step.trim();
            if !line.is_empty() {
                children.push(muted_text(&clip_chars(line, 300)));
            }
        }
    }
    let text = task.text.trim();
    if !text.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "Output",
            UiLocale::Zh => "输出",
        }));
        children.push(markdown(
            &format!("deleg_answer:{}", task.id),
            &clip_chars(text, MAX_ANSWER_CHARS),
        ));
    }
    if let Some(error) = task
        .error
        .as_deref()
        .map(str::trim)
        .filter(|error| !error.is_empty())
    {
        children.push(error_text(&clip_chars(error, 1000)));
    }
    children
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
    let start = tasks.len().saturating_sub(MAX_RECENT_TASKS);
    for task in &tasks[start..] {
        let status = delegation_status_label(&task.status, locale);
        let mut title = format!("{status} · {}", clip_chars(&task.agent, 60));
        if let Some(role) = task
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
        {
            title.push_str(&format!(" · {}", clip_chars(role, 40)));
        }
        let task_text = clip_chars(task.task.trim(), 100);
        if !task_text.is_empty() {
            title.push_str(&format!(" · {task_text}"));
        }
        let mut row_children = vec![bold_text(&title), delegation_task_buttons(task, locale)];
        if task.expanded {
            row_children.extend(delegation_detail_children(task, locale));
        } else {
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
            ..Default::default()
        }
    }

    fn count_nodes(node: &Value) -> usize {
        let mut count = usize::from(node.is_object());
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                count += count_nodes(child);
            }
        }
        count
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
        let buttons = row_children[1]["children"].as_array().unwrap();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0]["id"], "deleg_detail:1");
        assert_eq!(buttons[0]["text"], "Expand");
        assert_eq!(buttons[1]["id"], "deleg_cancel:1");
        assert_eq!(buttons[1]["text"], "Cancel");
        assert_eq!(row_children[2]["muted"], true);
        assert_eq!(row_children[2]["text"], "Looking at page nodes\nAll good");

        let failed_row = &children[2];
        let failed_children = failed_row["children"].as_array().unwrap();
        assert_eq!(failed_children[0]["spans"][0]["text"], "Failed · claude");
        // Non-running tasks never show a cancel button.
        let failed_buttons = failed_children[1]["children"].as_array().unwrap();
        assert_eq!(failed_buttons.len(), 1);
        assert_eq!(failed_buttons[0]["id"], "deleg_detail:2");
        assert_eq!(failed_children[2]["tone"], "error");
        assert_eq!(failed_children[2]["text"], "boom");

        assert_eq!(
            children[3]["children"][0]["spans"][0]["text"],
            "Done · gemini"
        );
        assert_eq!(children[3]["children"][2]["text"], "Finished summary");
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
        let buttons = children[1]["children"][1]["children"].as_array().unwrap();
        assert_eq!(buttons[0]["id"], "deleg_detail:7");
        assert_eq!(buttons[0]["text"], "展开");
        assert_eq!(buttons[1]["id"], "deleg_cancel:7");
        assert_eq!(buttons[1]["text"], "取消");
        assert_eq!(children[1]["children"][2]["text"], "正在检查组件");
        assert_eq!(
            children[2]["children"][0]["spans"][0]["text"],
            "已完成 · claude"
        );
        assert_eq!(children[2]["children"][2]["text"], "已完成");
        assert_eq!(
            children[3]["children"][0]["spans"][0]["text"],
            "失败 · qwen"
        );
        assert_eq!(children[3]["children"][2]["text"], "超时");
        assert_eq!(
            children[4]["children"][0]["spans"][0]["text"],
            "已取消 · gemini"
        );
        assert!(children[4]["children"][1]["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|button| !button["id"].as_str().unwrap().starts_with("deleg_cancel:")));
    }

    #[test]
    fn delegation_card_expanded_shows_detail_sections_and_bounds_nodes() {
        let mut expanded = task(5, "codex", "running");
        expanded.task = "Refactor the parser module".into();
        expanded.thought = "Planning the refactor".into();
        expanded.steps = (0..30).map(|i| format!("tool step {i}")).collect();
        expanded.text = format!("Long answer {}", "a".repeat(9000));
        expanded.expanded = true;
        let card = delegation_card(&[expanded], UiLocale::En);
        let row = &card["children"][1];
        let row_children = row["children"].as_array().unwrap();
        let buttons = row_children[1]["children"].as_array().unwrap();
        assert_eq!(buttons[0]["id"], "deleg_detail:5");
        assert_eq!(buttons[0]["text"], "Collapse");
        assert_eq!(buttons[1]["id"], "deleg_cancel:5");
        assert!(!row["id"].as_str().unwrap().is_empty());
        let text_dump = card.to_string();
        assert!(text_dump.contains("\"id\":\"deleg_prompt:5\""), "{text_dump}");
        assert!(text_dump.contains("\"id\":\"deleg_thought:5\""), "{text_dump}");
        assert!(text_dump.contains("\"id\":\"deleg_answer:5\""), "{text_dump}");
        assert!(text_dump.contains("Prompt"), "{text_dump}");
        assert!(text_dump.contains("Thought"), "{text_dump}");
        assert!(text_dump.contains("Steps"), "{text_dump}");
        assert!(text_dump.contains("Output"), "{text_dump}");
        // Only the last 25 steps are rendered; the oldest 5 are omitted.
        assert!(text_dump.contains("tool step 29"), "{text_dump}");
        assert!(!text_dump.contains("tool step 4\""), "{text_dump}");
        assert!(!text_dump.contains("tool step 0\""), "{text_dump}");
        // Prompt/thought/answer bodies use markdown `source`, not `text`.
        let prompt_node = row_children
            .iter()
            .find(|child| child["id"] == "deleg_prompt:5")
            .unwrap();
        assert_eq!(prompt_node["type"], "markdown");
        assert_eq!(prompt_node["source"], "Refactor the parser module");
        assert!(prompt_node.get("text").is_none());
        let answer_node = row_children
            .iter()
            .find(|child| child["id"] == "deleg_answer:5")
            .unwrap();
        assert!(answer_node["source"].as_str().unwrap().chars().count() <= MAX_ANSWER_CHARS);
        // Every text node stays within the Winc 2000-char text limit.
        fn assert_text_limits(node: &Value) {
            if node["type"] == "text" {
                if let Some(text) = node["text"].as_str() {
                    assert!(text.chars().count() <= 2000, "text node too long: {text}");
                }
            }
            if let Some(children) = node["children"].as_array() {
                for child in children {
                    assert_text_limits(child);
                }
            }
        }
        assert_text_limits(&card);

        // Eight expanded tasks with max steps stay far below 1500 nodes.
        let expanded_tasks: Vec<DelegatedAcpTask> = (1..=8)
            .map(|id| {
                let mut t = task(id, "codex", "running");
                t.task = "Do a big task".into();
                t.thought = "Think".into();
                t.steps = (0..30).map(|i| format!("step {i}")).collect();
                t.text = "Answer".into();
                t.expanded = true;
                t
            })
            .collect();
        let big = delegation_card(&expanded_tasks, UiLocale::En);
        let nodes = count_nodes(&big);
        assert!(nodes < 1500, "too many nodes: {nodes}");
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
