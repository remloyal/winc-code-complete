use serde_json::Value;

use super::{clip_preview, patch_summary, path_label, preview_block, str_arg};

pub fn needs_approval(name: &str) -> bool {
    matches!(
        name,
        "edit_file"
            | "create_file"
            | "run_command"
            | "run_background_command"
            | "apply_patch"
            | "fetch_url"
            | "delete_file"
            | "move_file"
            | "run_editor_command"
            | "send_editor_keys"
            | "delegate_to_acp"
    )
}

/// Destructive file operations always ask for approval (even under the `auto` policy).
pub fn always_requires_approval(name: &str) -> bool {
    matches!(name, "delete_file" | "move_file")
}

pub fn is_known_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_dir"
            | "grep_search"
            | "file_glob"
            | "edit_file"
            | "create_file"
            | "run_command"
            | "run_background_command"
            | "read_terminal_output"
            | "apply_patch"
            | "get_diagnostics"
            | "get_symbols"
            | "find_references"
            | "fetch_url"
            | "update_todo"
            | "delete_file"
            | "move_file"
            | "run_editor_command"
            | "send_editor_keys"
            | "search_codebase"
            | "spawn_subagent"
            | "delegate_to_acp"
            | "exit_plan_mode"
            | "update_goal"
    )
}

pub fn summarize_args(name: &str, args: &Value) -> String {
    match name {
        "read_file" => format!("read {}", clip_preview(&str_arg(args, "path"), 120)),
        "list_dir" => format!("list {}", clip_preview(&str_arg(args, "path"), 120)),
        "grep_search" => format!("grep {:?}", clip_preview(&str_arg(args, "pattern"), 80)),
        "file_glob" => format!("glob {:?}", clip_preview(&str_arg(args, "pattern"), 80)),
        "edit_file" => format!("edit {}", clip_preview(&str_arg(args, "path"), 120)),
        "create_file" => format!("create {}", clip_preview(&str_arg(args, "path"), 120)),
        "run_command" => format!("$ {}", clip_preview(&str_arg(args, "command"), 160)),
        "run_background_command" => {
            format!("bg {:?}", clip_preview(&str_arg(args, "command"), 120))
        }
        "read_terminal_output" => match args.get("id").and_then(Value::as_u64) {
            Some(id) => format!("terminal output {id}"),
            None => "terminal output latest".to_owned(),
        },
        "apply_patch" => patch_summary(&str_arg(args, "patch")),
        "get_diagnostics" => {
            format!("diagnostics {}", path_label(args))
        }
        "get_symbols" => format!("symbols {}", path_label(args)),
        "find_references" => format!(
            "references {}:{}:{}",
            path_label(args),
            args.get("line").and_then(Value::as_u64).unwrap_or(0),
            args.get("column").and_then(Value::as_u64).unwrap_or(0)
        ),
        "fetch_url" => format!("fetch {}", clip_preview(&str_arg(args, "url"), 120)),
        "update_todo" => {
            let count = args
                .get("items")
                .and_then(Value::as_array)
                .map(|items| items.len())
                .unwrap_or(0);
            format!("todo {count} items")
        }
        "delete_file" => format!("delete {}", clip_preview(&str_arg(args, "path"), 120)),
        "move_file" => format!(
            "move {} -> {}",
            clip_preview(&str_arg(args, "path"), 120),
            clip_preview(&str_arg(args, "to"), 120)
        ),
        "run_editor_command" => format!(
            "editor command {}",
            clip_preview(&str_arg(args, "command"), 120)
        ),
        "send_editor_keys" => format!("keys {:?}", clip_preview(&str_arg(args, "keys"), 80)),
        "search_codebase" => format!("codebase {:?}", clip_preview(&str_arg(args, "query"), 120)),
        "spawn_subagent" => {
            let task = clip_preview(&str_arg(args, "task"), 120);
            let workspace = args
                .get("mode")
                .and_then(Value::as_str)
                .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("workspace"));
            if workspace {
                format!("workspace subagent {task:?}")
            } else {
                format!("subagent {task:?}")
            }
        }
        "delegate_to_acp" => {
            let agent = str_arg(args, "agent");
            let role = str_arg(args, "role");
            let target = match (agent.trim().is_empty(), role.trim().is_empty()) {
                (false, false) => format!("{agent} ({role})"),
                (false, true) => agent,
                (true, false) => format!("role {role}"),
                (true, true) => "configured ACP agent".to_owned(),
            };
            format!(
                "{} via {}",
                clip_preview(&str_arg(args, "task"), 100),
                clip_preview(&target, 80)
            )
        }
        "exit_plan_mode" => format!("plan {}", clip_preview(&str_arg(args, "plan"), 80)),
        "update_goal" => match str_arg(args, "action")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "complete" => "goal complete".to_owned(),
            "block" => {
                let reason = clip_preview(&str_arg(args, "reason"), 120);
                if reason.trim().is_empty() {
                    "goal block".to_owned()
                } else {
                    format!("goal block {reason}")
                }
            }
            "" => "goal".to_owned(),
            other => format!("goal {other}"),
        },
        other => other.to_owned(),
    }
}

