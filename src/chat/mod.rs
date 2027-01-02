//! Continue-style Chat panel and built-in Agent: model streaming, context attach,
//! slash commands, tool calling with approvals, code apply and session history.

pub mod anthropic;
pub mod commands;
pub mod context_extras;
pub mod cost;
mod edited;
pub mod export;
pub mod fetch;
pub mod hunks;
pub mod image;
pub mod llm;
pub mod mcp_browse;
mod mode;
pub mod mentions;
pub mod page;
pub mod panel_settings;
pub mod pictures;
pub mod rules;
pub mod routing;
pub mod session;
pub mod subagent;
pub mod title;
pub mod tools;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use session::{ApplyTarget, ChatSession, ContextItem, ToolCall};
pub use mode::WorkMode;
pub use subagent::{SubagentHandle, SubagentSession, SubagentTask};

/// Tool call waiting for the user's allow/deny decision.
#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub call: ToolCall,
    pub args: Value,
    pub summary: String,
}

/// Plan submitted through `exit_plan_mode`, waiting for user approval or continued planning.
#[derive(Debug, Clone)]
pub struct PendingPlanReview {
    pub call_id: String,
    pub plan: String,
}

/// Session fields saved before a `session/load`/`session/resume` request so a failure can
/// restore the previous session state.
#[derive(Debug, Clone, Default)]
pub struct AcpSessionBackup {
    pub session_id: Option<String>,
    pub conv_acp_session_id: Option<String>,
    pub modes: Option<crate::acp::SessionModes>,
    pub config_options: Vec<crate::acp::ConfigOption>,
    pub commands: Vec<crate::acp::AcpCommand>,
    pub usage: Option<crate::acp::AcpUsage>,
    pub thought: String,
    pub messages: Vec<crate::chat::session::ChatMessage>,
    pub summary: Option<String>,
    pub acp_subagents: Vec<AcpSubagent>,
    pub acp_subagent_open: Option<usize>,
    pub todo_items: Vec<TodoItem>,
    pub acp_plans: Vec<(String, Vec<(String, String)>)>,
    pub acp_compaction: Option<AcpCompactionState>,
}

/// A running external ACP agent process bound to the current conversation.
pub struct AcpRuntime {
    pub conn: Arc<crate::acp::Connection>,
    /// Monotonic id of this connection; used to ignore stale events from replaced agents.
    pub conn_id: u64,
    pub session_id: Option<String>,
    /// Capabilities reported by `initialize`.
    pub capabilities: crate::acp::Capabilities,
    /// Sign-in methods reported by `initialize`.
    pub auth_methods: Vec<crate::acp::AuthMethod>,
    /// Modes reported by `session/new` (or `session/load`/`resume`).
    pub modes: Option<crate::acp::SessionModes>,
    /// Select config options reported by the session.
    pub config_options: Vec<crate::acp::ConfigOption>,
    /// Commands reported by `available_commands_update`.
    pub commands: Vec<crate::acp::AcpCommand>,
    /// Current streaming thought text from `agent_thought_chunk`.
    pub thought: String,
    /// Latest token usage reported by `usage_update`.
    pub usage: Option<crate::acp::AcpUsage>,
    /// Sessions reported by `session/list`.
    pub sessions: Vec<crate::acp::ListedSession>,
    /// Cursor for the next `session/list` page, when the agent reports one.
    pub sessions_next: Option<String>,
    /// Previous session state while a load/resume request is in flight.
    pub reopen_backup: Option<AcpSessionBackup>,
}

/// Session state remembered after an unexpected ACP agent disconnect, used to try
/// `session/resume` on the next reconnect.
#[derive(Debug, Clone, Default)]
pub struct AcpResumeCandidate {
    pub session_id: String,
    pub modes: Option<crate::acp::SessionModes>,
    pub config_options: Vec<crate::acp::ConfigOption>,
    pub auth_methods: Vec<crate::acp::AuthMethod>,
}

/// A pending `session/request_permission` request from the ACP agent.
pub struct AcpPermission {
    pub request_id: Value,
    pub conn: Arc<crate::acp::Connection>,
    /// Session that requested permission (the main session or a subagent child session).
    pub session_id: Option<String>,
    pub summary: String,
    pub detail: String,
    pub options: Vec<crate::acp::PermissionOption>,
}

/// One entry collected from a subagent child session for its inline card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpSubagentEntry {
    Message {
        id: Option<String>,
        text: String,
    },
    Thought {
        id: Option<String>,
        text: String,
    },
    Tool {
        id: String,
        title: String,
        status: String,
    },
    /// A message sent by the subagent to its parent session.
    Answer {
        id: String,
        text: String,
    },
    /// A message another session sent to the subagent.
    Received {
        id: String,
        text: String,
    },
}

