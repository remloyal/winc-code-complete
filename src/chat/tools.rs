//! Built-in agent tools: OpenAI/Ollama function schemas plus workspace-bounded file
//! helpers (read/list/grep/glob/edit/create) and shell command formatting.

use std::fs;
use std::path::{Path, PathBuf};

use globset::Glob;
use ignore::WalkBuilder;
use serde_json::{json, Value};

use crate::host::documents::DocumentStore;
use crate::privacy::SensitiveMatcher;

pub const MAX_AGENT_STEPS: u32 = 12;
pub const MAX_TOOL_RESULT_CHARS: usize = 12_000;

pub fn tool_schemas() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "read_file",
                "description": "Read a text file in the workspace. Returns numbered lines. Use start_line/end_line (1-based, inclusive) for large files.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Path relative to the workspace root." },
                        "start_line": { "type": "integer", "minimum": 1 },
                        "end_line": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "list_dir",
                "description": "List files and directories in a workspace directory.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Directory relative to the workspace root. Defaults to the root." }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "grep_search",
                "description": "Search for a text substring in workspace files. Returns path:line: text matches.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string" },
                        "path": { "type": "string", "description": "Optional file or directory relative to the workspace root." },
                        "case_sensitive": { "type": "boolean" }
                    },
                    "required": ["pattern"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "file_glob",
                "description": "Find workspace files matching a glob pattern such as '**/*.rs' or 'src/*.py'.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string" },
                        "path": { "type": "string", "description": "Optional directory relative to the workspace root." }
                    },
                    "required": ["pattern"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "edit_file",
                "description": "Replace an exact text occurrence in an existing workspace file. old_string must be unique unless replace_all is true. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "old_string": { "type": "string" },
                        "new_string": { "type": "string" },
                        "replace_all": { "type": "boolean" }
                    },
                    "required": ["path", "old_string", "new_string"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "create_file",
                "description": "Create a new file in the workspace with the given content. Fails if the file already exists. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string" },
                        "content": { "type": "string" }
                    },
                    "required": ["path", "content"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "run_command",
                "description": "Run a shell command in the workspace root and return exit code, stdout and stderr. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" },
                        "timeout": { "type": "integer", "minimum": 1, "maximum": 120, "description": "Timeout in seconds (default 30)." }
                    },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "apply_patch",
                "description": "Apply a single-file *** Begin Patch ... *** End Patch block (*** Update File: or *** Add File:) to the workspace. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "patch": { "type": "string", "description": "Patch text starting with *** Begin Patch and ending with *** End Patch, containing one *** Update File: path or *** Add File: path section." }
                    },
                    "required": ["patch"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "get_diagnostics",
                "description": "Read language-server diagnostics (errors and warnings) for a workspace file or the active editor.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Optional path relative to the workspace root; defaults to the active editor." }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "get_symbols",
                "description": "List symbols (functions, types, modules, etc.) with line numbers for a workspace file or the active editor.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Optional path relative to the workspace root; defaults to the active editor." }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "find_references",
                "description": "Find language-server references to the symbol at a 1-based line and column in a workspace file.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Optional path relative to the workspace root; defaults to the active editor." },
                        "line": { "type": "integer", "minimum": 1 },
                        "column": { "type": "integer", "minimum": 1 },
                        "include_declaration": { "type": "boolean" }
                    },
                    "required": ["line", "column"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "fetch_url",
                "description": "Fetch a web page or HTTP API URL and return its readable text (HTML is converted to text, truncated). Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string", "description": "Absolute http:// or https:// URL." }
                    },
                    "required": ["url"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "update_todo",
                "description": "Replace the visible task list for the current task. Use for multi-step work and update statuses as you progress. Does not modify files.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "items": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "text": { "type": "string", "description": "Short task description." },
                                    "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                                },
                                "required": ["text", "status"]
                            }
                        }
                    },
                    "required": ["items"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "delete_file",
                "description": "Delete a single file inside the workspace. This cannot be undone through the review card. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path relative to the workspace root." }
                    },
                    "required": ["path"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "move_file",
                "description": "Move or rename a file inside the workspace. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Existing file path relative to the workspace root." },
                        "to": { "type": "string", "description": "New path relative to the workspace root." },
                        "overwrite": { "type": "boolean", "description": "Allow replacing an existing destination file (default false)." }
                    },
                    "required": ["path", "to"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "run_editor_command",
                "description": "Run an allowed Winc editor command by id (workbench/editor commands such as workbench.action.files.save, workbench.action.quickOpen, editor.action.formatDocument). Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Winc command id." }
                    },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "send_editor_keys",
                "description": "Send a Vim-style key sequence to the active text editor (requires Winc Vim mode). Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "keys": { "type": "string", "description": "Vim key notation, e.g. <Esc>:w<CR>." }
                    },
                    "required": ["keys"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "search_codebase",
                "description": "Semantic search across workspace files using the configured embedding index (falls back to text search when no embeddingModel is configured). Returns matching snippets with paths and line ranges.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Natural-language or code query." },
                        "top_k": { "type": "integer", "minimum": 1, "maximum": 10, "description": "Number of chunks to return (default 5)." }
                    },
                    "required": ["query"]
                }
            }
        }
    ])
}

