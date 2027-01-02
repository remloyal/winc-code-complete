mod completion;
mod editor;
mod lifecycle;
mod lsp;
mod rpc;
mod status;
mod tabs;
mod workspace;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::autocomplete::cache::CompletionCache;
use crate::autocomplete::classify::{is_fast_trigger, is_lsp_yield_trigger, TriggerPacing};
use crate::autocomplete::context::extract_fim_context;
use crate::autocomplete::crossfile::ContextEngine;
use crate::autocomplete::generate::{FimClient, FimError, FimRequest, TokenUsage};
use crate::autocomplete::lsp_context::{
    file_uri_from_path, find_lsp_query_symbol, format_display_path, parse_lsp_diagnostics,
    parse_lsp_hover_text, parse_lsp_locations, to_lsp_position, LspDefinitionEntry, LspEncoding,
};
use crate::autocomplete::postprocess::{
    advance_position, clean_completion, clean_final_completion, normalize_lf,
};
use crate::autocomplete::WorkerEvent;
use crate::chat::page;
use crate::chat::panel_settings::SavedPanelSettings;
use crate::config::{apply_autocomplete_role, ConfigIssue, PluginConfig, Provider};
use crate::i18n::UiLocale;
use crate::privacy::SensitiveMatcher;
use crate::rpc::{Position, RpcSender};
use crate::{log_debug, log_warn};

use super::documents::{parse_changes, DocumentStore};
use super::editor::{parse_selection_changed, CursorState};
use super::ghost::{ActiveGhost, GhostAdvance};
use super::status::{ErrorKind, ErrorState, STATUS_ID};

pub(in crate::host) const MIN_GHOST_PROTOCOL_REVISION: u64 = 47;
pub(in crate::host) const DEFAULT_MAX_GHOST_BYTES: usize = 16 << 10;
pub(in crate::host) const DEFAULT_MAX_GHOST_LINES: usize = 64;
/// Maximum age of an unanswered JSON-RPC request before it is dropped from `pending`.
pub(in crate::host) const PENDING_RPC_TTL: Duration = Duration::from_secs(10);
/// Cooldown after transient API/network errors before auto-triggers retry.
pub(in crate::host) const TRANSIENT_ERROR_COOLDOWN: Duration = Duration::from_secs(15);
/// Minimum interval between opportunistic `winc/getSecret` re-checks while the key is missing.
pub(in crate::host) const API_KEY_RECHECK_COOLDOWN: Duration = Duration::from_secs(2);
/// Background poll interval / tick count so saving a secret in Settings is picked up even
/// when Winc does not emit `winc/settingsChanged` for secret-only saves.
pub(in crate::host) const API_KEY_POLL_INTERVAL: Duration = Duration::from_secs(5);
pub(in crate::host) const API_KEY_POLL_MAX_TICKS: u8 = 60;

#[derive(Debug, Clone)]
pub(in crate::host) struct Capabilities {
    pub(in crate::host) ghost_supported: bool,
    /// Real Winc 0.4.0 (protocol revision 47) has no `winc/showPage` request yet.
    pub(in crate::host) show_page_supported: bool,
    /// Winc supports `winc/putImage`, `image`/`svg` nodes and image input (`revision >= 37`).
    pub(in crate::host) images_supported: bool,
    pub(in crate::host) max_ghost_bytes: usize,
    pub(in crate::host) max_ghost_lines: usize,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            ghost_supported: false,
            show_page_supported: false,
            images_supported: false,
            max_ghost_bytes: DEFAULT_MAX_GHOST_BYTES,
            max_ghost_lines: DEFAULT_MAX_GHOST_LINES,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::host) struct PendingTrigger {
    pub(in crate::host) document: u64,
    pub(in crate::host) revision: u64,
    pub(in crate::host) position: Position,
    pub(in crate::host) manual: bool,
    pub(in crate::host) deadline: Instant,
}

#[derive(Debug)]
pub(in crate::host) struct PendingRpcEntry {
    pub(in crate::host) sent_at: Instant,
    pub(in crate::host) tab_id: u64,
    pub(in crate::host) request: PendingRpcRequest,
}

/// An open (inactive) session tab. The active tab lives in `Engine::chat`; its session UI state
/// lives in `ChatRuntime::session` and its per-tab state in `ChatRuntime::tab`.
pub(crate) struct OpenTab {
    pub id: u64,
    pub conversation_id: u64,
    pub tab: crate::chat::TabState,
    pub ui: crate::chat::session::SessionUiState,
}

