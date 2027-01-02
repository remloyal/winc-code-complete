//! Default-agent subagent task cards and persistent named subagent sessions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::session::ChatMessage;

pub const MAX_SUBAGENT_TASKS: usize = 20;
pub const MAX_SUBAGENT_TEXT: usize = 8000;
pub const MAX_SUBAGENT_STEPS: usize = 100;
pub const MAX_SUBAGENT_STEP_CHARS: usize = 300;
pub const MAX_SESSION_MESSAGES: usize = 40;
pub const MAX_SESSION_CHARS: usize = 80_000;
/// Prefix for synthetic tool call ids used when a workspace subagent stages a write.
pub const SYNTHETIC_WRITE_CALL_PREFIX: &str = "__subagent_write__";
pub const SUBAGENT_READ_ONLY_TOOLS: &[&str] =
    &["read_file", "list_dir", "grep_search", "file_glob"];
pub const SUBAGENT_WORKSPACE_TOOLS: &[&str] =
    &["edit_file", "create_file", "delete_file", "move_file"];

/// One default-agent `spawn_subagent` task shown in the transcript card.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTask {
    #[serde(default)]
    pub id: u64,
    /// Runtime-only tool call id used to match progress/completion/cancel while in flight.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub call_id: String,
    /// Optional persistent session name when the task continues/reuses a named subagent.
    #[serde(default)]
    pub session: Option<String>,
    /// Optional role prompt name (`explorer` default, `reviewer`, `tester`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// `workspace` when workspace write/MCP tools are enabled; `None` is read-only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Optional model id override for this subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub task: String,
    /// `running` / `done` / `error` / `cancelled`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub error: Option<String>,
    /// Progress steps (model rounds, read-only tool calls, completion notes).
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub expanded: bool,
}

/// Named persistent default-agent subagent conversation history.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SubagentSession {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
}

/// Runtime handle for an in-flight default-agent subagent task.
#[derive(Debug)]
pub struct SubagentHandle {
    pub task_id: u64,
    pub call_id: String,
    pub parent_seq: u64,
    pub abort: tokio::task::AbortHandle,
    /// Shared history written by the worker when a named subagent session finishes.
    pub history: Option<Arc<Mutex<Vec<ChatMessage>>>>,
    /// Pending Engine-executed workspace tool replies keyed by synthetic call id:
    /// `synthetic_call_id -> (sub_call_id, reply_sender)`.
    pub pending_tool_replies:
        HashMap<String, (String, tokio::sync::mpsc::UnboundedSender<(String, String)>)>,
}

/// Role instruction appended to the subagent system prompt. Unknown non-empty roles add
/// `Act as <role>.`; empty defaults to `explorer`.
pub fn subagent_role_instruction(role: &str) -> String {
    let role = role.trim();
    match role.to_ascii_lowercase().as_str() {
        "" | "explorer" => "Role: explorer. Locate and read the relevant files, map the code structure, and return concise evidence-based findings with file paths and line numbers.".to_owned(),
        "reviewer" => "Role: reviewer. Review the code for correctness, bugs, edge cases, security issues and maintainability; return concrete, actionable findings with file paths and line numbers, and do not modify files.".to_owned(),
        "tester" => "Role: tester. Analyze existing tests, edge cases and failure modes; identify coverage gaps and propose concrete test cases or verification steps.".to_owned(),
        "implementer" => "Role: implementer. Carry out the requested changes with the smallest correct edits; inspect relevant files first, use workspace write tools when available, and report what changed and why.".to_owned(),
        "planner" => "Role: planner. Break the task into ordered, concrete steps with risks and verification points; inspect relevant files as needed and return an actionable plan.".to_owned(),
        _ => format!("Act as {}.", clip_chars(role, 80)),
    }
}

/// Clips `text` to at most `max_chars` characters, appending an ellipsis when truncated.
pub fn clip_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Appends a bounded progress step line and trims `steps` to at most `MAX_SUBAGENT_STEPS`.
pub fn push_subagent_step(task: &mut SubagentTask, line: &str) {
    let line = clip_chars(line.trim(), MAX_SUBAGENT_STEP_CHARS);
    if line.is_empty() {
        return;
    }
    task.steps.push(line);
    if task.steps.len() > MAX_SUBAGENT_STEPS {
        let excess = task.steps.len() - MAX_SUBAGENT_STEPS;
        task.steps.drain(..excess);
    }
}

/// Bounded snapshot of a task for JSON history persistence.
pub fn persisted_subagent_task(task: &SubagentTask) -> SubagentTask {
    let start = task.steps.len().saturating_sub(MAX_SUBAGENT_STEPS);
    let steps: Vec<String> = task.steps[start..]
        .iter()
        .map(|step| clip_chars(step, MAX_SUBAGENT_STEP_CHARS))
        .collect();
    SubagentTask {
        id: task.id,
        call_id: String::new(),
        session: task
            .session
            .as_deref()
            .map(str::trim)
            .filter(|session| !session.is_empty())
            .map(|session| clip_chars(session, 100)),
        role: task
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .map(|role| clip_chars(role, 100)),
        mode: task
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
            .map(|mode| clip_chars(mode, 40)),
        model: task
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(|model| clip_chars(model, 120)),
        task: clip_chars(&task.task, 2000),
        status: task.status.clone(),
        text: clip_chars(&task.text, MAX_SUBAGENT_TEXT),
        error: task.error.as_ref().map(|error| clip_chars(error, 2000)),
        steps,
        expanded: task.expanded,
    }
}

