//! Pure capture of delegated ACP session updates into a `DelegatedAcpTask`'s clean answer
//! (`text`), bounded thought stream (`thought`) and bounded, de-duplicated `steps` lines.

use crate::acp::{ImageData, ToolReport, Update};
use crate::chat::image::ImageAttachment;
use crate::chat::DelegatedAcpTask;

pub(super) const MAX_DELEGATED_TEXT: usize = 12_000;
pub(super) const MAX_THOUGHT_CHARS: usize = 12_000;
pub(super) const MAX_STEPS: usize = 200;
pub(super) const MAX_STEP_LINE_CHARS: usize = 300;
pub(super) const MAX_TASK_IMAGES: usize = 8;

pub(super) fn clip_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

fn keep_last_chars(buf: &mut String, max_chars: usize) {
    if buf.len() <= max_chars {
        return; // char count <= byte count
    }
    let count = buf.chars().count();
    if count > max_chars {
        let skip = count - max_chars;
        if let Some((byte_idx, _)) = buf.char_indices().nth(skip) {
            buf.drain(..byte_idx);
        }
    }
}

/// Keeps at most the last `max_chars` chars of `buf` after appending `chunk`.
fn append_bounded_tail(buf: &mut String, chunk: &str, max_chars: usize) {
    if chunk.is_empty() || max_chars == 0 {
        return;
    }
    buf.push_str(chunk);
    keep_last_chars(buf, max_chars);
}

fn append_bounded_head(buf: &mut String, chunk: &str, max_chars: usize) {
    if chunk.is_empty() || max_chars == 0 {
        return;
    }
    if buf.len() >= max_chars.saturating_mul(4) && buf.chars().count() >= max_chars {
        return;
    }
    buf.push_str(chunk);
    if buf.chars().count() > max_chars {
        *buf = buf.chars().take(max_chars).collect();
    }
}

/// Appends a bounded step line and trims `steps` to at most `MAX_STEPS` (dropping oldest).
pub(super) fn push_step(task: &mut DelegatedAcpTask, line: &str) {
    let line = clip_text(line.trim(), MAX_STEP_LINE_CHARS);
    if line.is_empty() {
        return;
    }
    task.steps.push(line);
    if task.steps.len() > MAX_STEPS {
        let excess = task.steps.len() - MAX_STEPS;
        task.steps.drain(..excess);
    }
}

fn push_distinct_step(task: &mut DelegatedAcpTask, line: &str) {
    let clipped = clip_text(line.trim(), MAX_STEP_LINE_CHARS);
    if task.steps.last().map(String::as_str) != Some(clipped.as_str()) {
        push_step(task, &clipped);
    }
}

fn replace_step(task: &mut DelegatedAcpTask, index: usize, line: &str) {
    let clipped = clip_text(line.trim(), MAX_STEP_LINE_CHARS);
    if task.steps.get(index).map(String::as_str) != Some(clipped.as_str()) {
        task.steps[index] = clipped;
    }
}

fn tool_status(report: &ToolReport) -> &str {
    report
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pending")
}

fn tool_step_line(report: &ToolReport) -> String {
    let name = report
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| report.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| report.id.trim());
    let name = if name.is_empty() { "call" } else { name };
    let status = tool_status(report);
    let label = match report
        .target
        .as_deref()
        .map(str::trim)
        .filter(|target| !target.is_empty() && !name.contains(target))
    {
        Some(target) => format!("{name} ({target})"),
        None => name.to_owned(),
    };
    format!("tool {label} · {status}")
}