pub fn needs_approval(name: &str) -> bool {
    matches!(
        name,
        "edit_file"
            | "create_file"
            | "run_command"
            | "apply_patch"
            | "fetch_url"
            | "delete_file"
            | "move_file"
            | "run_editor_command"
            | "send_editor_keys"
    )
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
    )
}

pub fn agent_system_prompt(workspace_root: Option<&Path>) -> String {
    let root_line = match workspace_root {
        Some(root) => format!("Workspace root: {}", root.display()),
        None => "No workspace folder is open; file tools will fail.".to_owned(),
    };
    format!(
        "You are a coding agent inside the Winc editor. You can call tools to inspect and modify the workspace.\n\
         {root_line}\n\
         Rules:\n\
         - Use paths relative to the workspace root.\n\
         - Inspect files with read_file, list_dir, grep_search and file_glob before editing.\n\
         - Use edit_file with a unique old_string, apply_patch for multi-hunk patches, or create_file for new files.\n\
         - Use move_file to rename/move files and delete_file only when the user explicitly wants a file removed; both require approval.\n\
         - Use run_editor_command for allowed Winc editor commands and send_editor_keys for Vim key sequences; both require approval.\n\
         - Use search_codebase for semantic or conceptual code searches when you do not know the exact text to grep.\n\
         - Inspect diagnostics and symbols with get_diagnostics, get_symbols and find_references when debugging.\n\
         - Use fetch_url to read external web pages or HTTP APIs when the user asks about them; never put secrets in URLs.\n\
         - For multi-step work, keep the visible task list updated with update_todo (pending / in_progress / completed).\n\
         - Some tools require user approval; if a call is denied, do not retry it.\n\
         - After changes, summarize what changed and why. Keep answers concise; use fenced code blocks when helpful."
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
        "apply_patch" => match parse_patch_path(&str_arg(args, "patch")) {
            Some(path) => format!("patch {path}"),
            None => "apply patch".to_owned(),
        },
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
        "apply_patch" => preview_block(&str_arg(args, "patch"), 80, 1600),
        "fetch_url" => format!(
            "GET {}\nThe fetched page content will be returned to the model.",
            str_arg(args, "url")
        ),
        "delete_file" => format!(
            "Delete {}\nThis removes the file from disk and cannot be undone from the review card.",
            str_arg(args, "path")
        ),
        "move_file" => format!(
            "Move {} -> {}\n{}",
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

/// Extracts the target path from a `*** Begin Patch` block, for approval summaries.
pub fn parse_patch_path(patch: &str) -> Option<String> {
    for line in patch.lines() {
        let trimmed = line.trim();
        if let Some(path) = trimmed
            .strip_prefix("*** Update File:")
            .or_else(|| trimmed.strip_prefix("*** Add File:"))
        {
            let path = path.trim();
            if !path.is_empty() {
                return Some(path.to_owned());
            }
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchHunk {
    pub old: Vec<String>,
    pub new: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchAction {
    Update { path: String, hunks: Vec<PatchHunk> },
    Add { path: String, content: String },
}

/// Parses a single-file `*** Begin Patch` block (Aider/Continue patch format).
pub fn parse_apply_patch(patch: &str) -> Result<(String, PatchAction), String> {
    let lines: Vec<&str> = patch.lines().collect();
    let begin = lines
        .iter()
        .position(|l| l.trim() == "*** Begin Patch")
        .ok_or_else(|| "patch must start with *** Begin Patch".to_owned())?;
    let end = lines
        .iter()
        .position(|l| l.trim() == "*** End Patch")
        .ok_or_else(|| "patch must end with *** End Patch".to_owned())?;
    if end <= begin {
        return Err("empty patch".to_owned());
    }
    let body = &lines[begin + 1..end];
    let mut header: Option<(String, &str)> = None;
    for line in body {
        let trimmed = line.trim();
        if let Some(path) = trimmed
            .strip_prefix("*** Update File:")
            .or_else(|| trimmed.strip_prefix("*** Add File:"))
        {
            if header.is_some() {
                return Err("only one file per patch is supported".to_owned());
            }
            let path = path.trim();
            if path.is_empty() {
                return Err("patch file path is required".to_owned());
            }
            header = Some((path.to_owned(), trimmed));
        }
    }
    let (path, kind) =
        header.ok_or_else(|| "missing *** Update File: or *** Add File:".to_owned())?;
    let start = body
        .iter()
        .position(|l| {
            l.trim().starts_with("*** Update File:") || l.trim().starts_with("*** Add File:")
        })
        .unwrap_or(0);
    let content_lines = &body[start + 1..];

    if kind.starts_with("*** Add File:") {
        let mut added = Vec::new();
        for line in content_lines {
            let trimmed = line.trim_end_matches('\r');
            if let Some(rest) = trimmed.strip_prefix('+') {
                added.push(rest.to_owned());
            } else if trimmed.trim().is_empty() || trimmed.starts_with("***") {
                continue;
            } else {
                return Err("*** Add File: lines must start with '+'".to_owned());
            }
        }
        if added.is_empty() {
            return Err("*** Add File: has no content".to_owned());
        }
        let mut content = added.join("\n");
        content.push('\n');
        return Ok((path.clone(), PatchAction::Add { path, content }));
    }

    let mut hunks: Vec<PatchHunk> = Vec::new();
    let mut current = PatchHunk {
        old: Vec::new(),
        new: Vec::new(),
    };
    for line in content_lines {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.starts_with("@@") {
            if !current.old.is_empty() || !current.new.is_empty() {
                hunks.push(std::mem::take(&mut current));
            }
            continue;
        }
        if trimmed.starts_with("***") {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            current.old.push(rest.to_owned());
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            current.new.push(rest.to_owned());
        } else if let Some(rest) = trimmed.strip_prefix(' ') {
            current.old.push(rest.to_owned());
            current.new.push(rest.to_owned());
        } else if trimmed.is_empty() {
            current.old.push(String::new());
            current.new.push(String::new());
        } else {
            return Err("patch lines must start with ' ', '-', '+', or '@@'".to_owned());
        }
    }
    if !current.old.is_empty() || !current.new.is_empty() {
        hunks.push(current);
    }
    if hunks.is_empty() {
        return Err("patch has no hunks".to_owned());
    }
    Ok((path.clone(), PatchAction::Update { path, hunks }))
}

/// Applies parsed `PatchAction::Update` hunks to `current`, requiring each old block to be unique.
pub fn apply_patch_hunks(current: &str, hunks: &[PatchHunk]) -> Result<String, String> {
    let crlf = current.contains("\r\n");
    let lf = current.replace("\r\n", "\n");
    let trailing_newline = lf.ends_with('\n');
    let mut lines: Vec<String> = lf.lines().map(str::to_owned).collect();
    for hunk in hunks {
        if hunk.old.is_empty() {
            return Err("each patch hunk needs context or removed lines".to_owned());
        }
        let mut matches = Vec::new();
        if lines.len() >= hunk.old.len() {
            for at in 0..=lines.len() - hunk.old.len() {
                if lines[at..at + hunk.old.len()] == hunk.old[..] {
                    matches.push(at);
                }
            }
        }
        if matches.len() != 1 {
            return Err(format!(
                "patch context matches {} places; provide more context (expected 1)",
                matches.len()
            ));
        }
        let at = matches[0];
        lines.splice(at..at + hunk.old.len(), hunk.new.iter().cloned());
    }
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    if crlf {
        out = out.replace('\n', "\r\n");
    }
    Ok(out)
}

/// Formats LSP `textDocument/diagnostic` results as readable `path:line:col: message` lines.
pub fn format_lsp_diagnostics(display_path: &str, result: &Value) -> String {
    let items = result
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| result.as_array());
    let Some(items) = items else {
        return "No diagnostics available.".to_owned();
    };
    if items.is_empty() {
        return "No diagnostics (0 errors/warnings).".to_owned();
    }
    let mut out = Vec::new();
    for item in items.iter().take(100) {
        let line = item
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .map(|n| n + 1)
            .unwrap_or(1);
        let col = item
            .pointer("/range/start/character")
            .and_then(Value::as_u64)
            .map(|n| n + 1)
            .unwrap_or(1);
        let severity = match item.get("severity").and_then(Value::as_u64) {
            Some(1) => "error",
            Some(2) => "warning",
            Some(3) => "info",
            _ => "hint",
        };
        let message = item.get("message").and_then(Value::as_str).unwrap_or("");
        let source = item.get("source").and_then(Value::as_str).unwrap_or("");
        out.push(format!(
            "{display_path}:{line}:{col}: [{severity}] {message}{}",
            if source.is_empty() {
                String::new()
            } else {
                format!(" ({source})")
            }
        ));
    }
    truncate_output(&out.join("\n"), MAX_TOOL_RESULT_CHARS)
}

/// Formats `winc/getSymbols` results as `line:col kind name [container]`.
pub fn format_lsp_symbols(result: &Value) -> String {
    let Some(items) = result.get("symbols").and_then(Value::as_array) else {
        return "No symbols available.".to_owned();
    };
    if items.is_empty() {
        return "No symbols found.".to_owned();
    }
    let mut out = Vec::new();
    for item in items.iter().take(200) {
        let line = item.get("line").and_then(Value::as_u64).unwrap_or(0);
        let col = item.get("column").and_then(Value::as_u64).unwrap_or(0);
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("symbol");
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        let container = item.get("container").and_then(Value::as_str).unwrap_or("");
        out.push(format!(
            "{line}:{col} {kind} {name}{}",
            if container.is_empty() {
                String::new()
            } else {
                format!(" [{container}]")
            }
        ));
    }
    truncate_output(&out.join("\n"), MAX_TOOL_RESULT_CHARS)
}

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

/// Resolves `input` inside `root`, canonicalizing existing paths (or the nearest existing
/// ancestor for new files) so `..` escapes and symlinks outside the workspace are rejected.
pub fn resolve_path(root: &Path, input: &str) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("path is required".to_owned());
    }
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("workspace root unavailable: {e}"))?;
    let candidate = Path::new(input);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root_canon.join(candidate)
    };
    let resolved = if joined.exists() {
        joined
            .canonicalize()
            .map_err(|e| format!("invalid path: {e}"))?
    } else {
        let parent = joined.parent().ok_or_else(|| "invalid path".to_owned())?;
        let mut existing = parent.to_path_buf();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while !existing.exists() {
            let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
                return Err("invalid path".to_owned());
            };
            tail.push(name);
            let Some(next) = existing.parent().map(Path::to_path_buf) else {
                return Err("invalid path".to_owned());
            };
            existing = next;
        }
        let base = existing
            .canonicalize()
            .map_err(|e| format!("invalid path: {e}"))?;
        let mut result = base;
        for part in tail.into_iter().rev() {
            result.push(part);
        }
        if let Some(name) = joined.file_name() {
            if result.file_name() != Some(name) {
                result.push(name);
            }
        }
        result
    };
    if !resolved.starts_with(&root_canon) {
        return Err("path is outside the workspace".to_owned());
    }
    Ok(resolved)
}

/// Display path relative to the workspace root with forward slashes.
pub fn display_rel(root: &Path, resolved: &Path) -> String {
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    resolved
        .strip_prefix(&root_canon)
        .unwrap_or(resolved)
        .to_string_lossy()
        .replace('\\', "/")
}

fn blocked(root: &Path, root_canon: &Path, resolved: &Path, sensitive: &SensitiveMatcher) -> bool {
    let rel = resolved.strip_prefix(root_canon).unwrap_or(resolved);
    let check = root.join(rel);
    let name = check.file_name().and_then(|n| n.to_str()).unwrap_or("");
    sensitive.is_sensitive(Some(&check), name)
}

/// Reads a file's current text: prefers an open editor buffer (including unsaved edits).
pub fn read_file_text(
    _root: &Path,
    resolved: &Path,
    docs: &DocumentStore,
) -> Result<String, String> {
    if let Some(doc) = docs.iter().find(|(_, d)| {
        d.path
            .as_ref()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p == resolved)
    }) {
        return Ok(doc.1.rope.to_string());
    }
    let meta = fs::metadata(resolved).map_err(|e| format!("cannot read file: {e}"))?;
    if !meta.is_file() {
        return Err("not a file".to_owned());
    }
    if meta.len() > 2 * 1024 * 1024 {
        return Err("file is larger than 2 MiB".to_owned());
    }
    fs::read_to_string(resolved).map_err(|e| format!("cannot read file as UTF-8 text: {e}"))
}

