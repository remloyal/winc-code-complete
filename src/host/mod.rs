//! Winc code-plugin protocol host and autocomplete state machine.
//!
//! Dispatches `winc/*` notifications and response messages, tracks open documents, the
//! caret, settings/secrets, schedules debounced FIM requests, and drives ghost text.

mod acp_panel;
pub mod chat_panel;
pub mod documents;
pub mod editor;
pub mod format;
pub mod ghost;
pub mod path_links;
pub mod status;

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

use documents::{parse_changes, DocumentStore};
use editor::{parse_selection_changed, CursorState};
use ghost::{ActiveGhost, GhostAdvance};
use status::{ErrorKind, ErrorState, STATUS_ID};

const MIN_GHOST_PROTOCOL_REVISION: u64 = 47;
const DEFAULT_MAX_GHOST_BYTES: usize = 16 << 10;
const DEFAULT_MAX_GHOST_LINES: usize = 64;
/// Maximum age of an unanswered JSON-RPC request before it is dropped from `pending`.
const PENDING_RPC_TTL: Duration = Duration::from_secs(10);
/// Cooldown after transient API/network errors before auto-triggers retry.
const TRANSIENT_ERROR_COOLDOWN: Duration = Duration::from_secs(15);
/// Minimum interval between opportunistic `winc/getSecret` re-checks while the key is missing.
const API_KEY_RECHECK_COOLDOWN: Duration = Duration::from_secs(2);
/// Background poll interval / tick count so saving a secret in Settings is picked up even
/// when Winc does not emit `winc/settingsChanged` for secret-only saves.
const API_KEY_POLL_INTERVAL: Duration = Duration::from_secs(5);
const API_KEY_POLL_MAX_TICKS: u8 = 60;