/// A child session in which an ACP subagent works (`subagent_update`).
#[derive(Debug, Clone, Default)]
pub struct AcpSubagent {
    pub session_id: String,
    /// Working directory reported for the child session.
    pub cwd: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    /// `in_progress` / `pending` / `completed` / `cancelled` / `failed` / `unknown`.
    pub status: String,
    pub error: Option<String>,
    pub can_cancel: bool,
    pub entries: Vec<AcpSubagentEntry>,
}

impl AcpSubagent {
    pub fn name(&self) -> String {
        [&self.title, &self.description]
            .into_iter()
            .flatten()
            .find_map(|name| name.lines().map(str::trim).find(|line| !line.is_empty()))
            .unwrap_or("Subagent")
            .to_owned()
    }

    pub fn active(&self) -> bool {
        matches!(self.status.as_str(), "in_progress" | "pending")
    }

    pub fn can_stop(&self) -> bool {
        self.can_cancel && self.active()
    }

    pub fn latest_step(&self) -> Option<String> {
        self.entries.iter().rev().find_map(|entry| match entry {
            AcpSubagentEntry::Tool { title, status, .. } => Some(if status.is_empty() {
                title.clone()
            } else {
                format!("{title} · {status}")
            }),
            AcpSubagentEntry::Message { text, .. } | AcpSubagentEntry::Thought { text, .. } => {
                let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
                Some(line.to_owned())
            }
            AcpSubagentEntry::Answer { text, .. } | AcpSubagentEntry::Received { text, .. } => {
                let line = text.lines().map(str::trim).find(|line| !line.is_empty())?;
                Some(line.to_owned())
            }
        })
    }

    fn merge_entry(&mut self, id: Option<String>, text: &str, thought: bool) {
        if let Some(id) = &id {
            let existing = self.entries.iter_mut().rev().find_map(|entry| match entry {
                AcpSubagentEntry::Message {
                    id: Some(entry_id),
                    text,
                } if !thought && entry_id == id => Some(text),
                AcpSubagentEntry::Thought {
                    id: Some(entry_id),
                    text,
                } if thought && entry_id == id => Some(text),
                _ => None,
            });
            if let Some(existing) = existing {
                existing.push_str(text);
                return;
            }
        } else {
            let existing = self.entries.last_mut().and_then(|entry| match entry {
                AcpSubagentEntry::Message { id: None, text } if !thought => Some(text),
                AcpSubagentEntry::Thought { id: None, text } if thought => Some(text),
                _ => None,
            });
            if let Some(existing) = existing {
                existing.push_str(text);
                return;
            }
        }
        if thought {
            self.entries.push(AcpSubagentEntry::Thought {
                id,
                text: text.to_owned(),
            });
        } else {
            self.entries.push(AcpSubagentEntry::Message {
                id,
                text: text.to_owned(),
            });
        }
    }

    pub fn push_message(&mut self, id: Option<String>, text: &str) {
        self.merge_entry(id, text, false);
    }

    pub fn push_thought(&mut self, id: Option<String>, text: &str) {
        self.merge_entry(id, text, true);
    }

    pub fn push_tool(&mut self, report: &crate::acp::ToolReport) {
        if report.id.is_empty() {
            return;
        }
        let title = report
            .title
            .clone()
            .or_else(|| report.target.clone())
            .or_else(|| report.kind.clone())
            .unwrap_or_else(|| "tool".to_owned());
        let status = report.status.clone().unwrap_or_default();
        if let Some(AcpSubagentEntry::Tool {
            title: existing_title,
            status: existing_status,
            ..
        }) = self.entries.iter_mut().find(|entry| {
            matches!(entry, AcpSubagentEntry::Tool { id, .. } if *id == report.id)
        }) {
            if report.title.is_some() || report.target.is_some() || report.kind.is_some() {
                *existing_title = title;
            }
            if !status.is_empty() {
                *existing_status = status;
            }
            return;
        }
        self.entries.push(AcpSubagentEntry::Tool {
            id: report.id.clone(),
            title,
            status,
        });
    }

    pub fn push_directed(&mut self, id: &str, text: &str, more: bool, from_child: bool) {
        let existing = self.entries.iter_mut().find_map(|entry| match (entry, from_child) {
            (
                AcpSubagentEntry::Answer {
                    id: entry_id,
                    text,
                },
                true,
            )
            | (
                AcpSubagentEntry::Received {
                    id: entry_id,
                    text,
                },
                false,
            ) if entry_id == id => Some(text),
            _ => None,
        });
        if let Some(existing) = existing {
            if !more {
                existing.clear();
            }
            existing.push_str(text);
            return;
        }
        let entry = if from_child {
            AcpSubagentEntry::Answer {
                id: id.to_owned(),
                text: text.to_owned(),
            }
        } else {
            AcpSubagentEntry::Received {
                id: id.to_owned(),
                text: text.to_owned(),
            }
        };
        self.entries.push(entry);
    }
}