pub fn execute_read_tool(
    name: &str,
    args: &Value,
    root: &Path,
    docs: &DocumentStore,
    sensitive: &SensitiveMatcher,
) -> Result<String, String> {
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("workspace root unavailable: {e}"))?;
    match name {
        "read_file" => {
            let resolved = resolve_path(root, &str_arg(args, "path"))?;
            if blocked(root, &root_canon, &resolved, sensitive) {
                return Err("blocked by privacy policy".to_owned());
            }
            let text = read_file_text(root, &resolved, docs)?;
            let total = text.lines().count().max(1);
            let start = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|n| n.max(1) as usize)
                .unwrap_or(1);
            let end = args
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or_else(|| (start + 399).min(total));
            let end = end.min(total).max(start);
            let mut out = String::new();
            for (idx, line) in text.lines().enumerate() {
                let n = idx + 1;
                if n < start {
                    continue;
                }
                if n > end {
                    break;
                }
                out.push_str(&format!("{n}: {line}\n"));
            }
            if end < total {
                out.push_str(&format!(
                    "... ({} more lines; total {total})\n",
                    total - end
                ));
            }
            Ok(truncate_output(&out, MAX_TOOL_RESULT_CHARS))
        }
        "list_dir" => {
            let input = str_arg(args, "path");
            let dir = if input.trim().is_empty() {
                root_canon.clone()
            } else {
                resolve_path(root, &input)?
            };
            if blocked(root, &root_canon, &dir, sensitive) {
                return Err("blocked by privacy policy".to_owned());
            }
            if !dir.is_dir() {
                return Err("not a directory".to_owned());
            }
            let mut entries: Vec<(bool, String)> = Vec::new();
            for entry in fs::read_dir(&dir).map_err(|e| format!("cannot list directory: {e}"))? {
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if blocked(root, &root_canon, &path, sensitive) {
                    continue;
                }
                let is_dir = path.is_dir();
                entries.push((is_dir, if is_dir { format!("{name}/") } else { name }));
            }
            entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            entries.truncate(200);
            let out: Vec<String> = entries.into_iter().map(|(_, n)| n).collect();
            Ok(if out.is_empty() {
                "(empty directory)".to_owned()
            } else {
                out.join("\n")
            })
        }
        "grep_search" => {
            let pattern = str_arg(args, "pattern");
            if pattern.is_empty() {
                return Err("pattern is required".to_owned());
            }
            let case_sensitive = args
                .get("case_sensitive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let needle = if case_sensitive {
                pattern.clone()
            } else {
                pattern.to_lowercase()
            };
            let input = str_arg(args, "path");
            let target = if input.trim().is_empty() {
                root_canon.clone()
            } else {
                resolve_path(root, &input)?
            };
            let files: Vec<PathBuf> = if target.is_file() {
                vec![target]
            } else {
                WalkBuilder::new(&target)
                    .hidden(true)
                    .git_ignore(true)
                    .max_depth(Some(16))
                    .build()
                    .filter_map(Result::ok)
                    .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
                    .map(|e| e.into_path())
                    .collect()
            };
            let mut matches: Vec<String> = Vec::new();
            for file in files {
                if matches.len() >= 60 {
                    break;
                }
                if blocked(root, &root_canon, &file, sensitive) {
                    continue;
                }
                let Ok(meta) = fs::metadata(&file) else {
                    continue;
                };
                if meta.len() > 512 * 1024 {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&file) else {
                    continue;
                };
                let rel = display_rel(root, &file);
                for (idx, line) in text.lines().enumerate() {
                    let hit = if case_sensitive {
                        line.contains(&needle)
                    } else {
                        line.to_lowercase().contains(&needle)
                    };
                    if hit {
                        let trimmed: String = line.trim().chars().take(200).collect();
                        matches.push(format!("{rel}:{}: {trimmed}", idx + 1));
                        if matches.len() >= 60 {
                            break;
                        }
                    }
                }
            }
            if matches.is_empty() {
                Ok(format!("No matches for {:?}", pattern))
            } else {
                Ok(truncate_output(&matches.join("\n"), MAX_TOOL_RESULT_CHARS))
            }
        }
        "file_glob" => {
            let pattern = str_arg(args, "pattern");
            if pattern.is_empty() {
                return Err("pattern is required".to_owned());
            }
            let glob = Glob::new(&pattern).map_err(|e| format!("invalid glob: {e}"))?;
            let matcher = glob.compile_matcher();
            let input = str_arg(args, "path");
            let base = if input.trim().is_empty() {
                root_canon.clone()
            } else {
                resolve_path(root, &input)?
            };
            let mut found: Vec<String> = Vec::new();
            for entry in WalkBuilder::new(&base)
                .hidden(true)
                .git_ignore(true)
                .max_depth(Some(16))
                .build()
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            {
                let path = entry.into_path();
                if blocked(root, &root_canon, &path, sensitive) {
                    continue;
                }
                let rel_root = path
                    .strip_prefix(&root_canon)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                let rel_base = path
                    .strip_prefix(&base)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if matcher.is_match(&rel_root) || matcher.is_match(&rel_base) {
                    found.push(rel_root);
                    if found.len() >= 100 {
                        break;
                    }
                }
            }
            found.sort();
            Ok(if found.is_empty() {
                format!("No files match {:?}", pattern)
            } else {
                found.join("\n")
            })
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Applies a find-and-replace edit to `current`. Handles CRLF files by matching in LF form
/// and converting back.
pub fn apply_edit_text(
    current: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_string must not be empty".to_owned());
    }
    match apply_edit_exact(current, old, new, replace_all) {
        Ok(edited) => Ok(edited),
        Err(err) => {
            if current.contains("\r\n") {
                let lf = current.replace("\r\n", "\n");
                let old_lf = old.replace("\r\n", "\n");
                let new_lf = new.replace("\r\n", "\n");
                if let Ok(edited_lf) = apply_edit_exact(&lf, &old_lf, &new_lf, replace_all) {
                    return Ok(edited_lf.replace('\n', "\r\n"));
                }
            }
            Err(err)
        }
    }
}

