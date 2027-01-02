//! Built-in agent tools: OpenAI/Ollama function schemas plus workspace-bounded file
//! helpers (read/list/grep/glob/edit/create) and shell command formatting.

mod definitions;
mod files;
mod patch;
mod policy;
mod search;
mod shell;
mod trash;

#[cfg(test)]
mod tests;

pub use definitions::{
    agent_system_prompt, goal_tool_schema, plan_mode_allows_tool, plan_system_prompt,
    plan_tool_schemas, read_only_tool_schemas, subagent_system_prompt, tool_schemas,
    MAX_TOOL_RESULT_CHARS,
};
pub use files::{apply_edit_text, display_rel, execute_read_tool, read_file_text, resolve_path};
#[allow(unused_imports)]
pub use patch::{
    apply_patch_hunks, parse_apply_patch, parse_apply_patch_files, parse_patch_path, patch_summary,
    PatchAction, PatchHunk, MAX_PATCH_BYTES, MAX_PATCH_FILES,
};
pub use policy::{
    always_requires_approval, approval_details, is_known_tool, needs_approval, parse_todo_items,
    summarize_args, todo_summary,
};
pub use search::{format_lsp_diagnostics, format_lsp_symbols};
pub use shell::{
    background_argv, background_terminal_title, clamp_terminal_limit, format_run_result,
    format_terminal_output, shell_argv,
};
pub use trash::delete_to_trash;

use serde_json::Value;

fn clip_preview(text: &str, max_chars: usize) -> String {
    let single = text.replace(['\r', '\n'], " ");
    if single.chars().count() <= max_chars {
        return single;
    }
    let mut out: String = single.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn preview_block(text: &str, max_lines: usize, max_chars: usize) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    let mut clipped = false;
    if lines.len() > max_lines {
        lines.truncate(max_lines);
        clipped = true;
    }
    let joined = lines.join("\n");
    let mut out = if joined.chars().count() > max_chars {
        clipped = true;
        let mut s: String = joined.chars().take(max_chars).collect();
        s.push('…');
        s
    } else {
        joined
    };
    if clipped {
        out.push_str("\n… (truncated)");
    }
    out
}

fn str_arg(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn path_label(args: &Value) -> String {
    let path = str_arg(args, "path");
    if path.trim().is_empty() {
        "(active editor)".to_owned()
    } else {
        clip_preview(&path, 120)
    }
}

pub fn truncate_output(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n… (truncated)");
    out
}