pub use edited::{EditedFile, EditedFileKind};

/// Pending `@symbol:` mention resolution through the active editor's language server.
#[derive(Debug)]
pub struct PendingSymbolLookup {
    pub input: String,
    pub symbols: Vec<String>,
    pub document: u64,
    pub created: Instant,
}

/// Pending `@codebase` semantic retrieval lookup.
#[derive(Debug)]
pub struct PendingCodebaseLookup {
    pub input: String,
    pub created: Instant,
}

/// Pending `/mcp:<server>:<name>` prompt render request.
#[derive(Debug, Clone)]
pub struct PendingMcpPrompt {
    /// Arguments and extra text after the `/mcp:<server>:<name>` command token.
    pub original_rest: String,
    /// Original draft restored when prompt rendering fails.
    pub draft: String,
    pub server: String,
    pub name: String,
    /// Non-argument text appended after the rendered prompt.
    pub extra: String,
    pub created: Instant,
}

/// True when `part` can appear as `<server>` or `<name>` in `/mcp:<server>:<name>`.
pub fn mcp_prompt_component_valid(part: &str) -> bool {
    !part.is_empty() && !part.chars().any(|c| c.is_whitespace() || c == ':')
}

/// Builds `/mcp:<server>:<name>` when both components are representable in the command.
pub fn mcp_prompt_command(server: &str, name: &str) -> Option<String> {
    (mcp_prompt_component_valid(server) && mcp_prompt_component_valid(name))
        .then(|| format!("/mcp:{server}:{name}"))
}

/// True when `input` starts with `/mcp:` (case-insensitive).
pub fn has_mcp_prompt_prefix(input: &str) -> bool {
    input
        .as_bytes()
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"/mcp:"))
}

/// Parses `/mcp:<server>:<name> [rest]` into `(server, name, rest)`.
pub fn parse_mcp_prompt_command(input: &str) -> Option<(&str, &str, &str)> {
    let input = input.trim();
    if !has_mcp_prompt_prefix(input) {
        return None;
    }
    let after = &input[5..];
    let (command, rest) = match after.find(char::is_whitespace) {
        Some(index) => (&after[..index], after[index..].trim()),
        None => (after, ""),
    };
    let (server, name) = command.split_once(':')?;
    if !mcp_prompt_component_valid(server) || !mcp_prompt_component_valid(name) {
        return None;
    }
    Some((server, name, rest))
}

/// Result of an in-page "Test connection" request.
#[derive(Debug, Clone)]
pub enum ConnectionTest {
    Pending,
    Success(String),
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// A task-list entry shown in the panel (built-in agent `update_todo` or ACP `plan`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug)]
pub enum ChatEditorPurpose {
    Attach,
    Apply {
        code: String,
    },
    /// Selection context-menu quick action: attach the selection and immediately send `prompt`.
    QuickAction {
        prompt: String,
    },
}

/// Experimental ACP compaction status/summary shown as a small session card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpCompactionState {
    pub compaction_id: String,
    pub status: String,
    pub summary: String,
    pub error: String,
}

/// Search state for the in-page picker over ACP `session/list` results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpSessionPickerState {
    pub query: String,
}

/// Searchable picker for an ACP select config option with many choices (for example an agent
/// advertising dozens of models).
#[derive(Debug, Clone, Default)]
pub struct AcpOptionPickerState {
    pub option: crate::acp::ConfigOption,
    pub query: String,
}

impl AcpOptionPickerState {
    /// Options matching the query by display name, raw value or description.
    pub fn filtered(&self) -> Vec<(usize, &crate::acp::ConfigValue)> {
        let query = self.query.trim().to_lowercase();
        self.option
            .options
            .iter()
            .enumerate()
            .filter(|(_, value)| {
                query.is_empty()
                    || value.name.to_lowercase().contains(&query)
                    || value.value.to_lowercase().contains(&query)
                    || value.description.to_lowercase().contains(&query)
            })
            .collect()
    }
}

/// Candidate model picker shown after fetching a provider's available models. The user
/// checks the models to keep instead of having every fetched model appended to the profile.
#[derive(Debug, Clone, Default)]
pub struct ModelPickerState {
    pub profile_id: String,
    pub provider_name: String,
    /// Models returned by the provider, in provider order, with metadata.
    pub available: Vec<llm::ModelInfo>,
    /// Checked model ids.
    pub selected: HashSet<String>,
    /// Case-insensitive search filter over `available`.
    pub query: String,
}