fn count_message_chars(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .map(|message| {
            message.content.chars().count()
                + message
                    .tool_calls
                    .iter()
                    .map(|call| call.name.chars().count() + call.arguments.chars().count())
                    .sum::<usize>()
        })
        .sum()
}

/// Keeps a bounded, valid history without system messages: the oldest user-turn groups are
/// dropped until the last `MAX_SESSION_MESSAGES` messages fit within `MAX_SESSION_CHARS`.
pub fn bound_subagent_history(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    let mut cleaned: Vec<ChatMessage> = messages
        .into_iter()
        .filter(|message| message.role != "system")
        .collect();
    let Some(first_user) = cleaned.iter().position(|message| message.role == "user") else {
        return Vec::new();
    };
    if first_user > 0 {
        cleaned.drain(..first_user);
    }
    loop {
        let too_many = cleaned.len() > MAX_SESSION_MESSAGES;
        let too_large = count_message_chars(&cleaned) > MAX_SESSION_CHARS;
        if !too_many && !too_large {
            break;
        }
        match cleaned
            .iter()
            .skip(1)
            .position(|message| message.role == "user")
            .map(|index| index + 1)
        {
            Some(boundary) => {
                cleaned.drain(..boundary);
            }
            None => {
                cleaned.clear();
                break;
            }
        }
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_steps_and_bounds_persisted_task() {
        let mut task = SubagentTask {
            id: 3,
            call_id: "call_1".into(),
            session: Some(" worker ".into()),
            task: "t".repeat(2500),
            status: "done".into(),
            text: "x".repeat(MAX_SUBAGENT_TEXT + 100),
            steps: (0..150)
                .map(|i| format!("step {i} {}", "y".repeat(400)))
                .collect(),
            ..Default::default()
        };
        push_subagent_step(&mut task, &format!("last {}", "z".repeat(500)));
        assert_eq!(task.steps.len(), MAX_SUBAGENT_STEPS);
        assert!(task.steps.last().unwrap().starts_with("last "));
        let before = task.steps.len();
        push_subagent_step(&mut task, "   ");
        assert_eq!(task.steps.len(), before, "empty step is dropped");

        let snapshot = persisted_subagent_task(&task);
        assert!(snapshot.call_id.is_empty());
        assert_eq!(snapshot.session.as_deref(), Some("worker"));
        assert!(snapshot.task.chars().count() <= 2000);
        assert!(snapshot.text.chars().count() <= MAX_SUBAGENT_TEXT);
        assert!(snapshot.steps.len() <= MAX_SUBAGENT_STEPS);
        assert!(snapshot
            .steps
            .iter()
            .all(|s| s.chars().count() <= MAX_SUBAGENT_STEP_CHARS));

        task.role = Some(" reviewer ".into());
        task.mode = Some("workspace".into());
        task.model = Some(" alt-model ".into());
        let snapshot = persisted_subagent_task(&task);
        assert_eq!(snapshot.role.as_deref(), Some("reviewer"));
        assert_eq!(snapshot.mode.as_deref(), Some("workspace"));
        assert_eq!(snapshot.model.as_deref(), Some("alt-model"));
    }

    #[test]
    fn role_prompts_cover_builtins_and_unknown_roles() {
        assert!(subagent_role_instruction("").starts_with("Role: explorer."));
        assert!(subagent_role_instruction("explorer").contains("Locate and read"));
        assert!(subagent_role_instruction("Reviewer").contains("correctness"));
        assert!(subagent_role_instruction("tester").contains("test cases"));
        assert!(subagent_role_instruction("implementer").contains("workspace write tools"));
        assert!(subagent_role_instruction("planner").contains("actionable plan"));
        assert_eq!(
            subagent_role_instruction("security audit"),
            "Act as security audit."
        );
    }

    #[test]
    fn bounded_history_keeps_last_turn_groups_only() {
        let mut messages = Vec::new();
        for i in 0..25 {
            messages.push(ChatMessage::new("user", format!("task {i}")));
            messages.push(ChatMessage::new("assistant", format!("result {i}")));
        }
        messages.insert(0, ChatMessage::new("system", "system prompt"));
        let bounded = bound_subagent_history(messages);
        assert_eq!(bounded.len(), MAX_SESSION_MESSAGES);
        assert!(bounded.iter().all(|m| m.role != "system"));
        assert_eq!(bounded[0].role, "user");
        assert!(bounded[0].content.contains("task 5"), "{:?}", bounded[0]);
        assert!(bounded.last().unwrap().content.contains("result 24"));

        // A single huge turn is dropped whole rather than leaving orphan tool messages.
        let huge = vec![
            ChatMessage::new("user", "task"),
            ChatMessage::new("assistant", "a".repeat(MAX_SESSION_CHARS)),
        ];
        assert!(bound_subagent_history(huge).is_empty());

        // Assistant-only history without a user message is dropped defensively.
        let orphan = vec![ChatMessage::new("assistant", "hi")];
        assert!(bound_subagent_history(orphan).is_empty());
    }
}
