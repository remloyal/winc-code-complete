use serde_json::{json, Value};
use std::path::Path;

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
                "name": "run_background_command",
                "description": "Start a long-running background command (such as a dev server or file watcher) in a new Winc terminal. Does not block the agent turn; use read_terminal_output to inspect its output. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": { "type": "string" },
                        "cwd": { "type": "string", "description": "Optional working directory relative to the workspace root (or absolute inside the workspace). Defaults to the workspace root." }
                    },
                    "required": ["command"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "read_terminal_output",
                "description": "Read recent output from a background terminal started by run_background_command. Defaults to the most recently started background terminal.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "integer", "description": "Background terminal id returned by run_background_command; defaults to the latest." },
                        "limit": { "type": "integer", "minimum": 100, "maximum": 20000, "description": "Maximum characters of output to return (default 8000)." }
                    }
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "apply_patch",
                "description": "Apply a *** Begin Patch ... *** End Patch block to the workspace. The block may contain multiple file sections: *** Update File: path (optionally followed by *** Move to: newpath), *** Add File: path, and *** Delete File: path. Updates, adds, moves, and deletions are all tracked in the review card where the user can keep or undo them. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "patch": { "type": "string", "description": "Patch text starting with *** Begin Patch and ending with *** End Patch, containing one or more *** Update File:, *** Add File:, or *** Delete File: sections (at most 20 files)." }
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
                "description": "Delete a single file inside the workspace. Deletes the file on disk and records the deletion in the review card, where Undo restores the file's saved content. Requires user approval.",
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
                "description": "Move or rename a file inside the workspace. Recorded in the review card and can be undone from there. Requires user approval.",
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
        },
        {
            "type": "function",
            "function": {
                "name": "spawn_subagent",
                "description": "Run a subagent in a separate context and return a concise summary. Read-only by default (read_file/list_dir/grep_search/file_glob); optional `mode: \"workspace\"` also allows edit_file/create_file/delete_file/move_file and enabled MCP tools, gated by one parent approval card. Use for focused independent or parallel investigation. Optional `role` selects a built-in prompt (explorer default, reviewer, tester, implementer, planner; unknown roles add `Act as <role>.`), `model` overrides the model id, and `session` continues a named subagent conversation.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "Specific research question or task for the subagent." },
                        "max_steps": { "type": "integer", "minimum": 1, "maximum": 8, "description": "Maximum model steps (default 4)." },
                        "session": { "type": "string", "description": "Optional named session to continue a previous subagent conversation." },
                        "mode": { "type": "string", "enum": ["read_only", "workspace"], "description": "Optional execution mode: read_only (default) inspects files only; workspace allows workspace file writes/deletes/moves and enabled MCP tools with one parent approval." },
                        "role": { "type": "string", "description": "Optional role prompt: explorer (default), reviewer, tester, implementer, planner; unknown non-empty roles add `Act as <role>.`." },
                        "model": { "type": "string", "description": "Optional model id override for this subagent (uses the active provider, base URL and API key)." }
                    },
                    "required": ["task"]
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "delegate_to_acp",
                "description": "Delegate a self-contained task to a configured external ACP agent (such as Claude, Codex, opencode or pi). Use for complex implementation, review or research tasks when an ACP agent is a better fit. Runs in a separate ACP session and returns its final reply as a tool result. Requires user approval.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string", "description": "Complete task description; the delegated agent cannot see this conversation." },
                        "agent": { "type": "string", "description": "Optional configured ACP agent preset or label (for example claude, codex, opencode, pi)." },
                        "role": { "type": "string", "description": "Optional role such as coding, review or research; selects an enabled configured agent with that role." }
                    },
                    "required": ["task"]
                }
            }
        }
    ])
}

/// Only the read-only file inspection tools, for subagent contexts.
pub fn read_only_tool_schemas() -> Value {
    let filtered: Vec<Value> = tool_schemas()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            matches!(
                item.pointer("/function/name").and_then(Value::as_str),
                Some("read_file" | "list_dir" | "grep_search" | "file_glob")
            )
        })
        .cloned()
        .collect();
    json!(filtered)
}

/// Read-only tools allowed while exploring in Plan mode (in addition to `exit_plan_mode`).
const PLAN_READ_ONLY_TOOLS: &[&str] = &[
    "read_file",
    "list_dir",
    "grep_search",
    "file_glob",
    "get_diagnostics",
    "get_symbols",
    "find_references",
    "search_codebase",
    "fetch_url",
    "update_todo",
];

