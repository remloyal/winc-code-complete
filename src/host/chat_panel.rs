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
    extract_first_code_block, ApplyTarget, ChatMessage, ContextItem, GoalPhase, GoalState, ToolCall,
    CHAT_SYSTEM_PROMPT, DEFAULT_GOAL_MAX_ROUNDS,
};
use crate::chat::tools;
use crate::chat::{
    commands, ChatEditorPurpose, ConnectionTest, EditedFile, PendingApproval, PendingPlanReview,
    CHAT_FLUSH_INTERVAL,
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

type SubagentMcpTools = Vec<(
    crate::mcp::McpTool,
    std::sync::Arc<crate::mcp::McpConnection>,
)>;

struct SubagentProgress {
    tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    tab_id: u64,
    seq: u64,
    call_id: String,
}

impl SubagentProgress {
    fn step(&self, step: &str) {
        let step = crate::chat::subagent::clip_chars(step.trim(), 300);
        if step.is_empty() {
            return;
        }
        let _ = self.tx.send(WorkerEvent::AgentSubagentProgress {
            tab_id: self.tab_id,
            seq: self.seq,
            call_id: self.call_id.clone(),
            step,
        });
    }
}

struct SubagentToolBridge {
    tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    tab_id: u64,
    seq: u64,
    parent_call_id: String,
}

impl SubagentToolBridge {
    async fn request(&self, name: &str, arguments: &str, sub_call_id: &str) -> String {
        let (reply, mut reply_rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        let _ = self.tx.send(WorkerEvent::AgentSubagentToolRequest {
            tab_id: self.tab_id,
            seq: self.seq,
            parent_call_id: self.parent_call_id.clone(),
            sub_call_id: sub_call_id.to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
            reply,
        });
        match tokio::time::timeout(Duration::from_secs(120), reply_rx.recv()).await {
            Ok(Some((_id, text))) => text,
            Ok(None) => "Error: subagent workspace tool cancelled.".to_owned(),
            Err(_) => "Error: subagent workspace tool timed out.".to_owned(),
        }
    }
}

struct SubagentLoopOutcome {
    result: Result<String, String>,
    /// Updated conversation history excluding the system message.
    messages: Vec<ChatMessage>,
}

fn subagent_tool_step(name: &str, arguments: &str, workspace: bool) -> String {
    if name.starts_with("mcp__") {
        return format!("MCP {name}");
    }
    let args: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
    let detail = match name {
        "read_file" | "list_dir" | "edit_file" | "create_file" | "delete_file" | "move_file" => {
            args.get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned()
        }
        "grep_search" | "file_glob" => args
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned(),
        _ => String::new(),
    };
    let detail = crate::chat::subagent::clip_chars(&detail, 180);
    let prefix = if workspace && crate::chat::subagent::SUBAGENT_WORKSPACE_TOOLS.contains(&name) {
        "write "
    } else {
        ""
    };
    if detail.is_empty() {
        format!("{prefix}{name}")
    } else {
        format!("{prefix}{name} {detail}")
    }
}

fn subagent_tool_schemas(workspace: bool, mcp_tools: &SubagentMcpTools) -> Value {
    if !workspace {
        return tools::read_only_tool_schemas();
    }
    let mut names: Vec<&str> = crate::chat::subagent::SUBAGENT_READ_ONLY_TOOLS.to_vec();
    names.extend_from_slice(crate::chat::subagent::SUBAGENT_WORKSPACE_TOOLS);
    let mut schemas: Vec<Value> = tools::tool_schemas()
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item.pointer("/function/name")
                .and_then(Value::as_str)
                .is_some_and(|name| names.contains(&name))
        })
        .cloned()
        .collect();
    if workspace {
        for (tool, _) in mcp_tools {
            schemas.push(crate::mcp::tool_schema(tool));
        }
    }
    json!(schemas)
}