impl ModelPickerState {
    pub fn filtered(&self) -> Vec<(usize, &str)> {
        let query = self.query.trim().to_lowercase();
        self.available
            .iter()
            .enumerate()
            .filter(|(_, model)| query.is_empty() || model.id.to_lowercase().contains(&query))
            .map(|(idx, model)| (idx, model.id.as_str()))
            .collect()
    }

    pub fn selected_count(&self) -> usize {
        self.available
            .iter()
            .filter(|model| self.selected.contains(model.id.as_str()))
            .count()
    }

    pub fn all_selected(&self) -> bool {
        !self.available.is_empty()
            && self
                .available
                .iter()
                .all(|model| self.selected.contains(model.id.as_str()))
    }
}

/// One follow-up message queued while an ACP turn is running.
#[derive(Debug, Clone)]
pub struct AcpQueuedMessage {
    pub id: u64,
    pub text: String,
    pub context: Vec<ContextItem>,
    pub images: Vec<crate::chat::image::ImageAttachment>,
    /// True after Stop/error: the message is kept but waits for an explicit Send now.
    pub paused: bool,
}

/// Plugin-initiated delegated ACP task shown in the transcript card.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DelegatedAcpTask {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub task: String,
    /// `running` / `done` / `error` / `cancelled`.
    #[serde(default)]
    pub status: String,
    /// Accumulated assistant output (also used as the final result for tool calls).
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub error: Option<String>,
    /// Accumulated agent thought output from `agent_thought_chunk`.
    #[serde(default)]
    pub thought: String,
    /// Tool call/result, plan and notice summary lines for the expanded detail view.
    #[serde(default)]
    pub steps: Vec<String>,
    /// Whether the task detail section is expanded.
    #[serde(default)]
    pub expanded: bool,
    /// ACP preset used for this delegated task (for resume/retry after restart).
    #[serde(default)]
    pub preset: Option<String>,
    /// External ACP session id created for this task (for resume after restart).
    #[serde(default)]
    pub session_id: Option<String>,
    /// Original full task prompt used to retry/resume a delegated task.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Images produced by the delegated agent during the task.
    #[serde(default)]
    pub images: Vec<crate::chat::image::ImageAttachment>,
}

/// Prepared default-agent turn waiting for a routing suggestion decision.
#[derive(Debug, Clone)]
pub struct PendingRoute {
    pub seq: u64,
    pub expanded: String,
    pub context: Vec<crate::chat::session::ContextItem>,
    pub turn_target: Option<crate::chat::session::ApplyTarget>,
    pub suggestion: Option<crate::chat::routing::RouteSuggestion>,
    /// True while an asynchronous decision-model request is in flight.
    pub evaluating: bool,
}

/// Runtime handle for an in-flight delegated ACP task (connection and protocol state).
#[derive(Debug)]
pub struct DelegatedAcpHandle {
    pub task_id: u64,
    pub conn: Arc<crate::acp::Connection>,
    pub owner: u64,
    pub session_id: Option<String>,
    /// Parent tool call id when started from the `delegate_to_acp` tool; `None` for routed turns.
    pub call_id: Option<String>,
    pub parent_seq: u64,
}

/// Bridge between the Engine tool loop and an in-flight rig-agent worker batch.
pub struct RigTurnState {
    /// Tool call ids in the current rig batch whose results have not been returned yet.
    pub pending_calls: HashSet<String>,
    /// Channel back to the rig worker waiting for this batch's tool results.
    pub tool_tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
}

/// Per-tab runtime state (everything except the shared conversation store and global UI/workspace
/// state). `ChatRuntime` derefs to this struct, so existing field access keeps working.
pub struct TabState {
    pub dirty_full: bool,
    pub dirty_stream: bool,
    pub flush_at: Option<Instant>,
    pub stream_seq: u64,
    /// Model name used for the in-flight chat/agent stream (for per-message cost).
    pub stream_model: Option<String>,
    pub next_seq: u64,
    /// Reasoning API value selected in the composer for the active model (None = default).
    pub reasoning_effort: Option<String>,
    /// True while an export write/keep request is in flight.
    pub export_pending: bool,
    /// Monotonic id for background auto-title requests.
    pub title_generation: u64,
    /// Pending LSP lookup for `@symbol:` mentions in the next user turn.
    pub symbol_lookup: Option<PendingSymbolLookup>,
    /// Pending embedding retrieval for `@codebase` mentions in the next user turn.
    pub codebase_lookup: Option<PendingCodebaseLookup>,
    /// Pending `/mcp:` prompt rendering request.
    pub mcp_prompt_lookup: Option<PendingMcpPrompt>,
    /// True while a next-edit prediction request is running.
    pub next_edit_pending: bool,
    /// Winc terminal id opened from the chat composer (for live `@terminal` context).
    pub winc_terminal_id: Option<u64>,
    /// Background terminals started by `run_background_command`: `(terminal id, command)`.
    pub background_terminals: Vec<(u64, String)>,
    /// Exit labels for background terminals reported by `winc/terminalExited`.
    pub background_terminal_exits: HashMap<u64, String>,
    pub apply_targets: HashMap<(u64, usize), ApplyTarget>,
    pub pending_apply_target: Option<ApplyTarget>,
    pub task: Option<JoinHandle<()>>,