fn apply_edit_exact(
    current: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    let count = current.match_indices(old).count();
    if count == 0 {
        return Err("old_string was not found in the file".to_owned());
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_string appears {count} times; provide more context to make it unique or set replace_all=true"
        ));
    }
    Ok(if replace_all {
        current.replace(old, new)
    } else {
        current.replacen(old, new, 1)
    })
}

pub fn shell_argv(command: &str) -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd".to_owned(), "/C".to_owned(), command.to_owned()]
    } else {
        vec!["sh".to_owned(), "-c".to_owned(), command.to_owned()]
    }
}

pub fn format_run_result(result: &Value) -> String {
    let code = result
        .get("code")
        .and_then(Value::as_i64)
        .map(|c| c.to_string())
        .unwrap_or_else(|| "null".to_owned());
    let timed_out = result
        .get("timedOut")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let stdout = result.get("stdout").and_then(Value::as_str).unwrap_or("");
    let stderr = result.get("stderr").and_then(Value::as_str).unwrap_or("");
    let mut out = format!(
        "exit code: {code}{}\n",
        if timed_out { " (timed out)" } else { "" }
    );
    if !stdout.trim().is_empty() {
        out.push_str("stdout:\n");
        out.push_str(stdout);
        out.push('\n');
    }
    if !stderr.trim().is_empty() {
        out.push_str("stderr:\n");
        out.push_str(stderr);
        out.push('\n');
    }
    truncate_output(&out, 8000)
}