fn apply_tool_step(task: &mut DelegatedAcpTask, report: &ToolReport) {
    let id = report.id.trim();
    let tag = (!id.is_empty()).then(|| format!(" [{}]", clip_text(id, 24)));
    let existing = tag.as_ref().and_then(|tag| {
        task.steps
            .iter()
            .rposition(|step| step.starts_with("tool ") && step.ends_with(tag.as_str()))
    });
    let has_name = report
        .title
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
        || report
            .kind
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
    // Progress updates frequently omit title/kind: keep the label from the earlier line.
    let previous_label = existing.and_then(|index| {
        tag.as_deref().and_then(|tag| {
            task.steps[index]
                .strip_prefix("tool ")
                .and_then(|rest| rest.strip_suffix(tag))
                .and_then(|rest| rest.rsplit_once(" · "))
                .map(|(label, _)| label.to_owned())
        })
    });
    let mut line = match (has_name, previous_label) {
        (false, Some(label)) => format!("tool {label} · {}", tool_status(report)),
        _ => tool_step_line(report),
    };
    if let Some(tag) = tag {
        line.push_str(&tag);
        match existing {
            Some(index) => replace_step(task, index, &line),
            None => push_step(task, &line),
        }
    } else {
        // No toolCallId: coalesce only consecutive same-tool progress lines.
        let current_head = line.split(" · ").next().unwrap_or("");
        if let Some(last) = task.steps.last() {
            let last_head = last.split(" · ").next().unwrap_or("");
            if last.starts_with("tool ") && last_head == current_head {
                let index = task.steps.len() - 1;
                replace_step(task, index, &line);
                push_tool_images(task, report);
                return;
            }
        }
        push_step(task, &line);
    }
    push_tool_images(task, report);
}

fn push_image_attachment(task: &mut DelegatedAcpTask, attachment: ImageAttachment) {
    if task
        .images
        .iter()
        .any(|known| known.path == attachment.path)
    {
        return;
    }
    if task.images.len() >= MAX_TASK_IMAGES {
        let excess = task.images.len() + 1 - MAX_TASK_IMAGES;
        task.images.drain(..excess);
    }
    task.images.push(attachment);
}

/// Saves an ACP image block into the plugin image cache and records it on the task card.
fn record_image(task: &mut DelegatedAcpTask, image: &ImageData) {
    match ImageAttachment::from_base64(&image.mime, &image.data, Some("agent image")) {
        Ok(attachment) => push_image_attachment(task, attachment),
        Err(err) => crate::log_warn!("delegated acp image skipped: {}", err),
    }
}

fn push_tool_images(task: &mut DelegatedAcpTask, report: &ToolReport) {
    for image in &report.images {
        push_step(task, "[image]");
        record_image(task, image);
    }
}

fn apply_plan_step(task: &mut DelegatedAcpTask, entries: &[(String, String)]) {
    let total = entries.len();
    let line = if total == 0 {
        "plan: (empty)".to_owned()
    } else {
        let done = entries
            .iter()
            .filter(|(_, status)| status == "completed")
            .count();
        let current = entries
            .iter()
            .find(|(_, status)| status == "in_progress")
            .or_else(|| entries.iter().find(|(_, status)| status != "completed"))
            .or_else(|| entries.last())
            .map(|(content, _)| content.trim())
            .unwrap_or("");
        format!("plan: {done}/{total} done · {current}")
    };
    if let Some(index) = task.steps.iter().rposition(|s| s.starts_with("plan: ")) {
        replace_step(task, index, &line);
    } else {
        push_step(task, &line);
    }
}

fn apply_compaction_step(
    task: &mut DelegatedAcpTask,
    status: &str,
    summary: Option<&String>,
    error: Option<&String>,
) {
    let detail = error
        .map(|err| format!("error: {err}"))
        .or_else(|| summary.map(|text| text.trim().to_owned()).filter(|s| !s.is_empty()));
    let line = match detail {
        Some(detail) => format!("compact: {status} · {detail}"),
        None => format!("compact: {status}"),
    };
    let update_existing = task.steps.last().is_some_and(|last| {
        last.starts_with("compact: ")
            && !["completed", "failed", "error", "cancelled"]
                .iter()
                .any(|done| last["compact: ".len()..].starts_with(done))
    });
    if update_existing {
        let index = task.steps.len() - 1;
        replace_step(task, index, &line);
    } else {
        push_step(task, &line);
    }
}