/// One file staged by a multi-file `apply_patch` call.
#[derive(Debug, Clone)]
pub(crate) struct StagedPatchWrite {
    pub abs_path: String,
    pub display_path: String,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub(in crate::host) enum PendingRpcRequest {
    GetSecret {
        provider: Provider,
        notify_if_missing: bool,
        retry_trigger: Option<PendingTrigger>,
    },
    ResyncEditor,
    LspServers {
        document: u64,
    },
    LspLookup {
        document: u64,
        revision: u64,
        method: String,
        symbol: String,
    },
    LspDiagnostics {
        document: u64,
    },
    /// Request whose reply is not needed (e.g. `winc/watchFiles`).
    Ignore,
    /// Secret lookup for a rig-agent default turn.
    RigGetSecret {
        seq: u64,
        cfg: crate::chat::llm::ChatModelConfig,
        messages: Vec<crate::chat::session::ChatMessage>,
        tools: Option<Value>,
    },
    /// Secret lookup for the in-page connection test (uses the settings draft config).
    ChatTestGetSecret {
        seq: u64,
        cfg: crate::chat::llm::ChatModelConfig,
    },
    /// Secret lookup for background conversation title generation.
    ChatTitleGetSecret {
        conversation_id: u64,
        generation: u64,
        old_title: String,
        cfg: crate::chat::llm::ChatModelConfig,
        messages: Vec<crate::chat::session::ChatMessage>,
    },
    /// Secret lookup for the optional routing decision model.
    RouteDecisionGetSecret {
        seq: u64,
        cfg: crate::chat::llm::ChatModelConfig,
        messages: Vec<crate::chat::session::ChatMessage>,
    },
    /// Secret lookup for fetching a provider profile's model list (settings draft config).
    ChatProfileModelsGetSecret {
        profile_id: String,
        cfg: crate::config::PluginConfig,
    },
    ChatGetEditor {
        purpose: crate::chat::ChatEditorPurpose,
    },
    ChatApplyEdit,
    /// `winc/showPage` reply: on failure surface the reason in the panel instead of ignoring it.
    ChatShowPage,
    ChatRename {
        id: u64,
    },
    /// `winc/showPick` reply for choosing an ACP authentication method.
    ChatPickAuthMethod {
        methods: Vec<crate::acp::AuthMethod>,
    },
    /// `winc/showPick` reply for choosing the ACP preset of the current conversation.
    ChatPickAcpAgent {
        presets: Vec<String>,
    },
    /// `winc/showPick` reply for an ACP menu action (provider config, etc.).
    AcpMenuPick {
        purpose: String,
    },
    /// `winc/showInput` reply for an ACP menu action (provider config fields).
    AcpMenuInput {
        purpose: String,
    },
    /// `winc/openTerminal` reply for a terminal-based ACP sign-in method.
    AcpAuthTerminalOpen {
        method_id: String,
        name: String,
    },
    EditorCommand {
        seq: u64,
        call_id: String,
        command: String,
    },
    EditorKeys {
        seq: u64,
        call_id: String,
        keys: String,
    },
    NextEditGetSecret {
        cfg: crate::chat::llm::ChatModelConfig,
        document: u64,
        revision: u64,
        before: String,
    },
    /// `winc/chooseFile` reply for attach-image / import-history pickers.
    ChatChooseFile {
        purpose: ChatChooseFilePurpose,
    },
    /// Export: `winc/writeFile` reply, followed by `winc/keepChanges`.
    ChatExportWrite {
        abs_path: String,
        display_path: String,
    },
    /// Export: `winc/keepChanges` reply.
    ChatExportKeep {
        display_path: String,
    },
    /// `textDocument/documentSymbol` reply used to resolve `@symbol:` mentions.
    ChatResolveSymbols,
    AgentWrite {
        seq: u64,
        call_id: String,
        abs_path: String,
        display_path: String,
        tool: String,
        before: Option<String>,
        after: String,
    },
    /// Multi-file `apply_patch`: sequential `winc/writeFile` calls with one combined tool result.
    AgentPatchWrite {
        seq: u64,
        call_id: String,
        files: Vec<StagedPatchWrite>,
        index: usize,
        results: Vec<String>,
    },
    AgentRun {
        seq: u64,
        call_id: String,
        command: String,
    },
    AgentSubagentGetSecret {
        seq: u64,
        call_id: String,
        cfg: crate::chat::llm::ChatModelConfig,
        task: String,
        max_steps: usize,
    },
    AgentReview {
        keep: bool,
    },
    AgentHunkWrite {
        abs: String,
        prev_after: String,
        hunk_index: usize,
        prev_active: bool,
    },
    AgentRevertFile {
        abs: String,
        hunk_index: usize,
    },
    AgentSymbols {
        seq: u64,
        call_id: String,
    },
    AgentLsp {
        seq: u64,
        call_id: String,
        kind: AgentLspKind,
    },
    AgentDiff,
    /// `winc/openTerminal` reply for an agent-started background command.
    AgentBackgroundOpen {
        seq: u64,
        call_id: String,
        command: String,
    },
    /// `winc/terminalOutput` reply for `read_terminal_output`.
    AgentTerminalOutput {
        seq: u64,
        call_id: String,
        id: u64,
    },
    /// `winc/showTerminal` / `killTerminal` / `closeTerminal` reply for the chat card.
    BackgroundTerminalControl {
        id: u64,
        action: BackgroundTerminalAction,
    },
    /// `winc/openTerminal` reply storing the plugin-owned terminal id.
    TerminalOpen,
    /// `winc/listTerminals` reply used before polling `winc/terminalOutput`.
    TerminalList,
    /// `winc/terminalOutput` reply updating the terminal context buffer.
    TerminalOutput,
    /// `fs/write_text_file` request from an ACP agent; reply after `winc/writeFile`.
    AcpWrite {
        request_id: Value,
        conn: std::sync::Arc<crate::acp::Connection>,
        abs_path: String,
        display_path: String,
        before: Option<String>,
        after: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentLspKind {
    Diagnostics,
    References,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundTerminalAction {
    Show,
    Kill,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatChooseFilePurpose {
    Image,
    ImportHistory,
}

#[derive(Debug, Clone, Copy)]
pub(in crate::host) struct InFlight {
    pub(in crate::host) seq: u64,
}

#[derive(Debug, Default)]
pub(in crate::host) struct SessionStats {
    pub(in crate::host) requests: u64,
    pub(in crate::host) cache_served_local: u64,
    pub(in crate::host) prompt_tokens: u64,
    pub(in crate::host) completion_tokens: u64,
    pub(in crate::host) cache_hit_tokens: u64,
    pub(in crate::host) cache_miss_tokens: u64,
}

impl SessionStats {
    pub(in crate::host) fn record(&mut self, usage: &TokenUsage) {
        self.requests += 1;
        self.prompt_tokens += usage.prompt_tokens;
        self.completion_tokens += usage.completion_tokens;
        self.cache_hit_tokens += usage.cache_hit_tokens;
        self.cache_miss_tokens += usage.cache_miss_tokens;
    }
}

/// Persisted layout of open session tabs across plugin restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(in crate::host) struct StoredTabsState {
    #[serde(default)]
    pub(in crate::host) tabs: Vec<StoredTabState>,
    #[serde(default)]
    pub(in crate::host) active_tab_id: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(in crate::host) struct StoredTabState {
    pub(in crate::host) id: u64,
    pub(in crate::host) conversation_id: u64,
    #[serde(default, alias = "agent_mode")]
    pub(in crate::host) work_mode: crate::chat::WorkMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(in crate::host) draft: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::host) attached: Vec<StoredContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::host) attached_images: Vec<crate::chat::image::ImageAttachment>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(in crate::host) struct StoredContextItem {
    pub(in crate::host) label: String,
    pub(in crate::host) code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::host) target: Option<StoredApplyTarget>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(in crate::host) struct StoredApplyTarget {
    pub(in crate::host) document: u64,
    pub(in crate::host) start_line: usize,
    pub(in crate::host) start_column: usize,
    pub(in crate::host) end_line: usize,
    pub(in crate::host) end_column: usize,
}

impl StoredContextItem {
    pub(in crate::host) fn from_item(item: &crate::chat::session::ContextItem) -> Self {
        Self {
            label: item.label.clone(),
            code: item.code.clone(),
            target: item.target.map(|target| StoredApplyTarget {
                document: target.document,
                start_line: target.start.line,
                start_column: target.start.column,
                end_line: target.end.line,
                end_column: target.end.column,
            }),
        }
    }

    pub(in crate::host) fn into_item(self) -> crate::chat::session::ContextItem {
        crate::chat::session::ContextItem {
            label: self.label,
            code: self.code,
            target: self.target.map(|target| crate::chat::session::ApplyTarget {
                document: target.document,
                start: Position {
                    line: target.start_line,
                    column: target.start_column,
                },
                end: Position {
                    line: target.end_line,
                    column: target.end_column,
                },
            }),
        }
    }
}

pub struct Engine {
    pub(in crate::host) rpc: RpcSender,
    pub(in crate::host) worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    pub(in crate::host) fim: FimClient,

    pub(in crate::host) capabilities: Capabilities,
    pub(in crate::host) locale: UiLocale,
    pub(in crate::host) workspace_root: Option<PathBuf>,
    /// Extra local workspace folders reported by Winc (`folders` / `winc/foldersChanged`).
    pub(in crate::host) workspace_folders: Vec<PathBuf>,
    pub(in crate::host) docs: DocumentStore,
    pub(in crate::host) cursor: Option<CursorState>,
    pub(in crate::host) lsp: HashMap<u64, Option<LspEncoding>>,
    pub(in crate::host) sensitive: SensitiveMatcher,
    pub(in crate::host) context: ContextEngine,
    pub(in crate::host) cache: CompletionCache,

    pub(in crate::host) config: PluginConfig,
    pub(in crate::host) raw_settings: Value,
    /// In-page chat settings overrides (stored in the plugin's user data directory).
    pub(in crate::host) panel_settings: Option<SavedPanelSettings>,
    pub(in crate::host) api_key_setting: Option<String>,
    pub(in crate::host) api_key: Option<String>,
    pub(in crate::host) api_key_loaded: bool,
    pub(in crate::host) api_key_provider: Option<Provider>,
    pub(in crate::host) api_key_recheck_at: Option<Instant>,
    pub(in crate::host) missing_key_poll: Option<(Instant, u8)>,

    pub(in crate::host) active_ghost: Option<ActiveGhost>,
    /// Ghost text accepted by Winc: `(document, position, text)`. Used to avoid immediately
    /// re-triggering a completion for the insertion of the accepted suggestion itself.
    pub(in crate::host) just_accepted: Option<(u64, Position, String)>,
    pub(in crate::host) pending_trigger: Option<PendingTrigger>,
    pub(in crate::host) awaiting_selection_for: Option<(u64, u64)>,
    pub(in crate::host) in_flight_seq: u64,
    pub(in crate::host) in_flight: Option<InFlight>,
    pub(in crate::host) in_flight_task: Option<JoinHandle<()>>,

    pub(in crate::host) paused: bool,
    pub(in crate::host) last_error: Option<ErrorState>,
    pub(in crate::host) stats: SessionStats,

    pub(in crate::host) pending: HashMap<u64, PendingRpcEntry>,
    pub(in crate::host) next_rpc_id: u64,

    pub(in crate::host) chat: crate::chat::ChatRuntime,
    /// Inactive open session tabs (the active tab is `chat`).
    pub(in crate::host) tabs: Vec<OpenTab>,
    /// Display order of all open tab ids (including the active tab).
    pub(in crate::host) tab_order: Vec<u64>,
    pub(in crate::host) active_tab_id: u64,
    pub(in crate::host) next_tab_id: u64,
    /// True while dispatching a background tab's async event so UI output stays suppressed.
    pub(in crate::host) background_dispatch: bool,
    pub(in crate::host) chat_client: Option<crate::chat::llm::ChatClient>,
    pub(in crate::host) terminal_history: crate::chat::context_extras::TerminalHistory,
    pub(in crate::host) embeddings_index: Option<std::sync::Arc<crate::autocomplete::embeddings::EmbeddingIndex>>,
    pub(in crate::host) embeddings_generation: u64,
    pub(in crate::host) ghost_candidates: Vec<String>,
    pub(in crate::host) ghost_candidate_index: usize,
    pub(in crate::host) terminal_poll_at: Option<Instant>,
    pub(in crate::host) mcp_poll_at: Option<Instant>,
    pub(in crate::host) pictures: crate::chat::pictures::PictureManager,
    pub(in crate::host) mcp_browser: crate::chat::mcp_browse::McpBrowserState,

    pub(in crate::host) exit: bool,
}