pub fn truncate_output(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n… (truncated)");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_ws(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("winc_complete_tools_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/main.rs"),
            "fn main() {\n    println!(\"hi\");\n}\n",
        )
        .unwrap();
        fs::write(root.join("src/secret.txt"), "fn hidden_secret() {}\n").unwrap();
        fs::write(root.join(".winc-completeignore"), "src/secret.txt\n").unwrap();
        root
    }

    #[test]
    fn schemas_and_approval_flags() {
        let schemas = tool_schemas();
        let names: Vec<&str> = schemas
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"read_file"));
        assert!(names.contains(&"edit_file"));
        assert!(names.contains(&"run_command"));
        assert!(names.contains(&"fetch_url"));
        assert!(names.contains(&"update_todo"));
        assert!(names.contains(&"delete_file"));
        assert!(names.contains(&"move_file"));
        assert!(names.contains(&"run_editor_command"));
        assert!(names.contains(&"send_editor_keys"));
        assert!(names.contains(&"search_codebase"));
        assert!(!needs_approval("search_codebase"));
        assert!(is_known_tool("search_codebase"));
        assert_eq!(
            summarize_args("search_codebase", &json!({ "query": "jwt validation" })),
            "codebase \"jwt validation\""
        );
        assert!(!needs_approval("read_file"));
        assert!(needs_approval("edit_file"));
        assert!(needs_approval("create_file"));
        assert!(needs_approval("run_command"));
        assert!(needs_approval("fetch_url"));
        assert!(needs_approval("delete_file"));
        assert!(needs_approval("move_file"));
        assert!(needs_approval("run_editor_command"));
        assert!(needs_approval("send_editor_keys"));
        assert!(!needs_approval("update_todo"));
        assert!(is_known_tool("fetch_url"));
        assert!(is_known_tool("update_todo"));
        assert!(is_known_tool("delete_file"));
        assert!(is_known_tool("move_file"));
        assert!(is_known_tool("run_editor_command"));
        assert!(is_known_tool("send_editor_keys"));
        assert_eq!(
            summarize_args("move_file", &json!({ "path": "a.rs", "to": "b.rs" })),
            "move a.rs -> b.rs"
        );
        assert!(approval_details("delete_file", &json!({ "path": "a.rs" }))
            .contains("cannot be undone"));
        assert_eq!(
            summarize_args("fetch_url", &json!({ "url": "https://example.com/docs" })),
            "fetch https://example.com/docs"
        );
        assert!(
            approval_details("fetch_url", &json!({ "url": "https://example.com" }))
                .contains("GET https://example.com")
        );
    }

    #[test]
    fn parses_todo_items_and_statuses() {
        let items = parse_todo_items(&json!({
            "items": [
                { "text": "Read docs", "status": "completed" },
                { "text": "Implement feature", "status": "in_progress" },
                { "text": "Run tests", "status": "pending" }
            ]
        }))
        .unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].status, crate::chat::TodoStatus::Completed);
        assert_eq!(items[1].status, crate::chat::TodoStatus::InProgress);
        assert_eq!(items[2].status, crate::chat::TodoStatus::Pending);
        assert_eq!(todo_summary(&items), "Todo list updated: 1/3 completed.");
        assert!(parse_todo_items(&json!({ "items": [] }))
            .unwrap()
            .is_empty());
        assert_eq!(todo_summary(&[]), "Todo list cleared.");
        assert!(parse_todo_items(&json!({ "items": [{ "status": "pending" }] })).is_err());
        assert!(parse_todo_items(&json!({})).is_err());
    }

    #[test]
    fn resolves_workspace_paths_and_rejects_escapes() {
        let root = temp_ws("paths");
        let ok = resolve_path(&root, "src/main.rs").unwrap();
        assert!(ok.ends_with("main.rs"));
        assert!(resolve_path(&root, "../outside.txt").is_err());
        assert!(resolve_path(&root, "").is_err());
        let created = resolve_path(&root, "newdir/new_file.txt").unwrap();
        assert!(created.starts_with(root.canonicalize().unwrap()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_list_grep_glob_and_privacy() {
        let root = temp_ws("read");
        let docs = DocumentStore::default();
        let mut sensitive = SensitiveMatcher::new();
        sensitive.set_workspace_root(Some(root.clone()));
        sensitive.refresh();

        let read = execute_read_tool(
            "read_file",
            &json!({ "path": "src/main.rs", "start_line": 2, "end_line": 2 }),
            &root,
            &docs,
            &sensitive,
        )
        .unwrap();
        assert!(read.contains("2:     println!(\"hi\");"), "read: {read}");

        let list = execute_read_tool("list_dir", &json!({}), &root, &docs, &sensitive).unwrap();
        assert!(list.contains("src/"), "list: {list}");

        let grep = execute_read_tool(
            "grep_search",
            &json!({ "pattern": "println" }),
            &root,
            &docs,
            &sensitive,
        )
        .unwrap();
        assert!(grep.contains("src/main.rs:2"), "grep: {grep}");
        assert!(
            !grep.contains("secret"),
            "ignored file must be skipped: {grep}"
        );

        let glob = execute_read_tool(
            "file_glob",
            &json!({ "pattern": "*.rs" }),
            &root,
            &docs,
            &sensitive,
        )
        .unwrap();
        assert!(glob.contains("src/main.rs"), "glob: {glob}");

        let blocked = execute_read_tool(
            "read_file",
            &json!({ "path": "src/secret.txt" }),
            &root,
            &docs,
            &sensitive,
        );
        assert!(blocked.is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn edits_and_command_results() {
        let text = "a = 1\nb = 2\na = 1\n";
        let out = apply_edit_text(text, "a = 1", "a = 9", false);
        assert!(out.is_err());
        let out = apply_edit_text(text, "a = 1", "a = 9", true).unwrap();
        assert_eq!(out, "a = 9\nb = 2\na = 9\n");
        assert!(apply_edit_text(text, "missing", "x", false).is_err());

        let crlf = "one\r\ntwo\r\n";
        let edited = apply_edit_text(crlf, "one\ntwo", "one\nthree", false).unwrap();
        assert_eq!(edited, "one\r\nthree\r\n");

        let result = json!({ "code": 0, "stdout": "ok\n", "stderr": "", "timedOut": false });
        let formatted = format_run_result(&result);
        assert!(formatted.contains("exit code: 0"));
        assert!(formatted.contains("stdout:\nok"));
        assert!(shell_argv("echo hi").len() == 3);

        let edit = approval_details(
            "edit_file",
            &json!({
                "path": "src/main.rs",
                "old_string": "line1\nline2",
                "new_string": "line1\nchanged",
                "replace_all": true
            }),
        );
        assert!(
            edit.contains("--- old\nline1\nline2\n+++ new\nline1\nchanged"),
            "{edit}"
        );
        assert!(edit.contains("replace all occurrences"));
        let create = approval_details(
            "create_file",
            &json!({ "path": "new.txt", "content": "hello\nworld" }),
        );
        assert!(
            create.contains("new.txt\n--- content\nhello\nworld"),
            "{create}"
        );
        let run = approval_details(
            "run_command",
            &json!({ "command": "cargo test", "timeout": 60 }),
        );
        assert_eq!(run, "$ cargo test\ntimeout: 60s");
        let long = approval_details(
            "create_file",
            &json!({ "path": "big.txt", "content": "x".repeat(5000) }),
        );
        assert!(long.contains("(truncated)"), "long detail must be clipped");
    }

    #[test]
    fn parses_and_applies_single_file_patches() {
        let patch = concat!(
            "*** Begin Patch\n",
            "*** Update File: src/main.rs\n",
            "@@\n",
            " fn main() {\n",
            "-    println!(\"hi\");\n",
            "+    println!(\"hello\");\n",
            " }\n",
            "*** End Patch\n"
        );
        assert_eq!(parse_patch_path(patch).as_deref(), Some("src/main.rs"));
        let (path, action) = parse_apply_patch(patch).unwrap();
        assert_eq!(path, "src/main.rs");
        let PatchAction::Update { hunks, .. } = action else {
            panic!("expected update");
        };
        let current = "fn main() {\n    println!(\"hi\");\n}\n";
        assert_eq!(
            apply_patch_hunks(current, &hunks).unwrap(),
            "fn main() {\n    println!(\"hello\");\n}\n"
        );
        assert_eq!(
            apply_patch_hunks("fn other() {}\n", &hunks).unwrap_err(),
            "patch context matches 0 places; provide more context (expected 1)"
        );

        let add = concat!(
            "*** Begin Patch\n",
            "*** Add File: notes.txt\n",
            "+hello\n",
            "+world\n",
            "*** End Patch\n"
        );
        let (path, action) = parse_apply_patch(add).unwrap();
        assert_eq!(path, "notes.txt");
        assert_eq!(
            action,
            PatchAction::Add {
                path: "notes.txt".into(),
                content: "hello\nworld\n".into()
            }
        );
        assert!(parse_apply_patch("no markers").is_err());
    }

    #[test]
    fn formats_lsp_diagnostics_and_symbols() {
        let diagnostics = format_lsp_diagnostics(
            "src/main.rs",
            &json!({
                "items": [{
                    "range": { "start": { "line": 4, "character": 9 } },
                    "severity": 1,
                    "message": "cannot find value `foo`",
                    "source": "rustc"
                }]
            }),
        );
        assert_eq!(
            diagnostics,
            "src/main.rs:5:10: [error] cannot find value `foo` (rustc)"
        );
        assert_eq!(
            format_lsp_diagnostics("src/main.rs", &json!({ "items": [] })),
            "No diagnostics (0 errors/warnings)."
        );
        let symbols = format_lsp_symbols(&json!({
            "symbols": [{ "name": "main", "kind": "function", "line": 10, "column": 1 }]
        }));
        assert_eq!(symbols, "10:1 function main");
    }
}