/// Applies one parsed ACP session update to `task`. Returns `true` if any field changed
/// (the caller handles live session streaming of `Update::Message` and rendering).
pub(super) fn apply_session_update(task: &mut DelegatedAcpTask, update: &Update) -> bool {
    match update {
        Update::Message(text) => {
            if text.is_empty() {
                return false;
            }
            append_bounded_head(&mut task.text, text, MAX_DELEGATED_TEXT);
            true
        }
        Update::Thought(text) => {
            if text.is_empty() {
                return false;
            }
            append_bounded_tail(&mut task.thought, text, MAX_THOUGHT_CHARS);
            true
        }
        Update::Tool(report) => {
            apply_tool_step(task, report);
            true
        }
        Update::Plan(entries) | Update::PlanEntries { entries, .. } => {
            apply_plan_step(task, entries);
            true
        }
        Update::PlanRemoved(_) => {
            let line = "plan: (removed)";
            if let Some(index) = task.steps.iter().rposition(|s| s.starts_with("plan: ")) {
                replace_step(task, index, line);
            } else {
                push_step(task, line);
            }
            true
        }
        Update::Notice { severity, title } => {
            if title.trim().is_empty() {
                return false;
            }
            push_distinct_step(task, &format!("notice [{severity}] {title}"));
            true
        }
        Update::Compaction {
            status,
            summary,
            error,
            ..
        } => {
            apply_compaction_step(
                task,
                status,
                summary.as_ref().and_then(|s| s.as_ref()),
                error.as_ref().and_then(|e| e.as_ref()),
            );
            true
        }
        Update::CompactionSummary { text, .. } => {
            if text.trim().is_empty() {
                return false;
            }
            if let Some(last) = task.steps.last() {
                if last.starts_with("compact summary: ") && last.chars().count() < MAX_STEP_LINE_CHARS
                {
                    let merged = clip_text(&format!("{last}{text}"), MAX_STEP_LINE_CHARS);
                    let index = task.steps.len() - 1;
                    task.steps[index] = merged;
                    return true;
                }
            }
            push_step(task, &format!("compact summary: {text}"));
            true
        }
        Update::Image(image) => {
            push_step(task, "[image]");
            record_image(task, image);
            true
        }
        _ => false,
    }
}