    // Agent state
    pub work_mode: WorkMode,
    pub agent_turn_active: bool,
    pub pending_tool_calls: VecDeque<ToolCall>,
    /// Call ids of parallel read-only tool workers currently in flight.
    pub agent_in_flight: HashSet<String>,
    pub pending_approval: Option<PendingApproval>,
    /// Plan awaiting user approval (`exit_plan_mode`) in Plan mode.
    pub pending_plan_review: Option<PendingPlanReview>,
    /// Active rig-agent tool batch bridge (None for ACP turns).
    pub rig_turn: Option<RigTurnState>,
    /// Keys of tool-call cards whose full arguments/results are expanded in the chat view.
    pub tool_details_open: HashSet<String>,
    /// Streaming model reasoning for the active default-agent/chat turn.
    pub stream_thought: String,
    /// Start time of the current turn (for elapsed work duration display).
    pub turn_started_at: Option<Instant>,
    /// Start time of the current rig tool batch (for group elapsed duration display).
    pub tool_batch_started_at: Option<Instant>,
    /// Abort handles of detached tool tasks so Stop cancels them as well.
    pub tool_abort_handles: Vec<tokio::task::AbortHandle>,
    /// Tools the user chose to always allow for this conversation/panel session.
    pub agent_always_allow: HashSet<String>,
    pub edited_paths: Vec<EditedFile>,
    pub turn_context: Vec<ContextItem>,
    pub turn_expanded: String,
    /// Task list for the current conversation (from `update_todo` or ACP `plan`).
    pub todo_items: Vec<TodoItem>,
    /// ACP `plan_update` entries by plan id, flattened into `todo_items`.
    pub acp_plans: Vec<(String, Vec<(String, String)>)>,
    /// Latest experimental ACP context compaction state.
    pub acp_compaction: Option<AcpCompactionState>,
    /// Prewarm sequence currently trying a deferred `session/load` fallback.
    pub acp_deferred_load_seq: Option<u64>,

    // ACP backend state
    pub acp: Option<AcpRuntime>,
    pub acp_permissions: Vec<AcpPermission>,
    /// Remembered ACP config option changes queued after loading/resuming/forking a session.
    pub acp_pref_queue: Vec<(String, Value)>,
    /// True while confirming that closing the active tab discards running work.
    pub close_confirm: bool,
    /// Last ACP session snapshot kept across an unexpected agent exit.
    pub acp_resume_candidate: Option<AcpResumeCandidate>,
    /// Prompt blocks of the in-flight ACP turn, kept for automatic retry after sign-in.
    pub acp_prompt_blocks: Option<Vec<Value>>,
    /// Prompt blocks of the last ACP turn that failed with an authentication error.
    pub acp_auth_retry: Option<Vec<Value>>,
    /// Sequence id of an in-flight ACP prewarm/session setup (no prompt yet).
    pub acp_prewarm_seq: Option<u64>,
    /// Prompt waiting for the in-flight ACP session setup to finish.
    pub acp_pending_prompt: Option<(u64, Vec<Value>)>,
    /// True while an ACP `session/prompt` request is awaiting `PromptDone`.
    pub acp_prompt_in_flight: bool,
    /// Sequence id of the ACP prompt currently in flight.
    pub acp_prompt_seq: u64,
    /// Time the user last pressed Stop for an ACP turn.
    pub acp_stop_sent_at: Option<Instant>,
    /// Deadline after which a stuck ACP turn is force-restarted.
    pub acp_stop_deadline: Option<Instant>,
    /// Winc terminal id opened for a terminal-based ACP sign-in method.
    pub acp_auth_terminal: Option<u64>,
    /// Follow-up messages queued while an ACP turn is running.
    pub acp_queue: Vec<AcpQueuedMessage>,
    pub acp_queue_next_id: u64,
    /// Queued message to send once the current ACP turn has been cancelled.
    pub acp_send_after_stop: Option<u64>,
    /// Child sessions started by the active ACP agent.
    pub acp_subagents: Vec<AcpSubagent>,
    /// Index of the subagent whose log is expanded inline, if any.
    pub acp_subagent_open: Option<usize>,
    /// Cached `auth/status` display text for the active ACP agent.
    pub acp_auth_status_text: Option<String>,
    /// Cached `quota/status` display text for the active ACP agent.
    pub acp_quota_status_text: Option<String>,
    /// Cached `providers/list` response for provider configuration actions.
    pub acp_providers_json: Option<serde_json::Value>,
    /// Whether `session/list` includes archived ACP sessions.
    pub acp_include_archived_sessions: bool,
    /// Pending state for multi-step ACP menu actions (provider config, pickers).
    pub acp_menu_state: Option<serde_json::Value>,
    /// Delegated ACP tasks initiated by this tab (tool calls or routing).
    pub delegated_acp: Vec<DelegatedAcpTask>,
    /// Runtime handles for in-flight delegated ACP tasks.
    pub delegated_acp_handles: Vec<DelegatedAcpHandle>,
    /// All connected MCP tools before per-tool filtering (for settings UI).
    pub mcp_all_tools: Vec<crate::mcp::McpTool>,
    /// Default-agent subagent task cards for this tab.
    pub subagent_tasks: Vec<SubagentTask>,
    /// Runtime handles for in-flight default-agent subagent tasks.
    pub subagent_handles: Vec<SubagentHandle>,
    /// Monotonic id for default-agent subagent task cards.
    pub next_subagent_id: u64,
    /// Default-agent turn paused for a routing suggestion card.
    pub pending_route: Option<PendingRoute>,
    /// Generation for asynchronous routing decisions.
    pub route_seq: u64,
}