fn subagent_history(messages: Vec<ChatMessage>) -> Vec<ChatMessage> {
    messages
        .into_iter()
        .filter(|message| message.role != "system")
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn run_subagent_loop(
    client: crate::chat::llm::ChatClient,
    cfg: ChatModelConfig,
    key: String,
    task: String,
    max_steps: usize,
    reasoning_effort: Option<String>,
    workspace_root: Option<std::path::PathBuf>,
    history: Vec<ChatMessage>,
    role: Option<String>,
    workspace: bool,
    mcp_tools: SubagentMcpTools,
    bridge: SubagentToolBridge,
    progress: &SubagentProgress,
) -> SubagentLoopOutcome {
    let Some(root) = workspace_root else {
        return SubagentLoopOutcome {
            result: Err("no workspace folder is open.".to_owned()),
            messages: crate::chat::subagent::bound_subagent_history(history),
        };
    };
    let mut system = tools::subagent_system_prompt(Some(&root));
    system.push_str("\n\n");
    system.push_str(&crate::chat::subagent::subagent_role_instruction(
        role.as_deref().unwrap_or(""),
    ));
    if workspace {
        system.push_str(
            "\nWorkspace mode is enabled: you may use edit_file, create_file, delete_file, move_file and enabled MCP tools; changes are recorded in the parent review card.",
        );
    }
    let mut messages = vec![ChatMessage::new("system", system)];
    messages.extend(
        history
            .into_iter()
            .filter(|message| message.role != "system"),
    );
    messages.push(ChatMessage::new("user", task));
    let schemas = subagent_tool_schemas(workspace, &mcp_tools);
    let mut sensitive = crate::privacy::SensitiveMatcher::new();
    sensitive.set_workspace_root(Some(root.clone()));
    let docs = crate::host::documents::DocumentStore::default();
    let max_steps = max_steps.clamp(1, 8);
    let mut step_no = 0usize;
    for _ in 0..max_steps {
        step_no += 1;
        progress.step(&format!("step {step_no}: model call"));
        let turn = match client
            .chat_stream(
                &cfg,
                &key,
                &messages,
                Some(&schemas),
                reasoning_effort.as_deref(),
                |_| {},
                |_| {},
            )
            .await
        {
            Ok(turn) => turn,
            Err(err) => {
                progress.step("error: model request failed");
                return SubagentLoopOutcome {
                    result: Err(format!("{}: {}", err.short_label(), err.detail())),
                    messages: subagent_history(messages),
                };
            }
        };
        if turn.tool_calls.is_empty() {
            let text = turn.content.trim();
            let text = if text.is_empty() {
                "(subagent returned an empty response)".to_owned()
            } else {
                text.to_owned()
            };
            messages.push(ChatMessage::new("assistant", text.clone()));
            progress.step("done");
            return SubagentLoopOutcome {
                result: Ok(text),
                messages: subagent_history(messages),
            };
        }
        messages.push(ChatMessage::assistant_tool_calls(
            turn.content,
            turn.tool_calls.clone(),
        ));
        for call in turn.tool_calls {
            step_no += 1;
            progress.step(&format!(
                "step {step_no}: {}",
                subagent_tool_step(&call.name, &call.arguments, workspace)
            ));
            let read_only =
                crate::chat::subagent::SUBAGENT_READ_ONLY_TOOLS.contains(&call.name.as_str());
            let write_tool = workspace
                && crate::chat::subagent::SUBAGENT_WORKSPACE_TOOLS.contains(&call.name.as_str());
            let mcp_match = if workspace {
                mcp_tools
                    .iter()
                    .find(|(tool, _)| tool.exposed_name == call.name)
                    .cloned()
            } else {
                None
            };
            let result = if read_only {
                let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                if !args.is_object() {
                    "Error: invalid tool arguments: expected a JSON object.".to_owned()
                } else {
                    match tools::execute_read_tool(&call.name, &args, &root, &docs, &sensitive) {
                        Ok(text) => text,
                        Err(err) => format!("Error: {err}"),
                    }
                }
            } else if write_tool {
                bridge.request(&call.name, &call.arguments, &call.id).await
            } else if let Some((tool, connection)) = mcp_match {
                log_debug!("subagent mcp tool call: {} ({})", call.name, tool.server);
                let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                if !args.is_object() {
                    "Error: invalid tool arguments: expected a JSON object.".to_owned()
                } else {
                    let original_name = tool.original_name.clone();
                    match tokio::task::spawn_blocking(move || {
                        connection.call_tool(&original_name, args)
                    })
                    .await
                    {
                        Ok(Ok(value)) => match crate::mcp::format_tool_result(&value) {
                            Ok(text) => text,
                            Err(err) => format!("Error: {err}"),
                        },
                        Ok(Err(err)) => format!("Error: {err}"),
                        Err(err) => format!("Error: MCP tool task failed: {err}"),
                    }
                }
            } else {
                let mode_label = if workspace { "workspace" } else { "read-only" };
                format!(
                    "Error: tool {} is not allowed in {mode_label} subagent",
                    call.name
                )
            };
            let clipped = tools::truncate_output(&result, tools::MAX_TOOL_RESULT_CHARS);
            if clipped.starts_with("Error:") {
                progress.step(&format!(
                    "tool {} error: {}",
                    call.name,
                    crate::chat::subagent::clip_chars(clipped.trim(), 200)
                ));
            }
            messages.push(ChatMessage::tool_result(&call.id, &clipped));
        }
    }
    let text = format!("Stopped: reached the maximum of {max_steps} subagent steps.");
    messages.push(ChatMessage::new("assistant", text.clone()));
    progress.step("done");
    SubagentLoopOutcome {
        result: Ok(text),
        messages: subagent_history(messages),
    }
}