/// Bounded snapshot of a task for JSON history persistence.
pub(super) fn persisted_task_snapshot(task: &DelegatedAcpTask) -> DelegatedAcpTask {
    let mut thought = task.thought.clone();
    keep_last_chars(&mut thought, MAX_THOUGHT_CHARS);
    let steps: Vec<String> = task
        .steps
        .iter()
        .rev()
        .take(MAX_STEPS)
        .map(|line| clip_text(line, MAX_STEP_LINE_CHARS))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    DelegatedAcpTask {
        id: task.id,
        agent: clip_text(&task.agent, 200),
        role: task.role.as_ref().map(|role| clip_text(role, 100)),
        task: clip_text(&task.task, 2000),
        status: task.status.clone(),
        text: clip_text(&task.text, MAX_DELEGATED_TEXT),
        error: task.error.as_ref().map(|err| clip_text(err, 2000)),
        thought,
        steps,
        expanded: task.expanded,
        preset: task.preset.clone(),
        session_id: task.session_id.clone(),
        prompt: task.prompt.as_ref().map(|p| clip_text(p, 8000)),
        images: task
            .images
            .iter()
            .rev()
            .take(MAX_TASK_IMAGES)
            .rev()
            .cloned()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task() -> DelegatedAcpTask {
        DelegatedAcpTask {
            id: 1,
            agent: "agent".into(),
            status: "running".into(),
            ..Default::default()
        }
    }

    fn apply_json(task: &mut DelegatedAcpTask, value: &serde_json::Value) {
        let update = crate::acp::update(value);
        apply_session_update(task, &update);
    }

    #[test]
    fn separates_text_thought_and_bounds_thought_tail() {
        let mut task = task();
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking..."}}),
        );
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hello "}}),
        );
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "world"}}),
        );
        assert_eq!(task.text, "Hello world");
        assert_eq!(task.thought, "thinking...");

        let long = "x".repeat(MAX_THOUGHT_CHARS + 500);
        append_bounded_tail(&mut task.thought, &long, MAX_THOUGHT_CHARS);
        assert_eq!(task.thought.chars().count(), MAX_THOUGHT_CHARS);
        assert_eq!(task.text, "Hello world", "thoughts never pollute final answer text");
    }

    #[test]
    fn tool_steps_dedup_by_tool_call_id_and_bound_steps_and_lines() {
        let mut task = task();
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read file", "status": "pending"}),
        );
        assert_eq!(task.steps.len(), 1);
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "title": "Read file", "status": "in_progress"}),
        );
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"}),
        );
        assert_eq!(task.steps.len(), 1, "progress ticks update the same tool line");
        assert!(task.steps[0].contains("Read file"), "{:?}", task.steps);
        assert!(task.steps[0].contains("completed"), "{:?}", task.steps);

        // A second call with a different toolCallId gets its own line.
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "tool_call", "toolCallId": "t2", "title": "Read file", "status": "in_progress"}),
        );
        assert_eq!(task.steps.len(), 2);

        // Image content in message or tools produces an [image] step, not message text.
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "image", "data": "aGk=", "mimeType": "image/png"}}),
        );
        assert_eq!(task.steps.last().map(String::as_str), Some("[image]"));
        assert!(task.text.is_empty());

        // Bounds: 250 distinct notices keep only the last 200 steps.
        for i in 0..250 {
            push_step(&mut task, &format!("notice number {i} {}", "z".repeat(400)));
        }
        assert_eq!(task.steps.len(), MAX_STEPS);
        assert!(task.steps[0].contains("notice number 50"), "oldest dropped");
        assert!(task.steps.iter().all(|s| s.chars().count() <= MAX_STEP_LINE_CHARS));
    }

    #[test]
    fn image_updates_are_cached_deduped_and_capped() {
        let mut task = task();
        let png = crate::chat::image::base64_encode(&[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4,
        ]);
        for _ in 0..2 {
            apply_json(
                &mut task,
                &json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "image", "mimeType": "image/png", "data": png }
                }),
            );
        }
        assert_eq!(task.images.len(), 1, "same image bytes dedupe by cache path");
        assert!(std::path::Path::new(&task.images[0].path).is_file());
        assert_eq!(task.images[0].name, "agent image");
        let cached = task.images[0].clone();
        // Tool image content goes through the same cache/dedupe path.
        apply_json(
            &mut task,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "t-img",
                "title": "Capture",
                "status": "completed",
                "content": [{
                    "type": "content",
                    "content": { "type": "image", "mimeType": "image/png", "data": png }
                }]
            }),
        );
        assert_eq!(task.images.len(), 1);
        assert!(task.steps.iter().any(|step| step == "[image]"));

        for i in 0..12 {
            push_image_attachment(
                &mut task,
                ImageAttachment {
                    path: format!("C:/tmp/img-{i}.png"),
                    name: format!("img-{i}.png"),
                },
            );
        }
        assert_eq!(task.images.len(), MAX_TASK_IMAGES);
        assert_eq!(task.images.last().unwrap().path, "C:/tmp/img-11.png");
        // Duplicate path is ignored; cached earlier image still adds and evicts the oldest.
        let duplicate = task.images.last().unwrap().clone();
        push_image_attachment(&mut task, duplicate);
        assert_eq!(task.images.len(), MAX_TASK_IMAGES);
        assert_eq!(task.images.last().unwrap().path, "C:/tmp/img-11.png");
        push_image_attachment(&mut task, cached.clone());
        assert_eq!(task.images.len(), MAX_TASK_IMAGES);
        assert_eq!(task.images.last().unwrap().path, cached.path);
        let snapshot = persisted_task_snapshot(&task);
        assert_eq!(snapshot.images.len(), MAX_TASK_IMAGES);
        assert_eq!(snapshot.images.last().unwrap().path, cached.path);
        let _ = std::fs::remove_file(&cached.path);
    }

    #[test]
    fn plan_notice_and_compaction_steps_update_in_place() {
        let mut task = task();
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "plan", "entries": [
                {"content": "Inspect code", "status": "in_progress"},
                {"content": "Edit files", "status": "pending"}
            ]}),
        );
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "plan", "entries": [
                {"content": "Inspect code", "status": "completed"},
                {"content": "Edit files", "status": "in_progress"}
            ]}),
        );
        assert_eq!(task.steps.len(), 1);
        assert!(task.steps[0].starts_with("plan: 1/2 done · Edit files"), "{:?}", task.steps);

        apply_json(
            &mut task,
            &json!({"sessionUpdate": "notice", "severity": "warning", "title": "Rate limited"}),
        );
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "compaction_update", "compactionId": "c1", "status": "in_progress"}),
        );
        apply_json(
            &mut task,
            &json!({"sessionUpdate": "compaction_update", "compactionId": "c1", "status": "completed"}),
        );
        assert_eq!(task.steps.len(), 3, "compaction ticks coalesce into one line");
        assert!(task.steps[1].contains("Rate limited"));
        assert!(task.steps[2].starts_with("compact: completed"));

        let snapshot = persisted_task_snapshot(&task);
        assert_eq!(snapshot, task);
    }
}