fn exit_plan_mode_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "exit_plan_mode",
            "description": "Submit the completed implementation plan for user review and leave Plan mode. Provide a complete, concrete, executable markdown plan; approval switches to Agent mode to execute it, otherwise you continue planning.",
            "parameters": {
                "type": "object",
                "properties": {
                    "plan": {
                        "type": "string",
                        "description": "Complete markdown implementation plan: goals, affected files, ordered steps, verification and risks."
                    }
                },
                "required": ["plan"]
            }
        }
    })
}

/// Tool schema offered in Goal mode to mark the persistent goal complete or blocked.
pub fn goal_tool_schema() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": "update_goal",
            "description": "Update the current persistent goal: mark it complete when the objective is fully achieved, or block it when you cannot proceed.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["complete", "block"],
                        "description": "complete when fully achieved; block when progress is blocked."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why the goal is blocked (required for action block)."
                    }
                },
                "required": ["action"]
            }
        }
    })
}

/// Tool schemas offered in Plan mode: read-only exploration tools plus `exit_plan_mode`.
pub fn plan_tool_schemas() -> Value {
    let mut filtered: Vec<Value> = tool_schemas()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item.pointer("/function/name")
                .and_then(Value::as_str)
                .is_some_and(|name| PLAN_READ_ONLY_TOOLS.contains(&name))
        })
        .cloned()
        .collect();
    filtered.push(exit_plan_mode_schema());
    json!(filtered)
}

/// True when the tool may run in Plan mode (read-only tools and `exit_plan_mode`).
pub fn plan_mode_allows_tool(name: &str) -> bool {
    name == "exit_plan_mode" || PLAN_READ_ONLY_TOOLS.contains(&name)
}

/// System prompt for the built-in read-only research subagent.
pub fn subagent_system_prompt(workspace_root: Option<&Path>) -> String {
    let root_line = match workspace_root {
        Some(root) => format!("Workspace root: {}", root.display()),
        None => "No workspace folder is open; file tools will fail.".to_owned(),
    };
    format!(
        "You are a focused read-only research subagent inside the Winc editor.\n\
         {root_line}\n\
         Rules:\n\
         - You may only inspect files with read_file, list_dir, grep_search and file_glob; never modify files or run commands.\n\
         - Work in a small number of steps, verify findings with tools, and then return a concise, concrete summary for the parent agent.\n\
         - Include file paths and line numbers for important findings.\n\
         - Do not ask the user questions; return your best evidence-based answer."
    )
}

/// Extra guidance appended to the agent prompt in Plan mode.
pub fn plan_system_prompt(workspace_root: Option<&Path>) -> String {
    format!(
        "{}\n\
         Plan mode (read-only planning):\n\
         - Explore the codebase read-only with the available inspection tools; never modify files or run commands.\n\
         - Write, edit, delete, move, shell/editor command, subagent, delegation and MCP tools are disabled in Plan mode.\n\
         - When research is complete, you must call exit_plan_mode with a complete, concrete, executable markdown plan in the `plan` argument.\n\
         - The plan should cover goals, affected files, ordered steps, verification and risks. The user can approve it to switch to Agent mode for execution, or ask you to keep planning.",
        agent_system_prompt(workspace_root)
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
         - Use edit_file with a unique old_string, apply_patch for multi-hunk or multi-file patches (Update File, Add File, Delete File, and Move to inside Update File), or create_file for new files.\n\
         - Use move_file to rename/move files and delete_file only when the user explicitly wants a file removed; both require approval and are recorded in the review card (including apply_patch moves/deletions), where the user can keep or undo them.\n\
         - Use run_editor_command for allowed Winc editor commands and send_editor_keys for Vim key sequences; both require approval.\n\
         - Use run_background_command to start long-running processes (dev servers, watchers) without blocking the turn; inspect their output with read_terminal_output by terminal id (defaults to the most recent background terminal).\n\
         - Use search_codebase for semantic or conceptual code searches when you do not know the exact text to grep.\n\
         - Use spawn_subagent for focused read-only research in a separate context when a task can be investigated independently.\n\
         - When delegate_to_acp is available, use it to delegate complex implementation, review or research tasks to a configured specialized ACP agent; include a self-contained task description because the delegated agent cannot see this conversation.\n\
         - Inspect diagnostics and symbols with get_diagnostics, get_symbols and find_references when debugging.\n\
         - Use fetch_url to read external web pages or HTTP APIs when the user asks about them; never put secrets in URLs.\n\
         - For multi-step work, keep the visible task list updated with update_todo (pending / in_progress / completed).\n\
         - Some tools require user approval; if a call is denied, do not retry it.\n\
         - After changes, summarize what changed and why. Keep answers concise; use fenced code blocks when helpful."
    )
}
