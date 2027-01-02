use super::*;

use crate::chat::SubagentTask;

const MAX_RECENT_TASKS: usize = 6;
const MAX_DETAIL_STEPS: usize = 25;
const MAX_STEP_CHARS: usize = 300;
const MAX_ANSWER_CHARS: usize = 8000;
const MAX_ERROR_CHARS: usize = 1000;

fn subagent_status_label(status: &str, locale: UiLocale) -> String {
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

fn subagent_task_buttons(task: &SubagentTask, locale: UiLocale) -> Value {
    let mut buttons = vec![button(
        &format!("subagent_detail:{}", task.id),
        match (task.expanded, locale) {
            (true, UiLocale::En) => "Hide",
            (true, UiLocale::Zh) => "收起",
            (false, UiLocale::En) => "Details",
            (false, UiLocale::Zh) => "详情",
        },
        false,
        true,
        true,
        match locale {
            UiLocale::En => "Show or hide subagent steps and output",
            UiLocale::Zh => "展开或收起子代理步骤与输出",
        },
    )];
    if task.status == "running" {
        buttons.push(button(
            &format!("subagent_cancel:{}", task.id),
            match locale {
                UiLocale::En => "Cancel",
                UiLocale::Zh => "取消",
            },
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Cancel this subagent task",
                UiLocale::Zh => "取消这个子代理任务",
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

fn subagent_detail_children(task: &SubagentTask, locale: UiLocale) -> Vec<Value> {
    let mut children = Vec::new();
    if !task.steps.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "Steps",
            UiLocale::Zh => "步骤",
        }));
        let start = task.steps.len().saturating_sub(MAX_DETAIL_STEPS);
        for step in &task.steps[start..] {
            let line = step.trim();
            if !line.is_empty() {
                children.push(json!({
                    "type": "text",
                    "text": clip_chars(line, MAX_STEP_CHARS),
                    "mono": true,
                    "muted": true
                }));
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
            &format!("subagent_answer:{}", task.id),
            &clip_chars(text, MAX_ANSWER_CHARS),
        ));
    }
    if let Some(error) = task
        .error
        .as_deref()
        .map(str::trim)
        .filter(|error| !error.is_empty())
    {
        children.push(error_text(&clip_chars(error, MAX_ERROR_CHARS)));
    }
    children
}

/// Inline card for default-agent `spawn_subagent` tasks tracked by the host.
pub(super) fn agent_subagent_card(tasks: &[SubagentTask], locale: UiLocale) -> Value {
    if tasks.is_empty() {
        return json!({
            "type": "box",
            "id": "agent_subagent_card",
            "children": []
        });
    }
    let header = match locale {
        UiLocale::En => format!("Subagents ({})", tasks.len()),
        UiLocale::Zh => format!("子代理（{}）", tasks.len()),
    };
    let mut children = vec![muted_text(&header)];
    let start = tasks.len().saturating_sub(MAX_RECENT_TASKS);
    for task in &tasks[start..] {
        let status = subagent_status_label(&task.status, locale);
        let mut parts = vec![status];
        if let Some(role) = task
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
        {
            parts.push(clip_chars(role, 40));
        }
        if let Some(mode) = task
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
        {
            parts.push(match (mode, locale) {
                ("workspace", UiLocale::Zh) => "工作区".to_owned(),
                (other, _) => clip_chars(other, 24),
            });
        }
        if let Some(model) = task
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
        {
            parts.push(clip_chars(model, 60));
        }
        if let Some(session) = task
            .session
            .as_deref()
            .map(str::trim)
            .filter(|session| !session.is_empty())
        {
            parts.push(match locale {
                UiLocale::En => format!("session {}", clip_chars(session, 40)),
                UiLocale::Zh => format!("会话 {}", clip_chars(session, 40)),
            });
        }
        let task_text = clip_chars(task.task.trim(), 100);
        if !task_text.is_empty() {
            parts.push(task_text);
        }
        let title = parts.join(" · ");
        let mut row_children = vec![bold_text(&title), subagent_task_buttons(task, locale)];
        if task.expanded {
            row_children.extend(subagent_detail_children(task, locale));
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
            "id": format!("subagent_task:{}", task.id),
            "gap": 2,
            "children": row_children
        }));
    }
    json!({
        "type": "box",
        "id": "agent_subagent_card",
        "style": "surface",
        "gap": 4,
        "children": children
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, status: &str) -> SubagentTask {
        SubagentTask {
            id,
            status: status.to_owned(),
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

    fn assert_text_limits(node: &Value) {
        if node["type"] == "text" {
            if let Some(text) = node["text"].as_str() {
                assert!(text.chars().count() <= 2000, "text node too long: {text}");
            }
            if let Some(spans) = node["spans"].as_array() {
                for span in spans {
                    if let Some(text) = span["text"].as_str() {
                        assert!(text.chars().count() <= 2000, "span text too long: {text}");
                    }
                }
            }
        }
        if let Some(tooltip) = node["tooltip"].as_str() {
            assert!(
                tooltip.chars().count() <= 500,
                "tooltip too long: {tooltip}"
            );
        }
        if let Some(id) = node["id"].as_str() {
            assert!(id.chars().count() <= 128, "id too long: {id}");
        }
        if let Some(children) = node["children"].as_array() {
            for child in children {
                assert_text_limits(child);
            }
        }
    }

    #[test]
    fn empty_subagent_card_is_stable() {
        let card = agent_subagent_card(&[], UiLocale::En);
        assert_eq!(card["type"], "box");
        assert_eq!(card["id"], "agent_subagent_card");
        assert_eq!(card["children"].as_array().map(Vec::len), Some(0));
        assert!(card.get("style").is_none());
        let zh = agent_subagent_card(&[], UiLocale::Zh);
        assert_eq!(zh["id"], "agent_subagent_card");
        assert_eq!(zh["children"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn subagent_card_renders_collapsed_tasks_in_en() {
        let mut running = task(1, "running");
        running.session = Some("worker".into());
        running.task = "Inspect src/main.rs".into();
        running.steps = vec!["step 1: model call".into()];
        let mut failed = task(2, "error");
        failed.error = Some("model failed".into());
        let mut done = task(3, "done");
        done.text = "Summary of findings".into();
        let cancelled = task(4, "cancelled");
        let tasks = vec![running, failed, done, cancelled];

        let card = agent_subagent_card(&tasks, UiLocale::En);
        assert_eq!(card["type"], "box");
        assert_eq!(card["id"], "agent_subagent_card");
        assert_eq!(card["style"], "surface");
        assert_eq!(card["gap"], 4);
        let children = card["children"].as_array().unwrap();
        assert_eq!(children.len(), 5);
        assert_eq!(children[0]["text"], "Subagents (4)");
        assert_eq!(children[0]["muted"], true);

        let row = &children[1];
        assert_eq!(row["id"], "subagent_task:1");
        let row_children = row["children"].as_array().unwrap();
        assert_eq!(
            row_children[0]["spans"][0]["text"],
            "Running · session worker · Inspect src/main.rs"
        );
        let buttons = row_children[1]["children"].as_array().unwrap();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0]["id"], "subagent_detail:1");
        assert_eq!(buttons[0]["text"], "Details");
        assert_eq!(buttons[1]["id"], "subagent_cancel:1");
        assert_eq!(buttons[1]["text"], "Cancel");
        // Steps stay hidden until the task is expanded.
        assert_eq!(row_children.len(), 2);

        let failed_row = &children[2];
        let failed_children = failed_row["children"].as_array().unwrap();
        assert_eq!(failed_children[0]["spans"][0]["text"], "Failed");
        let failed_buttons = failed_children[1]["children"].as_array().unwrap();
        assert_eq!(
            failed_buttons.len(),
            1,
            "non-running tasks have no cancel button"
        );
        assert_eq!(failed_buttons[0]["id"], "subagent_detail:2");
        assert_eq!(failed_children[2]["tone"], "error");
        assert_eq!(failed_children[2]["text"], "model failed");

        assert_eq!(children[3]["children"][0]["spans"][0]["text"], "Done");
        assert_eq!(children[3]["children"][2]["text"], "Summary of findings");
        assert_eq!(children[4]["children"][0]["spans"][0]["text"], "Cancelled");
        assert!(children[4]["children"][1]["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|button| !button["id"]
                .as_str()
                .unwrap()
                .starts_with("subagent_cancel:")));
    }

    #[test]
    fn subagent_card_renders_zh() {
        let mut running = task(7, "running");
        running.session = Some("实现".into());
        running.task = "整理页面节点".into();
        running.text = "正在检查组件".into();
        let mut done = task(8, "done");
        done.text = "已完成".into();
        let mut failed = task(9, "error");
        failed.error = Some("超时".into());
        let cancelled = task(10, "cancelled");
        let tasks = vec![running, done, failed, cancelled];

        let card = agent_subagent_card(&tasks, UiLocale::Zh);
        let children = card["children"].as_array().unwrap();
        assert_eq!(children[0]["text"], "子代理（4）");
        assert_eq!(
            children[1]["children"][0]["spans"][0]["text"],
            "运行中 · 会话 实现 · 整理页面节点"
        );
        let buttons = children[1]["children"][1]["children"].as_array().unwrap();
        assert_eq!(buttons[0]["id"], "subagent_detail:7");
        assert_eq!(buttons[0]["text"], "详情");
        assert_eq!(buttons[1]["id"], "subagent_cancel:7");
        assert_eq!(buttons[1]["text"], "取消");
        assert_eq!(children[1]["children"][2]["text"], "正在检查组件");
        assert_eq!(children[2]["children"][0]["spans"][0]["text"], "已完成");
        assert_eq!(children[3]["children"][0]["spans"][0]["text"], "失败");
        assert_eq!(children[4]["children"][0]["spans"][0]["text"], "已取消");
    }

    #[test]
    fn subagent_card_expanded_shows_bounded_steps_and_output() {
        let mut expanded = task(5, "running");
        expanded.task = "Refactor the parser module".into();
        expanded.steps = (0..30)
            .map(|i| format!("step {i} {}", "s".repeat(400)))
            .collect();
        expanded.text = format!("Long answer {}", "a".repeat(9000));
        expanded.expanded = true;
        let card = agent_subagent_card(&[expanded], UiLocale::En);
        let row = &card["children"][1];
        let row_children = row["children"].as_array().unwrap();
        let buttons = row_children[1]["children"].as_array().unwrap();
        assert_eq!(buttons[0]["id"], "subagent_detail:5");
        assert_eq!(buttons[0]["text"], "Hide");
        assert_eq!(buttons[1]["id"], "subagent_cancel:5");
        let text_dump = card.to_string();
        assert!(
            text_dump.contains("\"id\":\"subagent_answer:5\""),
            "{text_dump}"
        );
        assert!(text_dump.contains("Steps"), "{text_dump}");
        assert!(text_dump.contains("Output"), "{text_dump}");
        // Last 25 steps are rendered; the oldest 5 are omitted.
        assert!(text_dump.contains("step 29"), "{text_dump}");
        assert!(text_dump.contains("step 5 "), "{text_dump}");
        assert!(!text_dump.contains("step 4 "), "{text_dump}");
        assert!(!text_dump.contains("step 0 "), "{text_dump}");
        let answer_node = row_children
            .iter()
            .find(|child| child["id"] == "subagent_answer:5")
            .unwrap();
        assert_eq!(answer_node["type"], "markdown");
        assert!(answer_node["source"].as_str().unwrap().chars().count() <= MAX_ANSWER_CHARS);
        assert_text_limits(&card);

        // Six expanded tasks with max steps stay below 1200 nodes.
        let expanded_tasks: Vec<SubagentTask> = (1..=6)
            .map(|id| {
                let mut item = task(id, "running");
                item.task = "Do a big task".into();
                item.steps = (0..30).map(|i| format!("step {i}")).collect();
                item.text = "Answer".into();
                item.expanded = true;
                item
            })
            .collect();
        let big = agent_subagent_card(&expanded_tasks, UiLocale::En);
        let nodes = count_nodes(&big);
        assert!(nodes < 1200, "too many nodes: {nodes}");
    }

    #[test]
    fn subagent_card_shows_only_last_six_tasks() {
        let tasks: Vec<SubagentTask> = (1..=8)
            .map(|id| {
                let mut item = task(id, "done");
                item.task = format!("task {id}");
                item
            })
            .collect();
        let card = agent_subagent_card(&tasks, UiLocale::En);
        let dump = card.to_string();
        assert!(dump.contains("Subagents (8)"), "{dump}");
        assert!(dump.contains("subagent_task:3"), "{dump}");
        assert!(dump.contains("subagent_task:8"), "{dump}");
        assert!(!dump.contains("subagent_task:1\""), "{dump}");
        assert!(!dump.contains("subagent_task:2\""), "{dump}");
    }

    #[test]
    fn subagent_card_shows_role_mode_model_tags() {
        let mut item = task(11, "running");
        item.role = Some("reviewer".into());
        item.mode = Some("workspace".into());
        item.model = Some("alt-model".into());
        item.session = Some("worker".into());
        item.task = "Review changes".into();

        let en = agent_subagent_card(&[item.clone()], UiLocale::En);
        assert_eq!(
            en["children"][1]["children"][0]["spans"][0]["text"],
            "Running · reviewer · workspace · alt-model · session worker · Review changes"
        );

        let zh = agent_subagent_card(&[item], UiLocale::Zh);
        assert_eq!(
            zh["children"][1]["children"][0]["spans"][0]["text"],
            "运行中 · reviewer · 工作区 · alt-model · 会话 worker · Review changes"
        );
    }
}