impl Default for TabState {
    fn default() -> Self {
        Self {
            dirty_full: false,
            dirty_stream: false,
            flush_at: None,
            stream_seq: 0,
            stream_model: None,
            next_seq: 1,
            reasoning_effort: None,
            export_pending: false,
            title_generation: 0,
            symbol_lookup: None,
            codebase_lookup: None,
            mcp_prompt_lookup: None,
            next_edit_pending: false,
            winc_terminal_id: None,
            background_terminals: Vec::new(),
            background_terminal_exits: HashMap::new(),
            apply_targets: HashMap::new(),
            pending_apply_target: None,
            task: None,
            work_mode: WorkMode::Chat,
            agent_turn_active: false,
            pending_tool_calls: VecDeque::new(),
            agent_in_flight: HashSet::new(),
            pending_approval: None,
            pending_plan_review: None,
            rig_turn: None,
            tool_details_open: HashSet::new(),
            stream_thought: String::new(),
            turn_started_at: None,
            tool_batch_started_at: None,
            tool_abort_handles: Vec::new(),
            agent_always_allow: HashSet::new(),
            edited_paths: Vec::new(),
            turn_context: Vec::new(),
            turn_expanded: String::new(),
            todo_items: Vec::new(),
            acp_plans: Vec::new(),
            acp_compaction: None,
            acp_deferred_load_seq: None,
            acp: None,
            acp_permissions: Vec::new(),
            acp_pref_queue: Vec::new(),
            close_confirm: false,
            acp_resume_candidate: None,
            acp_prompt_blocks: None,
            acp_auth_retry: None,
            acp_prewarm_seq: None,
            acp_pending_prompt: None,
            acp_prompt_in_flight: false,
            acp_prompt_seq: 0,
            acp_stop_sent_at: None,
            acp_stop_deadline: None,
            acp_auth_terminal: None,
            acp_queue: Vec::new(),
            acp_queue_next_id: 0,
            acp_send_after_stop: None,
            acp_subagents: Vec::new(),
            acp_subagent_open: None,
            acp_auth_status_text: None,
            acp_quota_status_text: None,
            acp_providers_json: None,
            acp_include_archived_sessions: false,
            acp_menu_state: None,
            delegated_acp: Vec::new(),
            delegated_acp_handles: Vec::new(),
            mcp_all_tools: Vec::new(),
            subagent_tasks: Vec::new(),
            subagent_handles: Vec::new(),
            next_subagent_id: 0,
            pending_route: None,
            route_seq: 0,
        }
    }
}

impl TabState {
    /// Convenience check for the agent family (Agent, Plan and Goal).
    pub fn is_agent_mode(&self) -> bool {
        self.work_mode.is_agent()
    }

    /// Aborts detached tool tasks belonging to this tab.
    pub fn abort_detached_tools(&mut self) {
        for handle in self.tool_abort_handles.drain(..) {
            handle.abort();
        }
    }

    /// Clears fields shared by default and ACP turns (streaming turn/tool/approval state).
    pub fn clear_turn_state(&mut self) {
        self.agent_turn_active = false;
        self.pending_tool_calls.clear();
        self.agent_in_flight.clear();
        self.abort_detached_tools();
        self.subagent_handles.clear();
        self.pending_approval = None;
        self.pending_plan_review = None;
        self.rig_turn = None;
        self.stream_thought.clear();
        self.turn_started_at = None;
        self.tool_batch_started_at = None;
        self.acp_permissions.clear();
        self.acp_pref_queue.clear();
        self.pending_apply_target = None;
        self.pending_route = None;
    }