#[derive(Debug, Clone)]
struct Capabilities {
    ghost_supported: bool,
    /// Real Winc 0.4.0 (protocol revision 47) has no `winc/showPage` request yet.
    show_page_supported: bool,
    /// Winc supports `winc/putImage`, `image`/`svg` nodes and image input (`revision >= 37`).
    images_supported: bool,
    max_ghost_bytes: usize,
    max_ghost_lines: usize,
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
struct PendingTrigger {
    document: u64,
    revision: u64,
    position: Position,
    manual: bool,
    deadline: Instant,
}

#[derive(Debug)]
struct PendingRpcEntry {
    sent_at: Instant,
    tab_id: u64,
    request: PendingRpcRequest,
}

/// An open (inactive) session tab. The active tab lives in `Engine::chat`; its session UI state
/// lives in `ChatRuntime::session` and its per-tab state in `ChatRuntime::tab`.
pub(super) struct OpenTab {
    pub id: u64,
    pub conversation_id: u64,
    pub tab: crate::chat::TabState,
    pub ui: crate::chat::session::SessionUiState,
}

/// One file staged by a multi-file `apply_patch` call.
#[derive(Debug, Clone)]
pub(super) struct StagedPatchWrite {
    pub abs_path: String,
    pub display_path: String,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum PendingRpcRequest {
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
    ChatGetSecret {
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
    /// `winc/openTerminal` reply for a terminal-based ACP sign-in method.
    AcpAuthTerminalOpen {
        method_id: String,
        name: String,
    },
    EditorCommand {
        call_id: String,
        command: String,
    },
    EditorKeys {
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
        call_id: String,
        abs_path: String,
        display_path: String,
        tool: String,
        before: Option<String>,
        after: String,
    },
    /// Multi-file `apply_patch`: sequential `winc/writeFile` calls with one combined tool result.
    AgentPatchWrite {
        call_id: String,
        files: Vec<StagedPatchWrite>,
        index: usize,
        results: Vec<String>,
    },
    AgentRun {
        call_id: String,
        command: String,
    },
    AgentSubagentGetSecret {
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
        call_id: String,
    },
    AgentLsp {
        call_id: String,
        kind: AgentLspKind,
    },
    AgentDiff,
    /// `winc/openTerminal` reply for an agent-started background command.
    AgentBackgroundOpen {
        call_id: String,
        command: String,
    },
    /// `winc/terminalOutput` reply for `read_terminal_output`.
    AgentTerminalOutput {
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
pub(super) enum AgentLspKind {
    Diagnostics,
    References,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BackgroundTerminalAction {
    Show,
    Kill,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatChooseFilePurpose {
    Image,
    ImportHistory,
}

#[derive(Debug, Clone, Copy)]
struct InFlight {
    seq: u64,
}

#[derive(Debug, Default)]
struct SessionStats {
    requests: u64,
    cache_served_local: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    cache_hit_tokens: u64,
    cache_miss_tokens: u64,
}

impl SessionStats {
    fn record(&mut self, usage: &TokenUsage) {
        self.requests += 1;
        self.prompt_tokens += usage.prompt_tokens;
        self.completion_tokens += usage.completion_tokens;
        self.cache_hit_tokens += usage.cache_hit_tokens;
        self.cache_miss_tokens += usage.cache_miss_tokens;
    }
}

/// Persisted layout of open session tabs across plugin restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredTabsState {
    #[serde(default)]
    tabs: Vec<StoredTabState>,
    #[serde(default)]
    active_tab_id: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredTabState {
    id: u64,
    conversation_id: u64,
    #[serde(default)]
    agent_mode: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    draft: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attached: Vec<StoredContextItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attached_images: Vec<crate::chat::image::ImageAttachment>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredContextItem {
    label: String,
    code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<StoredApplyTarget>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredApplyTarget {
    document: u64,
    start_line: usize,
    start_column: usize,
    end_line: usize,
    end_column: usize,
}

impl StoredContextItem {
    fn from_item(item: &crate::chat::session::ContextItem) -> Self {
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

    fn into_item(self) -> crate::chat::session::ContextItem {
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
    rpc: RpcSender,
    worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    fim: FimClient,

    capabilities: Capabilities,
    locale: UiLocale,
    workspace_root: Option<PathBuf>,
    /// Extra local workspace folders reported by Winc (`folders` / `winc/foldersChanged`).
    workspace_folders: Vec<PathBuf>,
    docs: DocumentStore,
    cursor: Option<CursorState>,
    lsp: HashMap<u64, Option<LspEncoding>>,
    sensitive: SensitiveMatcher,
    context: ContextEngine,
    cache: CompletionCache,

    config: PluginConfig,
    raw_settings: Value,
    /// In-page chat settings overrides (stored in the plugin's user data directory).
    panel_settings: Option<SavedPanelSettings>,
    api_key_setting: Option<String>,
    api_key: Option<String>,
    api_key_loaded: bool,
    api_key_provider: Option<Provider>,
    api_key_recheck_at: Option<Instant>,
    missing_key_poll: Option<(Instant, u8)>,

    active_ghost: Option<ActiveGhost>,
    /// Ghost text accepted by Winc: `(document, position, text)`. Used to avoid immediately
    /// re-triggering a completion for the insertion of the accepted suggestion itself.
    just_accepted: Option<(u64, Position, String)>,
    pending_trigger: Option<PendingTrigger>,
    awaiting_selection_for: Option<(u64, u64)>,
    in_flight_seq: u64,
    in_flight: Option<InFlight>,
    in_flight_task: Option<JoinHandle<()>>,

    paused: bool,
    last_error: Option<ErrorState>,
    stats: SessionStats,

    pending: HashMap<u64, PendingRpcEntry>,
    next_rpc_id: u64,

    chat: crate::chat::ChatRuntime,
    /// Inactive open session tabs (the active tab is `chat`).
    tabs: Vec<OpenTab>,
    /// Display order of all open tab ids (including the active tab).
    tab_order: Vec<u64>,
    active_tab_id: u64,
    next_tab_id: u64,
    /// True while dispatching a background tab's async event so UI output stays suppressed.
    background_dispatch: bool,
    chat_client: Option<crate::chat::llm::ChatClient>,
    terminal_history: crate::chat::context_extras::TerminalHistory,
    embeddings_index: Option<std::sync::Arc<crate::autocomplete::embeddings::EmbeddingIndex>>,
    embeddings_generation: u64,
    ghost_candidates: Vec<String>,
    ghost_candidate_index: usize,
    terminal_poll_at: Option<Instant>,
    mcp_poll_at: Option<Instant>,
    pictures: crate::chat::pictures::PictureManager,

    exit: bool,
}

impl Engine {
    pub fn new(
        rpc: RpcSender,
        fim: FimClient,
        worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    ) -> Self {
        let mut engine = Self {
            rpc,
            worker_tx,
            fim,
            capabilities: Capabilities::default(),
            locale: UiLocale::En,
            workspace_root: None,
            workspace_folders: Vec::new(),
            docs: DocumentStore::default(),
            cursor: None,
            lsp: HashMap::new(),
            sensitive: SensitiveMatcher::new(),
            context: ContextEngine::new(),
            cache: CompletionCache::new(64),
            config: PluginConfig::default(),
            raw_settings: Value::Null,
            panel_settings: SavedPanelSettings::load(),
            api_key_setting: Provider::DeepSeek.api_key_secret_key().map(str::to_owned),
            api_key: None,
            api_key_loaded: false,
            api_key_provider: None,
            api_key_recheck_at: None,
            missing_key_poll: None,
            active_ghost: None,
            just_accepted: None,
            pending_trigger: None,
            awaiting_selection_for: None,
            in_flight_seq: 0,
            in_flight: None,
            in_flight_task: None,
            paused: false,
            last_error: None,
            stats: SessionStats::default(),
            pending: HashMap::new(),
            next_rpc_id: 0,
            chat: crate::chat::ChatRuntime::default(),
            tabs: Vec::new(),
            tab_order: vec![1],
            active_tab_id: 1,
            next_tab_id: 2,
            background_dispatch: false,
            chat_client: crate::chat::llm::ChatClient::new().ok(),
            terminal_history: crate::chat::context_extras::TerminalHistory::default(),
            embeddings_index: None,
            embeddings_generation: 0,
            ghost_candidates: Vec::new(),
            ghost_candidate_index: 0,
            terminal_poll_at: None,
            mcp_poll_at: None,
            pictures: crate::chat::pictures::PictureManager::default(),
            exit: false,
        };
        if let Some(saved) = &engine.panel_settings {
            engine.chat.mcp_disabled = saved.mcp_disabled.clone().unwrap_or_default();
        }
        engine.restore_tabs_state();
        engine
    }

    pub fn should_exit(&self) -> bool {
        self.exit
    }

    pub fn cancel_in_flight(&mut self) {
        self.in_flight_seq = self.in_flight_seq.wrapping_add(1);
        self.in_flight = None;
        if let Some(handle) = self.in_flight_task.take() {
            handle.abort();
        }
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.wrapping_add(1);
        id
    }

    /// Restores the saved open-tab layout after the plugin history has loaded. Tabs whose
    /// conversation no longer exists are dropped; an empty/invalid state keeps the default tab.
    fn restore_tabs_state(&mut self) {
        let path = crate::chat::session::tabs_state_path();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return;
        };
        let Ok(state) = serde_json::from_str::<StoredTabsState>(&text) else {
            log_warn!("ignoring invalid tab state file {}", path.display());
            return;
        };
        let mut valid: Vec<StoredTabState> = Vec::new();
        for tab in state.tabs {
            if tab.id == 0
                || valid
                    .iter()
                    .any(|existing| existing.id == tab.id || existing.conversation_id == tab.conversation_id)
            {
                continue;
            }
            if self
                .chat
                .session
                .conversations
                .iter()
                .any(|conversation| conversation.id == tab.conversation_id)
            {
                valid.push(tab);
            }
        }
        if valid.is_empty() {
            return;
        }
        let active_index = valid
            .iter()
            .position(|tab| tab.id == state.active_tab_id)
            .unwrap_or(valid.len() - 1);
        let active_id = valid[active_index].id;
        let active_conversation = valid[active_index].conversation_id;
        let active_mode = valid[active_index].agent_mode;
        let active_draft = valid[active_index].draft.clone();
        let active_attached = valid[active_index]
            .attached
            .iter()
            .cloned()
            .map(StoredContextItem::into_item)
            .collect();
        let active_images = valid[active_index].attached_images.clone();
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState {
                draft: active_draft,
                attached: active_attached,
                attached_images: active_images,
                ..Default::default()
            });
        if !self.chat.session.activate_conversation(active_conversation) {
            return;
        }
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.agent_mode = active_mode;
        self.active_tab_id = active_id;
        self.tab_order = valid.iter().map(|tab| tab.id).collect();
        self.tabs = valid
            .into_iter()
            .filter(|tab| tab.id != active_id)
            .map(|tab| OpenTab {
                id: tab.id,
                conversation_id: tab.conversation_id,
                tab: crate::chat::TabState {
                    agent_mode: tab.agent_mode,
                    ..Default::default()
                },
                ui: crate::chat::session::SessionUiState {
                    draft: tab.draft,
                    attached: tab
                        .attached
                        .into_iter()
                        .map(StoredContextItem::into_item)
                        .collect(),
                    attached_images: tab.attached_images,
                    ..Default::default()
                },
            })
            .collect();
        self.next_tab_id = self
            .tab_order
            .iter()
            .copied()
            .max()
            .unwrap_or(1)
            .wrapping_add(1)
            .max(2);
        log_debug!(
            "restored {} open tab(s), active={}",
            self.tab_order.len(),
            self.active_tab_id
        );
    }

    /// Persists the ordered open tabs, active tab and per-tab Chat/Agent mode.
    pub(super) fn save_tabs_state(&self) {
        let mut tabs = Vec::new();
        for id in &self.tab_order {
            if *id == self.active_tab_id {
                tabs.push(StoredTabState {
                    id: *id,
                    conversation_id: self.chat.session.active_conversation_id(),
                    agent_mode: self.chat.agent_mode,
                    draft: self.chat.session.draft.clone(),
                    attached: self
                        .chat
                        .session
                        .attached
                        .iter()
                        .map(StoredContextItem::from_item)
                        .collect(),
                    attached_images: self.chat.session.attached_images.clone(),
                });
            } else if let Some(tab) = self.tabs.iter().find(|tab| tab.id == *id) {
                tabs.push(StoredTabState {
                    id: tab.id,
                    conversation_id: tab.conversation_id,
                    agent_mode: tab.tab.agent_mode,
                    draft: tab.ui.draft.clone(),
                    attached: tab
                        .ui
                        .attached
                        .iter()
                        .map(StoredContextItem::from_item)
                        .collect(),
                    attached_images: tab.ui.attached_images.clone(),
                });
            }
        }
        if tabs.is_empty() {
            return;
        }
        let state = StoredTabsState {
            tabs,
            active_tab_id: self.active_tab_id,
        };
        let path = crate::chat::session::tabs_state_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_string(&state) {
            Ok(text) => {
                if let Err(err) = std::fs::write(&path, text) {
                    log_warn!("failed to save tab state {}: {}", path.display(), err);
                }
            }
            Err(err) => log_warn!("failed to serialize tab state: {}", err),
        }
    }

    fn conversation_title(&self, conversation_id: u64) -> String {
        self.chat
            .session
            .conversations
            .iter()
            .find(|conversation| conversation.id == conversation_id)
            .map(|conversation| conversation.title.clone())
            .unwrap_or_else(|| "New chat".to_owned())
    }

    fn capture_active_tab(&mut self) -> OpenTab {
        let id = self.active_tab_id;
        let conversation_id = self.chat.session.active_conversation_id();
        let ui = self.chat.session.take_ui_state();
        let tab = std::mem::take(&mut self.chat.tab);
        OpenTab {
            id,
            conversation_id,
            tab,
            ui,
        }
    }

    fn load_active_tab(&mut self, tab: OpenTab) {
        self.chat.tab = tab.tab;
        self.chat.session.apply_ui_state(tab.ui);
        if !self.chat.session.activate_conversation(tab.conversation_id) {
            if self.chat.session.conversations.is_empty() {
                self.chat.session.push_empty_conversation();
            }
            self.chat.session.active = self
                .chat
                .session
                .active
                .min(self.chat.session.conversations.len().saturating_sub(1));
        }
        self.active_tab_id = tab.id;
    }

    pub(super) fn tab_id_for_conversation(&self, conversation_id: u64) -> Option<u64> {
        if self.chat.session.active_conversation_id() == conversation_id {
            return Some(self.active_tab_id);
        }
        self.tabs
            .iter()
            .find(|tab| tab.conversation_id == conversation_id)
            .map(|tab| tab.id)
    }

    /// Finds the tab that owns a Winc terminal id (background command, terminal context or
    /// terminal-based ACP sign-in).
    fn tab_id_owning_terminal(&self, terminal_id: u64) -> Option<u64> {
        let owns = |tab: &crate::chat::TabState| {
            tab.winc_terminal_id == Some(terminal_id)
                || tab.acp_auth_terminal == Some(terminal_id)
                || tab
                    .background_terminals
                    .iter()
                    .any(|(id, _)| *id == terminal_id)
        };
        if owns(&self.chat.tab) {
            Some(self.active_tab_id)
        } else {
            self.tabs
                .iter()
                .find(|tab| owns(&tab.tab))
                .map(|tab| tab.id)
        }
    }

    /// Applies `winc/terminalExited` to the owning tab, including terminal ACP sign-in retry.
    pub(super) fn handle_winc_terminal_exited(
        &mut self,
        terminal_id: u64,
        code: Option<i64>,
        signal: Option<&str>,
    ) {
        if self.chat.winc_terminal_id == Some(terminal_id) {
            self.chat.winc_terminal_id = None;
            self.terminal_poll_at = None;
        }
        if self
            .chat
            .background_terminals
            .iter()
            .any(|(id, _)| *id == terminal_id)
        {
            let label = if let Some(code) = code {
                format!("exit {code}")
            } else if let Some(signal) = signal {
                format!("signal {signal}")
            } else {
                "exited".to_owned()
            };
            self.chat
                .background_terminal_exits
                .insert(terminal_id, label);
        }
        self.acp_terminal_exited(terminal_id, code, signal);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn current_tab_is_reusable(&self) -> bool {
        self.chat.session.current().messages.is_empty()
            && !self.chat.session.streaming
            && !self.chat.agent_turn_active
            && self.chat.acp.is_none()
            && self.chat.session.draft.trim().is_empty()
            && self.chat.session.attached.is_empty()
            && self.chat.session.attached_images.is_empty()
    }

    fn clear_ui_modes(&mut self) {
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        self.chat.model_picker = None;
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.pending_models_profile = None;
        self.chat.connection_test = None;
        self.chat.log_view = None;
        self.chat.session.pending_delete = None;
        page::set_chat_search(false, String::new());
    }

    /// Agent backend effective for the active conversation (per-conversation override or global).
    pub(super) fn active_agent_backend(&self) -> crate::config::AgentBackend {
        self.chat
            .session
            .current()
            .agent_backend
            .as_deref()
            .map(crate::config::AgentBackend::parse)
            .unwrap_or(self.config.agent_backend)
    }

    pub(super) fn active_acp_backend(&self) -> bool {
        self.active_agent_backend() == crate::config::AgentBackend::Acp
    }

    /// ACP preset effective for the active conversation (per-conversation override or global).
    pub(super) fn active_acp_agent(&self) -> String {
        self.chat
            .session
            .current()
            .acp_agent
            .as_deref()
            .map(crate::config::normalize_acp_agent_preset)
            .unwrap_or_else(|| crate::config::normalize_acp_agent_preset(&self.config.acp_agent))
    }

    /// Global plugin config with the active conversation's backend/ACP preset applied.
    pub(super) fn active_acp_config(&self) -> PluginConfig {
        let mut config = self.config.clone();
        config.agent_backend = self.active_agent_backend();
        config.acp_agent = self.active_acp_agent();
        config
    }

    pub(super) fn active_acp_label(&self) -> String {
        self.active_acp_config().acp_label()
    }

    pub(super) fn active_acp_command_line(&self) -> Option<String> {
        self.active_acp_config().acp_command_line()
    }

    fn active_agent_choice(&self) -> (crate::config::AgentBackend, String) {
        (self.active_agent_backend(), self.active_acp_agent())
    }

    pub(super) fn set_active_agent_choice(
        &mut self,
        backend: crate::config::AgentBackend,
        acp_agent: &str,
    ) {
        let backend_name = match backend {
            crate::config::AgentBackend::Builtin => "builtin",
            crate::config::AgentBackend::Acp => "acp",
        };
        self.chat.session.set_current_agent_choice(
            Some(backend_name.to_owned()),
            Some(crate::config::normalize_acp_agent_preset(acp_agent)),
        );
    }

    /// Snapshots the current global agent defaults onto existing conversations so a later
    /// default change only affects new/selected conversations instead of unifying every tab.
    pub(super) fn freeze_conversation_agents(&mut self, skip_conversation_id: Option<u64>) {
        let backend_name = match self.config.agent_backend {
            crate::config::AgentBackend::Builtin => "builtin",
            crate::config::AgentBackend::Acp => "acp",
        };
        let acp_agent = crate::config::normalize_acp_agent_preset(&self.config.acp_agent);
        let mut changed = false;
        for conversation in &mut self.chat.session.conversations {
            if skip_conversation_id == Some(conversation.id) {
                continue;
            }
            if conversation.agent_backend.is_none() {
                conversation.agent_backend = Some(backend_name.to_owned());
                changed = true;
            }
            if conversation.acp_agent.is_none() {
                conversation.acp_agent = Some(acp_agent.clone());
                changed = true;
            }
        }
        if changed {
            self.chat.session.save();
        }
    }

    pub(super) fn session_tab_views(&self) -> Vec<page::SessionTabView> {
        let tab_title = |id: u64, title: String| {
            if title.trim() == "New chat" {
                format!("New chat #{id}")
            } else {
                title
            }
        };
        self.tab_order
            .iter()
            .filter_map(|id| {
                if *id == self.active_tab_id {
                    Some(page::SessionTabView {
                        id: *id,
                        title: tab_title(*id, self.chat.session.current().title.clone()),
                        active: true,
                        streaming: self.chat.session.streaming
                            || self.chat.agent_turn_active
                            || self.chat.acp_prewarm_seq.is_some(),
                        attention: self.chat.pending_approval.is_some()
                            || self.chat.acp_permission.is_some(),
                    })
                } else {
                    self.tabs
                        .iter()
                        .find(|tab| tab.id == *id)
                        .map(|tab| page::SessionTabView {
                            id: *id,
                            title: tab_title(*id, self.conversation_title(tab.conversation_id)),
                            active: false,
                            streaming: tab.ui.streaming
                                || tab.tab.agent_turn_active
                                || tab.tab.acp_prewarm_seq.is_some(),
                            attention: tab.tab.pending_approval.is_some()
                                || tab.tab.acp_permission.is_some(),
                        })
                }
            })
            .collect()
    }

    /// Switches the active session tab, preserving each tab's conversation, ACP process and
    /// in-flight streaming state.
    pub(super) fn switch_tab(&mut self, tab_id: u64) {
        if tab_id == self.active_tab_id {
            return;
        }
        let Some(pos) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        let old = self.capture_active_tab();
        let target = self.tabs.remove(pos);
        self.tabs.push(old);
        self.load_active_tab(target);
        self.clear_ui_modes();
        self.chat.session.save();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.agent_mode && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Routes an async event to `tab_id`, temporarily swapping a background tab into place when
    /// needed so existing handlers keep working; UI rendering stays suppressed while background.
    pub(super) fn with_tab_event<F>(&mut self, tab_id: u64, render_after: bool, f: F) -> bool
    where
        F: FnOnce(&mut Self),
    {
        if tab_id == self.active_tab_id {
            f(self);
            return true;
        }
        let Some(pos) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return false;
        };
        let old_id = self.active_tab_id;
        let old_conv = self.chat.session.active_conversation_id();
        let old_ui = self.chat.session.take_ui_state();
        let old_tab = std::mem::take(&mut self.chat.tab);
        let target = self.tabs.remove(pos);
        self.chat.tab = target.tab;
        self.chat.session.apply_ui_state(target.ui);
        self.chat
            .session
            .activate_conversation(target.conversation_id);
        self.active_tab_id = target.id;
        let previous_background = self.background_dispatch;
        self.background_dispatch = true;
        f(self);
        let new_ui = self.chat.session.take_ui_state();
        let new_tab = std::mem::take(&mut self.chat.tab);
        self.tabs.push(OpenTab {
            id: target.id,
            conversation_id: target.conversation_id,
            tab: new_tab,
            ui: new_ui,
        });
        self.chat.session.apply_ui_state(old_ui);
        if !self.chat.session.activate_conversation(old_conv) {
            self.chat.session.active = self
                .chat
                .session
                .active
                .min(self.chat.session.conversations.len().saturating_sub(1));
        }
        self.chat.tab = old_tab;
        self.active_tab_id = old_id;
        self.background_dispatch = previous_background;
        self.sync_acp_view();
        if render_after && self.chat.open && !previous_background {
            self.render_chat_full();
        }
        true
    }

    fn reuse_current_tab(
        &mut self,
        agent_mode: bool,
        title_reset: bool,
        agent_choice: Option<(crate::config::AgentBackend, String)>,
    ) {
        self.chat_reset_acp();
        self.clear_background_terminals();
        self.chat.agent_always_allow.clear();
        let usage = TokenUsage::default();
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState {
                usage,
                ..Default::default()
            });
        if title_reset {
            let conv = self.chat.session.current_mut();
            conv.title = "New chat".to_owned();
            conv.summary = None;
            conv.acp_session_id = None;
        }
        if let Some((backend, acp_agent)) = agent_choice {
            self.set_active_agent_choice(backend, &acp_agent);
        }
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.agent_mode = agent_mode;
        self.clear_ui_modes();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.agent_mode && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Creates a new session tab with a fresh conversation. When `reuse_empty` is true, a
    /// completely untouched empty tab is reset instead (used by backend switching).
    pub(super) fn open_new_chat_tab(&mut self, agent_mode: bool, reuse_empty: bool) {
        self.open_new_chat_tab_with_agent(agent_mode, reuse_empty, None);
    }

    /// Like `open_new_chat_tab`, optionally applying an explicit agent backend/ACP preset to
    /// the new/reset conversation. Other tabs keep their own ACP agent and running session.
    pub(super) fn open_new_chat_tab_with_agent(
        &mut self,
        agent_mode: bool,
        reuse_empty: bool,
        agent_choice: Option<(crate::config::AgentBackend, String)>,
    ) {
        let inherited = agent_choice.unwrap_or_else(|| self.active_agent_choice());
        if reuse_empty && self.current_tab_is_reusable() {
            self.reuse_current_tab(agent_mode, true, Some(inherited));
            return;
        }
        let old = self.capture_active_tab();
        self.tabs.push(old);
        self.chat.session.new_conversation();
        self.set_active_agent_choice(inherited.0, &inherited.1);
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState::default());
        let id = self.alloc_tab_id();
        self.active_tab_id = id;
        self.tab_order.push(id);
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.agent_mode = agent_mode;
        self.clear_ui_modes();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.agent_mode && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    /// Opens a saved conversation in a tab (reusing an empty active tab when possible).
    pub(super) fn open_conversation_tab(&mut self, conversation_id: u64) {
        if !self
            .chat
            .session
            .conversations
            .iter()
            .any(|conversation| conversation.id == conversation_id)
        {
            return;
        }
        if let Some(tab_id) = self.tab_id_for_conversation(conversation_id) {
            if tab_id == self.active_tab_id {
                self.clear_ui_modes();
                self.render_chat_full();
                if self.chat.open {
                    self.focus_chat_input();
                }
            } else {
                self.switch_tab(tab_id);
            }
            return;
        }
        let agent_mode = self.chat.agent_mode;
        if self.current_tab_is_reusable() {
            self.chat_reset_acp();
            self.clear_background_terminals();
            self.chat.agent_always_allow.clear();
            self.chat
                .session
                .apply_ui_state(crate::chat::session::SessionUiState::default());
            self.chat.session.activate_conversation(conversation_id);
            self.chat.tab = crate::chat::TabState::default();
            self.chat.tab.agent_mode = agent_mode;
            self.clear_ui_modes();
            self.save_tabs_state();
            self.sync_acp_view();
            self.render_chat_full();
            if self.chat.agent_mode && self.active_acp_backend() {
                self.prewarm_acp();
            }
            return;
        }
        let old = self.capture_active_tab();
        self.tabs.push(old);
        let id = self.alloc_tab_id();
        self.active_tab_id = id;
        self.tab_order.push(id);
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.agent_mode = agent_mode;
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState::default());
        self.chat.session.activate_conversation(conversation_id);
        self.clear_ui_modes();
        self.save_tabs_state();
        self.sync_acp_view();
        self.render_chat_full();
        if self.chat.open {
            self.focus_chat_input();
        }
        if self.chat.agent_mode && self.active_acp_backend() {
            self.prewarm_acp();
        }
    }

    fn stop_inactive_tab_resources(&mut self, tab: &mut OpenTab) {
        if let Some(task) = tab.tab.task.take() {
            task.abort();
        }
        if let Some(acp) = tab.tab.acp.take() {
            acp_panel::cleanup_terminals(acp.conn_id);
            acp.conn.stop(acp.session_id);
        }
        tab.tab.acp_permission = None;
        tab.tab.acp_resume_candidate = None;
        tab.tab.acp_prompt_blocks = None;
        tab.tab.acp_auth_retry = None;
        tab.tab.acp_prewarm_seq = None;
        tab.tab.acp_pending_prompt = None;
        tab.tab.todo_items.clear();
        tab.tab.acp_plans.clear();
        tab.tab.acp_compaction = None;
        tab.tab.acp_deferred_load_seq = None;
        tab.ui.streaming = false;
        tab.ui.stream_buf.clear();
        let mut ids: Vec<u64> = tab
            .tab
            .background_terminals
            .drain(..)
            .map(|(id, _)| id)
            .collect();
        if let Some(id) = tab.tab.acp_auth_terminal.take() {
            ids.push(id);
        }
        tab.tab.background_terminal_exits.clear();
        for id in ids {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
    }

    fn reset_active_tab_for_discard(&mut self) {
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        if let Some(acp) = self.chat.acp.take() {
            acp_panel::cleanup_terminals(acp.conn_id);
            acp.conn.stop(acp.session_id);
        }
        self.chat.acp_permission = None;
        self.chat.acp_resume_candidate = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_prewarm_seq = None;
        self.chat.acp_pending_prompt = None;
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.acp_deferred_load_seq = None;
        self.chat.agent_turn_active = false;
        self.chat.pending_approval = None;
        self.chat.agent_in_flight.clear();
        self.chat.pending_tool_calls.clear();
        let mut ids: Vec<u64> = self
            .chat
            .background_terminals
            .drain(..)
            .map(|(id, _)| id)
            .collect();
        if let Some(id) = self.chat.acp_auth_terminal.take() {
            ids.push(id);
        }
        self.chat.background_terminal_exits.clear();
        for id in ids {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
        self.chat
            .session
            .apply_ui_state(crate::chat::session::SessionUiState::default());
        self.chat.tab = crate::chat::TabState::default();
        self.page_reset_acp_view();
    }

    fn page_reset_acp_view(&mut self) {
        page::set_acp_view(None);
    }

    pub(super) fn close_tab(&mut self, tab_id: u64) {
        if !self.tab_order.contains(&tab_id) {
            return;
        }
        let Some(position) = self.tab_order.iter().position(|id| *id == tab_id) else {
            return;
        };
        if tab_id == self.active_tab_id {
            let agent_mode = self.chat.agent_mode;
            self.reset_active_tab_for_discard();
            self.pending.retain(|_, entry| entry.tab_id != tab_id);
            self.tab_order.remove(position);
            if self.tab_order.is_empty() {
                let new_id = self.alloc_tab_id();
                self.chat.session.apply_ui_state(Default::default());
                self.chat
                    .session
                    .activate_conversation(self.chat.session.current().id);
                self.chat.session.new_conversation();
                self.active_tab_id = new_id;
                self.tab_order.push(new_id);
                self.chat.tab = crate::chat::TabState::default();
                self.chat.tab.agent_mode = agent_mode;
            } else {
                let next_position = position.min(self.tab_order.len().saturating_sub(1));
                let next_id = self.tab_order[next_position];
                if let Some(index) = self.tabs.iter().position(|tab| tab.id == next_id) {
                    let target = self.tabs.remove(index);
                    self.load_active_tab(target);
                }
            }
            self.save_tabs_state();
            self.sync_acp_view();
            self.render_chat_full();
            if self.chat.open && !self.chat.history_mode && !self.chat.settings_mode {
                self.focus_chat_input();
            }
            if !self.chat.history_mode
                && !self.chat.settings_mode
                && self.chat.agent_mode
                && self.active_acp_backend()
            {
                self.prewarm_acp();
            }
        } else if let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) {
            let mut tab = self.tabs.remove(index);
            self.stop_inactive_tab_resources(&mut tab);
            self.pending.retain(|_, entry| entry.tab_id != tab_id);
            self.tab_order.retain(|id| *id != tab_id);
            self.save_tabs_state();
            self.render_chat_full();
        }
    }

    pub(super) fn reset_all_acp(&mut self) {
        self.chat_reset_acp();
        self.chat.acp_queue.clear();
        self.chat.acp_send_after_stop = None;
        let mut owners = Vec::new();
        let mut auth_terminals = Vec::new();
        for tab in &mut self.tabs {
            tab.tab.acp_queue.clear();
            tab.tab.acp_send_after_stop = None;
            if let Some(task) = tab.tab.task.take() {
                task.abort();
            }
            if let Some(acp) = tab.tab.acp.take() {
                owners.push(acp.conn_id);
                acp.conn.stop(acp.session_id);
            }
            tab.tab.acp_permission = None;
            tab.tab.acp_resume_candidate = None;
            tab.tab.acp_prompt_blocks = None;
            tab.tab.acp_auth_retry = None;
            tab.tab.acp_prewarm_seq = None;
            tab.tab.acp_pending_prompt = None;
            if let Some(id) = tab.tab.acp_auth_terminal.take() {
                auth_terminals.push(id);
            }
            tab.tab.todo_items.clear();
            tab.tab.acp_plans.clear();
            tab.tab.acp_compaction = None;
            tab.tab.acp_subagents.clear();
            tab.tab.acp_subagent_open = None;
            tab.tab.acp_deferred_load_seq = None;
            tab.tab.stream_seq = tab.tab.stream_seq.wrapping_add(1);
            tab.tab.agent_turn_active = false;
            tab.tab.pending_approval = None;
            tab.tab.agent_in_flight.clear();
            tab.tab.pending_tool_calls.clear();
            tab.ui.streaming = false;
            tab.ui.stream_buf.clear();
        }
        for owner in owners {
            acp_panel::cleanup_terminals(owner);
        }
        for id in auth_terminals {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
    }

    pub(super) fn clear_all_background_terminals(&mut self) {
        self.clear_background_terminals();
        let mut remaining = Vec::new();
        for tab in &mut self.tabs {
            let ids: Vec<u64> = tab
                .tab
                .background_terminals
                .drain(..)
                .map(|(id, _)| id)
                .collect();
            tab.tab.background_terminal_exits.clear();
            remaining.extend(ids);
        }
        for id in remaining {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
    }

    pub(super) fn shutdown_all_tabs(&mut self) {
        self.clear_all_background_terminals();
        self.chat_reset_acp();
        let mut owners = Vec::new();
        let mut auth_terminals = Vec::new();
        for tab in &mut self.tabs {
            if let Some(task) = tab.tab.task.take() {
                task.abort();
            }
            if let Some(acp) = tab.tab.acp.take() {
                owners.push(acp.conn_id);
                acp.conn.stop(acp.session_id);
            }
            if let Some(id) = tab.tab.acp_auth_terminal.take() {
                auth_terminals.push(id);
            }
            tab.tab.acp_permission = None;
            tab.tab.acp_pending_prompt = None;
        }
        for owner in owners {
            acp_panel::cleanup_terminals(owner);
        }
        for id in auth_terminals {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
    }

    pub fn next_wake_deadline(&self) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut consider = |t: Instant| {
            next = Some(next.map_or(t, |n| n.min(t)));
        };
        if let Some(p) = &self.pending_trigger {
            consider(p.deadline);
        }
        if let Some(err) = &self.last_error {
            if let Some(t) = err.retry_at {
                consider(t);
            }
        }
        if let Some((t, _)) = self.missing_key_poll {
            consider(t);
        }
        if let Some(t) = self.chat_next_wake_deadline() {
            consider(t);
        }
        if let Some(t) = self.terminal_poll_at {
            consider(t);
        }
        if let Some(t) = self.mcp_poll_at {
            consider(t);
        }
        next
    }

    fn poll_winc_terminal(&mut self) {
        if self.chat.winc_terminal_id.is_none() {
            return;
        }
        if self.pending.values().any(|entry| {
            matches!(
                entry.request,
                PendingRpcRequest::TerminalList | PendingRpcRequest::TerminalOutput
            )
        }) {
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::TerminalList,
            },
        );
        self.rpc.request(id, "winc/listTerminals", json!({}));
    }

    pub fn on_timer_tick(&mut self) {
        let now = Instant::now();
        self.sensitive.refresh();

        let retry_due = self
            .last_error
            .as_ref()
            .and_then(|e| e.retry_at)
            .is_some_and(|t| now >= t);
        if retry_due {
            self.last_error = None;
            self.update_status();
        }

        if let Some((next, remaining)) = self.missing_key_poll {
            if now >= next {
                if !self.has_pending_secret_query() && self.api_key_setting.is_some() {
                    self.request_api_key(false, None);
                }
                if remaining <= 1 {
                    self.missing_key_poll = None;
                } else {
                    self.missing_key_poll = Some((now + API_KEY_POLL_INTERVAL, remaining - 1));
                }
            }
        }

        let trigger_due = self
            .pending_trigger
            .as_ref()
            .is_some_and(|p| p.deadline <= now);
        if trigger_due {
            self.fire_pending_trigger();
        }

        self.evict_stale_pending_rpc();
        self.chat_on_timer_tick();
        if self
            .terminal_poll_at
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.terminal_poll_at = None;
            self.poll_winc_terminal();
        }
        if self
            .mcp_poll_at
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.mcp_poll_at = None;
            self.poll_mcp_changes();
        }
    }

    // ---------------------------------------------------------------------
    // Message dispatch
    // ---------------------------------------------------------------------

    pub fn handle_message(&mut self, msg: Value) {
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            let method = method.to_owned();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            if matches!(
                method.as_str(),
                "winc/initialize"
                    | "winc/pageOpened"
                    | "winc/pageClosed"
                    | "winc/submit"
                    | "winc/activate"
                    | "winc/change"
                    | "winc/settingsChanged"
                    | "winc/exit"
            ) {
                log_debug!("winc <- {}", method);
            }
            if method == "winc/completion" {
                if let Some(id) = msg.get("id").cloned().filter(|id| !id.is_null()) {
                    let reply = completion_reply(
                        &params,
                        self.active_ghost.as_ref(),
                        &self.ghost_candidates,
                    );
                    self.rpc.respond(id, reply);
                    return;
                }
            }
            if method == "winc/format" {
                if let Some(id) = msg.get("id").cloned().filter(|id| !id.is_null()) {
                    let document_id = params.get("document").and_then(Value::as_u64);
                    let text = document_id
                        .and_then(|id| self.docs.get(id))
                        .map(|doc| doc.rope.to_string())
                        .unwrap_or_default();
                    let workspace = self
                        .workspace_root
                        .clone()
                        .unwrap_or_else(std::env::temp_dir);
                    match format::format_reply(&params, &text, &workspace) {
                        Ok(reply) => self.rpc.respond(id, reply),
                        Err(err) => self.rpc.respond_error(id, -32603, &err),
                    }
                    return;
                }
            }
            self.handle_notification(&method, &params);
        } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            self.handle_response(id, &msg);
        }
    }

    pub fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::ChatDelta { tab_id, seq, text } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_worker_event(seq, Some(text), None);
                });
            }
            WorkerEvent::ChatDone {
                tab_id,
                seq,
                result,
            } => {
                let mapped = result.map_err(|e| format!("{}: {}", e.short_label(), e.detail()));
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_worker_event(seq, None, Some(mapped));
                });
            }
            WorkerEvent::ChatTest {
                tab_id,
                seq,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_connection_test_event(seq, result);
                });
            }
            WorkerEvent::ChatTitle {
                tab_id,
                conversation_id,
                generation,
                old_title,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_title_event(conversation_id, generation, old_title, result);
                });
            }
            WorkerEvent::ProfileModels { profile_id, result } => {
                self.chat_profile_models_event(profile_id, result);
            }
            WorkerEvent::AgentFetch {
                tab_id,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_fetch_event(call_id, result);
                });
            }
            WorkerEvent::AgentRead {
                tab_id,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_read_event(call_id, result);
                });
            }
            WorkerEvent::AgentSubagent {
                tab_id,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_subagent_event(call_id, result);
                });
            }
            WorkerEvent::McpReady {
                generation,
                configs,
                connections,
                tools,
                prompts,
                failed,
            } => self.chat_mcp_ready(generation, configs, connections, tools, prompts, failed),
            WorkerEvent::McpCheck { name, result } => self.chat_mcp_check_event(name, result),
            WorkerEvent::McpCall {
                tab_id,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_mcp_call_event(call_id, result);
                });
            }
            WorkerEvent::McpPromptReady {
                tab_id,
                original_rest,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_mcp_prompt_event(original_rest, result);
                });
            }
            WorkerEvent::EmbeddingsReady { generation, result } => {
                if generation == self.embeddings_generation {
                    match result {
                        Ok(index) => {
                            log_debug!(
                                "embeddings ready: {} chunks for model {}",
                                index.chunks.len(),
                                index.model
                            );
                            self.embeddings_index = Some(std::sync::Arc::new(index));
                        }
                        Err(err) => {
                            log_warn!("embeddings index failed: {}", err);
                            self.embeddings_index = None;
                        }
                    }
                }
            }
            WorkerEvent::CodebaseReady {
                tab_id,
                input,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_codebase_event(input, result);
                });
            }
            WorkerEvent::NextEdit {
                tab_id,
                document,
                revision,
                before,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_next_edit_event(document, revision, before, result);
                });
            }
            WorkerEvent::AgentCodebase {
                tab_id,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_codebase_event(call_id, result);
                });
            }
            WorkerEvent::Acp { tab_id, event } => {
                let render_after = matches!(
                    &event,
                    crate::acp::AcpEvent::PromptDone { .. }
                        | crate::acp::AcpEvent::ControlDone { .. }
                        | crate::acp::AcpEvent::SessionReady { .. }
                        | crate::acp::AcpEvent::ListDone { .. }
                        | crate::acp::AcpEvent::Incoming {
                            incoming: crate::acp::Incoming::Closed,
                            ..
                        }
                );
                self.with_tab_event(tab_id, render_after, |engine| {
                    engine.chat_acp_event(event);
                });
            }
            WorkerEvent::Partial {
                seq,
                document,
                revision,
                position,
                suffix,
                single_line,
                raw,
            } => {
                if self.in_flight.map(|f| f.seq) != Some(seq) {
                    return;
                }
                if !self.is_cursor_still_at(document, revision, position) {
                    return;
                }
                if let Some(cleaned) = clean_completion(
                    &raw,
                    &suffix,
                    single_line,
                    self.capabilities.max_ghost_bytes,
                    self.capabilities.max_ghost_lines,
                ) {
                    self.publish_ghost(document, revision, position, cleaned);
                }
            }
            WorkerEvent::Done {
                seq,
                document,
                revision,
                position,
                suffix,
                single_line,
                cache_key,
                candidates,
                result,
            } => {
                if self.in_flight.map(|f| f.seq) != Some(seq) {
                    return;
                }
                self.in_flight = None;
                self.in_flight_task = None;

                match result {
                    Ok(resp) => {
                        if let Some(ref u) = resp.usage {
                            self.stats.record(u);
                            log_debug!(
                                "usage #{}: prompt={} (hit={} miss={}) out={} ttft={}ms total={}ms",
                                seq,
                                u.prompt_tokens,
                                u.cache_hit_tokens,
                                u.cache_miss_tokens,
                                u.completion_tokens,
                                resp.ttft_ms.unwrap_or(resp.total_ms),
                                resp.total_ms,
                            );
                        } else {
                            self.stats.requests += 1;
                        }
                        self.last_error = None;
                        self.update_status();
                        let cleaned = clean_final_completion(
                            &resp.text,
                            &suffix,
                            single_line,
                            self.capabilities.max_ghost_bytes,
                            self.capabilities.max_ghost_lines,
                        );
                        let mut cleaned_candidates: Vec<String> = Vec::new();
                        if let Some(primary) = &cleaned {
                            cleaned_candidates.push(primary.clone());
                            for candidate in &candidates {
                                if let Some(cleaned_candidate) = clean_final_completion(
                                    candidate,
                                    &suffix,
                                    single_line,
                                    self.capabilities.max_ghost_bytes,
                                    self.capabilities.max_ghost_lines,
                                ) {
                                    if !cleaned_candidates.contains(&cleaned_candidate) {
                                        cleaned_candidates.push(cleaned_candidate);
                                    }
                                }
                            }
                        }
                        if let Some(cleaned) = cleaned {
                            log_debug!(
                                "done #{}: ghost {} bytes ({} lines, {} candidates) in {}ms",
                                seq,
                                cleaned.len(),
                                cleaned.split('\n').count(),
                                cleaned_candidates.len(),
                                resp.total_ms,
                            );
                            self.cache.insert(cache_key, cleaned.clone());
                            if self.is_cursor_still_at(document, revision, position) {
                                self.ghost_candidates = cleaned_candidates;
                                self.ghost_candidate_index = 0;
                                self.publish_ghost(document, revision, position, cleaned);
                            }
                        } else {
                            log_debug!("done #{}: empty completion", seq);
                            if self.active_ghost.as_ref().is_some_and(|g| {
                                g.document == document
                                    && g.revision == revision
                                    && g.position == position
                            }) {
                                self.clear_ghost(true);
                            }
                        }
                    }
                    Err(err) => {
                        let detail = err.detail();
                        log_warn!("error #{} ({}): {}", seq, err.short_label(), detail);
                        let (kind, retry_at, arm_key_watch) = match &err {
                            FimError::Unauthorized(_) => (ErrorKind::Auth, None, true),
                            FimError::RateLimited(_) => (
                                ErrorKind::RateLimit,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                            FimError::HttpStatus(402, _) => (ErrorKind::NoBalance, None, true),
                            FimError::HttpStatus(401 | 403, _) => (ErrorKind::Auth, None, true),
                            FimError::HttpStatus(429, _) => (
                                ErrorKind::RateLimit,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                            FimError::HttpStatus(_, _) => (
                                ErrorKind::Api,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                            FimError::Network(_) => (
                                ErrorKind::Network,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                        };
                        if arm_key_watch {
                            self.arm_missing_key_poll();
                        }
                        self.last_error = Some(ErrorState {
                            kind,
                            detail,
                            retry_at,
                        });
                        self.update_status();
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // Notifications
    // ---------------------------------------------------------------------

    fn handle_notification(&mut self, method: &str, params: &Value) {
        if self.chat_handle_notification(method, params) {
            return;
        }
        match method {
            "winc/initialize" => self.on_initialize(params),
            "winc/settingsChanged" => self.on_settings_changed(params),
            "winc/workspaceChanged" => self.on_workspace_changed(params, true),
            "winc/foldersChanged" => self.on_workspace_changed(params, false),
            "winc/secretChanged" | "winc/secretsChanged" => {
                if self.api_key_setting.is_some() {
                    self.request_api_key(false, None);
                }
            }
            "winc/filesChanged" => self.on_files_changed(params),
            "winc/documentOpened" => self.on_document_opened(params),
            "winc/documentChanged" => self.on_document_changed(params),
            "winc/documentClosed" => self.on_document_closed(params),
            "winc/documentSaved" => {}
            "winc/selectionChanged" => self.on_selection_changed(params),
            "winc/ghostTextAccepted" => self.on_ghost_accepted(),
            "winc/ghostTextDismissed" => self.on_ghost_dismissed(params),
            "winc/action" => self.on_action(params),
            "winc/statusClicked" => self.on_status_clicked(params),
            "winc/terminalExited" => {
                if let Some(id) = params.get("id").and_then(Value::as_u64) {
                    let code = params.get("code").and_then(Value::as_i64);
                    let signal = params.get("signal").and_then(|value| {
                        value
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| value.as_i64().map(|number| number.to_string()))
                    });
                    if let Some(tab_id) = self.tab_id_owning_terminal(id) {
                        self.with_tab_event(tab_id, true, |engine| {
                            engine.handle_winc_terminal_exited(id, code, signal.as_deref());
                        });
                    }
                }
            }
            "winc/exit" => {
                self.exit = true;
                self.save_tabs_state();
                self.cancel_in_flight();
                self.shutdown_all_tabs();
                self.stop_mcp();
            }
            _ => {}
        }
    }

    fn on_initialize(&mut self, params: &Value) {
        if let Some(tag) = params.get("locale").and_then(Value::as_str) {
            self.locale = UiLocale::from_tag(tag);
        }
        if let Some(settings) = params.get("settings") {
            self.raw_settings = settings.clone();
            let (cfg, key_setting) = self.effective_config();
            self.config = cfg;
            self.api_key_setting = key_setting;
        }
        self.chat.reasoning_effort = self.config.reasoning_effort.clone();
        self.workspace_root = extract_workspace_root(params);
        self.workspace_folders = extract_workspace_folders(params);
        self.sensitive
            .set_workspace_root(self.workspace_root.clone());
        self.context.set_workspace_root(self.workspace_root.clone());

        let caps = params.get("capabilities");
        let revision = caps
            .and_then(|c| c.get("revision"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let has_ghost = caps
            .and_then(|c| c.get("notifications"))
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("winc/setGhostText")));
        let show_page_supported = caps
            .and_then(|c| c.get("requests"))
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("winc/showPage")));

        let mut max_ghost_bytes = DEFAULT_MAX_GHOST_BYTES;
        let mut max_ghost_lines = DEFAULT_MAX_GHOST_LINES;
        if let Some(limits) = caps.and_then(|c| c.get("limits")) {
            if let Some(b) = limits.get("ghostBytes").and_then(Value::as_u64) {
                max_ghost_bytes = (b as usize).clamp(512, DEFAULT_MAX_GHOST_BYTES);
            }
            if let Some(l) = limits.get("ghostLines").and_then(Value::as_u64) {
                max_ghost_lines = (l as usize).clamp(1, DEFAULT_MAX_GHOST_LINES);
            }
        }

        self.capabilities = Capabilities {
            ghost_supported: revision >= MIN_GHOST_PROTOCOL_REVISION || has_ghost,
            show_page_supported,
            images_supported: revision >= 37,
            max_ghost_bytes,
            max_ghost_lines,
        };
        page::set_image_previews(self.capabilities.images_supported);
        log_debug!(
            "initialized: protocol_rev={} ghost={} provider={} model={} has_root={}",
            revision,
            self.capabilities.ghost_supported,
            self.config.provider.as_str(),
            self.config.effective_model().unwrap_or("<unset>"),
            self.workspace_root.is_some(),
        );

        self.rpc.watch_selection(true);
        self.watch_config_file();
        self.request_api_key(false, None);
        self.refresh_mcp();
        self.refresh_embeddings_index();
        self.update_status();

        if !self.capabilities.ghost_supported {
            self.rpc.show_notice(self.locale.notice_upgrade());
        }
    }

    fn watch_config_file(&mut self) {
        let mut patterns = Vec::new();
        let path = self.config.config_file.trim();
        if !path.is_empty() {
            patterns.push(path.to_owned());
        }
        patterns.push(".winc-complete/mcp.json".to_owned());
        patterns.push(".mcp.json".to_owned());
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.watch_files(id, &patterns);
    }

    fn on_settings_changed(&mut self, params: &Value) {
        let mut reset_active_acp = false;
        if let Some(settings) = params.get("settings") {
            self.raw_settings = settings.clone();
            let mut new_cfg = PluginConfig::from_settings(settings);
            if let Some(saved) = &self.panel_settings {
                saved.apply_to(&mut new_cfg);
            }
            let new_key_setting = apply_autocomplete_role(&mut new_cfg);
            let provider_changed = new_cfg.provider != self.config.provider;
            let key_changed = new_key_setting != self.api_key_setting || provider_changed;
            let behavior_changed = provider_changed
                || new_cfg.effective_model() != self.config.effective_model()
                || new_cfg.effective_base_url() != self.config.effective_base_url()
                || new_cfg.template != self.config.template
                || new_cfg.context_size != self.config.context_size
                || new_cfg.config_file != self.config.config_file;
            if behavior_changed {
                self.cancel_in_flight();
                self.clear_ghost(true);
                self.pending_trigger = None;
                self.stats = SessionStats::default();
                self.cache.clear();
                self.context.bump_epoch();
                self.context.clear_lsp_defs();
            }
            if key_changed {
                self.api_key = None;
                self.api_key_loaded = false;
                self.api_key_provider = None;
                self.api_key_recheck_at = None;
                self.missing_key_poll = None;
                self.last_error = None;
            }
            let old_backend = self.config.agent_backend;
            let old_acp_agent = crate::config::normalize_acp_agent_preset(&self.config.acp_agent);
            let old_acp_command = self.config.acp_command.clone();
            let old_acp_init = self.config.acp_init_command.clone();
            let active_conversation = self.chat.session.active_conversation_id();
            self.freeze_conversation_agents(Some(active_conversation));
            let config_file_changed = new_cfg.config_file != self.config.config_file;
            self.api_key_setting = new_key_setting;
            self.config = new_cfg;
            if config_file_changed {
                self.watch_config_file();
            }
            let agent_changed = self.config.agent_backend != old_backend
                || crate::config::normalize_acp_agent_preset(&self.config.acp_agent)
                    != old_acp_agent;
            let launch_changed = self.config.acp_command != old_acp_command
                || self.config.acp_init_command != old_acp_init;
            if agent_changed {
                self.chat.session.set_current_agent_choice(None, None);
            }
            reset_active_acp = agent_changed || launch_changed;
        }
        self.last_error = None;
        self.request_api_key(false, None);
        self.update_status();
        if reset_active_acp {
            self.chat_reset_acp();
            self.chat.acp_queue.clear();
            self.chat.acp_send_after_stop = None;
            self.prewarm_acp();
        }
        self.chat_on_settings_changed();
        self.refresh_embeddings_index();
    }

    fn on_files_changed(&mut self, _params: &Value) {
        self.sensitive.refresh();
        let (new_cfg, new_key_setting) = self.effective_config();
        let behavior_changed = new_cfg.provider != self.config.provider
            || new_cfg.effective_model() != self.config.effective_model()
            || new_cfg.effective_base_url() != self.config.effective_base_url()
            || new_cfg.template != self.config.template;
        if !behavior_changed {
            self.api_key_setting = new_key_setting;
            self.config = new_cfg;
            self.refresh_mcp();
            return;
        }
        self.cancel_in_flight();
        self.clear_ghost(true);
        self.pending_trigger = None;
        self.cache.clear();
        self.context.bump_epoch();
        self.context.clear_lsp_defs();
        if new_cfg.provider != self.config.provider || new_key_setting != self.api_key_setting {
            self.api_key = None;
            self.api_key_loaded = false;
            self.api_key_provider = None;
            self.api_key_recheck_at = None;
            self.missing_key_poll = None;
            self.last_error = None;
        }
        self.api_key_setting = new_key_setting;
        self.config = new_cfg;
        self.request_api_key(false, None);
        self.update_status();
        self.refresh_mcp();
    }

    /// Effective config: Winc settings (secrets) + saved panel settings, then the config-file role.
    fn effective_config(&self) -> (PluginConfig, Option<String>) {
        let mut cfg = PluginConfig::from_settings(&self.raw_settings);
        if let Some(saved) = &self.panel_settings {
            saved.apply_to(&mut cfg);
        }
        let key_setting = apply_autocomplete_role(&mut cfg);
        (cfg, key_setting)
    }

    /// Rebuilds the effective config from Winc settings + saved panel settings + autocomplete role.
    pub(super) fn rebuild_config_with_overrides(&mut self) {
        let old = self.config.clone();
        let old_key_setting = self.api_key_setting.clone();
        let (cfg, key_setting) = self.effective_config();
        self.api_key_setting = key_setting;
        self.config = cfg;
        self.chat.reasoning_effort = self.config.reasoning_effort.clone();
        let provider_changed = self.config.provider != old.provider;
        let config_file_changed = self.config.config_file != old.config_file;
        let behavior_changed = provider_changed
            || self.config.effective_model() != old.effective_model()
            || self.config.effective_base_url() != old.effective_base_url()
            || self.config.template != old.template
            || self.config.context_size != old.context_size
            || config_file_changed
            || self.config.embedding_model != old.embedding_model
            || self.config.embedding_base_url != old.embedding_base_url;
        if behavior_changed {
            self.cancel_in_flight();
            self.clear_ghost(true);
            self.pending_trigger = None;
            self.cache.clear();
            self.context.bump_epoch();
            self.context.clear_lsp_defs();
        }
        if provider_changed || self.api_key_setting != old_key_setting {
            self.api_key = None;
            self.api_key_loaded = false;
            self.api_key_provider = None;
            self.api_key_recheck_at = None;
            self.missing_key_poll = None;
            self.last_error = None;
            self.stats = SessionStats::default();
            self.request_api_key(false, None);
        }
        if behavior_changed || provider_changed || self.api_key_setting != old_key_setting {
            self.update_status();
        }
        if config_file_changed {
            self.watch_config_file();
        }
        self.refresh_embeddings_index();
    }

    fn embedding_config(&self) -> Option<crate::autocomplete::embeddings::EmbeddingConfig> {
        let model = self.config.embedding_model.trim();
        if model.is_empty() {
            return None;
        }
        let root = self.workspace_root.as_deref()?;
        let base = if !self.config.embedding_base_url.trim().is_empty() {
            self.config
                .embedding_base_url
                .trim()
                .trim_end_matches('/')
                .to_owned()
        } else {
            if self.config.provider == Provider::Anthropic {
                return None;
            }
            self.config
                .effective_base_url()?
                .trim_end_matches('/')
                .to_owned()
        };
        let ollama = self.config.provider == Provider::Ollama
            && self.config.embedding_base_url.trim().is_empty();
        let api_key = if ollama {
            String::new()
        } else {
            self.api_key.clone().unwrap_or_default()
        };
        let cache_path = if let Some(custom) =
            std::env::var_os("WINC_COMPLETE_EMBEDDINGS_CACHE").filter(|value| !value.is_empty())
        {
            PathBuf::from(custom)
        } else {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            root.to_string_lossy().hash(&mut hasher);
            model.hash(&mut hasher);
            let base = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .unwrap_or_else(std::env::temp_dir);
            base.join("winc-complete")
                .join(format!("embeddings-{:016x}.json", hasher.finish()))
        };
        Some(crate::autocomplete::embeddings::EmbeddingConfig {
            model: model.to_owned(),
            base_url: base,
            api_key,
            ollama,
            cache_path,
        })
    }

    /// Rebuilds the workspace embedding index in the background when `embeddingModel` is set.
    pub(super) fn refresh_embeddings_index(&mut self) {
        self.embeddings_generation = self.embeddings_generation.wrapping_add(1);
        let generation = self.embeddings_generation;
        let Some(cfg) = self.embedding_config() else {
            self.embeddings_index = None;
            return;
        };
        let Some(root) = self.workspace_root.clone() else {
            self.embeddings_index = None;
            return;
        };
        let tx = self.worker_tx.clone();
        tokio::spawn(async move {
            let client = match reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(120))
                .build()
            {
                Ok(client) => client,
                Err(err) => {
                    let _ = tx.send(WorkerEvent::EmbeddingsReady {
                        generation,
                        result: Err(err.to_string()),
                    });
                    return;
                }
            };
            let result =
                crate::autocomplete::embeddings::index_workspace(&client, &cfg, &root).await;
            let _ = tx.send(WorkerEvent::EmbeddingsReady { generation, result });
        });
    }

    fn on_workspace_changed(&mut self, params: &Value, root_changed: bool) {
        let folders = extract_workspace_folders(params);
        let folders_changed = folders != self.workspace_folders;
        self.workspace_folders = folders;
        if !root_changed && !folders_changed {
            return;
        }
        self.reset_all_acp();
        self.clear_all_background_terminals();
        if root_changed {
            self.workspace_root = extract_workspace_root(params);
            self.sensitive
                .set_workspace_root(self.workspace_root.clone());
            self.context.set_workspace_root(self.workspace_root.clone());
            self.lsp.clear();
            let ids = self.docs.ids();
            for id in ids {
                self.request_lsp_servers(id);
            }
        }
        self.refresh_mcp();
        self.refresh_embeddings_index();
        self.chat_on_settings_changed();
        self.update_status();
    }

    fn on_document_opened(&mut self, params: &Value) {
        if let Some(id) = self.docs.open_from_params(params) {
            self.sensitive.refresh();
            self.context.bump_epoch();
            self.lsp.remove(&id);
            self.request_lsp_servers(id);
            if let Some(doc) = self.docs.get(id) {
                log_debug!(
                    "document opened: id={} rev={} lang={} chars={}",
                    doc.id,
                    doc.revision,
                    doc.language,
                    doc.rope.len_chars()
                );
            }
            self.update_status();
        }
    }

    fn on_document_closed(&mut self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        if let Some(doc) = self.docs.get(doc_id) {
            if let Some(path) = doc.path.clone() {
                let path_ref = self.winc_file_ref(&path);
                self.rpc.notify(
                    "winc/setDiagnostics",
                    json!({ "files": [{ "path": path_ref, "items": [] }] }),
                );
            }
        }
        self.docs.close(doc_id);
        self.lsp.remove(&doc_id);
        self.context.bump_epoch();
        if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| g.document == doc_id)
        {
            self.active_ghost = None;
        }
        if self
            .pending_trigger
            .as_ref()
            .is_some_and(|p| p.document == doc_id)
        {
            self.pending_trigger = None;
        }
        if self.cursor.as_ref().is_some_and(|c| c.document == doc_id) {
            self.cursor = None;
            self.cancel_in_flight();
            self.update_status();
        }
    }

    fn on_document_changed(&mut self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        let Some(revision) = params.get("revision").and_then(Value::as_u64) else {
            return;
        };
        self.sensitive.refresh();
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;

        let mut single_insert: Option<(Position, String)> = None;
        let mut inserted_any = false;
        let mut synced = false;

        if let Some(doc) = self.docs.get_mut(doc_id) {
            if let Some(full_text) = params.get("text").and_then(Value::as_str) {
                doc.apply_full_text(revision, full_text);
                inserted_any = !full_text.is_empty();
                synced = true;
            } else if let Some(changes_val) = params.get("changes") {
                if let Some(changes) = parse_changes(changes_val) {
                    inserted_any = changes.iter().any(|c| !c.text.is_empty());
                    if changes.len() == 1
                        && changes[0].start == changes[0].end
                        && !changes[0].text.is_empty()
                    {
                        single_insert = Some((changes[0].start, changes[0].text.clone()));
                    }
                    let base = params.get("baseRevision").and_then(Value::as_u64);
                    synced = doc.apply_changes(revision, base, &changes);
                }
            }
        }

        if !synced {
            self.active_ghost = None;
            self.just_accepted = None;
            self.cancel_in_flight();
            self.request_resync_editor();
            return;
        }

        let edit_mark = single_insert.as_ref().map(|(pos, _)| *pos);
        let single_insert_info = single_insert.map(|(insert_pos, inserted)| {
            let normalized = normalize_lf(&inserted);
            let new_pos = advance_position(insert_pos, &normalized);
            let pacing = self.classify_trigger_pacing(doc_id, new_pos, &normalized);
            (insert_pos, inserted, new_pos, pacing)
        });

        // If this change is Winc inserting the suggestion the user just accepted, update the
        // cursor but do not immediately ask for another completion; the next keystroke will.
        let accepted_insert =
            single_insert_info
                .as_ref()
                .is_some_and(|(insert_pos, inserted, _, _)| {
                    self.just_accepted.as_ref().is_some_and(|(doc, pos, text)| {
                        *doc == doc_id
                            && pos == insert_pos
                            && normalize_lf(inserted) == text.as_str()
                    })
                });
        self.just_accepted = None;
        if !accepted_insert {
            if let Some(pos) = edit_mark {
                self.context.record_edit(doc_id, pos);
            }
        }

        // Keep prefix-eating in lockstep with Winc's native ghost following, except when
        // yielding to an LSP completion point (where leftover ghost must not steal Tab).
        if let Some((insert_pos, ref inserted, new_pos, pacing)) = single_insert_info {
            if pacing == TriggerPacing::SuppressForLsp {
                if self
                    .active_ghost
                    .as_ref()
                    .is_some_and(|g| g.document == doc_id)
                {
                    self.active_ghost = None;
                    self.rpc.set_ghost_text(doc_id, revision, new_pos, "");
                }
            } else if let Some(ghost) = self.active_ghost.clone() {
                match ghost.follow_single_insert(doc_id, revision, insert_pos, inserted) {
                    GhostAdvance::MatchedRemaining(next_ghost) => {
                        let next_pos = next_ghost.position;
                        let next_text = next_ghost.text.clone();
                        self.active_ghost = Some(next_ghost);
                        self.cursor = Some(CursorState {
                            document: doc_id,
                            revision,
                            position: next_pos,
                            selection_start: next_pos,
                            selection_end: next_pos,
                            has_selection: false,
                            multi_cursor: false,
                        });
                        self.pending_trigger = None;
                        self.rpc
                            .set_ghost_text(doc_id, revision, next_pos, &next_text);
                        return;
                    }
                    GhostAdvance::Completed | GhostAdvance::Mismatch => {
                        self.active_ghost = None;
                    }
                }
            }
        } else if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| g.document == doc_id)
        {
            self.active_ghost = None;
        }

        self.cancel_in_flight();

        if let Some((_, _, new_pos, pacing)) = single_insert_info {
            self.cursor = Some(CursorState {
                document: doc_id,
                revision,
                position: new_pos,
                selection_start: new_pos,
                selection_end: new_pos,
                has_selection: false,
                multi_cursor: false,
            });
            self.awaiting_selection_for = None;
            self.maybe_recheck_missing_key();
            if !accepted_insert {
                self.schedule_trigger(doc_id, revision, new_pos, false, pacing);
            }
        } else if inserted_any {
            self.pending_trigger = None;
            self.awaiting_selection_for = Some((doc_id, revision));
        } else {
            // Pure deletion: don't immediately re-suggest the code the user just removed.
            self.pending_trigger = None;
            self.awaiting_selection_for = None;
        }
    }

    fn on_selection_changed(&mut self, params: &Value) {
        let Some(parsed) = parse_selection_changed(params) else {
            return;
        };
        let Some(new_cursor) = parsed else {
            self.cursor = None;
            self.pending_trigger = None;
            self.awaiting_selection_for = None;
            self.active_ghost = None;
            self.cancel_in_flight();
            self.update_status();
            return;
        };

        let doc_switched = self
            .cursor
            .as_ref()
            .is_none_or(|prev| prev.document != new_cursor.document);
        let same_spot = self.cursor.as_ref().is_some_and(|prev| prev == &new_cursor);
        if !same_spot {
            self.ghost_candidates.clear();
            self.ghost_candidate_index = 0;
        }
        self.cursor = Some(new_cursor.clone());

        if doc_switched {
            self.update_status();
        }
        self.maybe_recheck_missing_key();

        if self.awaiting_selection_for == Some((new_cursor.document, new_cursor.revision)) {
            self.awaiting_selection_for = None;
            if !new_cursor.has_selection && !new_cursor.multi_cursor {
                self.schedule_trigger(
                    new_cursor.document,
                    new_cursor.revision,
                    new_cursor.position,
                    false,
                    TriggerPacing::Normal,
                );
            }
            return;
        }

        if let Some(ref mut pending) = self.pending_trigger {
            if pending.document == new_cursor.document && pending.revision == new_cursor.revision {
                if new_cursor.has_selection || new_cursor.multi_cursor {
                    self.pending_trigger = None;
                } else {
                    pending.position = new_cursor.position;
                }
            }
        }

        if same_spot {
            return;
        }

        if let Some(ref ghost) = self.active_ghost {
            if ghost.document != new_cursor.document
                || ghost.revision != new_cursor.revision
                || ghost.position != new_cursor.position
                || new_cursor.has_selection
                || new_cursor.multi_cursor
            {
                self.active_ghost = None;
                self.cancel_in_flight();
                self.pending_trigger = None;
            }
        }
    }

    fn on_ghost_accepted(&mut self) {
        let accepted = self.active_ghost.take();
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;
        self.just_accepted = accepted.map(|g| (g.document, g.position, g.text));
        self.pending_trigger = None;
        self.awaiting_selection_for = None;
        self.cancel_in_flight();
        self.last_error = None;
        self.update_status();
    }

    fn on_ghost_dismissed(&mut self, params: &Value) {
        let doc_id = params.get("document").and_then(Value::as_u64);
        if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| doc_id.is_none_or(|id| id == g.document))
        {
            self.active_ghost = None;
        }
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;
        self.just_accepted = None;
        let reason = params.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason == "escape" {
            self.pending_trigger = None;
            self.cancel_in_flight();
        }
    }

    fn on_action(&mut self, params: &Value) {
        let Some(action) = params.get("action").and_then(Value::as_str) else {
            return;
        };
        match action {
            "trigger" => {
                if let Some(c) = self.cursor.clone() {
                    if !c.has_selection && !c.multi_cursor {
                        self.last_error = None;
                        self.schedule_trigger(
                            c.document,
                            c.revision,
                            c.position,
                            true,
                            TriggerPacing::Fast,
                        );
                    }
                }
            }
            "toggle" => self.toggle_paused(),
            "next-candidate" | "nextCandidate" => self.cycle_candidate(true),
            "prev-candidate" | "prevCandidate" => self.cycle_candidate(false),
            "next-edit" | "nextEdit" => self.start_next_edit(),
            _ => {}
        }
    }

    fn cycle_candidate(&mut self, forward: bool) {
        let Some(ghost) = self.active_ghost.clone() else {
            return;
        };
        if self.ghost_candidates.len() <= 1 {
            return;
        }
        if !self.is_cursor_still_at(ghost.document, ghost.revision, ghost.position) {
            return;
        }
        let len = self.ghost_candidates.len();
        let next = if forward {
            (self.ghost_candidate_index + 1) % len
        } else {
            (self.ghost_candidate_index + len - 1) % len
        };
        self.ghost_candidate_index = next;
        let text = self.ghost_candidates[next].clone();
        self.publish_ghost(ghost.document, ghost.revision, ghost.position, text);
    }

    fn on_status_clicked(&mut self, params: &Value) {
        let Some(id) = params.get("id").and_then(Value::as_str) else {
            return;
        };
        if id != STATUS_ID {
            return;
        }
        if let Some(err) = &self.last_error {
            if err.is_active(Instant::now()) {
                self.last_error = None;
                self.pending_trigger = None;
                self.update_status();
                return;
            }
        }
        self.toggle_paused();
    }

    fn toggle_paused(&mut self) {
        self.paused = !self.paused;
        if !self.is_auto_enabled() {
            self.pending_trigger = None;
            self.cancel_in_flight();
            self.clear_ghost(true);
        }
        self.update_status();
    }

    // ---------------------------------------------------------------------
    // Responses
    // ---------------------------------------------------------------------

    fn handle_response(&mut self, id: u64, msg: &Value) {
        let Some(entry) = self.pending.remove(&id) else {
            return;
        };
        let tab_id = entry.tab_id;
        if tab_id == self.active_tab_id {
            self.handle_response_entry(entry, msg);
        } else {
            self.with_tab_event(tab_id, true, |engine| {
                engine.handle_response_entry(entry, msg);
            });
        }
    }

    fn handle_response_entry(&mut self, entry: PendingRpcEntry, msg: &Value) {
        if matches!(
            &entry.request,
            PendingRpcRequest::ChatGetSecret { .. }
                | PendingRpcRequest::ChatTestGetSecret { .. }
                | PendingRpcRequest::ChatTitleGetSecret { .. }
                | PendingRpcRequest::ChatProfileModelsGetSecret { .. }
                | PendingRpcRequest::ChatGetEditor { .. }
                | PendingRpcRequest::ChatApplyEdit
                | PendingRpcRequest::ChatShowPage
                | PendingRpcRequest::ChatRename { .. }
                | PendingRpcRequest::ChatPickAuthMethod { .. }
                | PendingRpcRequest::AcpAuthTerminalOpen { .. }
                | PendingRpcRequest::EditorCommand { .. }
                | PendingRpcRequest::EditorKeys { .. }
                | PendingRpcRequest::NextEditGetSecret { .. }
                | PendingRpcRequest::ChatChooseFile { .. }
                | PendingRpcRequest::ChatExportWrite { .. }
                | PendingRpcRequest::ChatExportKeep { .. }
                | PendingRpcRequest::ChatResolveSymbols
                | PendingRpcRequest::AgentWrite { .. }
                | PendingRpcRequest::AgentPatchWrite { .. }
                | PendingRpcRequest::AgentRun { .. }
                | PendingRpcRequest::AgentReview { .. }
                | PendingRpcRequest::AgentHunkWrite { .. }
                | PendingRpcRequest::AgentRevertFile { .. }
                | PendingRpcRequest::AgentSymbols { .. }
                | PendingRpcRequest::AgentLsp { .. }
                | PendingRpcRequest::AgentDiff
                | PendingRpcRequest::AgentBackgroundOpen { .. }
                | PendingRpcRequest::AgentTerminalOutput { .. }
                | PendingRpcRequest::BackgroundTerminalControl { .. }
                | PendingRpcRequest::AgentSubagentGetSecret { .. }
                | PendingRpcRequest::AcpWrite { .. }
        ) {
            self.chat_handle_response(entry.request, msg);
            return;
        }
        match entry.request {
            PendingRpcRequest::GetSecret {
                provider,
                notify_if_missing,
                retry_trigger,
            } => self.on_api_key_response(provider, msg, notify_if_missing, retry_trigger),
            PendingRpcRequest::ResyncEditor => {
                if let Some(result) = msg.get("result").filter(|r| r.is_object()) {
                    if let Some(doc_id) = self.docs.open_from_params(result) {
                        log_debug!("resynced document {}", doc_id);
                        self.update_status();
                    }
                }
            }
            PendingRpcRequest::LspServers { document } => {
                let encoding = msg
                    .get("result")
                    .and_then(|r| r.get("servers"))
                    .and_then(Value::as_array)
                    .and_then(|list| list.first())
                    .map(|server| {
                        LspEncoding::from_name(
                            server
                                .get("encoding")
                                .and_then(Value::as_str)
                                .unwrap_or("utf-16"),
                        )
                    });
                if self.docs.get(document).is_some() {
                    log_debug!(
                        "lsp attached for document {}: {}",
                        document,
                        encoding.is_some()
                    );
                    self.lsp.insert(document, encoding);
                }
            }
            PendingRpcRequest::LspLookup {
                document,
                revision,
                method,
                symbol,
            } => self.on_lsp_lookup_response(document, revision, &method, symbol, msg),
            PendingRpcRequest::LspDiagnostics { document } => {
                let lsp_result = msg.get("result").and_then(|r| r.get("result"));
                if let Some(result) = lsp_result {
                    if !result.is_null() {
                        let items = parse_lsp_diagnostics(result);
                        if !items.is_empty() {
                            self.context.record_diagnostics(document, items);
                        }
                        self.publish_lsp_diagnostics(document, result);
                    }
                }
            }
            PendingRpcRequest::TerminalOpen => {
                if let Some(id) = msg.pointer("/result/id").and_then(Value::as_u64) {
                    self.chat.winc_terminal_id = Some(id);
                    self.terminal_history
                        .push("winc terminal", format!("Opened terminal #{id}"));
                    self.terminal_poll_at = Some(Instant::now() + Duration::from_millis(300));
                }
            }
            PendingRpcRequest::TerminalList => {
                if let Some(id) = self.chat.winc_terminal_id {
                    let request_id = self.alloc_id();
                    self.pending.insert(
                        request_id,
                        PendingRpcEntry {
                            sent_at: Instant::now(),
                            tab_id: self.active_tab_id,
                            request: PendingRpcRequest::TerminalOutput,
                        },
                    );
                    self.rpc.request(
                        request_id,
                        "winc/terminalOutput",
                        json!({ "id": id, "limit": 8192 }),
                    );
                }
            }
            PendingRpcRequest::TerminalOutput => {
                if let Some(output) = msg
                    .pointer("/result/output")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|output| !output.is_empty())
                {
                    self.terminal_history.set_latest("winc terminal", output);
                }
                if self.chat.winc_terminal_id.is_some() {
                    self.terminal_poll_at = Some(Instant::now() + Duration::from_millis(1500));
                }
            }
            PendingRpcRequest::Ignore => {}
            PendingRpcRequest::ChatGetSecret { .. }
            | PendingRpcRequest::ChatTestGetSecret { .. }
            | PendingRpcRequest::ChatTitleGetSecret { .. }
            | PendingRpcRequest::ChatProfileModelsGetSecret { .. }
            | PendingRpcRequest::ChatGetEditor { .. }
            | PendingRpcRequest::ChatApplyEdit
            | PendingRpcRequest::ChatShowPage
            | PendingRpcRequest::ChatRename { .. }
            | PendingRpcRequest::ChatPickAuthMethod { .. }
            | PendingRpcRequest::AcpAuthTerminalOpen { .. }
            | PendingRpcRequest::EditorCommand { .. }
            | PendingRpcRequest::EditorKeys { .. }
            | PendingRpcRequest::NextEditGetSecret { .. }
            | PendingRpcRequest::ChatChooseFile { .. }
            | PendingRpcRequest::ChatExportWrite { .. }
            | PendingRpcRequest::ChatExportKeep { .. }
            | PendingRpcRequest::ChatResolveSymbols
            | PendingRpcRequest::AgentWrite { .. }
            | PendingRpcRequest::AgentPatchWrite { .. }
            | PendingRpcRequest::AgentRun { .. }
            | PendingRpcRequest::AgentReview { .. }
            | PendingRpcRequest::AgentHunkWrite { .. }
            | PendingRpcRequest::AgentRevertFile { .. }
            | PendingRpcRequest::AgentSymbols { .. }
            | PendingRpcRequest::AgentLsp { .. }
            | PendingRpcRequest::AgentDiff
            | PendingRpcRequest::AgentBackgroundOpen { .. }
            | PendingRpcRequest::AgentTerminalOutput { .. }
            | PendingRpcRequest::BackgroundTerminalControl { .. }
            | PendingRpcRequest::AgentSubagentGetSecret { .. }
            | PendingRpcRequest::AcpWrite { .. } => unreachable!("handled above"),
        }
    }

    fn on_lsp_lookup_response(
        &mut self,
        document: u64,
        _revision: u64,
        method: &str,
        symbol: String,
        msg: &Value,
    ) {
        let Some(result_obj) = msg.get("result") else {
            return;
        };
        let Some(lsp_result) = result_obj.get("result") else {
            return;
        };
        if lsp_result.is_null() {
            return;
        }
        if method == "textDocument/hover" {
            if let Some(text) = parse_lsp_hover_text(lsp_result) {
                if let Some(doc) = self.docs.get(document) {
                    let path = doc.path.clone().unwrap_or_default();
                    let display_path = doc
                        .path
                        .as_deref()
                        .map(|p| format_display_path(p, self.workspace_root.as_deref()))
                        .unwrap_or_else(|| doc.name.clone());
                    self.context.record_lsp_definition(LspDefinitionEntry {
                        symbol,
                        path,
                        display_path,
                        start_line: 0,
                        content: text,
                        hover: true,
                    });
                }
            }
            return;
        }

        self.sensitive.refresh();
        let locations = parse_lsp_locations(lsp_result);
        let root = self.workspace_root.clone();
        for location in locations.into_iter().take(2) {
            let name = location
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if self.sensitive.is_sensitive(Some(&location.path), name) {
                continue;
            }
            let content = if let Some(open) = self
                .docs
                .iter()
                .find(|(_, d)| d.path.as_deref() == Some(location.path.as_path()))
                .map(|(_, d)| d)
            {
                extract_rope_lines(&open.rope, location.start_line, location.end_line)
            } else {
                match self.context.read_disk_cached(&location.path) {
                    Some(text) => extract_text_lines(&text, location.start_line, location.end_line),
                    None => continue,
                }
            };
            if content.trim().is_empty() {
                continue;
            }
            let display_path = format_display_path(&location.path, root.as_deref());
            self.context.record_lsp_definition(LspDefinitionEntry {
                symbol: symbol.clone(),
                path: location.path,
                display_path,
                start_line: location.start_line,
                content,
                hover: false,
            });
        }
    }

    fn on_api_key_response(
        &mut self,
        provider: Provider,
        msg: &Value,
        notify_if_missing: bool,
        retry_trigger: Option<PendingTrigger>,
    ) {
        if provider != self.config.provider {
            return;
        }
        let old_key = self.api_key.clone();
        let value = msg
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|v| !v.trim().is_empty());
        self.api_key = value;
        self.api_key_loaded = true;
        self.api_key_provider = Some(provider);
        self.api_key_recheck_at = Some(Instant::now() + API_KEY_RECHECK_COOLDOWN);

        if self.api_key.is_some() && self.api_key != old_key {
            self.last_error = None;
            self.missing_key_poll = None;
            if let Some(t) = retry_trigger {
                self.resume_trigger(t);
            }
        } else if self.api_key.is_none() && notify_if_missing {
            self.rpc
                .show_notice(&self.locale.notice_missing_key(provider.display_name()));
        }
        self.update_status();
    }

    // ---------------------------------------------------------------------
    // Triggers and requests
    // ---------------------------------------------------------------------

    fn is_auto_enabled(&self) -> bool {
        !self.paused
    }

    fn is_auto_backed_off(&self) -> bool {
        self.last_error
            .as_ref()
            .is_some_and(|e| e.is_active(Instant::now()))
    }

    fn has_attached_lsp(&self, document: u64) -> bool {
        self.lsp.get(&document).is_some_and(|v| v.is_some())
    }

    fn lsp_encoding(&self, document: u64) -> LspEncoding {
        self.lsp.get(&document).and_then(|v| *v).unwrap_or_default()
    }

    /// Asks Winc's attached language server for definitions / hover of the symbol under
    /// the cursor; results are cached in the context engine and injected into later prompts.
    fn prefetch_lsp_context(&mut self, document: u64, revision: u64, position: Position) {
        if !self.has_attached_lsp(document) || self.is_doc_sensitive(document) {
            return;
        }
        let doc_uri = self
            .docs
            .get(document)
            .and_then(|doc| doc.path.as_deref())
            .map(file_uri_from_path);
        if let Some(uri) = doc_uri {
            let already_pending = self
                .pending
                .values()
                .any(|e| matches!(&e.request, PendingRpcRequest::LspDiagnostics { document: d } if *d == document));
            if !self.context.has_recent_diagnostics(document) && !already_pending {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::LspDiagnostics { document },
                    },
                );
                self.rpc.lsp_request(
                    id,
                    document,
                    revision,
                    "textDocument/diagnostic",
                    serde_json::json!({ "textDocument": { "uri": uri } }),
                );
            }
        }
        let prepared = {
            let Some(doc) = self.docs.get(document) else {
                return;
            };
            let Some(target) = find_lsp_query_symbol(doc, position) else {
                return;
            };
            let Some(path) = doc.path.clone() else {
                return;
            };
            let encoding = self.lsp_encoding(document);
            let Some((line, character)) = to_lsp_position(doc, target.position, encoding) else {
                return;
            };
            (target.symbol, file_uri_from_path(&path), line, character)
        };
        let (symbol, uri, line, character) = prepared;
        if self.context.has_recent_lsp_symbol(&symbol) {
            return;
        }
        let params = serde_json::json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        });
        for method in [
            "textDocument/typeDefinition",
            "textDocument/definition",
            "textDocument/hover",
        ] {
            let already_pending = self.pending.values().any(|e| {
                matches!(
                    &e.request,
                    PendingRpcRequest::LspLookup {
                        document: d,
                        method: m,
                        symbol: s,
                        ..
                    } if *d == document && m == method && s == &symbol
                )
            });
            if already_pending {
                continue;
            }
            let id = self.alloc_id();
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::LspLookup {
                        document,
                        revision,
                        method: method.to_owned(),
                        symbol: symbol.clone(),
                    },
                },
            );
            self.rpc
                .lsp_request(id, document, revision, method, params.clone());
        }
    }

    fn classify_trigger_pacing(
        &self,
        document: u64,
        position: Position,
        inserted: &str,
    ) -> TriggerPacing {
        if is_fast_trigger(inserted) {
            return TriggerPacing::Fast;
        }
        if self.has_attached_lsp(document)
            && self
                .docs
                .get(document)
                .is_some_and(|doc| is_lsp_yield_trigger(doc, position, inserted))
        {
            return TriggerPacing::SuppressForLsp;
        }
        TriggerPacing::Normal
    }

    fn schedule_trigger(
        &mut self,
        document: u64,
        revision: u64,
        position: Position,
        manual: bool,
        pacing: TriggerPacing,
    ) {
        if !self.capabilities.ghost_supported {
            return;
        }
        if !manual && !self.is_auto_enabled() {
            return;
        }
        if self.is_doc_sensitive(document) {
            self.pending_trigger = None;
            if manual {
                self.rpc.show_notice(self.locale.notice_protected_file());
            }
            self.update_status();
            return;
        }
        if !manual && self.is_auto_backed_off() {
            return;
        }
        let Some(doc) = self.docs.get(document) else {
            return;
        };
        if doc.read_only || doc.desynced {
            return;
        }
        if !manual && self.config.is_language_disabled(&doc.language) {
            return;
        }
        if !manual && pacing == TriggerPacing::SuppressForLsp {
            self.pending_trigger = None;
            log_debug!(
                "auto-trigger suppressed (lsp): doc={} rev={} pos={}:{}",
                document,
                revision,
                position.line,
                position.column,
            );
            self.prefetch_lsp_context(document, revision, position);
            return;
        }

        let delay_ms = if manual {
            0
        } else {
            match pacing {
                TriggerPacing::Fast => (self.config.debounce_ms * 3 / 4).max(120),
                TriggerPacing::Normal | TriggerPacing::SuppressForLsp => self.config.debounce_ms,
            }
        };
        self.pending_trigger = Some(PendingTrigger {
            document,
            revision,
            position,
            manual,
            deadline: Instant::now() + Duration::from_millis(delay_ms),
        });
        // Overlap the LSP lookup with the typing debounce window.
        self.prefetch_lsp_context(document, revision, position);
    }

    fn resume_trigger(&mut self, t: PendingTrigger) {
        let doc_ok = self
            .docs
            .get(t.document)
            .is_some_and(|d| d.revision == t.revision && !d.read_only && !d.desynced);
        let cursor_ok = self.cursor.as_ref().is_none_or(|c| {
            c.document == t.document
                && c.position == t.position
                && !c.has_selection
                && !c.multi_cursor
        });
        if !doc_ok || !cursor_ok || self.is_doc_sensitive(t.document) {
            return;
        }
        self.pending_trigger = Some(PendingTrigger {
            deadline: Instant::now(),
            ..t
        });
    }

    fn has_key(&self) -> bool {
        self.api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    fn current_config_issue(&self) -> Option<ConfigIssue> {
        if self.config.provider.requires_api_key() && !self.api_key_loaded {
            if self.config.effective_base_url().is_none() {
                return Some(ConfigIssue::MissingBaseUrl);
            }
            if self.config.effective_model().is_none() {
                return Some(ConfigIssue::MissingModel);
            }
            return None;
        }
        let has_key = if self.config.provider.requires_api_key() {
            self.has_key()
        } else {
            true
        };
        self.config.config_issue(has_key)
    }

    fn fire_pending_trigger(&mut self) {
        self.evict_stale_pending_rpc();
        let Some(trigger) = self.pending_trigger.take() else {
            return;
        };
        if self.is_doc_sensitive(trigger.document) {
            if trigger.manual {
                self.rpc.show_notice(self.locale.notice_protected_file());
            }
            self.update_status();
            return;
        }
        if !trigger.manual && self.is_auto_backed_off() {
            return;
        }
        let Some(doc) = self.docs.get(trigger.document).cloned() else {
            return;
        };
        if doc.revision != trigger.revision || doc.read_only || doc.desynced {
            return;
        }
        if let Some(ref c) = self.cursor {
            if c.document != trigger.document
                || c.position != trigger.position
                || c.has_selection
                || c.multi_cursor
            {
                return;
            }
        }

        // Waiting for the keychain read of the active provider's secret.
        if self.config.provider.requires_api_key()
            && !self.api_key_loaded
            && self.config.effective_base_url().is_some()
            && self.config.effective_model().is_some()
        {
            if !self.has_pending_secret_query() {
                self.request_api_key(trigger.manual, Some(trigger));
            }
            self.update_status();
            return;
        }

        let api_key = self.api_key.clone().unwrap_or_default();
        if let Some(issue) = self.current_config_issue() {
            if issue == ConfigIssue::MissingApiKey {
                self.arm_missing_key_poll();
                self.maybe_recheck_missing_key();
                self.update_status();
                return;
            }
            if trigger.manual {
                let notice = self
                    .locale
                    .notice_config_issue(issue, self.config.provider.display_name());
                self.rpc.show_notice(&notice);
            }
            self.update_status();
            return;
        }

        let (Some(base_url), Some(model_name)) = (
            self.config.effective_base_url().map(ToOwned::to_owned),
            self.config.effective_model().map(ToOwned::to_owned),
        ) else {
            self.update_status();
            return;
        };

        let Some(ctx) = extract_fim_context(
            &doc,
            trigger.position,
            self.config.prefix_chars(),
            self.config.suffix_chars(),
            self.config.multiline,
        ) else {
            return;
        };

        if !trigger.manual && ctx.prefix.trim().is_empty() && ctx.suffix.trim().is_empty() {
            return;
        }

        let mut context_header = if self.config.cross_file_chars() >= 128 {
            self.context.build_header(
                &doc,
                trigger.position,
                &self.docs,
                &self.sensitive,
                self.config.cross_file_chars(),
                trigger.manual,
            )
        } else {
            String::new()
        };
        let terminal = if self.config.terminal_context {
            self.terminal_history.latest_text(1500)
        } else {
            None
        };
        let clipboard = if self.config.clipboard_context {
            let text = if let Ok(override_text) = std::env::var("WINC_COMPLETE_CLIPBOARD_TEXT") {
                Some(override_text)
            } else {
                crate::chat::context_extras::read_clipboard_text().ok()
            };
            text.map(|text| crate::autocomplete::context::sanitize_clipboard(&text, 2000))
                .filter(|text| !text.trim().is_empty())
        } else {
            None
        };
        let extra = crate::autocomplete::context::extra_context_header(
            terminal.as_deref(),
            clipboard.as_deref(),
            2000,
        );
        if !extra.is_empty() {
            if !context_header.is_empty() {
                context_header.push_str("\n\n");
            }
            context_header.push_str(&extra);
        }
        let file_path = doc
            .path
            .as_deref()
            .map(|p| format_display_path(p, self.workspace_root.as_deref()))
            .unwrap_or_else(|| doc.name.clone());
        let repo_name = self
            .workspace_root
            .as_ref()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let cache_key = CompletionCache::make_key(
            self.config.provider.as_str(),
            &base_url,
            &model_name,
            &self.config.template,
            &context_header,
            &ctx.prefix,
            &ctx.suffix,
            ctx.single_line,
        );
        if !trigger.manual {
            if let Some(cached) = self.cache.get(cache_key) {
                self.stats.cache_served_local += 1;
                log_debug!(
                    "cache hit: doc={} rev={}",
                    trigger.document,
                    trigger.revision
                );
                self.publish_ghost(trigger.document, trigger.revision, trigger.position, cached);
                self.update_status();
                return;
            }
        }

        self.cancel_in_flight();
        let seq = self.in_flight_seq;
        self.in_flight = Some(InFlight { seq });

        let semantic = self
            .embedding_config()
            .zip(self.embeddings_index.clone())
            .map(|(cfg, index)| {
                let mut query: String = ctx.prefix.chars().rev().take(1500).collect();
                query = query.chars().rev().collect();
                query.push('\n');
                query.extend(ctx.suffix.chars().take(500));
                (cfg, index, query)
            });
        let fim_req = FimRequest {
            provider: self.config.provider,
            base_url,
            api_key,
            model: model_name,
            template: self.config.template.clone(),
            prefix: ctx.prefix,
            suffix: ctx.suffix,
            context: context_header,
            file_path,
            repo_name,
            max_tokens: if self.config.max_output_tokens > 0 {
                self.config
                    .max_tokens()
                    .min(self.config.max_output_tokens.min(u32::MAX as u64) as u32)
                    .max(1)
            } else {
                self.config.max_tokens()
            },
            single_line: ctx.single_line,
            max_bytes: self.capabilities.max_ghost_bytes,
            max_lines: self.capabilities.max_ghost_lines,
            candidates: self.config.candidate_count.clamp(1, 4),
            reasoning_effort: self.config.reasoning_effort.clone(),
        };

        self.last_error = None;
        self.update_status();
        log_debug!(
            "req #{}: doc={} rev={} pos={}:{} model={} single_line={} prompt_bytes={} suffix_bytes={} ctx_bytes={}",
            seq,
            trigger.document,
            trigger.revision,
            trigger.position.line,
            trigger.position.column,
            fim_req.model,
            fim_req.single_line,
            fim_req.prefix.len(),
            fim_req.suffix.len(),
            fim_req.context.len(),
        );

        let client = self.fim.clone();
        let worker_tx = self.worker_tx.clone();
        let document = trigger.document;
        let revision = trigger.revision;
        let position = trigger.position;
        let single_line = fim_req.single_line;

        let handle = tokio::spawn(async move {
            let mut fim_req = fim_req;
            if let Some((cfg, index, query)) = semantic {
                if let Ok(http) = reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(20))
                    .build()
                {
                    if let Ok(mut vectors) =
                        crate::autocomplete::embeddings::fetch_embeddings(&http, &cfg, &[query])
                            .await
                    {
                        if let Some(vector) = vectors.pop() {
                            let results =
                                crate::autocomplete::embeddings::search(&index, &vector, 4);
                            if !results.is_empty() {
                                if !fim_req.context.is_empty() {
                                    fim_req.context.push_str("\n\n");
                                }
                                fim_req.context.push_str("// Semantic codebase matches:\n");
                                fim_req.context.push_str(
                                    &crate::autocomplete::embeddings::format_results(
                                        &results, 2500,
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            let partial_tx = worker_tx.clone();
            let partial_suffix = fim_req.suffix.clone();
            let result = client
                .complete_streaming(&fim_req, move |partial| {
                    let _ = partial_tx.send(WorkerEvent::Partial {
                        seq,
                        document,
                        revision,
                        position,
                        suffix: partial_suffix.clone(),
                        single_line,
                        raw: partial.to_owned(),
                    });
                })
                .await;
            let _ = worker_tx.send(WorkerEvent::Done {
                seq,
                document,
                revision,
                position,
                suffix: fim_req.suffix.clone(),
                single_line,
                cache_key,
                candidates: result
                    .as_ref()
                    .map(|response| response.candidates.clone())
                    .unwrap_or_default(),
                result,
            });
        });

        self.in_flight_task = Some(handle);
    }

    fn is_cursor_still_at(&self, document: u64, revision: u64, position: Position) -> bool {
        let Some(doc) = self.docs.get(document) else {
            return false;
        };
        if doc.revision != revision || doc.read_only {
            return false;
        }
        self.cursor.as_ref().is_none_or(|c| {
            c.document == document && c.position == position && !c.has_selection && !c.multi_cursor
        })
    }

    fn publish_ghost(&mut self, document: u64, revision: u64, position: Position, text: String) {
        if self.active_ghost.as_ref().is_some_and(|g| {
            g.document == document
                && g.revision == revision
                && g.position == position
                && g.text == text
        }) {
            return;
        }
        self.active_ghost = Some(ActiveGhost {
            document,
            revision,
            position,
            text: text.clone(),
        });
        self.rpc.set_ghost_text(document, revision, position, &text);
        self.rpc.notify(
            "winc/setDecorations",
            json!({
                "document": document,
                "revision": revision,
                "items": [{
                    "line": position.line,
                    "text": "AI",
                    "icon": "winc:generate",
                    "color": "accent",
                    "tooltip": "Winc Complete suggestion (Tab to accept, Esc to dismiss)",
                    "id": "winc-complete-ghost"
                }]
            }),
        );
    }

    fn clear_ghost(&mut self, notify_editor: bool) {
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;
        if let Some(ghost) = self.active_ghost.take() {
            if notify_editor {
                if let Some(doc) = self.docs.get(ghost.document) {
                    self.rpc
                        .set_ghost_text(ghost.document, doc.revision, ghost.position, "");
                    self.rpc.notify(
                        "winc/setDecorations",
                        json!({
                            "document": ghost.document,
                            "revision": doc.revision,
                            "items": []
                        }),
                    );
                }
            }
        }
    }

    fn winc_file_ref(&self, path: &std::path::Path) -> String {
        if let Some(root) = &self.workspace_root {
            if let Ok(root) = root.canonicalize() {
                if let Ok(rel) = path.strip_prefix(&root) {
                    return rel.to_string_lossy().replace('\\', "/");
                }
            }
        }
        path.to_string_lossy().replace('\\', "/")
    }

    fn publish_lsp_diagnostics(&self, document: u64, result: &Value) {
        let Some(doc) = self.docs.get(document) else {
            return;
        };
        let Some(path) = doc.path.clone() else {
            return;
        };
        let items = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.as_array());
        let Some(items) = items else {
            return;
        };
        let diag_items: Vec<Value> = items
            .iter()
            .take(1000)
            .filter_map(|item| {
                let range = item.get("range")?;
                let start_line = range.pointer("/start/line")?.as_u64()? + 1;
                let start_col = range
                    .pointer("/start/character")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    + 1;
                let severity = match item.get("severity").and_then(Value::as_u64) {
                    Some(1) => "error",
                    Some(2) => "warning",
                    Some(3) => "info",
                    _ => "hint",
                };
                let message = item
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut obj = json!({
                    "start": { "line": start_line, "column": start_col },
                    "severity": severity,
                    "message": message,
                });
                if let Some(end_line) = range.pointer("/end/line").and_then(Value::as_u64) {
                    let end_col = range
                        .pointer("/end/character")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        + 1;
                    obj["end"] = json!({
                        "line": end_line + 1,
                        "column": end_col,
                    });
                }
                if let Some(code) = item.get("code") {
                    let code = code
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| code.to_string());
                    if !code.is_empty() {
                        obj["code"] = json!(code);
                    }
                }
                Some(obj)
            })
            .collect();
        let path_ref = self.winc_file_ref(&path);
        self.rpc.notify(
            "winc/setDiagnostics",
            json!({
                "files": [{
                    "path": path_ref,
                    "revision": doc.revision,
                    "items": diag_items,
                }]
            }),
        );
    }

    // ---------------------------------------------------------------------
    // Secrets and status
    // ---------------------------------------------------------------------

    fn alloc_id(&mut self) -> u64 {
        self.next_rpc_id = self.next_rpc_id.wrapping_add(1);
        self.next_rpc_id
    }

    fn request_api_key(&mut self, notify_if_missing: bool, retry_trigger: Option<PendingTrigger>) {
        let Some(key_name) = self.api_key_setting.clone() else {
            self.api_key = None;
            self.api_key_loaded = true;
            self.api_key_provider = Some(self.config.provider);
            self.missing_key_poll = None;
            if let Some(t) = retry_trigger {
                self.resume_trigger(t);
            }
            self.update_status();
            return;
        };
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::GetSecret {
                    provider: self.config.provider,
                    notify_if_missing,
                    retry_trigger,
                },
            },
        );
        self.rpc.get_secret(id, &key_name);
    }

    fn has_pending_secret_query(&self) -> bool {
        self.pending
            .values()
            .any(|e| matches!(e.request, PendingRpcRequest::GetSecret { .. }))
    }

    fn arm_missing_key_poll(&mut self) {
        if self.api_key_setting.is_some() {
            self.missing_key_poll = Some((
                Instant::now() + API_KEY_POLL_INTERVAL,
                API_KEY_POLL_MAX_TICKS,
            ));
        }
    }

    fn maybe_recheck_missing_key(&mut self) {
        if !self.config.provider.requires_api_key() || self.has_key() {
            return;
        }
        if self.has_pending_secret_query() {
            return;
        }
        if self.api_key_recheck_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.request_api_key(false, None);
    }

    fn request_resync_editor(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ResyncEditor,
            },
        );
        self.rpc.get_editor(id, true);
    }

    fn request_lsp_servers(&mut self, document: u64) {
        if self.is_doc_sensitive(document) {
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::LspServers { document },
            },
        );
        self.rpc.lsp_servers(id, document);
    }

    fn evict_stale_pending_rpc(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|_, e| now.duration_since(e.sent_at) < PENDING_RPC_TTL);
    }

    fn is_doc_sensitive(&self, id: u64) -> bool {
        self.docs
            .get(id)
            .is_some_and(|doc| self.sensitive.is_sensitive(doc.path.as_deref(), &doc.name))
    }

    fn update_status(&mut self) {
        let (text, tooltip) = self.status_text();
        self.rpc.set_status(STATUS_ID, Some(&text), Some(&tooltip));
    }

    fn status_text(&self) -> (String, String) {
        let now = Instant::now();
        let provider = self.config.provider;
        let model = self.config.effective_model().unwrap_or("");
        let base_tip = format!(
            "Winc Complete · {}/{} · ctx {} · req {} · local {} · tokens {}+{} · cache hit {}/{}",
            provider.as_str(),
            if model.is_empty() { "<unset>" } else { model },
            self.config.context_size.as_str(),
            self.stats.requests,
            self.stats.cache_served_local,
            self.stats.prompt_tokens,
            self.stats.completion_tokens,
            self.stats.cache_hit_tokens,
            self.stats.cache_hit_tokens + self.stats.cache_miss_tokens,
        );

        if !self.capabilities.ghost_supported {
            return (self.locale.upgrade_winc().to_owned(), base_tip);
        }
        if self.paused {
            return (self.locale.paused().to_owned(), base_tip);
        }
        if let Some(issue) = self.current_config_issue() {
            let label = match issue {
                ConfigIssue::MissingApiKey => self.locale.no_key(),
                ConfigIssue::MissingBaseUrl => self.locale.no_url(),
                ConfigIssue::MissingModel => self.locale.no_model(),
            };
            return (label.to_owned(), base_tip);
        }
        if let Some(err) = &self.last_error {
            if err.is_active(now) {
                return (
                    err.kind.label(self.locale).to_owned(),
                    format!("{base_tip}\n{}", err.detail),
                );
            }
        }
        let short = if model.is_empty() {
            provider.display_name().to_owned()
        } else {
            truncate_chars(model, 24)
        };
        (short, base_tip)
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn extract_rope_lines(rope: &ropey::Rope, start_line: usize, end_line: usize) -> String {
    let len_lines = rope.len_lines();
    let start_idx = start_line.saturating_sub(1).min(len_lines);
    let end_idx = end_line.max(start_line).min(len_lines);
    if start_idx >= end_idx || start_idx >= len_lines {
        return String::new();
    }
    let start_char = rope.line_to_char(start_idx);
    let end_char = if end_idx >= len_lines {
        rope.len_chars()
    } else {
        rope.line_to_char(end_idx)
    };
    if start_char >= end_char {
        return String::new();
    }
    rope.slice(start_char..end_char).to_string()
}

fn extract_text_lines(text: &str, start_line: usize, end_line: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start_idx = start_line.saturating_sub(1).min(lines.len());
    let end_idx = end_line.max(start_line).min(lines.len());
    if start_idx >= end_idx {
        return String::new();
    }
    lines[start_idx..end_idx].join("\n")
}

fn extract_workspace_root(params: &Value) -> Option<PathBuf> {
    if let Some(ws) = params.get("workspace") {
        if let Some(s) = ws.as_str().filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(s));
        }
        if let Some(s) = ws
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(s));
        }
    }
    // `winc/workspaceChanged` passes a `place(root)` object directly (`{ path, remote }`).
    if let Some(s) = params
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(s));
    }
    if let Some(folders) = params.get("folders").and_then(Value::as_array) {
        if let Some(first) = folders.first() {
            if let Some(s) = first.as_str().filter(|s| !s.is_empty()) {
                return Some(PathBuf::from(s));
            }
            if let Some(s) = first
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

/// Extracts local extra workspace folders from Winc `folders` payloads (skipping remote folders).
fn extract_workspace_folders(params: &Value) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    let Some(items) = params.get("folders").and_then(Value::as_array) else {
        return folders;
    };
    for item in items {
        if item.get("remote").is_some_and(|remote| !remote.is_null()) {
            continue;
        }
        let path = item
            .as_str()
            .or_else(|| item.get("path").and_then(Value::as_str))
            .map(str::trim)
            .filter(|path| !path.is_empty());
        if let Some(path) = path {
            let folder = PathBuf::from(path);
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders
}

/// Builds the `winc/completion` reply. Automatic triggers return no items so the completion
/// list never competes with ghost text; a manual invoke (`Ctrl+Space`) offers all fetched
/// candidates (starting with the active ghost suggestion) as completion-list items.
fn completion_reply(params: &Value, ghost: Option<&ActiveGhost>, candidates: &[String]) -> Value {
    let empty = json!({ "items": [] });
    if params.get("trigger").and_then(Value::as_str) != Some("invoked") {
        return empty;
    }
    let Some(ghost) = ghost else {
        return empty;
    };
    if ghost.text.trim().is_empty() {
        return empty;
    }
    let document = params.get("document").and_then(Value::as_u64);
    let position = params.get("position").and_then(Position::from_json);
    if document != Some(ghost.document) || position != Some(ghost.position) {
        return empty;
    }
    let mut texts: Vec<&str> = Vec::new();
    for candidate in
        std::iter::once(ghost.text.as_str()).chain(candidates.iter().map(String::as_str))
    {
        let candidate = candidate.trim_end();
        if candidate.trim().is_empty()
            || texts
                .iter()
                .any(|existing| existing.trim() == candidate.trim())
        {
            continue;
        }
        texts.push(candidate);
        if texts.len() >= 4 {
            break;
        }
    }
    let mut items = Vec::new();
    for (index, text) in texts.iter().enumerate() {
        let mut insert_text = String::new();
        for ch in text.chars() {
            if insert_text.len() + ch.len_utf8() > 16 * 1024 {
                break;
            }
            insert_text.push(ch);
        }
        if insert_text.is_empty() {
            continue;
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Winc Complete");
        let label: String = first_line.chars().take(80).collect();
        items.push(json!({
            "label": label,
            "kind": 1,
            "detail": if texts.len() > 1 {
                format!("Winc Complete ({}/{})", index + 1, texts.len())
            } else {
                "Winc Complete".to_owned()
            },
            "insertText": insert_text,
            "snippet": false,
            "range": { "start": ghost.position.to_json(), "end": ghost.position.to_json() }
        }));
    }
    if items.is_empty() {
        return empty;
    }
    let mut reply = json!({ "items": items });
    if let Some(items) = params.get("items").and_then(Value::as_array) {
        let keep: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let insert = item
                    .get("insertText")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                !texts.iter().any(|text| text.trim() == insert)
            })
            .map(|(index, _)| index)
            .collect();
        reply["keep"] = json!(keep);
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ghost() -> ActiveGhost {
        ActiveGhost {
            document: 7,
            revision: 3,
            position: Position { line: 4, column: 9 },
            text: "println!(\"hi\");\n}".into(),
        }
    }

    #[test]
    fn extracts_workspace_root_and_extra_folders() {
        let init = json!({
            "workspace": { "path": "C:/work/root" },
            "folders": [
                { "path": "C:/work/extra", "remote": null },
                { "path": "/remote/path", "remote": { "host": "box", "path": "/remote/path" } },
                "C:/work/string-extra"
            ]
        });
        assert_eq!(
            extract_workspace_root(&init),
            Some(PathBuf::from("C:/work/root"))
        );
        assert_eq!(
            extract_workspace_folders(&init),
            vec![
                PathBuf::from("C:/work/extra"),
                PathBuf::from("C:/work/string-extra")
            ]
        );
        let changed = json!({ "path": "C:/work/new-root", "remote": null });
        assert_eq!(
            extract_workspace_root(&changed),
            Some(PathBuf::from("C:/work/new-root"))
        );
        assert!(extract_workspace_folders(&changed).is_empty());
        assert_eq!(
            extract_workspace_folders(&json!({
                "folders": [{ "path": "C:/work/extra" }, { "path": "C:/work/extra" }]
            })),
            vec![PathBuf::from("C:/work/extra")]
        );
    }

    #[test]
    fn completion_popup_only_answers_manual_invoke() {
        let ghost = ghost();
        let invoked = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "invoked"
        });
        let reply = completion_reply(&invoked, Some(&ghost), &[]);
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["insertText"], "println!(\"hi\");\n}");
        let multi = completion_reply(
            &invoked,
            Some(&ghost),
            &["return 0;".to_owned(), "println!(\"hi\");\n}".to_owned()],
        );
        let multi_items = multi["items"].as_array().unwrap();
        assert_eq!(multi_items.len(), 2);
        assert_eq!(multi_items[1]["insertText"], "return 0;");
        assert_eq!(
            items[0]["range"]["start"],
            json!({ "line": 4, "column": 9 })
        );
        assert_eq!(items[0]["range"]["end"], json!({ "line": 4, "column": 9 }));

        // Automatic triggers stay empty so the popup does not compete with ghost text.
        let automatic = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "character",
            "character": "."
        });
        assert_eq!(
            completion_reply(&automatic, Some(&ghost), &[])["items"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        // Stale positions or missing ghost return no items.
        let stale = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 5, "column": 1 },
            "trigger": "invoked"
        });
        assert!(completion_reply(&stale, Some(&ghost), &[])["items"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(completion_reply(&invoked, None, &[])["items"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn completion_transform_mode_filters_duplicate_lsp_item() {
        let ghost = ghost();
        let request = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "invoked",
            "items": [
                { "label": "println!", "insertText": "println!(\"hi\");\n}" },
                { "label": "print", "insertText": "print" },
                { "label": "other" }
            ]
        });
        let reply = completion_reply(&request, Some(&ghost), &[]);
        assert_eq!(reply["items"].as_array().unwrap().len(), 1);
        assert_eq!(reply["keep"], json!([1, 2]));
        // Automatic transform requests keep all LSP items and add nothing.
        let automatic = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "character",
            "character": ".",
            "items": [{ "label": "foo", "insertText": "foo" }]
        });
        let reply = completion_reply(&automatic, Some(&ghost), &[]);
        assert!(reply["items"].as_array().unwrap().is_empty());
        assert!(reply.get("keep").is_none());
    }
}