/// Readable detail for the approval card: old/new previews for edits, content preview
/// for new files, command and timeout for shell calls; pretty JSON otherwise.
pub fn approval_details(name: &str, args: &Value) -> String {
    match name {
        "edit_file" => {
            let mut out = format!(
                "{}\n--- old\n{}\n+++ new\n{}",
                str_arg(args, "path"),
                preview_block(&str_arg(args, "old_string"), 24, 700),
                preview_block(&str_arg(args, "new_string"), 24, 700)
            );
            if args
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                out.push_str("\n(replace all occurrences)");
            }
            out
        }
        "create_file" => format!(
            "{}\n--- content\n{}",
            str_arg(args, "path"),
            preview_block(&str_arg(args, "content"), 30, 1200)
        ),
        "run_command" => {
            let timeout = args.get("timeout").and_then(Value::as_u64).unwrap_or(30);
            format!("$ {}\ntimeout: {timeout}s", str_arg(args, "command"))
        }
        "run_background_command" => {
            let cwd = str_arg(args, "cwd");
            let cwd = cwd.trim();
            let cwd = if cwd.is_empty() {
                "(workspace root)"
            } else {
                cwd
            };
            format!(
                "$ {}\ncwd: {cwd}\nRuns in a new Winc terminal in the background; does not block the agent turn.",
                preview_block(&str_arg(args, "command"), 40, 1200)
            )
        }
        "apply_patch" => preview_block(&str_arg(args, "patch"), 80, 1600),
        "fetch_url" => format!(
            "GET {}\nThe fetched page content will be returned to the model.",
            str_arg(args, "url")
        ),
        "delete_file" => format!(
            "Delete {}\nThis deletes the file on disk immediately and records it in the review card, where Undo can restore its saved content; it always requires approval.",
            str_arg(args, "path")
        ),
        "move_file" => format!(
            "Move {} -> {}\n{}\nThis changes files on disk immediately and is recorded in the review card, where Undo can revert the move; it always requires approval.",
            str_arg(args, "path"),
            str_arg(args, "to"),
            if args
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "Existing destination file may be overwritten."
            } else {
                "Destination must not exist."
            }
        ),
        "run_editor_command" => format!("Run Winc command: {}", str_arg(args, "command")),
        "send_editor_keys" => format!(
            "Send keys to the active editor (requires Vim mode): {}",
            str_arg(args, "keys")
        ),
        "spawn_subagent" => {
            let mode = str_arg(args, "mode");
            let workspace = mode.trim().eq_ignore_ascii_case("workspace");
            let mut out = format!(
                "Run a {} subagent.\n--- task\n{}",
                if workspace {
                    "workspace"
                } else {
                    "read-only research"
                },
                preview_block(&str_arg(args, "task"), 40, 1400)
            );
            out.push_str(&format!(
                "\nmode: {}",
                if workspace { "workspace" } else { "read_only" }
            ));
            let role = str_arg(args, "role");
            let role = role.trim();
            out.push_str(&format!(
                "\nrole: {}",
                if role.is_empty() {
                    "explorer (default)".to_owned()
                } else {
                    clip_preview(role, 80)
                }
            ));
            let model = str_arg(args, "model");
            let model = model.trim();
            if !model.is_empty() {
                out.push_str(&format!("\nmodel: {}", clip_preview(model, 100)));
            }
            let session = str_arg(args, "session");
            let session = session.trim();
            if !session.is_empty() {
                out.push_str(&format!("\nsession: {}", clip_preview(session, 80)));
            }
            if workspace {
                out.push_str(
                    "\nWarning: this workspace subagent can edit, create, delete and move workspace files and call enabled MCP tools without further per-action approval cards; changes are recorded in the review card.",
                );
            }
            out
        }
        "delegate_to_acp" => {
            let agent = str_arg(args, "agent");
            let role = str_arg(args, "role");
            let target = match (agent.trim().is_empty(), role.trim().is_empty()) {
                (false, false) => format!("{agent} (role: {role})"),
                (false, true) => agent,
                (true, false) => format!("configured agent for role `{role}`"),
                (true, true) => "configured default ACP agent".to_owned(),
            };
            format!(
                "Delegate task to ACP agent: {target}\nRuns an external ACP agent session in this workspace; its final reply is returned to the model.\n--- task\n{}",
                preview_block(&str_arg(args, "task"), 40, 1400)
            )
        }
        _ => serde_json::to_string_pretty(args).unwrap_or_else(|_| args.to_string()),
    }
}

/// Parses `update_todo` arguments into panel task items. Empty `items` clears the list.
pub fn parse_todo_items(args: &Value) -> Result<Vec<crate::chat::TodoItem>, String> {
    let items = args
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "items must be an array".to_owned())?;
    let mut out = Vec::new();
    for (index, item) in items.iter().take(30).enumerate() {
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| format!("item {}: text is required", index + 1))?;
        let status = match item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "completed" | "complete" | "done" => crate::chat::TodoStatus::Completed,
            "in_progress" | "in-progress" | "active" | "doing" => {
                crate::chat::TodoStatus::InProgress
            }
            _ => crate::chat::TodoStatus::Pending,
        };
        let text = if text.chars().count() > 160 {
            let mut clipped: String = text.chars().take(159).collect();
            clipped.push('…');
            clipped
        } else {
            text.to_owned()
        };
        out.push(crate::chat::TodoItem { text, status });
    }
    Ok(out)
}

/// Short tool result text for an `update_todo` call.
pub fn todo_summary(items: &[crate::chat::TodoItem]) -> String {
    if items.is_empty() {
        return "Todo list cleared.".to_owned();
    }
    let done = items
        .iter()
        .filter(|item| item.status == crate::chat::TodoStatus::Completed)
        .count();
    format!("Todo list updated: {done}/{} completed.", items.len())
}