    /// Clears ACP prompt/session-setup bookkeeping kept across turns.
    pub fn clear_acp_prompt_state(&mut self) {
        self.acp_prompt_blocks = None;
        self.acp_auth_retry = None;
        self.acp_prewarm_seq = None;
        self.acp_pending_prompt = None;
        self.acp_prompt_in_flight = false;
        self.acp_stop_sent_at = None;
        self.acp_stop_deadline = None;
        self.acp_pref_queue.clear();
    }

    /// Clears ACP session-scoped transcript cards and resume/session UI state.
    pub fn clear_acp_session_state(&mut self) {
        self.todo_items.clear();
        self.acp_plans.clear();
        self.acp_compaction = None;
        self.acp_deferred_load_seq = None;
        self.acp_resume_candidate = None;
        self.acp_subagents.clear();
        self.acp_subagent_open = None;
    }
}

/// Page tabs in the in-page settings view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Model,
    Completion,
    Agent,
    Diagnostics,
}

impl SettingsTab {
    pub const ALL: [Self; 4] = [Self::Model, Self::Completion, Self::Agent, Self::Diagnostics];

    pub fn index(self) -> usize {
        match self {
            Self::Model => 0,
            Self::Completion => 1,
            Self::Agent => 2,
            Self::Diagnostics => 3,
        }
    }

    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    pub fn is_diagnostics(self) -> bool {
        self == Self::Diagnostics
    }
}

pub struct ChatRuntime {
    pub session: ChatSession,
    pub open: bool,
    pub history_mode: bool,
    pub settings_mode: bool,
    pub settings_draft: crate::chat::panel_settings::SettingsDraft,
    /// Active category tab in the in-page settings view.
    pub settings_tab: SettingsTab,
    /// Cached log file tail shown in the settings Logs tab.
    pub log_view: Option<String>,
    /// Fetched model candidate picker open over the settings view.
    pub model_picker: Option<ModelPickerState>,
    /// Searchable picker for an ACP config option with many choices (composer popup).
    pub acp_option_picker: Option<AcpOptionPickerState>,
    /// Searchable picker for stored ACP sessions shown over the chat panel.
    pub acp_session_picker: Option<AcpSessionPickerState>,
    /// Profile id of an in-flight "fetch available models" request.
    pub pending_models_profile: Option<String>,
    pub connection_test: Option<ConnectionTest>,
    pub connection_test_seq: u64,
    /// MCP tools discovered from workspace `.winc-complete/mcp.json` / `.mcp.json`.
    pub mcp_tools: Vec<crate::mcp::McpTool>,
    /// MCP prompt templates advertised by connected servers (server name, prompt).
    pub mcp_prompts: Vec<(String, crate::mcp::McpPrompt)>,
    pub mcp_connections: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)>,
    /// All configured MCP servers from the workspace config (including failed/disabled ones).
    pub mcp_configs: Vec<crate::mcp::McpServerConfig>,
    /// Servers that failed to connect in the last refresh (`name`, error).
    pub mcp_failed: Vec<(String, String)>,
    /// Names of MCP servers switched off in the MCP settings section.
    pub mcp_disabled: Vec<String>,
    pub mcp_generation: u64,
    /// True when the last `refresh_mcp` was requested by the user (show completion notice).
    pub mcp_refresh_notice: bool,
    /// Next connection id assigned to a spawned ACP agent process (shared across tabs).
    pub next_acp_conn_id: u64,
    /// Next id assigned to a plugin-initiated delegated ACP task (shared across tabs).
    pub next_delegated_acp_id: u64,
    /// Last UI action id/time for duplicate click suppression (shared across tabs).
    pub last_action: Option<(String, Instant)>,
    pub tab: TabState,
}

impl Default for ChatRuntime {
    fn default() -> Self {
        Self {
            session: ChatSession::default(),
            open: false,
            history_mode: false,
            settings_mode: false,
            settings_draft: crate::chat::panel_settings::SettingsDraft::from_config(
                &crate::config::PluginConfig::default(),
            ),
            settings_tab: SettingsTab::default(),
            log_view: None,
            model_picker: None,
            acp_option_picker: None,
            acp_session_picker: None,
            pending_models_profile: None,
            connection_test: None,
            connection_test_seq: 0,
            mcp_tools: Vec::new(),
            mcp_prompts: Vec::new(),
            mcp_connections: Vec::new(),
            mcp_configs: Vec::new(),
            mcp_failed: Vec::new(),
            mcp_disabled: Vec::new(),
            mcp_generation: 0,
            mcp_refresh_notice: false,
            next_acp_conn_id: 0,
            next_delegated_acp_id: 0,
            last_action: None,
            tab: TabState::default(),
        }
    }
}

