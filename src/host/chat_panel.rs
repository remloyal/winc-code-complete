//! Chat panel and built-in Agent host controller: page lifecycle, streaming updates,
//! context attach, code apply, tool-calling agent loop with approvals and change review,
//! session history and secrets (implemented on `Engine`).

use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

use crate::autocomplete::lsp_context::{
    file_uri_from_path, lsp_range_to_chars, parse_lsp_document_symbols, parse_lsp_locations,
    to_lsp_position, LspEncoding,
};
use crate::autocomplete::WorkerEvent;
use crate::chat::llm::{ChatModelConfig, ChatTurnResult};
use crate::chat::mentions::{self, Mention};
use crate::chat::page;
use crate::chat::panel_settings::{
    self, approval_policy_name, SettingsDraft, ACP_AGENT_VALUES, APPROVAL_VALUES, BACKEND_VALUES,
    PROVIDER_VALUES,
};
use crate::chat::rules;
use crate::chat::session::{
    extract_first_code_block, ApplyTarget, ChatMessage, ContextItem, ToolCall, CHAT_SYSTEM_PROMPT,
};
use crate::chat::tools;
use crate::chat::{
    commands, ChatEditorPurpose, ConnectionTest, EditedFile, PendingApproval, CHAT_FLUSH_INTERVAL,
};
use crate::config::{apply_autocomplete_role, PluginConfig};
use crate::i18n::UiLocale;
use crate::rpc::Position;
use crate::{log_debug, log_warn};

use super::{
    AgentLspKind, BackgroundTerminalAction, ChatChooseFilePurpose, Engine, PendingRpcEntry,
    PendingRpcRequest, StagedPatchWrite,
};

const LOG_VIEW_MAX_CHARS: usize = 80_000;

enum DirectPatchAction {
    Delete {
        path: std::path::PathBuf,
        display: String,
    },
    Move {
        from: std::path::PathBuf,
        from_display: String,
        to: std::path::PathBuf,
        to_display: String,
        content: Option<String>,
    },
}

mod acp;
mod actions;
mod agent;
mod agent_catalog;
mod agent_tools;
mod context;
mod events;
mod export;
mod history;
mod lifecycle;
mod mcp;
mod profiles;
mod review;
mod rig;
mod settings;
mod turn;

fn primary_selection_positions(result: &Value) -> (Position, Position) {
    let first = result
        .get("selections")
        .and_then(Value::as_array)
        .and_then(|s| s.first());
    let start = first
        .and_then(|s| s.get("start"))
        .and_then(Position::from_json)
        .unwrap_or(Position { line: 1, column: 1 });
    let end = first
        .and_then(|s| s.get("end"))
        .and_then(Position::from_json)
        .unwrap_or(start);
    if start <= end {
        (start, end)
    } else {
        (end, start)
    }
}

fn extract_editor_context(result: &Value) -> Option<ContextItem> {
    let text = result.get("text").and_then(Value::as_str)?.to_owned();
    let name = result
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            result
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Untitled".to_owned());
    let (start, end) = primary_selection_positions(result);

    let rope = ropey::Rope::from_str(&text);
    let start_char = position_to_char(&rope, start)?;
    let end_char = position_to_char(&rope, end)?;

    let document = result.get("document").and_then(Value::as_u64);
    if start_char != end_char {
        let code = rope.slice(start_char..end_char).to_string();
        let label = if start.line == end.line {
            format!("{name}:{}", start.line)
        } else {
            format!("{name}:{}-{}", start.line, end.line)
        };
        let target = document.map(|document| ApplyTarget {
            document,
            start,
            end,
        });
        Some(ContextItem {
            label,
            code,
            target,
        })
    } else {
        // No selection: attach the whole file and insert at caret when applying.
        let label = format!("{name} (file)");
        Some(ContextItem {
            label,
            code: text,
            target: document.map(|document| ApplyTarget {
                document,
                start,
                end: start,
            }),
        })
    }
}

fn position_to_char(rope: &ropey::Rope, pos: Position) -> Option<usize> {
    let line_idx = pos.line.checked_sub(1)?;
    if line_idx >= rope.len_lines() {
        return None;
    }
    let line_start = rope.line_to_char(line_idx);
    let line = rope.line(line_idx);
    let mut content_len = line.len_chars();
    while content_len > 0
        && (line.char(content_len - 1) == '\n' || line.char(content_len - 1) == '\r')
    {
        content_len -= 1;
    }
    let off = pos.column - 1;
    if off > content_len {
        if off <= line.len_chars() {
            return Some((line_start + off).min(rope.len_chars()));
        }
        return None;
    }
    Some((line_start + off).min(rope.len_chars()))
}