impl std::ops::Deref for ChatRuntime {
    type Target = TabState;

    fn deref(&self) -> &Self::Target {
        &self.tab
    }
}

impl std::ops::DerefMut for ChatRuntime {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.tab
    }
}

pub const CHAT_FLUSH_INTERVAL: Duration = Duration::from_millis(70);
pub const MAX_BACKGROUND_TERMINALS: usize = 8;

impl ChatRuntime {
    /// True while any ACP subagent child session is still active.
    pub fn subagents_active(&self) -> bool {
        self.acp_subagents.iter().any(AcpSubagent::active)
    }

    /// Records a background terminal, keeping only the most recent entries.
    pub fn track_background_terminal(&mut self, id: u64, command: &str) {
        self.background_terminal_exits.remove(&id);
        self.background_terminals.push((id, command.to_owned()));
        if self.background_terminals.len() > MAX_BACKGROUND_TERMINALS {
            let excess = self.background_terminals.len() - MAX_BACKGROUND_TERMINALS;
            self.background_terminals.drain(..excess);
        }
    }

    /// Most recently started background terminal id.
    pub fn latest_background_terminal(&self) -> Option<u64> {
        self.background_terminals.last().map(|(id, _)| *id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_merges_messages_thoughts_tools_and_directed_updates() {
        let mut sub = AcpSubagent::default();
        sub.push_message(Some("m1".into()), "hello");
        sub.push_message(Some("m1".into()), " world");
        assert_eq!(
            sub.entries,
            vec![AcpSubagentEntry::Message {
                id: Some("m1".into()),
                text: "hello world".into()
            }]
        );
        sub.push_thought(Some("t1".into()), "think");
        sub.push_thought(Some("t1".into()), " more");
        assert_eq!(
            sub.entries.last(),
            Some(&AcpSubagentEntry::Thought {
                id: Some("t1".into()),
                text: "think more".into()
            })
        );
        sub.push_tool(&crate::acp::ToolReport {
            id: "tool-1".into(),
            title: Some("Read".into()),
            status: Some("in_progress".into()),
            ..Default::default()
        });
        sub.push_tool(&crate::acp::ToolReport {
            id: "tool-1".into(),
            title: Some("Read".into()),
            status: Some("completed".into()),
            ..Default::default()
        });
        assert!(
            sub.entries.iter().any(|entry| matches!(
                entry,
                AcpSubagentEntry::Tool { status, .. } if status == "completed"
            )),
            "{:?}",
            sub.entries
        );
        assert!(!sub.entries.iter().any(|entry| matches!(
            entry,
            AcpSubagentEntry::Tool { status, .. } if status == "in_progress"
        )));
        sub.push_directed("a1", "part", false, true);
        sub.push_directed("a1", " two", true, true);
        assert_eq!(
            sub.entries.last(),
            Some(&AcpSubagentEntry::Answer {
                id: "a1".into(),
                text: "part two".into()
            })
        );
    }

    #[test]
    fn subagents_active_detects_running_children() {
        let mut runtime = ChatRuntime::default();
        assert!(!runtime.subagents_active());
        runtime.acp_subagents.push(AcpSubagent {
            status: "completed".into(),
            ..Default::default()
        });
        assert!(!runtime.subagents_active());
        runtime.acp_subagents.push(AcpSubagent {
            status: "in_progress".into(),
            ..Default::default()
        });
        assert!(runtime.subagents_active());
        runtime.acp_subagents[1].status = "cancelled".into();
        assert!(!runtime.subagents_active());
        runtime.acp_subagents[1].status = "pending".into();
        assert!(runtime.subagents_active());
    }

    #[test]
    fn image_only_user_turn_builds_multimodal_message() {
        let dir = std::env::temp_dir().join(format!("winc_img_only_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("only.png");
        std::fs::write(&png, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
        let mut session = session::ChatSession::load(dir.join("history.json"));
        session.current_mut().messages.clear();
        session
            .attach_image(crate::chat::image::ImageAttachment::from_path(&png).unwrap())
            .unwrap();
        let turn = session.prepare_user_turn_raw("").expect("image-only turn allowed");
        assert_eq!(turn.0, "");
        assert!(session.attached_images.is_empty());
        let wire = session.current().messages.last().unwrap().to_wire();
        let parts = wire["content"].as_array().expect("content parts");
        assert_eq!(parts.len(), 1, "{wire}");
        assert_eq!(parts[0]["type"], "image_url");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