fn export_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn extract_patch_block(text: &str) -> Option<&str> {
    let start = text.find("*** Begin Patch")?;
    let rest = &text[start..];
    let end = rest.find("*** End Patch")? + "*** End Patch".len();
    Some(&rest[..end])
}

fn approval_policy_label(locale: UiLocale, policy: &str) -> &'static str {
    match (locale, policy) {
        (UiLocale::En, "ask") => "Ask every time",
        (UiLocale::En, "edits") => "Auto edits",
        (UiLocale::En, _) => "Auto all",
        (UiLocale::Zh, "ask") => "每次询问",
        (UiLocale::Zh, "edits") => "自动编辑",
        (UiLocale::Zh, _) => "全部允许",
    }
}

struct McpPromptArguments {
    arguments: serde_json::Map<String, Value>,
    extra: String,
}

fn split_mcp_prompt_tokens(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut has_token = false;
    for ch in rest.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                has_token = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn parse_mcp_prompt_arguments(rest: &str, prompt: &crate::mcp::McpPrompt) -> McpPromptArguments {
    let mut arguments = serde_json::Map::new();
    let mut extra_tokens = Vec::new();
    for token in split_mcp_prompt_tokens(rest) {
        if let Some((key, value)) = token.split_once('=') {
            let key = key.trim();
            if !key.is_empty() && !key.contains(char::is_whitespace) {
                arguments.insert(key.to_owned(), Value::String(value.to_owned()));
                continue;
            }
        }
        extra_tokens.push(token);
    }
    // A single-argument prompt takes bare trailing text as that argument's value.
    if prompt.arguments.len() == 1 && !extra_tokens.is_empty() {
        let arg_name = &prompt.arguments[0].name;
        if !arguments.contains_key(arg_name) {
            arguments.insert(arg_name.clone(), Value::String(extra_tokens.join(" ")));
            extra_tokens.clear();
        }
    }
    McpPromptArguments {
        arguments,
        extra: extra_tokens.join(" "),
    }
}

async fn run_subagent_loop(
    client: crate::chat::llm::ChatClient,
    cfg: ChatModelConfig,
    key: String,
    task: String,
    max_steps: usize,
    reasoning_effort: Option<String>,
    workspace_root: Option<std::path::PathBuf>,
) -> Result<String, String> {
    let Some(root) = workspace_root else {
        return Err("no workspace folder is open.".to_owned());
    };
    let system = tools::subagent_system_prompt(Some(&root));
    let mut messages = vec![
        ChatMessage::new("system", system),
        ChatMessage::new("user", task),
    ];
    let schemas = tools::read_only_tool_schemas();
    let mut sensitive = crate::privacy::SensitiveMatcher::new();
    sensitive.set_workspace_root(Some(root.clone()));
    let docs = crate::host::documents::DocumentStore::default();
    for _ in 0..max_steps {
        let turn = client
            .chat_stream(
                &cfg,
                &key,
                &messages,
                Some(&schemas),
                reasoning_effort.as_deref(),
                |_| {},
            )
            .await
            .map_err(|err| format!("{}: {}", err.short_label(), err.detail()))?;
        if turn.tool_calls.is_empty() {
            let text = turn.content.trim();
            return Ok(if text.is_empty() {
                "(subagent returned an empty response)".to_owned()
            } else {
                text.to_owned()
            });
        }
        messages.push(ChatMessage::assistant_tool_calls(
            turn.content,
            turn.tool_calls.clone(),
        ));
        for call in turn.tool_calls {
            let result = if !matches!(
                call.name.as_str(),
                "read_file" | "list_dir" | "grep_search" | "file_glob"
            ) {
                format!(
                    "Error: tool {} is not allowed in read-only subagent",
                    call.name
                )
            } else {
                let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                if !args.is_object() {
                    "Error: invalid tool arguments: expected a JSON object.".to_owned()
                } else {
                    match tools::execute_read_tool(&call.name, &args, &root, &docs, &sensitive) {
                        Ok(text) => text,
                        Err(err) => format!("Error: {err}"),
                    }
                }
            };
            let clipped = tools::truncate_output(&result, tools::MAX_TOOL_RESULT_CHARS);
            messages.push(ChatMessage::tool_result(&call.id, &clipped));
        }
    }
    Ok(format!(
        "Stopped: reached the maximum of {max_steps} subagent steps."
    ))
}
