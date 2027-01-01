//! Builds the Winc page node tree for the Chat/Agent panel and computes incremental
//! node updates while streaming. Pure functions — no I/O or RPC here.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::autocomplete::generate::TokenUsage;
use crate::chat::cost::{self, ModelPrice};
use crate::chat::hunks::hunk_label;
use crate::chat::image::ImageAttachment;
use crate::chat::panel_settings::{
    value_index, QuickModelChoice, ReasoningLevel, SettingsDraft, ACP_AGENT_VALUES,
    APPROVAL_VALUES, BACKEND_VALUES, PROVIDER_VALUES,
};
use crate::chat::session::{extract_first_code_block, ChatMessage, ChatSession, ToolCall};
use crate::chat::tools;
use crate::chat::{
    AcpCompactionState, AcpOptionPickerState, AcpQueuedMessage, AcpSessionPickerState,
    AcpSubagent, AcpSubagentEntry, ConnectionTest, EditedFile, ModelPickerState, TodoItem,
    TodoStatus,
};
use crate::i18n::UiLocale;

pub const PAGE_ID: &str = "chat";
pub const INPUT_ID: &str = "input";
pub const HISTORY_SEARCH_ID: &str = "history_search";
pub const HISTORY_LIST_ID: &str = "history_list";
pub const MODEL_PICKER_SEARCH_ID: &str = "model_picker_search";
pub const MODEL_PICKER_LIST_ID: &str = "model_picker_list";
pub const ACP_OPTION_SEARCH_ID: &str = "acp_option_search";
pub const ACP_OPTION_LIST_ID: &str = "acp_option_list";
pub const ACP_SESSION_SEARCH_ID: &str = "acp_session_search";
pub const ACP_SESSION_LIST_ID: &str = "acp_session_list";
pub const STREAM_NODE_ID: &str = "stream_md";
pub const CHAT_ROOT_ID: &str = "chat_root";
const MAX_MARKDOWN_BYTES: usize = 200 * 1024;

pub const TEMPLATE_VALUES: &[&str] = &[
    "auto",
    "qwen-coder",
    "deepseek",
    "codestral",
    "starcoder",
    "codellama",
    "codegemma",
    "granite4",
    "seed-coder",
    "hole-filler",
];
pub const CONTEXT_SIZE_VALUES: &[&str] = &["compact", "balanced", "large"];
pub const MULTILINE_VALUES: &[&str] = &["auto", "always", "never"];

/// Snapshot of the active ACP session shown by the panel (modes, config options, commands and
/// streaming thought text). Only present while an ACP session is ready in Agent mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpView {
    pub modes: Option<crate::acp::SessionModes>,
    pub config_options: Vec<crate::acp::ConfigOption>,
    pub commands: Vec<crate::acp::AcpCommand>,
    pub thought: String,
}

/// ACP usage snapshot shown in the panel footer (from `usage_update`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpUsageView {
    pub used: u64,
    pub size: u64,
    pub cost: Option<String>,
}

/// One open session tab rendered in the chat header tab bar.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionTabView {
    pub id: u64,
    pub title: String,
    pub active: bool,
    pub streaming: bool,
    /// Waiting for a tool/permission approval.
    pub attention: bool,
}

/// One stored ACP session shown in the top-right menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpSessionView {
    pub id: String,
    pub title: Option<String>,
    pub updated: Option<String>,
    pub cwd: String,
}

/// One ACP authentication method shown in the top-right menu.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpAuthMethodView {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// Header/menu snapshot for the ACP backend (available in both Chat and Agent modes).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpMenuView {
    pub enabled: bool,
    /// Configured ACP preset (`claude`, `codex`, `gemini`, `cline`, `qwen`, `custom`).
    pub current_agent: String,
    pub agent_mode: bool,
    pub session_id: Option<String>,
    pub sessions: Vec<AcpSessionView>,
    pub auth_methods: Vec<AcpAuthMethodView>,
    pub can_load: bool,
    pub can_resume: bool,
    pub can_list: bool,
    pub can_close: bool,
    pub can_delete: bool,
    #[doc = "Experimental session/fork support."]
    pub can_fork: bool,
    pub usage: Option<AcpUsageView>,
    pub sessions_next: Option<String>,
}

/// One MCP server shown in the Agent & context settings tab.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServerView {
    pub name: String,
    pub tools: usize,
    pub prompts: usize,
    pub transport: String,
    pub endpoint: String,
    pub enabled: bool,
    pub builtin: bool,
    /// `connected` / `failed` / `disabled` / `checking` / `ok` / `check_failed` / `not_connected`.
    pub status: String,
    pub detail: String,
    pub open: bool,
}

fn mcp_status_label(status: &str, locale: UiLocale) -> &'static str {
    match (status, locale) {
        ("connected", UiLocale::En) => "Connected",
        ("connected", UiLocale::Zh) => "已连接",
        ("failed", UiLocale::En) => "Failed",
        ("failed", UiLocale::Zh) => "连接失败",
        ("disabled", UiLocale::En) => "Disabled",
        ("disabled", UiLocale::Zh) => "已禁用",
        ("checking", UiLocale::En) => "Checking…",
        ("checking", UiLocale::Zh) => "检查中…",
        ("ok", UiLocale::En) => "Check passed",
        ("ok", UiLocale::Zh) => "检查通过",
        ("check_failed", UiLocale::En) => "Check failed",
        ("check_failed", UiLocale::Zh) => "检查失败",
        (_, UiLocale::En) => "Not connected",
        (_, UiLocale::Zh) => "未连接",
    }
}

/// Action selected from the top-right `+` menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewMenuAction {
    NewChat,
    UseBuiltinAgent,
    UseAcpAgent { preset: String },
    NewAcpChat,
    RefreshAcpSessions,
    SearchAcpSessions,
    LoadAcpSession { id: String, cwd: String, load: bool },
    CloseAcpSession,
    DeleteAcpSession,
    ForkAcpSession,
    Authenticate(String),
    LoadMoreAcpSessions,
}

/// One rendered entry of the top-right `+` menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMenuItem {
    pub action: NewMenuAction,
    pub label: String,
    pub group: Option<String>,
    pub note: Option<String>,
}

/// Builds the entries of the top-right `+` menu. The handler in the host rebuilds the same list
/// from current state and indexes into it by the `winc/change` option index.
pub fn new_menu_items(acp: Option<&AcpMenuView>, locale: UiLocale) -> Vec<NewMenuItem> {
    let new_chat = match locale {
        UiLocale::En => "New chat",
        UiLocale::Zh => "新建聊天",
    };
    let mut items = vec![NewMenuItem {
        action: NewMenuAction::NewChat,
        label: new_chat.to_owned(),
        group: None,
        note: None,
    }];
    let agent_group = match locale {
        UiLocale::En => "Agent backend",
        UiLocale::Zh => "Agent 后端",
    };
    let current_note = match locale {
        UiLocale::En => "current",
        UiLocale::Zh => "当前",
    };
    let builtin_label = match locale {
        UiLocale::En => "Built-in Agent",
        UiLocale::Zh => "内置 Agent",
    };
    items.push(NewMenuItem {
        action: NewMenuAction::UseBuiltinAgent,
        label: builtin_label.to_owned(),
        group: Some(agent_group.to_owned()),
        note: (acp.is_some() && !acp.is_some_and(|view| view.enabled))
            .then(|| current_note.to_owned()),
    });
    for preset in ACP_AGENT_VALUES {
        let is_current = acp.is_some_and(|view| {
            view.enabled && view.current_agent.trim().eq_ignore_ascii_case(preset)
        });
        items.push(NewMenuItem {
            action: NewMenuAction::UseAcpAgent {
                preset: (*preset).to_owned(),
            },
            label: acp_agent_label(preset, locale),
            group: Some(agent_group.to_owned()),
            note: is_current.then(|| current_note.to_owned()),
        });
    }
    let Some(view) = acp.filter(|view| view.enabled) else {
        return items;
    };
    let acp_group = match locale {
        UiLocale::En => "ACP",
        UiLocale::Zh => "ACP",
    };
    let sessions_group = match locale {
        UiLocale::En => "ACP sessions",
        UiLocale::Zh => "ACP 会话",
    };
    let new_acp = match locale {
        UiLocale::En => "New ACP conversation",
        UiLocale::Zh => "新建 ACP 对话",
    };
    items.push(NewMenuItem {
        action: NewMenuAction::NewAcpChat,
        label: new_acp.to_owned(),
        group: Some(acp_group.to_owned()),
        note: None,
    });
    if view.can_list {
        let refresh = match locale {
            UiLocale::En => "Refresh ACP sessions",
            UiLocale::Zh => "刷新 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::RefreshAcpSessions,
            label: refresh.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.can_load || view.can_resume {
        if !view.sessions.is_empty() {
            let search = match locale {
                UiLocale::En => "Search ACP sessions…",
                UiLocale::Zh => "搜索 ACP 会话…",
            };
            items.push(NewMenuItem {
                action: NewMenuAction::SearchAcpSessions,
                label: search.to_owned(),
                group: Some(sessions_group.to_owned()),
                note: None,
            });
        }
        for session in view.sessions.iter().take(20) {
            let title = session
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| session.id.clone());
            let note = session
                .updated
                .as_deref()
                .filter(|updated| !updated.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let cwd = session.cwd.trim();
                    (!cwd.is_empty()).then(|| cwd.to_owned())
                });
            items.push(NewMenuItem {
                action: NewMenuAction::LoadAcpSession {
                    id: session.id.clone(),
                    cwd: session.cwd.clone(),
                    load: view.can_load,
                },
                label: title,
                group: Some(sessions_group.to_owned()),
                note,
            });
        }
        if view
            .sessions_next
            .as_deref()
            .is_some_and(|cursor| !cursor.trim().is_empty())
        {
            let label = match locale {
                UiLocale::En => "Load more ACP sessions",
                UiLocale::Zh => "加载更多 ACP 会话",
            };
            items.push(NewMenuItem {
                action: NewMenuAction::LoadMoreAcpSessions,
                label: label.to_owned(),
                group: Some(sessions_group.to_owned()),
                note: None,
            });
        }
    }
    if view.session_id.is_some() && view.can_close {
        let label = match locale {
            UiLocale::En => "Close current ACP session",
            UiLocale::Zh => "关闭当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::CloseAcpSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.session_id.is_some() && view.can_delete {
        let label = match locale {
            UiLocale::En => "Delete current ACP session",
            UiLocale::Zh => "删除当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::DeleteAcpSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.session_id.is_some() && view.can_fork {
        let label = match locale {
            UiLocale::En => "Fork current ACP session",
            UiLocale::Zh => "派生当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::ForkAcpSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if !view.auth_methods.is_empty() {
        let label = match locale {
            UiLocale::En => "Sign in to ACP agent…",
            UiLocale::Zh => "ACP 登录认证…",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::Authenticate(String::new()),
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    items
}

thread_local! {
    static ACP_VIEW: RefCell<Option<AcpView>> = const { RefCell::new(None) };
    static IMAGE_PREVIEWS: RefCell<bool> = const { RefCell::new(false) };
}

/// Enables/disables Winc `image`/`svg` previews, paste and drop based on host revision.
pub fn set_image_previews(enabled: bool) {
    IMAGE_PREVIEWS.with(|slot| *slot.borrow_mut() = enabled);
}

fn image_previews() -> bool {
    IMAGE_PREVIEWS.with(|slot| *slot.borrow())
}

fn image_preview_node(image: &ImageAttachment, height: Option<u32>, locale: UiLocale) -> Value {
    if !image.can_preview() {
        let note = match locale {
            UiLocale::En => format!("[Image preview unavailable: {}]", image.name),
            UiLocale::Zh => format!("[图片预览不可用：{}]", image.name),
        };
        return muted_text(&note);
    }
    match image.winc_key() {
        Ok(key) => {
            let mut node = json!({
                "type": if image.is_svg() { "svg" } else { "image" },
                "key": key,
                "alt": clip_chars(&image.name, 120)
            });
            if let Some(height) = height {
                node["height"] = json!(height);
            }
            node
        }
        Err(_) => {
            let note = match locale {
                UiLocale::En => format!("[Image unavailable: {}]", image.name),
                UiLocale::Zh => format!("[图片不可用：{}]", image.name),
            };
            muted_text(&note)
        }
    }
}

fn message_images_node(
    images: &[ImageAttachment],
    height: Option<u32>,
    locale: UiLocale,
) -> Option<Value> {
    if images.is_empty() || !image_previews() {
        return None;
    }
    Some(json!({
        "type": "box",
        "gap": 4,
        "children": images.iter().map(|image| image_preview_node(image, height, locale)).collect::<Vec<_>>()
    }))
}

/// Updates the ACP snapshot rendered by the panel (called by the host).
pub fn set_acp_view(view: Option<AcpView>) {
    ACP_VIEW.with(|slot| *slot.borrow_mut() = view);
}

/// Reads the current ACP snapshot, if any.
pub fn acp_view() -> Option<AcpView> {
    ACP_VIEW.with(|slot| slot.borrow().clone())
}

/// In-conversation message search state shown in the chat header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatSearchState {
    pub open: bool,
    pub query: String,
}

thread_local! {
    static CHAT_SEARCH: RefCell<ChatSearchState> = RefCell::new(ChatSearchState::default());
}

/// Updates the in-conversation search state rendered by the chat panel.
pub fn set_chat_search(open: bool, query: impl Into<String>) {
    CHAT_SEARCH.with(|slot| {
        *slot.borrow_mut() = ChatSearchState {
            open,
            query: query.into(),
        }
    });
}

/// Reads the current in-conversation search state.
pub fn chat_search() -> ChatSearchState {
    CHAT_SEARCH.with(|slot| slot.borrow().clone())
}

thread_local! {
    static MCP_PROMPTS: RefCell<Vec<(String, crate::mcp::McpPrompt)>> = const { RefCell::new(Vec::new()) };
}

/// Updates the MCP prompt list shown in the slash panel (called by the host).
pub fn set_mcp_prompts(prompts: Vec<(String, crate::mcp::McpPrompt)>) {
    MCP_PROMPTS.with(|slot| *slot.borrow_mut() = prompts);
}

fn mcp_prompt_entries() -> Vec<(String, crate::mcp::McpPrompt)> {
    MCP_PROMPTS.with(|slot| slot.borrow().clone())
}

/// View state supplied by the host when rendering the panel.
pub struct ChatViewOptions<'a> {
    pub model_label: &'a str,
    pub locale: UiLocale,
    pub history_mode: bool,
    pub settings_mode: bool,
    pub agent_mode: bool,
    /// Hide thoughts and tool calls in the main chat transcript.
    pub concise_chat: bool,
    pub pending_approval: Option<(&'a str, &'a str)>,
    pub edited_paths: &'a [EditedFile],
    pub settings_draft: Option<&'a SettingsDraft>,
    /// Active category tab in the in-page settings view (0..=5).
    pub settings_tab: usize,
    /// Open session tabs shown at the top of the chat view.
    pub session_tabs: &'a [SessionTabView],
    /// Persistent log file path shown in the Logs tab.
    pub log_path: Option<&'a str>,
    /// Recent log text shown in the Logs tab.
    pub log_text: Option<&'a str>,
    /// Fetched candidate model picker shown instead of the settings tabs while open.
    pub model_picker: Option<&'a ModelPickerState>,
    /// Searchable picker for an ACP config option shown above the composer.
    pub acp_option_picker: Option<&'a AcpOptionPickerState>,
    /// Searchable picker over stored ACP sessions shown above the composer.
    pub acp_session_picker: Option<&'a AcpSessionPickerState>,
    /// Follow-up messages queued while an ACP turn is running.
    pub acp_queue: &'a [AcpQueuedMessage],
    /// Subagent child sessions started by the active ACP agent.
    pub acp_subagents: &'a [AcpSubagent],
    /// Index of the subagent whose inline log is expanded.
    pub acp_subagent_open: Option<usize>,
    pub has_overrides: bool,
    pub api_key_present: bool,
    /// Approval policy key (`ask`/`edits`/`auto`); `None` hides the bottom-bar selector.
    pub approval_policy: Option<&'a str>,
    /// All configured profile models for the composer quick switch (hidden when <= 1).
    pub quick_models: &'a [QuickModelChoice],
    /// Selected index into `quick_models`.
    pub quick_model_index: usize,
    /// Reasoning levels configured on the active model; empty hides the composer selector.
    pub reasoning_levels: &'a [ReasoningLevel],
    /// Currently selected reasoning API value (None = send no reasoning_effort).
    pub reasoning_effort: Option<&'a str>,
    /// In-page connection test state shown in the settings view.
    pub connection_test: Option<&'a ConnectionTest>,
    /// Task list shown at the top of the chat view.
    pub todo_items: &'a [TodoItem],
    /// Latest experimental ACP compaction state/summary card.
    pub acp_compaction: Option<&'a AcpCompactionState>,
    /// Background terminals started by `run_background_command` (`id`, command).
    pub background_terminals: &'a [(u64, String)],
    /// Exit labels reported for background terminals (`id` -> `exit 0` / `signal 9`).
    pub background_terminal_exits: &'a HashMap<u64, String>,
    /// Connected MCP servers and their tool/prompt counts (settings view).
    pub mcp_servers: &'a [McpServerView],
    /// Optional per-model pricing overrides loaded from `.winc-complete/pricing.json`.
    pub pricing_overrides: &'a HashMap<String, ModelPrice>,
    /// Header/menu snapshot for the ACP backend.
    pub acp_menu: Option<&'a AcpMenuView>,
    /// Workspace root used for `@` mention suggestions.
    pub workspace_root: Option<&'a std::path::Path>,
    /// Explicit context window override in tokens (0 = model-name heuristic).
    pub context_window_override: u64,
}

fn clip(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn button(
    id: &str,
    label: &str,
    primary: bool,
    subtle: bool,
    compact: bool,
    tooltip: &str,
) -> Value {
    json!({
        "type": "button",
        "id": id,
        "text": label,
        "primary": primary,
        "subtle": subtle,
        "compact": compact,
        "tooltip": tooltip
    })
}

fn icon_button(
    id: &str,
    icon: &str,
    label: &str,
    primary: bool,
    subtle: bool,
    compact: bool,
    tooltip: &str,
) -> Value {
    let mut value = button(id, label, primary, subtle, compact, tooltip);
    value["icon"] = json!(icon);
    value
}

fn select_control(
    id: &str,
    options: Vec<String>,
    selected: usize,
    opens_up: bool,
    tooltip: &str,
) -> Value {
    json!({
        "type": "select",
        "id": id,
        "kind": "dropdown",
        "options": options,
        "value": selected,
        "compact": true,
        "opens": if opens_up { "up" } else { "down" },
        "tooltip": tooltip
    })
}

/// Localized label for an ACP config option value, keeping the setting name recognizable
/// (e.g. `Model: …`, `思考：high`) instead of showing only a bare value name.
fn acp_option_label(option: &crate::acp::ConfigOption, raw: &str, locale: UiLocale) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return option.name.clone();
    }
    let id = option.id.to_ascii_lowercase();
    let category = option
        .category
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let name = option.name.trim().to_ascii_lowercase();
    let is_thought = category == "thought_level"
        || category == "thought"
        || id == "thought_level"
        || id == "thinking"
        || name == "thinking"
        || name == "thought level";
    if is_thought {
        let suffix = raw
            .split_once(':')
            .or_else(|| raw.split_once('：'))
            .and_then(|(left, right)| {
                let left = left.trim().to_ascii_lowercase();
                ((!name.is_empty() && left == name)
                    || left == "thinking"
                    || left == "thought"
                    || left == "thought level")
                    .then(|| right.trim())
            })
            .unwrap_or(raw);
        return match locale {
            UiLocale::En => format!("Thinking: {suffix}"),
            UiLocale::Zh => format!("思考：{suffix}"),
        };
    }
    let is_model = category == "model" || id == "model";
    if is_model {
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("model:") || lower.starts_with("model：") || raw.starts_with("模型：")
        {
            return raw.to_owned();
        }
        return match locale {
            UiLocale::En => format!("Model: {raw}"),
            UiLocale::Zh => format!("模型：{raw}"),
        };
    }
    if !name.is_empty() && !raw.to_ascii_lowercase().starts_with(&name) {
        return match locale {
            UiLocale::En => format!("{}: {raw}", option.name.trim()),
            UiLocale::Zh => format!("{}：{raw}", option.name.trim()),
        };
    }
    raw.to_owned()
}

/// True when the ACP session modes and a select config option describe the same choices
/// (for example pi-acp exposes thinking levels as both `modes` and `thought_level`).
fn acp_modes_duplicate_config(
    modes: &crate::acp::SessionModes,
    configs: &[&crate::acp::ConfigOption],
) -> bool {
    let ids: Vec<&str> = modes
        .available_modes
        .iter()
        .map(|mode| mode.id.as_str())
        .collect();
    if ids.is_empty() {
        return false;
    }
    configs.iter().any(|option| {
        matches!(option.kind, crate::acp::ConfigOptionKind::Select)
            && option.options.len() == ids.len()
            && ids
                .iter()
                .all(|id| option.options.iter().any(|value| value.value == *id))
            && option.current_value == modes.current_mode_id
    })
}

fn muted_text(text: &str) -> Value {
    json!({ "type": "text", "muted": true, "text": text })
}

fn error_text(text: &str) -> Value {
    if text.contains('\n') {
        json!({ "type": "text", "tone": "error", "mono": true, "text": text })
    } else {
        json!({ "type": "text", "tone": "error", "text": text })
    }
}

fn notice_text(text: &str) -> Value {
    if text.contains('\n') {
        json!({ "type": "text", "muted": true, "mono": true, "text": text })
    } else {
        muted_text(text)
    }
}

fn bold_text(text: &str) -> Value {
    json!({ "type": "text", "spans": [{ "text": text, "bold": true }] })
}

fn markdown(id: &str, source: &str) -> Value {
    json!({
        "type": "markdown",
        "id": id,
        "source": clip(source, MAX_MARKDOWN_BYTES)
    })
}

pub fn stream_markdown_node(source: &str) -> Value {
    markdown(STREAM_NODE_ID, source)
}

pub fn build_nodes(session: &ChatSession, opts: &ChatViewOptions) -> Vec<Value> {
    let head = build_header(session, opts);
    let body = if opts.settings_mode {
        build_settings(opts, session)
    } else if opts.history_mode {
        build_history(session, opts.locale)
    } else {
        build_chat(
            session,
            opts.locale,
            opts.agent_mode,
            opts.concise_chat,
            opts.pending_approval,
            opts.edited_paths,
            opts.todo_items,
            opts.acp_compaction,
            opts.background_terminals,
            opts.background_terminal_exits,
            opts.acp_subagents,
            opts.acp_subagent_open,
            opts.model_label,
            opts.pricing_overrides,
        )
    };
    let mut children = vec![head, body];
    if !opts.settings_mode {
        children.push(build_bottom(session, opts));
    }
    vec![json!({
        "type": "box",
        "id": "view",
        "grow": true,
        "gap": 8,
        "children": children
    })]
}

fn build_header(session: &ChatSession, opts: &ChatViewOptions) -> Value {
    let locale = opts.locale;
    let title = match (opts.settings_mode, opts.history_mode, locale) {
        (true, _, UiLocale::En) => "Settings",
        (true, _, UiLocale::Zh) => "设置",
        (false, true, UiLocale::En) => "Conversations",
        (false, true, UiLocale::Zh) => "会话",
        (false, false, UiLocale::En) => "Chat",
        (false, false, UiLocale::Zh) => "聊天",
    };
    let history_tip = match (opts.history_mode, locale) {
        (true, UiLocale::En) => "Back to chat",
        (true, UiLocale::Zh) => "返回对话",
        (false, UiLocale::En) => "Conversation history",
        (false, UiLocale::Zh) => "会话历史",
    };
    let settings_tip = match (opts.settings_mode, locale) {
        (true, UiLocale::En) => "Back to chat",
        (true, UiLocale::Zh) => "返回对话",
        (false, UiLocale::En) => "Panel settings",
        (false, UiLocale::Zh) => "面板设置",
    };
    let clear_tip = match locale {
        UiLocale::En => "Clear current conversation",
        UiLocale::Zh => "清空当前对话",
    };
    let export_tip = match (opts.history_mode, locale) {
        (true, UiLocale::En) => "Export all conversations (Markdown)",
        (true, UiLocale::Zh) => "导出全部对话（Markdown）",
        (false, UiLocale::En) => "Export current conversation (Markdown)",
        (false, UiLocale::Zh) => "导出当前对话（Markdown）",
    };
    let disabled = session.streaming;
    let mut top_children = vec![bold_text(title)];
    top_children.push(json!({ "type": "box", "grow": true, "children": [] }));
    let menu_items = new_menu_items(opts.acp_menu, locale);
    let menu_options: Vec<Value> = menu_items
        .iter()
        .map(|item| {
            let mut entry = json!({ "label": item.label });
            if let Some(group) = &item.group {
                entry["group"] = json!(group);
            }
            if let Some(note) = &item.note {
                entry["note"] = json!(note);
            }
            entry
        })
        .collect();
    let new_tip = match locale {
        UiLocale::En => "New chat / agent backend / ACP sessions",
        UiLocale::Zh => "新建聊天 / Agent 后端 / ACP 会话",
    };
    let mut menu = json!({
        "type": "select",
        "id": "new_menu",
        "kind": "menu",
        "compact": true,
        "icon": "winc:add",
        "options": menu_options,
        "opens": "down",
        "tooltip": new_tip
    });
    menu["disabled"] = json!(disabled);
    top_children.push(menu);
    let mut icons = vec![
        ("history", "winc:history", history_tip),
        ("settings", "winc:settings", settings_tip),
    ];
    if !opts.history_mode && !opts.settings_mode {
        let find_tip = match locale {
            UiLocale::En => "Search in conversation",
            UiLocale::Zh => "在当前对话中搜索",
        };
        icons.insert(0, ("find", "winc:search", find_tip));
    }
    if !opts.settings_mode {
        icons.push(("export", "winc:export", export_tip));
    }
    icons.push(("clear", "winc:delete", clear_tip));
    for (id, icon, tip) in icons {
        let mut control = icon_button(id, icon, "", false, true, true, tip);
        control["disabled"] = json!(disabled);
        top_children.push(control);
    }

    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": top_children
    })];
    if !opts.history_mode && !opts.settings_mode && !opts.session_tabs.is_empty() {
        let close_tip = match locale {
            UiLocale::En => "Close session tab",
            UiLocale::Zh => "关闭会话标签页",
        };
        let new_tip = match locale {
            UiLocale::En => "New session tab",
            UiLocale::Zh => "新建会话标签页",
        };
        let mut row = Vec::new();
        for tab in opts.session_tabs {
            let title = clip_chars(&tab.title, 24);
            let label = if tab.attention {
                format!("! {title}")
            } else if tab.streaming {
                format!("● {title}")
            } else {
                title.clone()
            };
            let tip = if tab.attention {
                match locale {
                    UiLocale::En => format!("{} · waiting for approval", tab.title),
                    UiLocale::Zh => format!("{} · 等待审批", tab.title),
                }
            } else if tab.streaming {
                match locale {
                    UiLocale::En => format!("{} · running", tab.title),
                    UiLocale::Zh => format!("{} · 运行中", tab.title),
                }
            } else {
                tab.title.clone()
            };
            row.push(button(
                &format!("session_tab:{}", tab.id),
                &label,
                tab.active,
                !tab.active,
                true,
                &tip,
            ));
            row.push(button(
                &format!("session_tab_close:{}", tab.id),
                "×",
                false,
                true,
                true,
                close_tip,
            ));
        }
        row.push(button("session_tab_new", "+", false, true, true, new_tip));
        children.push(json!({
            "type": "box",
            "id": "session_tabs",
            "direction": "row",
            "gap": 4,
            "children": row
        }));
    }
    if !opts.history_mode && !opts.settings_mode {
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [muted_text(opts.model_label)]
        }));
        let search = chat_search();
        if search.open {
            let placeholder = match locale {
                UiLocale::En => "Search messages…",
                UiLocale::Zh => "搜索消息…",
            };
            let close_tip = match locale {
                UiLocale::En => "Close search",
                UiLocale::Zh => "关闭搜索",
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    {
                        "type": "input",
                        "id": "chat_search",
                        "placeholder": placeholder,
                        "value": search.query
                    },
                    button("find_close", "×", false, true, true, close_tip)
                ]
            }));
        }
    }
    children.push(json!({ "type": "separator", "bleed": true }));
    json!({ "type": "box", "gap": 6, "children": children })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn format_relative_time(updated_at_ms: u64, now_ms: u64, locale: UiLocale) -> String {
    let diff = now_ms.saturating_sub(updated_at_ms) / 1000;
    if updated_at_ms == 0 || diff < 60 {
        return match locale {
            UiLocale::En => "just now".to_owned(),
            UiLocale::Zh => "刚刚".to_owned(),
        };
    }
    let (value, unit) = if diff < 3600 {
        (diff / 60, 0)
    } else if diff < 86_400 {
        (diff / 3600, 1)
    } else if diff < 30 * 86_400 {
        (diff / 86_400, 2)
    } else if diff < 365 * 86_400 {
        ((diff / 86_400 / 30).max(1), 3)
    } else {
        ((diff / (365 * 86_400)).max(1), 4)
    };
    match (locale, unit) {
        (UiLocale::En, 0) => format!("{value}m ago"),
        (UiLocale::En, 1) => format!("{value}h ago"),
        (UiLocale::En, 2) => format!("{value}d ago"),
        (UiLocale::En, 3) => format!("{value}mo ago"),
        (UiLocale::En, _) => format!("{value}y ago"),
        (UiLocale::Zh, 0) => format!("{value} 分钟前"),
        (UiLocale::Zh, 1) => format!("{value} 小时前"),
        (UiLocale::Zh, 2) => format!("{value} 天前"),
        (UiLocale::Zh, 3) => format!("{value} 个月前"),
        (UiLocale::Zh, _) => format!("{value} 年前"),
    }
}

fn build_history(session: &ChatSession, locale: UiLocale) -> Value {
    let search_placeholder = match locale {
        UiLocale::En => "Search conversations…",
        UiLocale::Zh => "搜索会话…",
    };
    let search = json!({
        "type": "input",
        "id": HISTORY_SEARCH_ID,
        "placeholder": search_placeholder,
        "value": session.history_query
    });
    let export_md = match locale {
        UiLocale::En => "Export all (Markdown)",
        UiLocale::Zh => "导出全部（Markdown）",
    };
    let export_json = match locale {
        UiLocale::En => "Export JSON",
        UiLocale::Zh => "导出 JSON",
    };
    let export_html = match locale {
        UiLocale::En => "Export all (HTML)",
        UiLocale::Zh => "导出全部（HTML）",
    };
    let import_json = match locale {
        UiLocale::En => "Import JSON",
        UiLocale::Zh => "导入 JSON",
    };
    let export_row = json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button("export_all_md", export_md, false, true, true, export_md),
            button("export_json", export_json, false, true, true, export_json),
            button("export_all_html", export_html, false, true, true, export_html),
            button("import_history", import_json, false, true, true, import_json)
        ]
    });
    json!({
        "type": "box",
        "gap": 6,
        "children": [search, export_row, history_list_node(session, locale)]
    })
}

fn conversation_preview(conv: &crate::chat::session::Conversation, locale: UiLocale) -> String {
    let content = conv
        .messages
        .iter()
        .rev()
        .find(|message| !message.content.trim().is_empty())
        .map(|message| {
            message
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        });
    match content {
        Some(text) => clip_chars(&text, 60),
        None => match locale {
            UiLocale::En => "No messages yet".to_owned(),
            UiLocale::Zh => "暂无消息".to_owned(),
        },
    }
}

pub fn history_list_node(session: &ChatSession, locale: UiLocale) -> Value {
    let mut children = Vec::new();
    let mut filtered: Vec<_> = session
        .conversations
        .iter()
        .filter(|conv| {
            crate::chat::session::conversation_matches_query(conv, &session.history_query)
        })
        .collect();
    filtered.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    if session.conversations.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "No conversations",
            UiLocale::Zh => "暂无历史会话",
        }));
    } else if filtered.is_empty() {
        children.push(muted_text(match locale {
            UiLocale::En => "No matching conversations",
            UiLocale::Zh => "没有匹配的会话",
        }));
    }
    let rename_label = match locale {
        UiLocale::En => "Rename",
        UiLocale::Zh => "重命名",
    };
    let delete_label = match locale {
        UiLocale::En => "Delete",
        UiLocale::Zh => "删除",
    };
    let confirm_label = match locale {
        UiLocale::En => "Confirm delete",
        UiLocale::Zh => "确认删除",
    };
    let pin_label = match locale {
        UiLocale::En => "Pin",
        UiLocale::Zh => "置顶",
    };
    let unpin_label = match locale {
        UiLocale::En => "Unpin",
        UiLocale::Zh => "取消置顶",
    };
    let now = now_ms();
    let total = filtered.len();
    let limit = session.history_limit.max(1);
    for conv in filtered.into_iter().take(limit) {
        let current = conv.id == session.current().id;
        let marker = if current { "● " } else { "" };
        let pin_marker = if conv.pinned { "📌 " } else { "" };
        let title = conv.title.clone();
        let preview = conversation_preview(conv, locale);
        let time = format_relative_time(conv.updated_at, now, locale);
        let mut actions = Vec::new();
        actions.push(button(
            &format!("pinconv:{}", conv.id),
            if conv.pinned { unpin_label } else { pin_label },
            false,
            true,
            true,
            if conv.pinned { unpin_label } else { pin_label },
        ));
        if session.pending_delete == Some(conv.id) {
            actions.push(button(
                &format!("confirmdelconv:{}", conv.id),
                confirm_label,
                true,
                false,
                true,
                confirm_label,
            ));
        } else {
            actions.push(button(
                &format!("rename:{}", conv.id),
                rename_label,
                false,
                true,
                true,
                rename_label,
            ));
            actions.push(button(
                &format!("delconv:{}", conv.id),
                delete_label,
                false,
                true,
                true,
                delete_label,
            ));
        }
        children.push(json!({
            "type": "box",
            "style": "surface",
            "gap": 3,
            "children": [
                {
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        button(
                            &format!("conv:{}", conv.id),
                            &format!("{marker}{pin_marker}{title}"),
                            current,
                            !current,
                            true,
                            &title,
                        ),
                        { "type": "box", "grow": true, "children": [] },
                        muted_text(&time)
                    ]
                },
                muted_text(&preview),
                { "type": "box", "direction": "row", "gap": 4, "children": actions }
            ]
        }));
    }
    if total > limit {
        let remaining = total - limit;
        let more_label = match locale {
            UiLocale::En => format!("More ({remaining})"),
            UiLocale::Zh => format!("更多（{remaining}）"),
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button("history_more", &more_label, false, true, true, &more_label),
                muted_text(&format!("{limit} / {total}"))
            ]
        }));
    }
    json!({
        "type": "box",
        "id": HISTORY_LIST_ID,
        "grow": true,
        "gap": 6,
        "children": children
    })
}

fn provider_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &[
            "DeepSeek",
            "Codestral",
            "Ollama (local)",
            "Custom (OpenAI-compatible)",
            "Anthropic (Claude)",
        ],
        UiLocale::Zh => &[
            "DeepSeek",
            "Codestral",
            "Ollama（本地）",
            "自定义（OpenAI 兼容）",
            "Anthropic（Claude）",
        ],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

fn approval_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Ask every time", "Auto edits", "Auto all"],
        UiLocale::Zh => &["每次询问", "自动编辑", "全部允许"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

fn backend_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Built-in Agent", "External ACP agent"],
        UiLocale::Zh => &["内置 Agent", "外部 ACP agent"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

fn acp_agent_labels(locale: UiLocale) -> Vec<String> {
    ACP_AGENT_VALUES
        .iter()
        .map(|preset| acp_agent_label(preset, locale))
        .collect()
}

/// Display name for one ACP preset, shared by the `+` menu and settings select.
pub fn acp_agent_label(preset: &str, locale: UiLocale) -> String {
    let normalized = crate::config::normalize_acp_agent_preset(preset);
    let name = match normalized.as_str() {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "gemini" => "Gemini CLI",
        "copilot" => "GitHub Copilot",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        "pi" => "pi",
        "cline" => "Cline",
        "qwen" => "Qwen Code",
        "kimi" => "Kimi Code",
        "goose" => "goose",
        "amp" => "Amp",
        "auggie" => "Auggie CLI",
        "kilo" => "Kilo",
        "antigravity" => "Google Antigravity",
        "mi" => "mi",
        "custom" => match locale {
            UiLocale::En => "Custom ACP",
            UiLocale::Zh => "自定义 ACP",
        },
        other if !other.is_empty() => other,
        _ => "ACP agent",
    };
    name.to_owned()
}

fn template_labels(locale: UiLocale) -> Vec<String> {
    let auto = match locale {
        UiLocale::En => "Auto (match model name)",
        UiLocale::Zh => "自动（按模型名匹配）",
    };
    let mut labels = vec![auto.to_owned()];
    labels.extend(TEMPLATE_VALUES.iter().skip(1).map(|s| (*s).to_owned()));
    labels
}

fn context_size_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Compact", "Balanced", "Large"],
        UiLocale::Zh => &["精简", "均衡", "大"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

fn multiline_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Auto", "Always", "Never"],
        UiLocale::Zh => &["自动", "始终", "从不"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

fn field_group(label: &str, control: Value, hint: Option<&str>) -> Value {
    let mut children = vec![muted_text(label), control];
    if let Some(hint) = hint {
        children.push(muted_text(hint));
    }
    json!({ "type": "box", "gap": 2, "children": children })
}

fn settings_section(title: &str, body: Vec<Value>) -> Value {
    let mut children = vec![bold_text(title)];
    children.extend(body);
    json!({
        "type": "box",
        "style": "surface",
        "gap": 8,
        "children": children
    })
}

fn settings_tab_titles(locale: UiLocale) -> [&'static str; 6] {
    match locale {
        UiLocale::En => [
            "Model & service",
            "Inline completion",
            "Embeddings",
            "Agent & context",
            "Project rules",
            "Logs",
        ],
        UiLocale::Zh => [
            "模型与服务",
            "行内补全",
            "嵌入检索",
            "Agent 与上下文",
            "项目规则",
            "日志",
        ],
    }
}

fn text_input(id: &str, value: &str, placeholder: &str) -> Value {
    json!({
        "type": "input",
        "id": id,
        "value": value,
        "placeholder": placeholder
    })
}

/// Button that selects all available candidate models or clears the selection.
pub fn model_picker_select_all_button(picker: &ModelPickerState, locale: UiLocale) -> Value {
    let label = if picker.all_selected() {
        match locale {
            UiLocale::En => "Clear all",
            UiLocale::Zh => "清空",
        }
    } else {
        match locale {
            UiLocale::En => "Select all",
            UiLocale::Zh => "全选",
        }
    };
    let tip = match locale {
        UiLocale::En => "Select all available models / clear selection",
        UiLocale::Zh => "全选所有可用模型 / 清空选择",
    };
    button("model_picker_select_all", label, false, true, true, tip)
}

/// Candidate checkbox list (also sent through `winc/update` while filtering or checking).
pub fn model_picker_list_node(picker: &ModelPickerState, locale: UiLocale) -> Value {
    let total = picker.available.len();
    let selected = picker.selected_count();
    let filtered = picker.filtered();
    let mut summary = match locale {
        UiLocale::En => format!("Selected {selected} of {total} models"),
        UiLocale::Zh => format!("已选 {selected}/{total} 个模型"),
    };
    let query = picker.query.trim();
    if !query.is_empty() {
        summary.push_str(&match locale {
            UiLocale::En => format!(" · Showing {}", filtered.len()),
            UiLocale::Zh => format!(" · 显示 {} 个", filtered.len()),
        });
    }
    let mut children = vec![muted_text(&summary)];
    if filtered.is_empty() {
        let message = if query.is_empty() {
            match locale {
                UiLocale::En => "No models available.".to_owned(),
                UiLocale::Zh => "没有可用模型。".to_owned(),
            }
        } else {
            match locale {
                UiLocale::En => format!("No models match \"{query}\"."),
                UiLocale::Zh => format!("没有匹配“{query}”的模型。"),
            }
        };
        children.push(muted_text(&message));
    } else {
        for (idx, id) in filtered {
            children.push(json!({
                "type": "checkbox",
                "id": format!("model_pick:{idx}"),
                "label": id,
                "value": picker.selected.contains(id),
                "tooltip": id
            }));
        }
    }
    json!({
        "type": "box",
        "id": MODEL_PICKER_LIST_ID,
        "gap": 4,
        "children": children
    })
}

fn build_model_picker_popup(picker: &ModelPickerState, locale: UiLocale) -> Value {
    let title = match locale {
        UiLocale::En => "Select models",
        UiLocale::Zh => "选择模型",
    };
    let provider = picker.provider_name.trim();
    let intro = match locale {
        UiLocale::En if provider.is_empty() => {
            "Available models from this provider. Checked models become the model list.".to_owned()
        }
        UiLocale::En => {
            format!("Available models from {provider}. Checked models become the model list.")
        }
        UiLocale::Zh if provider.is_empty() => {
            "以下是模型提供商的可用模型，勾选的模型即为模型列表。".to_owned()
        }
        UiLocale::Zh => format!("以下是 {provider} 的可用模型，勾选的模型即为模型列表。"),
    };
    let search_placeholder = match locale {
        UiLocale::En => "Search models",
        UiLocale::Zh => "搜索模型",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let update_label = match locale {
        UiLocale::En => "Update list",
        UiLocale::Zh => "更新列表",
    };
    let mut children = vec![
        bold_text(title),
        muted_text(&intro),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "input",
                    "id": MODEL_PICKER_SEARCH_ID,
                    "value": picker.query,
                    "placeholder": search_placeholder
                },
                model_picker_select_all_button(picker, locale)
            ]
        }),
        json!({
            "type": "box",
            "id": "model_picker_list_scroll",
            "maxHeight": 240,
            "gap": 2,
            "children": [model_picker_list_node(picker, locale)]
        }),
    ];
    if picker.selected_count() == 0 {
        children.push(muted_text(match locale {
            UiLocale::En => "Select at least one model to update the list.",
            UiLocale::Zh => "请至少选择一个模型后再更新列表。",
        }));
    }
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button("model_picker_cancel", cancel_label, false, true, false, cancel_label),
            button("model_picker_apply", update_label, true, false, false, update_label)
        ]
    }));
    json!({
        "type": "box",
        "id": "model_picker_popup",
        "float": "above",
        "maxHeight": 520,
        "gap": 6,
        "children": children
    })
}

fn build_settings(opts: &ChatViewOptions, session: &ChatSession) -> Value {
    let locale = opts.locale;
    let Some(draft) = opts.settings_draft else {
        return json!({
            "type": "box",
            "gap": 6,
            "children": [muted_text("Settings unavailable")]
        });
    };
    let mut children = Vec::new();

    let status_on = match locale {
        UiLocale::En => "Using page settings (saved locally).",
        UiLocale::Zh => "正在使用页面设置（保存在本机）。",
    };
    let status_off = match locale {
        UiLocale::En => "Using default settings.",
        UiLocale::Zh => "正在使用默认设置。",
    };
    let save_label = match locale {
        UiLocale::En => "Save",
        UiLocale::Zh => "保存",
    };
    let reset_label = match locale {
        UiLocale::En => "Reset to defaults",
        UiLocale::Zh => "恢复默认",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let mut reset = button(
        "reset_settings",
        reset_label,
        false,
        true,
        false,
        reset_label,
    );
    reset["disabled"] = json!(!opts.has_overrides);
    let mut settings_header = vec![
        muted_text(if opts.has_overrides {
            status_on
        } else {
            status_off
        }),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button("save_settings", save_label, true, false, false, save_label),
                reset,
                button("settings_back", cancel_label, false, true, false, cancel_label)
            ]
        }),
    ];
    if let Some(err) = &session.last_error {
        settings_header.push(error_text(err));
    }
    if let Some(notice) = &session.notice {
        settings_header.push(notice_text(notice));
    }
    children.push(json!({
        "type": "box",
        "style": "surface",
        "gap": 4,
        "children": settings_header
    }));

    // 1. Model & service
    let tab_titles = settings_tab_titles(locale);
    let mut model = Vec::new();
    let active_label = match locale {
        UiLocale::En => "Active",
        UiLocale::Zh => "当前",
    };
    let use_label = match locale {
        UiLocale::En => "Use",
        UiLocale::Zh => "设为当前",
    };
    let use_tip = match locale {
        UiLocale::En => "Use this provider and its chat model for Chat, Agent and FIM",
        UiLocale::Zh => "Chat、Agent 与 FIM 使用此服务及其对话模型",
    };
    let delete_label = match locale {
        UiLocale::En => "Delete",
        UiLocale::Zh => "删除",
    };
    let add_profile_label = match locale {
        UiLocale::En => "Add provider",
        UiLocale::Zh => "添加模型服务",
    };
    let add_model_label = match locale {
        UiLocale::En => "Add model",
        UiLocale::Zh => "添加模型",
    };
    let fetch_models_label = match locale {
        UiLocale::En => "Fetch available models",
        UiLocale::Zh => "获取可用模型",
    };
    let models_label = match locale {
        UiLocale::En => "Models",
        UiLocale::Zh => "模型",
    };
    let chat_model_label = match locale {
        UiLocale::En => "Chat model",
        UiLocale::Zh => "对话模型",
    };
    let completion_model_label = match locale {
        UiLocale::En => "Completion model (FIM)",
        UiLocale::Zh => "补全模型（FIM）",
    };
    let same_as_chat = match locale {
        UiLocale::En => "Same as chat model",
        UiLocale::Zh => "跟随对话模型",
    };
    let model_id_placeholder = match locale {
        UiLocale::En => "model id (e.g. group/deepseek-flash)",
        UiLocale::Zh => "模型 ID（如 group/deepseek-flash）",
    };
    let model_name_placeholder = match locale {
        UiLocale::En => "Display name (optional)",
        UiLocale::Zh => "显示名称（可选）",
    };
    let context_placeholder = match locale {
        UiLocale::En => "Context window (tokens, 0=auto)",
        UiLocale::Zh => "上下文窗口（Token，0=自动）",
    };
    let max_output_placeholder = match locale {
        UiLocale::En => "Max output tokens (0=default)",
        UiLocale::Zh => "最大输出 Token（0=默认）",
    };
    let input_type_label = match locale {
        UiLocale::En => "Input types",
        UiLocale::Zh => "输入类型",
    };
    let text_label = match locale {
        UiLocale::En => "Text",
        UiLocale::Zh => "文本",
    };
    let image_label = match locale {
        UiLocale::En => "Image",
        UiLocale::Zh => "图片",
    };
    let reasoning_label = match locale {
        UiLocale::En => "Reasoning levels",
        UiLocale::Zh => "推理等级",
    };
    let reasoning_tip = match locale {
        UiLocale::En => "Enable reasoning and configure selectable effort tiers",
        UiLocale::Zh => "开启并配置可选的推理档位",
    };
    let tier_placeholder = match locale {
        UiLocale::En => "Tier",
        UiLocale::Zh => "档位",
    };
    let api_value_placeholder = match locale {
        UiLocale::En => "API value",
        UiLocale::Zh => "API 参数值",
    };
    let add_level_label = match locale {
        UiLocale::En => "+ Add level",
        UiLocale::Zh => "+ 添加档位",
    };
    let params_placeholder = match locale {
        UiLocale::En => "Supported parameters (e.g. tools, reasoning)",
        UiLocale::Zh => "支持的参数（如 tools, reasoning）",
    };
    let api_key_hint = match locale {
        UiLocale::En => {
            "API key: set in Winc → Settings → Plugins → Winc Complete (credential store)."
        }
        UiLocale::Zh => "API Key：在 Winc → 设置 → 插件 → Winc Complete 的凭据库中填写。",
    };

    for (p_index, profile) in draft.profiles.iter().enumerate() {
        let active = profile.id == draft.active_profile;
        let mut card = Vec::new();
        let mut header = vec![text_input(
            &format!("prof:{p_index}:name"),
            &profile.name,
            match locale {
                UiLocale::En => "Service name",
                UiLocale::Zh => "服务名称",
            },
        )];
        if active {
            header.push(json!({
                "type": "text",
                "spans": [{ "text": active_label, "bold": true }]
            }));
        } else {
            header.push(button(
                &format!("prof_activate:{p_index}"),
                use_label,
                false,
                true,
                true,
                use_tip,
            ));
        }
        if draft.profiles.len() > 1 {
            header.push(button(
                &format!("prof_del:{p_index}"),
                delete_label,
                false,
                true,
                true,
                delete_label,
            ));
        }
        card.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": header
        }));
        card.push(field_group(
            match locale {
                UiLocale::En => "Provider type",
                UiLocale::Zh => "服务类型",
            },
            select_control(
                &format!("prof:{p_index}:provider"),
                provider_labels(locale),
                value_index(PROVIDER_VALUES, &profile.provider),
                false,
                match locale {
                    UiLocale::En => "Provider protocol used by this service",
                    UiLocale::Zh => "该服务使用的提供方协议",
                },
            ),
            None,
        ));
        let base_placeholder = match profile.provider.as_str() {
            "ollama" => "http://localhost:11434",
            "custom" => "http://localhost:8080/v1",
            "anthropic" => "https://api.anthropic.com",
            "codestral" => "https://api.codestral.com",
            _ => "https://api.deepseek.com",
        };
        card.push(field_group(
            match locale {
                UiLocale::En => "API base URL",
                UiLocale::Zh => "API 地址（Base URL）",
            },
            text_input(
                &format!("prof:{p_index}:base_url"),
                &profile.base_url,
                base_placeholder,
            ),
            None,
        ));

        let model_ids: Vec<String> = profile
            .models
            .iter()
            .map(|model| {
                if !model.id.trim().is_empty() {
                    model.id.trim().to_owned()
                } else if !model.display_name.trim().is_empty() {
                    model.display_name.trim().to_owned()
                } else {
                    match locale {
                        UiLocale::En => "(unnamed)".to_owned(),
                        UiLocale::Zh => "（未命名）".to_owned(),
                    }
                }
            })
            .collect();
        if model_ids.is_empty() {
            card.push(muted_text(match locale {
                UiLocale::En => "No models yet — add one or fetch available models.",
                UiLocale::Zh => "尚无模型——请添加模型或点击“获取可用模型”。",
            }));
        } else {
            let mut chat_selected = profile
                .models
                .iter()
                .position(|model| model.id.trim() == profile.chat_model.trim())
                .unwrap_or(0);
            if profile.chat_model.trim().is_empty() {
                chat_selected = 0;
            }
            card.push(field_group(
                chat_model_label,
                select_control(
                    &format!("prof:{p_index}:chat"),
                    model_ids.clone(),
                    chat_selected,
                    false,
                    chat_model_label,
                ),
                None,
            ));
            let mut completion_options = vec![same_as_chat.to_owned()];
            completion_options.extend(model_ids.iter().cloned());
            let completion_selected = if profile.completion_model.trim().is_empty() {
                0
            } else {
                profile
                    .models
                    .iter()
                    .position(|model| model.id.trim() == profile.completion_model.trim())
                    .map(|idx| idx + 1)
                    .unwrap_or(0)
            };
            card.push(field_group(
                completion_model_label,
                select_control(
                    &format!("prof:{p_index}:completion"),
                    completion_options,
                    completion_selected,
                    false,
                    completion_model_label,
                ),
                None,
            ));
        }

        if !profile.models.is_empty() {
            card.push(muted_text(models_label));
        }
        for (m_index, model) in profile.models.iter().enumerate() {
            let row_children = vec![
                text_input(
                    &format!("model:{p_index}:{m_index}:id"),
                    &model.id,
                    model_id_placeholder,
                ),
                text_input(
                    &format!("model:{p_index}:{m_index}:name"),
                    &model.display_name,
                    model_name_placeholder,
                ),
                button(
                    &format!("model_del:{p_index}:{m_index}"),
                    delete_label,
                    false,
                    true,
                    true,
                    delete_label,
                ),
            ];
            let mut model_children = vec![
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": row_children
                }),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        text_input(
                            &format!("model:{p_index}:{m_index}:ctx"),
                            &model.context_window.to_string(),
                            context_placeholder,
                        ),
                        text_input(
                            &format!("model:{p_index}:{m_index}:max"),
                            &model.max_output_tokens.to_string(),
                            max_output_placeholder,
                        )
                    ]
                }),
                muted_text(input_type_label),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        {
                            "type": "checkbox",
                            "id": format!("model:{p_index}:{m_index}:text"),
                            "label": text_label,
                            "value": model.input_text,
                            "tooltip": text_label
                        },
                        {
                            "type": "checkbox",
                            "id": format!("model:{p_index}:{m_index}:image"),
                            "label": image_label,
                            "value": model.input_image,
                            "tooltip": image_label
                        }
                    ]
                }),
                json!({
                    "type": "checkbox",
                    "id": format!("model:{p_index}:{m_index}:reasoning_on"),
                    "label": reasoning_label,
                    "value": model.reasoning,
                    "toggle": true,
                    "tooltip": reasoning_tip
                }),
            ];
            if model.reasoning {
                let tier_options =
                    crate::chat::panel_settings::reasoning_tier_options(&model.reasoning_levels);
                for (level_index, level) in model.reasoning_levels.iter().enumerate() {
                    let selected = tier_options
                        .iter()
                        .position(|option| option.eq_ignore_ascii_case(level.tier.trim()))
                        .unwrap_or(0);
                    model_children.push(json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": [
                            select_control(
                                &format!("model:{p_index}:{m_index}:level:{level_index}"),
                                tier_options.clone(),
                                selected,
                                false,
                                tier_placeholder,
                            ),
                            text_input(
                                &format!("model:{p_index}:{m_index}:api:{level_index}"),
                                &level.api_value,
                                api_value_placeholder,
                            ),
                            icon_button(
                                &format!("reasoning_del:{p_index}:{m_index}:{level_index}"),
                                "winc:delete",
                                "",
                                false,
                                true,
                                true,
                                delete_label,
                            )
                        ]
                    }));
                }
                model_children.push(button(
                    &format!("reasoning_add:{p_index}:{m_index}"),
                    add_level_label,
                    false,
                    true,
                    true,
                    add_level_label,
                ));
            }
            model_children.push(text_input(
                &format!("model:{p_index}:{m_index}:params"),
                &crate::chat::panel_settings::format_tag_list(&model.supported_parameters),
                params_placeholder,
            ));
            card.push(json!({
                "type": "box",
                "style": "card",
                "gap": 4,
                "children": model_children
            }));
        }
        if let Some(picker) = opts
            .model_picker
            .filter(|picker| picker.profile_id == profile.id)
        {
            card.push(build_model_picker_popup(picker, locale));
        }
        card.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button(
                    &format!("fetch_models:{p_index}"),
                    fetch_models_label,
                    false,
                    true,
                    true,
                    fetch_models_label,
                ),
                button(
                    &format!("model_add:{p_index}"),
                    add_model_label,
                    false,
                    true,
                    true,
                    add_model_label,
                )
            ]
        }));
        card.push(muted_text(api_key_hint));
        model.push(json!({
            "type": "box",
            "style": "card",
            "gap": 6,
            "children": card
        }));
    }
    model.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [button(
            "prof_add",
            add_profile_label,
            false,
            true,
            true,
            add_profile_label,
        )]
    }));
    model.push(field_group(
        match locale {
            UiLocale::En => "Config file (configFile)",
            UiLocale::Zh => "配置文件（configFile）",
        },
        text_input(
            "set_config_file",
            &draft.config_file,
            ".winc-complete/config.json",
        ),
        Some(match locale {
            UiLocale::En => "Optional Continue-style models/roles JSON config.",
            UiLocale::Zh => "可选的 Continue 风格 models/roles JSON 配置。",
        }),
    ));

    let test_label = match locale {
        UiLocale::En => "Test connection",
        UiLocale::Zh => "测试连接",
    };
    let testing = matches!(opts.connection_test, Some(ConnectionTest::Pending));
    let mut test_button = button(
        "test_connection",
        test_label,
        false,
        false,
        false,
        match locale {
            UiLocale::En => {
                "Send a minimal chat request using the values above (including unsaved edits)"
            }
            UiLocale::Zh => "使用上方当前填写的配置（含未保存修改）发送一次最小请求测试连通性",
        },
    );
    test_button["disabled"] = json!(testing);
    let mut test_children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [test_button]
    })];
    match opts.connection_test {
        Some(ConnectionTest::Pending) => test_children.push(muted_text(match locale {
            UiLocale::En => "Testing connection…",
            UiLocale::Zh => "正在测试连接…",
        })),
        Some(ConnectionTest::Success(detail)) => {
            let text = match locale {
                UiLocale::En => format!("Connection OK: {detail}"),
                UiLocale::Zh => format!("连接成功：{detail}"),
            };
            test_children.push(json!({
                "type": "text",
                "tone": "success",
                "text": text
            }));
        }
        Some(ConnectionTest::Error(err)) => {
            let text = match locale {
                UiLocale::En => format!("Connection failed: {err}"),
                UiLocale::Zh => format!("连接失败：{err}"),
            };
            test_children.push(error_text(&text));
        }
        None => {}
    }
    model.push(json!({ "type": "box", "gap": 4, "children": test_children }));

    let key_status = match (opts.api_key_present, locale) {
        (true, UiLocale::En) => "API key for the current provider: configured",
        (false, UiLocale::En) => "API key for the current provider: missing",
        (true, UiLocale::Zh) => "当前提供方 API Key：已配置",
        (false, UiLocale::Zh) => "当前提供方 API Key：未配置",
    };
    let key_label = match locale {
        UiLocale::En => "How to set API keys",
        UiLocale::Zh => "如何设置 API Key",
    };
    model.push(json!({
        "type": "box",
        "gap": 4,
        "children": [
            muted_text(key_status),
            button("api_key_help", key_label, false, true, true, key_label)
        ]
    }));
    // 2. Inline completion (FIM)
    let mut fim = Vec::new();
    fim.push(field_group(
        match locale {
            UiLocale::En => "FIM template",
            UiLocale::Zh => "FIM 模板",
        },
        select_control(
            "set_template",
            template_labels(locale),
            value_index(TEMPLATE_VALUES, &draft.template),
            false,
            match locale {
                UiLocale::En => "Prompt template for custom FIM endpoints",
                UiLocale::Zh => "自定义 FIM 端点的提示模板",
            },
        ),
        None,
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Context size",
            UiLocale::Zh => "上下文大小",
        },
        select_control(
            "set_context_size",
            context_size_labels(locale),
            value_index(CONTEXT_SIZE_VALUES, &draft.context_size),
            false,
            match locale {
                UiLocale::En => "Inline completion context budget",
                UiLocale::Zh => "行内补全上下文预算",
            },
        ),
        None,
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Multiline completions",
            UiLocale::Zh => "多行补全",
        },
        select_control(
            "set_multiline",
            multiline_labels(locale),
            value_index(MULTILINE_VALUES, &draft.multiline),
            false,
            match locale {
                UiLocale::En => "Whether inline completions may span lines",
                UiLocale::Zh => "行内补全是否允许跨行",
            },
        ),
        None,
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Debounce (ms)",
            UiLocale::Zh => "防抖（毫秒）",
        },
        text_input("set_debounce_ms", &draft.debounce_ms, "250"),
        Some(match locale {
            UiLocale::En => "50–3000 ms between a keystroke and an auto completion request.",
            UiLocale::Zh => "按键后到自动补全请求的延迟（50–3000 毫秒）。",
        }),
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Completion candidates (1–4)",
            UiLocale::Zh => "补全候选数（1–4）",
        },
        text_input("set_candidates", &draft.candidates, "1"),
        Some(match locale {
            UiLocale::En => "Cycle multiple candidates with Alt+] / Alt+[.",
            UiLocale::Zh => "可用 Alt+] / Alt+[ 在多个候选间切换。",
        }),
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Disabled languages",
            UiLocale::Zh => "禁用语言",
        },
        text_input(
            "set_disabled_languages",
            &draft.disabled_languages,
            "markdown,plaintext",
        ),
        Some(match locale {
            UiLocale::En => {
                "Comma-separated language ids with automatic inline completion disabled."
            }
            UiLocale::Zh => "以逗号分隔的语言 id，这些语言禁用自动行内补全。",
        }),
    ));
    fim.push(json!({
        "type": "checkbox",
        "id": "set_terminal_context",
        "label": match locale {
            UiLocale::En => "Terminal context (include recent command output in FIM)",
            UiLocale::Zh => "终端上下文（把最近命令输出加入 FIM）",
        },
        "value": draft.terminal_context,
        "tooltip": match locale {
            UiLocale::En => "Append recent approved run_command output to inline completion context",
            UiLocale::Zh => "把最近一次已批准 run_command 的输出附加到行内补全上下文",
        }
    }));
    fim.push(json!({
        "type": "checkbox",
        "id": "set_clipboard_context",
        "label": match locale {
            UiLocale::En => "Clipboard context (include clipboard text in FIM)",
            UiLocale::Zh => "剪贴板上下文（把剪贴板文本加入 FIM）",
        },
        "value": draft.clipboard_context,
        "tooltip": match locale {
            UiLocale::En => "Disabled by default because the clipboard may contain sensitive text",
            UiLocale::Zh => "默认关闭，因为剪贴板可能含敏感内容",
        }
    }));
    // 3. Embeddings & semantic search
    let embeddings = vec![
        field_group(
            match locale {
                UiLocale::En => "Embedding model (embeddingModel)",
                UiLocale::Zh => "嵌入模型（embeddingModel）",
            },
            text_input(
                "set_embedding_model",
                &draft.embedding_model,
                "text-embedding-3-small / nomic-embed-text",
            ),
            Some(match locale {
                UiLocale::En => {
                    "Empty disables @codebase semantic search and semantic FIM context."
                }
                UiLocale::Zh => "留空关闭 @codebase 语义检索与 FIM 语义上下文。",
            }),
        ),
        field_group(
            match locale {
                UiLocale::En => "Embedding base URL (embeddingBaseUrl)",
                UiLocale::Zh => "嵌入端点 Base URL（embeddingBaseUrl）",
            },
            text_input(
                "set_embedding_base_url",
                &draft.embedding_base_url,
                "https://api.example.com/v1",
            ),
            None,
        ),
    ];
    // 4. Agent & context
    let mut agent = Vec::new();
    agent.push(field_group(
        match locale {
            UiLocale::En => "Agent backend",
            UiLocale::Zh => "Agent 后端",
        },
        select_control(
            "set_backend",
            backend_labels(locale),
            value_index(BACKEND_VALUES, &draft.agent_backend),
            false,
            match locale {
                UiLocale::En => "Built-in tool loop or external ACP agent",
                UiLocale::Zh => "内置工具循环或外部 ACP Agent",
            },
        ),
        None,
    ));
    if draft.agent_backend == "acp" {
        agent.push(field_group(
            match locale {
                UiLocale::En => "ACP agent",
                UiLocale::Zh => "ACP Agent",
            },
            select_control(
                "set_acp_agent",
                acp_agent_labels(locale),
                value_index(ACP_AGENT_VALUES, &draft.acp_agent),
                false,
                match locale {
                    UiLocale::En => "Preset ACP agent launched with npx",
                    UiLocale::Zh => "通过 npx 启动的 ACP 预设",
                },
            ),
            None,
        ));
        agent.push(field_group(
            match locale {
                UiLocale::En => "ACP command (used when Custom)",
                UiLocale::Zh => "ACP 命令（选择自定义时使用）",
            },
            text_input(
                "set_acp_command",
                &draft.acp_command,
                "npx -y @agentclientprotocol/claude-agent-acp",
            ),
            Some(match locale {
                UiLocale::En => "Required for Custom; presets ignore it.",
                UiLocale::Zh => "自定义时必填；预设会忽略此项。",
            }),
        ));
        agent.push(field_group(
            match locale {
                UiLocale::En => "ACP init command (optional)",
                UiLocale::Zh => "ACP 启动前命令（可选）",
            },
            text_input(
                "set_acp_init_command",
                &draft.acp_init_command,
                "fnm use 26",
            ),
            Some(match locale {
                UiLocale::En => {
                    "Runs in a shell before the agent starts (affects all presets). Supports `{command}`; e.g. `fnm use 26`, `source ~/.nvm/nvm.sh && nvm use 22`, or `set VAR=1`. Use && for multiple commands."
                }
                UiLocale::Zh => {
                    "启动 ACP 前在 Shell 中执行并沿用其环境（对所有预设生效），如 `fnm use 26`、`source ~/.nvm/nvm.sh && nvm use 22`、`set VAR=1`；`{command}` 表示 Agent 命令，多条用 && 连接。"
                }
            }),
        ));
    }
    agent.push(field_group(
        match locale {
            UiLocale::En => "Approval policy",
            UiLocale::Zh => "审批策略",
        },
        select_control(
            "set_approval",
            approval_labels(locale),
            value_index(APPROVAL_VALUES, &draft.approval_policy),
            false,
            match locale {
                UiLocale::En => "Which agent tools run without approval",
                UiLocale::Zh => "哪些 Agent 工具无需审批即可执行",
            },
        ),
        None,
    ));
    agent.push(field_group(
        match locale {
            UiLocale::En => "Always-allow tools (all conversations)",
            UiLocale::Zh => "始终允许的工具（所有对话）",
        },
        text_input(
            "set_always_allow_tools",
            &draft.always_allow_tools,
            "run_command, fetch_url",
        ),
        Some(match locale {
            UiLocale::En => "Comma-separated tool names that run without approval everywhere (also updated by Always allow).",
            UiLocale::Zh => "以逗号分隔的工具名，在所有对话中无需审批即可运行（点击“总是允许”也会更新）。",
        }),
    ));
    agent.push(json!({
        "type": "checkbox",
        "id": "set_auto_context",
        "label": match locale {
            UiLocale::En => "Auto context (attach selection or current file on send)",
            UiLocale::Zh => "自动上下文（发送时附带选区或当前文件）",
        },
        "value": draft.auto_context,
        "tooltip": match locale {
            UiLocale::En => "Automatically attach the active editor selection or file when sending with no explicit context",
            UiLocale::Zh => "发送消息且未手动附加上下文时，自动附带当前编辑器选区或文件",
        }
    }));
    agent.push(json!({
        "type": "checkbox",
        "id": "set_auto_title",
        "label": match locale {
            UiLocale::En => "Auto-generate conversation titles with the chat model",
            UiLocale::Zh => "使用对话模型自动生成会话标题",
        },
        "value": draft.auto_title,
        "tooltip": match locale {
            UiLocale::En => "After the first assistant reply in a conversation, ask the chat model for a short title (uses a small extra request; manual renames are kept)",
            UiLocale::Zh => "对话首次回复后调用对话模型生成简短标题（会产生一次很小的额外请求；手动重命名不会被覆盖）",
        }
    }));
    agent.push(json!({
        "type": "checkbox",
        "id": "set_concise_chat",
        "label": match locale {
            UiLocale::En => "Concise chat (hide thoughts and tool calls in the transcript)",
            UiLocale::Zh => "简洁对话（隐藏思考过程与工具调用卡片）",
        },
        "value": draft.concise_chat,
        "tooltip": match locale {
            UiLocale::En => "Show only user messages, assistant replies and approval cards; thoughts, tool calls and tool results stay hidden",
            UiLocale::Zh => "只显示用户消息、助手回复和审批卡片；隐藏思考过程、工具调用与工具结果",
        }
    }));
    let mut mcp_rows = Vec::new();
    if opts.mcp_servers.is_empty() {
        mcp_rows.push(muted_text(match locale {
            UiLocale::En => {
                "No MCP servers configured. Add .winc-complete/mcp.json in the workspace."
            }
            UiLocale::Zh => "未配置 MCP 服务器。可在工作区创建 .winc-complete/mcp.json。",
        }));
    } else {
        for (index, server) in opts.mcp_servers.iter().enumerate() {
            let status = mcp_status_label(&server.status, locale);
            let counts = match locale {
                UiLocale::En => format!(
                    "{status} · {} tool(s) · {} prompt(s)",
                    server.tools, server.prompts
                ),
                UiLocale::Zh => format!(
                    "{status} · {} 个工具 · {} 个提示词",
                    server.tools, server.prompts
                ),
            };
            let checking = server.status == "checking";
            let check_label = match (checking, locale) {
                (true, UiLocale::En) => "Checking…",
                (true, UiLocale::Zh) => "检查中…",
                (false, UiLocale::En) => "Check",
                (false, UiLocale::Zh) => "检查",
            };
            let mut check = button(
                &format!("mcp_check:{index}"),
                check_label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Connect to this MCP server and list its tools",
                    UiLocale::Zh => "连接该 MCP 服务器并列出其工具",
                },
            );
            if checking {
                check["disabled"] = json!(true);
            }
            let detail_label = match (server.open, locale) {
                (true, UiLocale::En) => "Hide",
                (true, UiLocale::Zh) => "收起",
                (false, UiLocale::En) => "Details",
                (false, UiLocale::Zh) => "详情",
            };
            let header = vec![
                json!({
                    "type": "checkbox",
                    "id": format!("mcp_toggle:{index}"),
                    "value": server.enabled,
                    "tooltip": match locale {
                        UiLocale::En => "Enable this MCP server for the built-in agent and ACP sessions",
                        UiLocale::Zh => "为内置 Agent 与 ACP 会话启用该 MCP 服务器",
                    }
                }),
                json!({
                    "type": "text",
                    "spans": [{ "text": clip_chars(&server.name, 80), "bold": true }]
                }),
                muted_text(&counts),
                json!({ "type": "box", "grow": true, "children": [] }),
                check,
                button(
                    &format!("mcp_detail:{index}"),
                    detail_label,
                    false,
                    true,
                    true,
                    detail_label,
                ),
            ];
            mcp_rows.push(json!({
                "type": "box",
                "gap": 2,
                "children": [
                    json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": header
                    }),
                    muted_text(&format!(
                        "{} · {}",
                        server.transport,
                        clip_chars(&server.endpoint, 140)
                    ))
                ]
            }));
            if server.open {
                let mut details = Vec::new();
                if server.builtin {
                    details.push(muted_text(match locale {
                        UiLocale::En => {
                            "Built-in read-only workspace server (forwarded to ACP agents as `winc`)."
                        }
                        UiLocale::Zh => {
                            "内置只读工作区服务器（以 `winc` 名称转发给 ACP Agent）。"
                        }
                    }));
                }
                if !server.detail.is_empty() {
                    if matches!(server.status.as_str(), "failed" | "check_failed") {
                        details.push(error_text(&clip_chars(&server.detail, 1000)));
                    } else {
                        details.push(muted_text(&clip_chars(&server.detail, 1000)));
                    }
                }
                if details.is_empty() {
                    details.push(muted_text(match locale {
                        UiLocale::En => "No details.",
                        UiLocale::Zh => "暂无详情。",
                    }));
                }
                mcp_rows.push(json!({
                    "type": "box",
                    "gap": 2,
                    "children": details
                }));
            }
        }
    }
    mcp_rows.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button(
                "mcp_refresh",
                match locale {
                    UiLocale::En => "Refresh MCP",
                    UiLocale::Zh => "刷新 MCP",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Reconnect workspace MCP servers and reload tools/prompts (editing mcp.json also auto-refreshes)",
                    UiLocale::Zh => "重新连接工作区 MCP 服务器并重新加载工具/提示词（修改 mcp.json 也会自动刷新）",
                },
            ),
            button(
                "mcp_check_all",
                match locale {
                    UiLocale::En => "Check all",
                    UiLocale::Zh => "检查全部",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Connect to every enabled MCP server and report its tools or error",
                    UiLocale::Zh => "逐个连接所有已启用的 MCP 服务器并报告工具或错误",
                },
            ),
            button(
                "mcp_edit_config",
                match locale {
                    UiLocale::En => "Edit mcp.json",
                    UiLocale::Zh => "编辑 mcp.json",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Open .winc-complete/mcp.json in Winc (creates it if missing)",
                    UiLocale::Zh => "在 Winc 中打开 .winc-complete/mcp.json（不存在时自动创建）",
                },
            )
        ]
    }));
    agent.push(field_group(
        match locale {
            UiLocale::En => "MCP servers",
            UiLocale::Zh => "MCP 服务器",
        },
        json!({
            "type": "box",
            "id": "mcp_servers",
            "gap": 4,
            "children": mcp_rows
        }),
        Some(match locale {
            UiLocale::En => {
                "The built-in `winc` server exposes read-only workspace tools to ACP agents. Workspace servers come from .winc-complete/mcp.json."
            }
            UiLocale::Zh => {
                "内置 `winc` 服务器为 ACP Agent 提供只读工作区工具；工作区服务器来自 .winc-complete/mcp.json。"
            }
        }),
    ));
    agent.push(field_group(
        match locale {
            UiLocale::En => "Context window override (tokens)",
            UiLocale::Zh => "上下文窗口覆盖（Token）",
        },
        text_input("set_context_window", &draft.context_window, "0"),
        Some(match locale {
            UiLocale::En => "0 uses the model-name heuristic; also trims old history to fit.",
            UiLocale::Zh => "0 表示按模型名启发式判断；同时用于裁剪过旧历史以适配预算。",
        }),
    ));
    // 5. Rules
    let rules = vec![field_group(
        match locale {
            UiLocale::En => "Rules file (rulesFile)",
            UiLocale::Zh => "规则文件（rulesFile）",
        },
        text_input("set_rules_file", &draft.rules_file, "AGENTS.md"),
        Some(match locale {
            UiLocale::En => "Empty auto-loads AGENTS.md and .winc-complete/rules/*.md (frontmatter globs supported).",
            UiLocale::Zh => "留空自动读取 AGENTS.md 与 .winc-complete/rules/*.md（支持 frontmatter globs）。",
        }),
    )];

    // 6. Logs
    let log_path = opts.log_path.unwrap_or("").trim();
    let mut logs = vec![
        muted_text(match locale {
            UiLocale::En => {
                "All plugin logs (including DEBUG) are appended to the file below, including ACP launch commands, agent stderr and errors. The plugin does not log API keys; agent stderr is recorded as-is."
            }
            UiLocale::Zh => {
                "插件的全部日志（含 DEBUG，包含 ACP 启动命令、Agent stderr 与错误）都会追加写入下面的文件；插件不会主动记录 API Key，Agent stderr 会原样记录。"
            }
        }),
        json!({
            "type": "text",
            "mono": true,
            "text": if log_path.is_empty() { "(unknown)" } else { log_path }
        }),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button(
                    "logs_refresh",
                    match locale {
                        UiLocale::En => "Refresh logs",
                        UiLocale::Zh => "刷新日志",
                    },
                    false,
                    true,
                    true,
                    match locale {
                        UiLocale::En => "Reload the current log file",
                        UiLocale::Zh => "重新读取当前日志文件",
                    }
                ),
                button(
                    "logs_clear",
                    match locale {
                        UiLocale::En => "Clear log file",
                        UiLocale::Zh => "清空日志文件",
                    },
                    false,
                    true,
                    true,
                    match locale {
                        UiLocale::En => "Truncate the log file",
                        UiLocale::Zh => "清空日志文件内容",
                    }
                )
            ]
        }),
    ];
    let log_text = opts.log_text.unwrap_or("");
    if log_text.trim().is_empty() {
        logs.push(muted_text(match locale {
            UiLocale::En => "No log entries yet.",
            UiLocale::Zh => "暂无日志。",
        }));
    } else {
        logs.push(json!({
            "type": "box",
            "id": "logs_view",
            "gap": 2,
            "children": [json!({
                "type": "text",
                "mono": true,
                "text": log_text
            })]
        }));
    }

    let active_tab = opts.settings_tab.min(tab_titles.len() - 1);
    let mut tab_buttons = Vec::new();
    for (index, title) in tab_titles.iter().enumerate() {
        let active = index == active_tab;
        tab_buttons.push(button(
            &format!("settings_tab:{index}"),
            title,
            active,
            !active,
            true,
            title,
        ));
    }
    children.push(json!({
        "type": "box",
        "id": "settings_tabs",
        "direction": "row",
        "gap": 4,
        "children": tab_buttons
    }));
    let sections = [
        (tab_titles[0], model),
        (tab_titles[1], fim),
        (tab_titles[2], embeddings),
        (tab_titles[3], agent),
        (tab_titles[4], rules),
        (tab_titles[5], logs),
    ];
    let (title, body) = sections
        .into_iter()
        .nth(active_tab)
        .unwrap_or_else(|| (tab_titles[0], Vec::new()));
    children.push(settings_section(title, body));

    children.push(muted_text(match locale {
        UiLocale::En => "All non-secret settings are saved locally in panel-settings.json. API keys stay in the Winc credential store — set them in Winc → Settings → Plugins → Winc Complete.",
        UiLocale::Zh => "所有非密钥设置都保存在本机 panel-settings.json。API Key 仍保存在 Winc 凭据库——请在 Winc → 设置 → 插件 → Winc Complete 中填写。",
    }));

    json!({
        "type": "box",
        "id": "settings_form",
        "grow": true,
        "gap": 8,
        "children": children
    })
}

fn tool_call_card(call: &ToolCall) -> Value {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let summary = if args.is_object() {
        if tools::is_known_tool(&call.name) {
            tools::summarize_args(&call.name, &args)
        } else {
            // ACP tool calls carry their title in `name`; show a compact raw input preview.
            let raw = call.arguments.trim();
            if raw.is_empty() {
                String::new()
            } else {
                clip_chars(&raw.split_whitespace().collect::<Vec<_>>().join(" "), 100)
            }
        }
    } else {
        clip_chars(&call.arguments, 80)
    };
    let mut spans = vec![
        json!({ "text": "tool ", "dim": true }),
        json!({ "text": clip_chars(&call.name, 120), "bold": true }),
    ];
    if !summary.is_empty() {
        spans.push(json!({ "text": format!("  {summary}"), "dim": true }));
    }
    json!({
        "type": "box",
        "style": "rail",
        "gap": 2,
        "children": [
            {
                "type": "text",
                "spans": spans
            }
        ]
    })
}

fn tool_result_card(name: &str, content: &str) -> Value {
    let preview = clip_chars(content.trim_end(), 1200);
    let mut children = vec![
        json!({
            "type": "text",
            "spans": [
                { "text": "result ", "dim": true },
                { "text": name, "bold": true }
            ]
        }),
        json!({ "type": "text", "mono": true, "muted": true, "text": preview }),
    ];
    let links = crate::host::path_links::extract_path_links(content, 4);
    if !links.is_empty() {
        let mut row = vec![muted_text("Open:")];
        for link in links {
            let id = format!("openpath:{}:{}:{}", link.line, link.column, link.path);
            row.push(button(
                &id,
                &clip_chars(&link.label, 80),
                false,
                true,
                true,
                &link.label,
            ));
        }
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": row
        }));
    }
    json!({
        "type": "box",
        "style": "rail",
        "gap": 2,
        "children": children
    })
}

fn tool_name_for(messages: &[ChatMessage], tool_call_id: &str) -> String {
    for message in messages.iter().rev() {
        if let Some(name) = message
            .tool_calls
            .iter()
            .find(|c| c.id == tool_call_id)
            .map(|c| c.name.clone())
        {
            return name;
        }
    }
    "tool".to_owned()
}

fn todo_card(items: &[TodoItem], locale: UiLocale) -> Option<Value> {
    if items.is_empty() {
        return None;
    }
    let done = items
        .iter()
        .filter(|item| item.status == TodoStatus::Completed)
        .count();
    let title = match locale {
        UiLocale::En => "Todo",
        UiLocale::Zh => "待办",
    };
    let clear_label = match locale {
        UiLocale::En => "Clear",
        UiLocale::Zh => "清除",
    };
    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            bold_text(&format!("{title} {done}/{}", items.len())),
            { "type": "box", "grow": true, "children": [] },
            button("todo_clear", clear_label, false, true, true, clear_label)
        ]
    })];
    for item in items {
        let symbol = match item.status {
            TodoStatus::Completed => "✓",
            TodoStatus::InProgress => "◐",
            TodoStatus::Pending => "○",
        };
        children.push(json!({
            "type": "text",
            "spans": [
                {
                    "text": symbol,
                    "bold": item.status == TodoStatus::InProgress,
                    "dim": item.status == TodoStatus::Completed
                },
                {
                    "text": format!(" {}", item.text),
                    "bold": item.status == TodoStatus::InProgress,
                    "dim": item.status == TodoStatus::Completed
                }
            ]
        }));
    }
    Some(json!({
        "type": "box",
        "id": "todo_card",
        "style": "surface",
        "gap": 3,
        "children": children
    }))
}

fn acp_compaction_card(
    state: Option<&AcpCompactionState>,
    locale: UiLocale,
) -> Option<Value> {
    let state = state?;
    let status = state.status.trim().to_ascii_lowercase();
    if state.compaction_id.is_empty() && status.is_empty() {
        return None;
    }
    if status == "completed"
        && state.summary.trim().is_empty()
        && state.error.trim().is_empty()
    {
        return None;
    }
    let label = match (status.as_str(), locale) {
        ("in_progress", UiLocale::En) => "compacting",
        ("in_progress", UiLocale::Zh) => "压缩中",
        ("completed", UiLocale::En) => "compacted",
        ("completed", UiLocale::Zh) => "已压缩",
        ("failed", UiLocale::En) => "compaction failed",
        ("failed", UiLocale::Zh) => "压缩失败",
        ("cancelled", UiLocale::En) => "compaction cancelled",
        ("cancelled", UiLocale::Zh) => "压缩已取消",
        ("", UiLocale::En) => "compaction",
        ("", UiLocale::Zh) => "压缩",
        (other, _) => other,
    };
    let title = match locale {
        UiLocale::En => format!("Context: {label}"),
        UiLocale::Zh => format!("上下文：{label}"),
    };
    let mut children = vec![bold_text(&title)];
    if !state.summary.trim().is_empty() {
        children.push(muted_text(&clip_chars(state.summary.trim(), 600)));
    }
    if !state.error.trim().is_empty() {
        children.push(error_text(state.error.trim()));
    }
    Some(json!({
        "type": "box",
        "id": "acp_compaction_card",
        "style": "surface",
        "gap": 2,
        "children": children
    }))
}

fn background_terminals_card(
    terminals: &[(u64, String)],
    exits: &HashMap<u64, String>,
    locale: UiLocale,
) -> Option<Value> {
    if terminals.is_empty() {
        return None;
    }
    let title = match locale {
        UiLocale::En => "Background commands",
        UiLocale::Zh => "后台命令",
    };
    let show_label = match locale {
        UiLocale::En => "Show",
        UiLocale::Zh => "显示",
    };
    let kill_label = match locale {
        UiLocale::En => "Kill",
        UiLocale::Zh => "终止",
    };
    let close_label = match locale {
        UiLocale::En => "Close",
        UiLocale::Zh => "关闭",
    };
    let mut children = vec![bold_text(&format!("{title} ({})", terminals.len()))];
    for (id, command) in terminals.iter().take(8) {
        let status = exits
            .get(id)
            .map(|exit| format!(" ({exit})"))
            .unwrap_or_default();
        children.push(json!({
            "type": "text",
            "mono": true,
            "muted": true,
            "text": clip_chars(&format!("#{id} {command}{status}"), 180)
        }));
        let show_tip = match locale {
            UiLocale::En => format!("Show terminal #{id}"),
            UiLocale::Zh => format!("显示终端 #{id}"),
        };
        let kill_tip = match locale {
            UiLocale::En => format!("Kill the process in terminal #{id}"),
            UiLocale::Zh => format!("终止终端 #{id} 中的进程"),
        };
        let close_tip = match locale {
            UiLocale::En => format!("Close terminal #{id} and remove it from this list"),
            UiLocale::Zh => format!("关闭终端 #{id} 并从列表中移除"),
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button(
                    &format!("term_show:{id}"),
                    show_label,
                    false,
                    true,
                    true,
                    &show_tip
                ),
                button(
                    &format!("term_kill:{id}"),
                    kill_label,
                    false,
                    true,
                    true,
                    &kill_tip
                ),
                button(
                    &format!("term_close:{id}"),
                    close_label,
                    false,
                    true,
                    true,
                    &close_tip
                )
            ]
        }));
    }
    Some(json!({
        "type": "box",
        "id": "background_terminals_card",
        "style": "surface",
        "gap": 4,
        "children": children
    }))
}

fn summary_card(summary: &str, locale: UiLocale) -> Value {
    let title = match locale {
        UiLocale::En => "Conversation summary",
        UiLocale::Zh => "历史摘要",
    };
    json!({
        "type": "box",
        "id": "summary_card",
        "style": "surface",
        "gap": 2,
        "children": [
            bold_text(title),
            muted_text(&clip_chars(summary, 320))
        ]
    })
}

fn subagent_status_label(status: &str, locale: UiLocale) -> String {
    match (status, locale) {
        ("in_progress", UiLocale::En) => "Running".to_owned(),
        ("in_progress", UiLocale::Zh) => "运行中".to_owned(),
        ("pending", UiLocale::En) => "Waiting for approval".to_owned(),
        ("pending", UiLocale::Zh) => "等待批准".to_owned(),
        ("completed", UiLocale::En) => "Completed".to_owned(),
        ("completed", UiLocale::Zh) => "已完成".to_owned(),
        ("cancelled", UiLocale::En) => "Cancelled".to_owned(),
        ("cancelled", UiLocale::Zh) => "已取消".to_owned(),
        ("failed", UiLocale::En) => "Failed".to_owned(),
        ("failed", UiLocale::Zh) => "失败".to_owned(),
        (_, UiLocale::En) => "Unknown".to_owned(),
        (_, UiLocale::Zh) => "状态未知".to_owned(),
    }
}

/// Inline cards for subagent child sessions started by the active ACP agent.
fn acp_subagents_card(
    subagents: &[AcpSubagent],
    open: Option<usize>,
    locale: UiLocale,
) -> Option<Value> {
    if subagents.is_empty() {
        return None;
    }
    let mut cards = Vec::new();
    for (index, sub) in subagents.iter().enumerate() {
        let name = clip_chars(&sub.name(), 80);
        let status = subagent_status_label(&sub.status, locale);
        let mut header = vec![bold_text(&name), muted_text(&status)];
        if sub.can_stop() {
            let stop = match locale {
                UiLocale::En => "Stop",
                UiLocale::Zh => "停止",
            };
            header.push(button(
                &format!("acp_subagent_stop:{index}"),
                stop,
                false,
                true,
                true,
                stop,
            ));
        }
        let expanded = open == Some(index);
        let toggle = match (expanded, locale) {
            (true, UiLocale::En) => "Hide",
            (true, UiLocale::Zh) => "收起",
            (false, UiLocale::En) => "View",
            (false, UiLocale::Zh) => "查看",
        };
        header.push(button(
            &format!("acp_subagent_toggle:{index}"),
            toggle,
            false,
            true,
            true,
            toggle,
        ));
        let mut card_children = vec![json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": header
        })];
        if let Some(description) = sub
            .description
            .as_deref()
            .map(str::trim)
            .filter(|description| !description.is_empty() && *description != name)
        {
            card_children.push(muted_text(&clip_chars(description, 200)));
        }
        if let Some(error) = sub
            .error
            .as_deref()
            .map(str::trim)
            .filter(|error| !error.is_empty())
        {
            card_children.push(error_text(&clip_chars(error, 400)));
        }
        if sub.active() {
            if let Some(step) = sub.latest_step() {
                card_children.push(muted_text(&clip_chars(&format!("↳ {step}"), 180)));
            }
        }
        if expanded {
            let mut entries = Vec::new();
            if sub.entries.is_empty() {
                entries.push(muted_text(match locale {
                    UiLocale::En => "No subagent output yet.",
                    UiLocale::Zh => "子代理暂无输出。",
                }));
            }
            let start = sub.entries.len().saturating_sub(60);
            for entry in &sub.entries[start..] {
                match entry {
                    AcpSubagentEntry::Message { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(json!({
                                "type": "text",
                                "text": clip_chars(text, 1200)
                            }));
                        }
                    }
                    AcpSubagentEntry::Thought { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(muted_text(&format!("💭 {}", clip_chars(text, 1000))));
                        }
                    }
                    AcpSubagentEntry::Tool { title, status, .. } => {
                        let line = if status.is_empty() {
                            title.clone()
                        } else {
                            format!("{title} · {status}")
                        };
                        entries.push(muted_text(&format!("🔧 {}", clip_chars(&line, 180))));
                    }
                    AcpSubagentEntry::Answer { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(json!({
                                "type": "text",
                                "text": clip_chars(&format!("→ {text}"), 1200)
                            }));
                        }
                    }
                    AcpSubagentEntry::Received { text, .. } => {
                        let text = text.trim();
                        if !text.is_empty() {
                            entries.push(muted_text(&format!("↳ {}", clip_chars(text, 1200))));
                        }
                    }
                }
            }
            card_children.push(json!({
                "type": "box",
                "gap": 2,
                "children": entries
            }));
        }
        cards.push(json!({
            "type": "box",
            "id": format!("acp_subagent:{index}"),
            "style": "surface",
            "gap": 4,
            "children": card_children
        }));
    }
    Some(json!({
        "type": "box",
        "id": "acp_subagents_card",
        "gap": 4,
        "children": cards
    }))
}

#[allow(clippy::too_many_arguments)]
fn build_chat(
    session: &ChatSession,
    locale: UiLocale,
    agent_mode: bool,
    concise_chat: bool,
    pending_approval: Option<(&str, &str)>,
    edited_paths: &[EditedFile],
    todo_items: &[TodoItem],
    acp_compaction: Option<&AcpCompactionState>,
    background_terminals: &[(u64, String)],
    background_terminal_exits: &HashMap<u64, String>,
    acp_subagents: &[AcpSubagent],
    acp_subagent_open: Option<usize>,
    model_label: &str,
    pricing_overrides: &HashMap<String, ModelPrice>,
) -> Value {
    let current_model = model_label
        .split_once('/')
        .map(|(_, m)| m)
        .unwrap_or(model_label);
    let mut children = Vec::new();
    if let Some(card) = todo_card(todo_items, locale) {
        children.push(card);
    }
    if let Some(card) = acp_compaction_card(acp_compaction, locale) {
        children.push(card);
    }
    if let Some(card) = acp_subagents_card(acp_subagents, acp_subagent_open, locale) {
        children.push(card);
    }
    if let Some(card) =
        background_terminals_card(background_terminals, background_terminal_exits, locale)
    {
        children.push(card);
    }
    let current = session.current();
    let search = chat_search();
    let search_query = search.query.trim().to_owned();
    let search_lower = search_query.to_lowercase();
    let matching_count = (!search_lower.is_empty()).then(|| {
        current
            .messages
            .iter()
            .filter(|message| message_matches_search(message, &search_lower))
            .count()
    });
    if let Some(count) = matching_count {
        let note = if count == 0 {
            match locale {
                UiLocale::En => format!("No messages match \"{search_query}\"."),
                UiLocale::Zh => format!("没有匹配“{search_query}”的消息。"),
            }
        } else {
            match locale {
                UiLocale::En => {
                    format!("Showing {count} matching messages for \"{search_query}\".")
                }
                UiLocale::Zh => format!("显示 {count} 条匹配“{search_query}”的消息。"),
            }
        };
        children.push(muted_text(&note));
    }
    if let Some(summary) = current
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
    {
        children.push(summary_card(summary, locale));
    }
    let pinned_messages: Vec<(usize, &ChatMessage)> = current
        .messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.pinned)
        .collect();
    if !pinned_messages.is_empty() {
        let pin_title = match locale {
            UiLocale::En => "Pinned messages",
            UiLocale::Zh => "置顶消息",
        };
        let unpin_label = match locale {
            UiLocale::En => "Unpin",
            UiLocale::Zh => "取消置顶",
        };
        let mut rows = vec![muted_text(pin_title)];
        for (idx, message) in pinned_messages.iter().take(6) {
            let role = match message.role.as_str() {
                "user" => match locale {
                    UiLocale::En => "You",
                    UiLocale::Zh => "你",
                },
                _ => "Winc Complete",
            };
            let preview = message
                .content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            rows.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    muted_text(&format!("📌 {role}: {}", clip_chars(&preview, 60))),
                    button(
                        &format!("pinmsg:{idx}"),
                        unpin_label,
                        false,
                        true,
                        true,
                        unpin_label
                    )
                ]
            }));
        }
        children.push(json!({
            "type": "box",
            "id": "pinned_card",
            "style": "card",
            "gap": 4,
            "children": rows
        }));
    }
    if current.messages.is_empty() && !session.streaming {
        children.push(muted_text(match (agent_mode, locale) {
            (false, UiLocale::En) => {
                "Ask about your code. Commands: /explain /fix /test /doc /refactor /compact /clear"
            }
            (false, UiLocale::Zh) => {
                "向模型提问代码问题。可用命令：/explain /fix /test /doc /refactor /compact /clear"
            }
            (true, UiLocale::En) => {
                "Agent mode: the model can inspect and edit workspace files. Writes and commands need your approval."
            }
            (true, UiLocale::Zh) => {
                "Agent 模式：模型可读取和修改工作区文件；写文件与运行命令需你批准。"
            }
        }));
        if !session.custom_commands.is_empty() && !agent_mode {
            let names = session
                .custom_commands
                .iter()
                .map(|name| format!("/{name}"))
                .collect::<Vec<_>>()
                .join(" ");
            let text = match locale {
                UiLocale::En => format!("Custom commands: {names}"),
                UiLocale::Zh => format!("自定义命令：{names}"),
            };
            children.push(muted_text(&text));
        }
    }

    let edit_label = match locale {
        UiLocale::En => "Edit",
        UiLocale::Zh => "编辑",
    };
    let edit_tip = match locale {
        UiLocale::En => "Load this message into the input to edit and resend",
        UiLocale::Zh => "载入输入框以编辑并重发",
    };
    let retry_msg_label = match locale {
        UiLocale::En => "Retry",
        UiLocale::Zh => "重试",
    };
    let retry_msg_tip = match locale {
        UiLocale::En => "Regenerate from this reply",
        UiLocale::Zh => "从这条回复重新生成",
    };
    let pin_msg_label = match locale {
        UiLocale::En => "Pin",
        UiLocale::Zh => "置顶",
    };
    let unpin_msg_label = match locale {
        UiLocale::En => "Unpin",
        UiLocale::Zh => "取消置顶",
    };
    let branch_label = match locale {
        UiLocale::En => "Branch",
        UiLocale::Zh => "分支",
    };
    let branch_tip = match locale {
        UiLocale::En => "Start a new conversation from this message",
        UiLocale::Zh => "从这条消息创建新对话分支",
    };

    for (idx, msg) in current.messages.iter().enumerate() {
        if !search_lower.is_empty() && !message_matches_search(msg, &search_lower) {
            continue;
        }
        match msg.role.as_str() {
            "user" => {
                let mut user_inner = vec![json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        muted_text(match locale {
                            UiLocale::En => "You",
                            UiLocale::Zh => "你",
                        }),
                        button(&format!("edit:{idx}"), edit_label, false, true, true, edit_tip),
                        button(
                            &format!("pinmsg:{idx}"),
                            if msg.pinned { unpin_msg_label } else { pin_msg_label },
                            false,
                            true,
                            true,
                            if msg.pinned { unpin_msg_label } else { pin_msg_label }
                        ),
                        button(
                            &format!("branch:{idx}"),
                            branch_label,
                            false,
                            true,
                            true,
                            branch_tip
                        )
                    ]
                })];
                if !msg.content.trim().is_empty() {
                    user_inner.push(markdown(&format!("u{idx}"), &msg.content));
                }
                if let Some(images) = message_images_node(&msg.images, Some(96), locale) {
                    user_inner.push(images);
                }
                children.push(json!({
                    "type": "box",
                    "style": "surface",
                    "gap": 4,
                    "children": user_inner
                }));
            }
            "tool" => {
                if concise_chat {
                    continue;
                }
                let name = msg
                    .tool_call_id
                    .as_deref()
                    .map(|id| tool_name_for(&current.messages, id))
                    .unwrap_or_else(|| "tool".to_owned());
                let mut tool_nodes = vec![tool_result_card(&name, &msg.content)];
                if let Some(images) = message_images_node(&msg.images, None, locale) {
                    tool_nodes.push(images);
                }
                children.push(json!({ "type": "box", "gap": 4, "children": tool_nodes }));
            }
            _ => {
                if concise_chat && msg.content.trim().is_empty() && !msg.tool_calls.is_empty() {
                    continue;
                }
                let mut header = vec![muted_text("Winc Complete")];
                if msg.tool_calls.is_empty() && !msg.content.trim().is_empty() {
                    header.push(button(
                        &format!("retry:{idx}"),
                        retry_msg_label,
                        false,
                        true,
                        true,
                        retry_msg_tip,
                    ));
                }
                header.push(button(
                    &format!("pinmsg:{idx}"),
                    if msg.pinned {
                        unpin_msg_label
                    } else {
                        pin_msg_label
                    },
                    false,
                    true,
                    true,
                    if msg.pinned {
                        unpin_msg_label
                    } else {
                        pin_msg_label
                    },
                ));
                header.push(button(
                    &format!("branch:{idx}"),
                    branch_label,
                    false,
                    true,
                    true,
                    branch_tip,
                ));
                let mut inner = vec![json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": header
                })];
                if !msg.content.trim().is_empty() {
                    inner.push(markdown(&format!("msg_{idx}"), &msg.content));
                }
                if let Some(images) = message_images_node(&msg.images, None, locale) {
                    inner.push(images);
                }
                if let Some(usage) = &msg.usage {
                    if has_usage(usage) {
                        let mut line = usage_label(usage, locale);
                        let model = msg
                            .model
                            .as_deref()
                            .filter(|model| !model.trim().is_empty())
                            .unwrap_or(current_model);
                        if let Some(price) = cost::price_for(model, pricing_overrides) {
                            let estimated = cost::estimate_cost_usd(&price, usage);
                            line.push_str(&match locale {
                                UiLocale::En => {
                                    format!(" · est. {}", cost::format_cost_usd(estimated))
                                }
                                UiLocale::Zh => {
                                    format!(" · 约 {}", cost::format_cost_usd(estimated))
                                }
                            });
                        }
                        inner.push(muted_text(&line));
                    }
                }
                if !concise_chat {
                    for call in &msg.tool_calls {
                        inner.push(tool_call_card(call));
                    }
                }
                if msg.tool_calls.is_empty() && extract_first_code_block(&msg.content).is_some() {
                    let apply_label = match locale {
                        UiLocale::En => "Apply code",
                        UiLocale::Zh => "应用代码",
                    };
                    inner.push(json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": [
                            button(&format!("apply:{idx}"), apply_label, false, true, true, apply_label)
                        ]
                    }));
                }
                children.push(json!({
                    "type": "box",
                    "gap": 4,
                    "children": inner
                }));
            }
        }
    }

    if agent_mode && !concise_chat {
        if let Some(view) = acp_view() {
            let thought = view.thought.trim();
            if !thought.is_empty() {
                let label = match locale {
                    UiLocale::En => "Thinking…",
                    UiLocale::Zh => "思考中…",
                };
                children.push(json!({
                    "type": "box",
                    "id": "acp_thought",
                    "gap": 2,
                    "children": [
                        muted_text(label),
                        muted_text(&clip_chars(thought, 2000))
                    ]
                }));
            }
        }
    }

    if session.streaming {
        let label = match (agent_mode, locale) {
            (true, UiLocale::En) => "Agent running…",
            (true, UiLocale::Zh) => "智能体运行中…",
            (false, UiLocale::En) => "Winc Complete (streaming…)",
            (false, UiLocale::Zh) => "Winc Complete（生成中…）",
        };
        let initial = if session.stream_buf.trim().is_empty() {
            "…"
        } else {
            session.stream_buf.as_str()
        };
        children.push(json!({
            "type": "box",
            "gap": 4,
            "children": [
                muted_text(label),
                stream_markdown_node(initial)
            ]
        }));
    }

    if let Some((summary, detail)) = pending_approval {
        let (title, allow_label, always_label, deny_label) = match locale {
            UiLocale::En => ("Allow tool call:", "Allow once", "Always allow", "Deny"),
            UiLocale::Zh => ("允许执行工具：", "允许一次", "总是允许", "拒绝"),
        };
        let always_tip = match locale {
            UiLocale::En => "Always allow this tool in this conversation",
            UiLocale::Zh => "本对话内始终允许这个工具",
        };
        children.push(json!({
            "type": "box",
            "id": "approval_card",
            "style": "card",
            "gap": 8,
            "children": [
                {
                    "type": "text",
                    "spans": [
                        { "text": title, "bold": true },
                        { "text": format!(" {summary}") }
                    ]
                },
                { "type": "code", "text": clip_chars(detail, 1800) },
                {
                    "type": "box",
                    "direction": "row",
                    "gap": 6,
                    "children": [
                        button("tool_allow", allow_label, true, false, false, allow_label),
                        button("tool_allow_all", always_label, false, false, false, always_tip),
                        button("tool_deny", deny_label, false, true, false, deny_label)
                    ]
                }
            ]
        }));
    }

    if !edited_paths.is_empty() {
        let title = match locale {
            UiLocale::En => "Modified files (pending review)",
            UiLocale::Zh => "已修改的文件（待确认）",
        };
        let keep_label = match locale {
            UiLocale::En => "Keep changes",
            UiLocale::Zh => "保留修改",
        };
        let reject_label = match locale {
            UiLocale::En => "Undo changes",
            UiLocale::Zh => "撤销修改",
        };
        let diff_label = match locale {
            UiLocale::En => "Diff",
            UiLocale::Zh => "差异",
        };
        let undo_hunk_label = match locale {
            UiLocale::En => "Undo hunk",
            UiLocale::Zh => "撤销此块",
        };
        let undo_hunk_tip = match locale {
            UiLocale::En => "Revert just this hunk in the staged file",
            UiLocale::Zh => "只撤销暂存文件中的这一块修改",
        };
        let redo_hunk_label = match locale {
            UiLocale::En => "Redo hunk",
            UiLocale::Zh => "恢复此块",
        };
        let redo_hunk_tip = match locale {
            UiLocale::En => "Reapply this hunk in the staged file",
            UiLocale::Zh => "重新应用暂存文件中的这一块修改",
        };
        let mut inner = vec![muted_text(title)];
        for (i, file) in edited_paths.iter().enumerate() {
            inner.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": clip_chars(&file.display, 120) },
                    button(&format!("diff:{i}"), diff_label, false, true, true, diff_label)
                ]
            }));
            for (hunk_idx, hunk) in file.hunks.iter().enumerate().take(12) {
                let (label, action_id, action_label, action_tip) = if hunk.active {
                    (
                        hunk_label(hunk),
                        format!("undohunk:{i}:{hunk_idx}"),
                        undo_hunk_label,
                        undo_hunk_tip,
                    )
                } else {
                    (
                        format!("↺ {}", hunk_label(hunk)),
                        format!("redohunk:{i}:{hunk_idx}"),
                        redo_hunk_label,
                        redo_hunk_tip,
                    )
                };
                inner.push(json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        {
                            "type": "text",
                            "mono": true,
                            "muted": true,
                            "text": clip_chars(&label, 72)
                        },
                        button(
                            &action_id,
                            action_label,
                            false,
                            true,
                            true,
                            action_tip
                        )
                    ]
                }));
            }
            if file.hunks.len() > 12 {
                inner.push(muted_text(&format!(
                    "+{} more hunks",
                    file.hunks.len() - 12
                )));
            }
        }
        inner.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 8,
            "children": [
                button("agent_keep", keep_label, true, false, false, keep_label),
                button("agent_reject", reject_label, false, true, false, reject_label)
            ]
        }));
        children.push(json!({
            "type": "box",
            "style": "card",
            "gap": 4,
            "children": inner
        }));
    }

    let mut root_node = json!({
        "type": "box",
        "id": CHAT_ROOT_ID,
        "grow": true,
        "anchor": "end",
        "gap": 10,
        "children": children
    });
    if image_previews() {
        root_node["drop"] = json!(true);
    }
    root_node
}

fn message_matches_search(message: &ChatMessage, query_lower: &str) -> bool {
    if message.content.to_lowercase().contains(query_lower) {
        return true;
    }
    message.tool_calls.iter().any(|call| {
        call.name.to_lowercase().contains(query_lower)
            || call.arguments.to_lowercase().contains(query_lower)
    })
}

/// Builds only the chat message area node (`chat_root`), used for in-place updates while typing
/// in the in-conversation search box.
#[allow(clippy::too_many_arguments)]
pub fn chat_root_node(
    session: &ChatSession,
    locale: UiLocale,
    agent_mode: bool,
    concise_chat: bool,
    pending_approval: Option<(&str, &str)>,
    edited_paths: &[EditedFile],
    todo_items: &[TodoItem],
    acp_compaction: Option<&AcpCompactionState>,
    background_terminals: &[(u64, String)],
    background_terminal_exits: &HashMap<u64, String>,
    acp_subagents: &[AcpSubagent],
    acp_subagent_open: Option<usize>,
    model_label: &str,
    pricing_overrides: &HashMap<String, ModelPrice>,
) -> Value {
    build_chat(
        session,
        locale,
        agent_mode,
        concise_chat,
        pending_approval,
        edited_paths,
        todo_items,
        acp_compaction,
        background_terminals,
        background_terminal_exits,
        acp_subagents,
        acp_subagent_open,
        model_label,
        pricing_overrides,
    )
}

fn builtin_command_descriptions(locale: UiLocale) -> Vec<(&'static str, &'static str)> {
    match locale {
        UiLocale::En => vec![
            ("explain", "Explain attached code"),
            ("fix", "Fix bugs in attached code"),
            ("test", "Write unit tests for attached code"),
            ("doc", "Add doc comments"),
            ("refactor", "Refactor attached code"),
            (
                "export",
                "Export current conversation: /export md or /export html",
            ),
            ("compact", "Summarize older messages locally"),
            ("clear", "Clear the current conversation"),
            ("help", "Show commands and mention syntax"),
        ],
        UiLocale::Zh => vec![
            ("explain", "解释附加的代码"),
            ("fix", "修复附加代码中的问题"),
            ("test", "为附加代码编写单元测试"),
            ("doc", "补充文档注释"),
            ("refactor", "重构附加代码"),
            ("export", "导出当前对话：/export md 或 /export html"),
            ("compact", "本地压缩较早对话为摘要"),
            ("clear", "清空当前对话"),
            ("help", "显示可用命令与引用语法"),
        ],
    }
}

/// Keeps command labels compact: Winc rejects strict `winc/update` nodes with a button
/// tooltip longer than 500 characters, which would otherwise drop the whole slash palette.
const ACP_COMMAND_DESCRIPTION_MAX_CHARS: usize = 180;
const ACP_COMMAND_DETAIL_MAX_CHARS: usize = 240;
const ACP_COMMAND_TOOLTIP_MAX_CHARS: usize = 480;

fn acp_command_detail(command: &crate::acp::AcpCommand, locale: UiLocale) -> String {
    let description = if command.description.trim().is_empty() {
        match locale {
            UiLocale::En => "ACP command".to_owned(),
            UiLocale::Zh => "ACP 命令".to_owned(),
        }
    } else {
        command.description.trim().to_owned()
    };
    // Clip the description before appending the argument hint so long agent descriptions cannot
    // push the hint out or make the strict winc/update node fail Winc's tooltip limit.
    let mut detail = clip_chars(&description, ACP_COMMAND_DESCRIPTION_MAX_CHARS);
    if let Some(hint) = &command.input_hint {
        let hint = hint.trim();
        if hint.is_empty() {
            detail.push_str(match locale {
                UiLocale::En => " · takes arguments",
                UiLocale::Zh => " · 可带参数",
            });
        } else {
            detail.push_str(&match locale {
                UiLocale::En => format!(" · args: {hint}"),
                UiLocale::Zh => format!(" · 参数：{hint}"),
            });
        }
    }
    clip_chars(&detail, ACP_COMMAND_DETAIL_MAX_CHARS)
}

fn acp_command_row(command: &crate::acp::AcpCommand, locale: UiLocale) -> Value {
    let detail = acp_command_detail(command, locale);
    let tooltip = clip_chars(
        &format!("/{} — {detail}", command.name),
        ACP_COMMAND_TOOLTIP_MAX_CHARS,
    );
    json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            button(
                &format!("insertcmd:{}", command.name),
                &format!("/{}", command.name),
                false,
                true,
                true,
                &tooltip
            ),
            muted_text(&detail)
        ]
    })
}

/// One node in the hierarchical slash-command tree. Colon-separated names (`morph:plan`) always
/// nest under their namespace, and hyphen-suffixed commands (`goal-contract`) nest under an
/// existing parent command (`goal`) so both styles expose a clickable next level.
struct AcpCommandGroup<'a> {
    segment: String,
    prefix: String,
    command: Option<&'a crate::acp::AcpCommand>,
    children: Vec<AcpCommandGroup<'a>>,
    count: usize,
}

fn acp_command_tree<'a>(commands: &'a [crate::acp::AcpCommand]) -> Vec<AcpCommandGroup<'a>> {
    fn insert<'a>(
        nodes: &mut Vec<AcpCommandGroup<'a>>,
        parent_prefix: &str,
        segments: &[&str],
        command: &'a crate::acp::AcpCommand,
    ) {
        let Some((segment, rest)) = segments.split_first() else {
            return;
        };
        let segment = segment.trim();
        if segment.is_empty() {
            return;
        }
        let prefix = if parent_prefix.is_empty() {
            segment.to_owned()
        } else {
            format!("{parent_prefix}:{segment}")
        };
        let index = match nodes
            .iter()
            .position(|node| node.segment.eq_ignore_ascii_case(segment))
        {
            Some(index) => index,
            None => {
                nodes.push(AcpCommandGroup {
                    segment: segment.to_owned(),
                    prefix,
                    command: None,
                    children: Vec::new(),
                    count: 0,
                });
                nodes.len() - 1
            }
        };
        if rest.is_empty() {
            nodes[index].command = Some(command);
        } else {
            let parent = nodes[index].prefix.clone();
            insert(&mut nodes[index].children, &parent, rest, command);
        }
    }
    fn merge_hyphen_children<'a>(nodes: &mut Vec<AcpCommandGroup<'a>>) {
        loop {
            let mut found = None;
            'outer: for (parent, parent_node) in nodes.iter().enumerate() {
                if parent_node.command.is_none() {
                    continue;
                }
                let parent_prefix = format!("{}-", parent_node.segment.to_ascii_lowercase());
                for (child, node) in nodes.iter().enumerate() {
                    if child == parent {
                        continue;
                    }
                    let lower = node.segment.to_ascii_lowercase();
                    if lower.starts_with(&parent_prefix) && lower.len() > parent_prefix.len() {
                        let rest = node.segment[parent_prefix.len()..].to_owned();
                        found = Some((parent, child, rest));
                        break 'outer;
                    }
                }
            }
            let Some((parent, child, rest)) = found else {
                break;
            };
            let mut moved = nodes.remove(child);
            let parent_index = if child < parent { parent - 1 } else { parent };
            moved.segment = rest;
            nodes[parent_index].children.push(moved);
        }
        for node in nodes.iter_mut() {
            merge_hyphen_children(&mut node.children);
        }
    }
    fn count(node: &mut AcpCommandGroup<'_>) -> usize {
        let mut total = usize::from(node.command.is_some());
        for child in &mut node.children {
            total += count(child);
        }
        node.count = total;
        total
    }
    let mut roots = Vec::new();
    for command in commands {
        let segments = command
            .name
            .split(':')
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>();
        if !segments.is_empty() {
            insert(&mut roots, "", &segments, command);
        }
    }
    merge_hyphen_children(&mut roots);
    for root in &mut roots {
        count(root);
    }
    roots
}

enum AcpPaletteView<'a> {
    Level {
        nodes: &'a [AcpCommandGroup<'a>],
        prefix: String,
        filter: Option<String>,
        command: Option<&'a crate::acp::AcpCommand>,
    },
    SingleCommand(&'a crate::acp::AcpCommand),
}

fn find_acp_group<'a>(
    nodes: &'a [AcpCommandGroup<'a>],
    prefix: &str,
) -> Option<&'a AcpCommandGroup<'a>> {
    for node in nodes {
        if node.prefix.eq_ignore_ascii_case(prefix) {
            return Some(node);
        }
        if let Some(found) = find_acp_group(&node.children, prefix) {
            return Some(found);
        }
    }
    None
}

fn find_acp_parent<'a>(
    nodes: &'a [AcpCommandGroup<'a>],
    raw_lower: &str,
) -> Option<(&'a AcpCommandGroup<'a>, String)> {
    fn visit<'a>(
        nodes: &'a [AcpCommandGroup<'a>],
        raw_lower: &str,
        best: &mut Option<(&'a AcpCommandGroup<'a>, String)>,
    ) {
        for node in nodes {
            if node.children.is_empty() {
                continue;
            }
            let prefix_lower = node.prefix.to_ascii_lowercase();
            for separator in [':', '-'] {
                let needle = format!("{prefix_lower}{separator}");
                if let Some(rest) = raw_lower.strip_prefix(&needle) {
                    let longer = best
                        .as_ref()
                        .is_none_or(|(existing, _)| {
                            existing.prefix.chars().count() < node.prefix.chars().count()
                        });
                    if longer {
                        *best = Some((node, rest.to_owned()));
                    }
                }
            }
            visit(&node.children, raw_lower, best);
        }
    }
    let mut best = None;
    visit(nodes, raw_lower, &mut best);
    best
}

fn resolve_acp_palette_view<'a>(
    roots: &'a [AcpCommandGroup<'a>],
    raw: &str,
) -> AcpPaletteView<'a> {
    let raw_lower = raw.to_ascii_lowercase();
    let ends_colon = raw.ends_with(':');
    let trimmed = raw.trim_end_matches(':');
    if trimmed.is_empty() {
        return AcpPaletteView::Level {
            nodes: roots,
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    if let Some(node) = find_acp_group(roots, trimmed) {
        if !node.children.is_empty() {
            if ends_colon || node.command.is_none() {
                return AcpPaletteView::Level {
                    nodes: &node.children,
                    prefix: node.prefix.clone(),
                    filter: None,
                    command: None,
                };
            }
            return AcpPaletteView::Level {
                nodes: &node.children,
                prefix: node.prefix.clone(),
                filter: None,
                command: node.command,
            };
        }
        if let Some(command) = node.command {
            return AcpPaletteView::SingleCommand(command);
        }
        return AcpPaletteView::Level {
            nodes: &roots[..0],
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    if let Some((node, rest)) = find_acp_parent(roots, &raw_lower) {
        return AcpPaletteView::Level {
            nodes: &node.children,
            prefix: node.prefix.clone(),
            filter: (!rest.is_empty()).then_some(rest),
            command: None,
        };
    }
    if ends_colon {
        return AcpPaletteView::Level {
            nodes: &roots[..0],
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    AcpPaletteView::Level {
        nodes: roots,
        prefix: String::new(),
        filter: Some(raw_lower),
        command: None,
    }
}

fn acp_argument_choice_row(
    command: &crate::acp::AcpCommand,
    draft: &str,
    locale: UiLocale,
) -> Option<Value> {
    let choices = crate::acp::command_argument_choices(command);
    if choices.is_empty() {
        return None;
    }
    let current = draft.split_whitespace().nth(1);
    let mut children = vec![muted_text(match locale {
        UiLocale::En => "Next options:",
        UiLocale::Zh => "下一级选项：",
    })];
    for (index, choice) in choices.iter().enumerate() {
        let selected = current.is_some_and(|value| value.eq_ignore_ascii_case(choice));
        children.push(button(
            &format!("acp_arg:{index}"),
            choice,
            selected,
            true,
            true,
            &format!("/{} {}", command.name, choice),
        ));
    }
    Some(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": children
    }))
}

fn acp_group_row(group: &AcpCommandGroup<'_>, locale: UiLocale) -> Value {
    let sub_count: usize = group.children.iter().map(|child| child.count).sum();
    let detail = match locale {
        UiLocale::En if group.command.is_some() => format!(
            "main command + {sub_count} subcommands · open next level"
        ),
        UiLocale::En => format!("{} commands · open next level", group.count),
        UiLocale::Zh if group.command.is_some() => {
            format!("主命令 + {sub_count} 个下一级 · 展开")
        }
        UiLocale::Zh => format!("下一级 · {} 个命令", group.count),
    };
    let action_id = format!("acp_cmd_group:{}", group.prefix);
    if action_id.chars().count() > 120 {
        return json!({
            "type": "box",
            "direction": "row",
            "gap": 6,
            "children": [muted_text(&format!("/{} — {detail}", group.prefix))]
        });
    }
    let tooltip = clip_chars(
        &match locale {
            UiLocale::En => format!(
                "/{} — open next-level commands ({})",
                group.prefix, group.count
            ),
            UiLocale::Zh => format!("/{} — 展开下一级命令（{}）", group.prefix, group.count),
        },
        ACP_COMMAND_TOOLTIP_MAX_CHARS,
    );
    json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            button(
                &action_id,
                &format!("/{}", group.prefix),
                false,
                true,
                true,
                &tooltip
            ),
            muted_text(&detail)
        ]
    })
}

fn acp_palette_rows(nodes: &[&AcpCommandGroup<'_>], locale: UiLocale) -> Vec<Value> {
    let mut rows = Vec::new();
    for node in nodes {
        if !node.children.is_empty() {
            rows.push(acp_group_row(node, locale));
        } else if let Some(command) = node.command {
            rows.push(acp_command_row(command, locale));
        }
    }
    rows
}

fn acp_palette_scroll(rows: Vec<Value>, max_height: u32) -> Value {
    json!({
        "type": "box",
        "id": "slash_panel_acp",
        "maxHeight": max_height,
        "gap": 2,
        "children": rows
    })
}

fn acp_commands_scroll(
    commands: &[&crate::acp::AcpCommand],
    locale: UiLocale,
    max_height: u32,
) -> Value {
    let mut rows = Vec::new();
    for command in commands.iter().take(200) {
        rows.push(acp_command_row(command, locale));
    }
    if commands.len() > 200 {
        rows.push(muted_text(&match locale {
            UiLocale::En => format!(
                "… {} more commands (keep typing to filter)",
                commands.len() - 200
            ),
            UiLocale::Zh => format!("… 另有 {} 个命令（继续输入可筛选）", commands.len() - 200),
        }));
    }
    json!({
        "type": "box",
        "id": "slash_panel_acp",
        "maxHeight": max_height,
        "gap": 2,
        "children": rows
    })
}

fn active_acp_command<'a>(
    draft: &str,
    commands: &'a [crate::acp::AcpCommand],
) -> Option<&'a crate::acp::AcpCommand> {
    let trimmed = draft.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    let name = trimmed
        .split_whitespace()
        .next()
        .and_then(|token| token.strip_prefix('/'))?;
    if name.is_empty() {
        return None;
    }
    commands
        .iter()
        .find(|command| command.name.eq_ignore_ascii_case(name))
}

/// Context bar shown while an ACP command that accepts arguments is in the composer.
pub fn acp_command_bar(session: &ChatSession, locale: UiLocale) -> Value {
    let empty = json!({
        "type": "box",
        "id": "acp_command_bar",
        "children": []
    });
    let draft = session.draft.trim_start();
    // Keep the bar hidden while the command token is still being chosen in the slash palette;
    // it appears once the command is inserted (with a trailing space) or arguments are typed.
    if !draft.starts_with('/') || !draft.contains(char::is_whitespace) {
        return empty;
    }
    let view = acp_view();
    let Some(command) = view
        .as_ref()
        .and_then(|view| active_acp_command(&session.draft, &view.commands))
    else {
        return empty;
    };
    let Some(hint) = &command.input_hint else {
        return empty;
    };
    let hint = if hint.trim().is_empty() {
        match locale {
            UiLocale::En => "arguments",
            UiLocale::Zh => "参数",
        }
    } else {
        hint.trim()
    };
    let detail = acp_command_detail(command, locale);
    let title = match locale {
        UiLocale::En => format!("/{} · {detail} · Input: {hint}", command.name),
        UiLocale::Zh => format!("/{} · {detail} · 输入：{hint}", command.name),
    };
    let cancel = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let mut rows = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            muted_text(&title),
            button("acp_cmd_cancel", cancel, false, true, true, cancel)
        ]
    })];
    if let Some(choice_row) = acp_argument_choice_row(command, &session.draft, locale) {
        rows.push(choice_row);
    }
    json!({
        "type": "box",
        "id": "acp_command_bar",
        "style": "surface",
        "gap": 4,
        "children": rows
    })
}

/// Filtered rows of the ACP session picker; refreshed through `winc/update` while typing.
pub fn acp_session_list_node(
    menu: &AcpMenuView,
    picker: &AcpSessionPickerState,
    locale: UiLocale,
) -> Value {
    let query = picker.query.trim().to_lowercase();
    let filtered: Vec<(usize, &AcpSessionView)> = menu
        .sessions
        .iter()
        .enumerate()
        .filter(|(_, session)| {
            if query.is_empty() {
                return true;
            }
            let title = session.title.as_deref().unwrap_or("");
            title.to_lowercase().contains(&query)
                || session.id.to_lowercase().contains(&query)
                || session.cwd.to_lowercase().contains(&query)
                || session
                    .updated
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&query)
        })
        .collect();
    let total = menu.sessions.len();
    let mut summary = match locale {
        UiLocale::En => format!("{total} sessions · Showing {}", filtered.len()),
        UiLocale::Zh => format!("共 {total} 个会话 · 显示 {} 个", filtered.len()),
    };
    let query_text = picker.query.trim();
    if !query_text.is_empty() {
        summary.push_str(&match locale {
            UiLocale::En => format!(" for \"{query_text}\""),
            UiLocale::Zh => format!("（搜索“{query_text}”）"),
        });
    }
    let mut children = vec![muted_text(&summary)];
    if filtered.is_empty() {
        let message = if query_text.is_empty() {
            match locale {
                UiLocale::En => "No ACP sessions loaded yet. Refresh to fetch sessions.".to_owned(),
                UiLocale::Zh => "尚未加载 ACP 会话，请点击刷新获取会话列表。".to_owned(),
            }
        } else {
            match locale {
                UiLocale::En => format!("No ACP sessions match \"{query_text}\"."),
                UiLocale::Zh => format!("没有匹配“{query_text}”的 ACP 会话。"),
            }
        };
        children.push(muted_text(&message));
    } else {
        for (index, session) in filtered {
            let title = session
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .unwrap_or(session.id.as_str());
            let note = session
                .updated
                .as_deref()
                .map(str::trim)
                .filter(|updated| !updated.is_empty())
                .or_else(|| {
                    let cwd = session.cwd.trim();
                    (!cwd.is_empty()).then_some(cwd)
                })
                .unwrap_or("");
            let tooltip = if note.is_empty() {
                format!("{title} ({})", session.id)
            } else {
                format!("{title} ({}) — {note}", session.id)
            };
            let mut row = vec![button(
                &format!("acp_session_pick:{index}"),
                &truncate_label(title, 80),
                false,
                true,
                true,
                &tooltip,
            )];
            if !note.is_empty() {
                row.push(muted_text(&truncate_label(note, 60)));
            }
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": row
            }));
        }
    }
    json!({
        "type": "box",
        "id": ACP_SESSION_LIST_ID,
        "gap": 2,
        "children": children
    })
}

/// Searchable card above the composer for loading/resuming an ACP `session/list` entry.
fn acp_session_popup_node(
    menu: &AcpMenuView,
    picker: &AcpSessionPickerState,
    locale: UiLocale,
) -> Value {
    let title = match locale {
        UiLocale::En => "Open ACP session",
        UiLocale::Zh => "打开 ACP 会话",
    };
    let intro = match locale {
        UiLocale::En => "Search sessions reported by the ACP agent, then load or resume one.",
        UiLocale::Zh => "搜索 ACP Agent 返回的会话，然后加载或恢复。",
    };
    let search_placeholder = match locale {
        UiLocale::En => "Search sessions",
        UiLocale::Zh => "搜索会话",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let mut footer = Vec::new();
    if menu.can_list {
        let refresh = match locale {
            UiLocale::En => "Refresh",
            UiLocale::Zh => "刷新",
        };
        footer.push(button(
            "acp_session_refresh",
            refresh,
            false,
            true,
            true,
            refresh,
        ));
    }
    if menu
        .sessions_next
        .as_deref()
        .is_some_and(|cursor| !cursor.trim().is_empty())
    {
        let more = match locale {
            UiLocale::En => "Load more",
            UiLocale::Zh => "加载更多",
        };
        footer.push(button(
            "acp_session_more",
            more,
            false,
            true,
            true,
            more,
        ));
    }
    let mut children = vec![
        bold_text(title),
        muted_text(intro),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "input",
                    "id": ACP_SESSION_SEARCH_ID,
                    "value": picker.query,
                    "placeholder": search_placeholder
                },
                button("acp_session_cancel", cancel_label, false, true, false, cancel_label)
            ]
        }),
        json!({
            "type": "box",
            "id": "acp_session_list_scroll",
            "maxHeight": 280,
            "gap": 2,
            "children": [acp_session_list_node(menu, picker, locale)]
        }),
    ];
    if !footer.is_empty() {
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": footer
        }));
    }
    json!({
        "type": "box",
        "id": "acp_session_popup",
        "style": "card",
        "gap": 4,
        "children": children
    })
}

/// Filtered rows of the ACP option picker; refreshed through `winc/update` while typing.
pub fn acp_option_list_node(picker: &AcpOptionPickerState, locale: UiLocale) -> Value {
    let filtered = picker.filtered();
    let total = picker.option.options.len();
    let query = picker.query.trim();
    let mut summary = match locale {
        UiLocale::En => format!("{total} options · Showing {}", filtered.len()),
        UiLocale::Zh => format!("共 {total} 个选项 · 显示 {} 个", filtered.len()),
    };
    if !query.is_empty() {
        summary.push_str(&match locale {
            UiLocale::En => format!(" for \"{query}\""),
            UiLocale::Zh => format!("（搜索“{query}”）"),
        });
    }
    let mut children = vec![muted_text(&summary)];
    if filtered.is_empty() {
        children.push(muted_text(&match locale {
            UiLocale::En => format!("No options match \"{query}\"."),
            UiLocale::Zh => format!("没有匹配“{query}”的选项。"),
        }));
    } else {
        for (index, value) in filtered {
            let label = acp_option_label(&picker.option, &value.name, locale);
            let selected = value.value == picker.option.current_value;
            let tooltip = if value.description.trim().is_empty() {
                format!("{} ({})", value.name.trim(), value.value.trim())
            } else {
                format!(
                    "{} ({}) — {}",
                    value.name.trim(),
                    value.value.trim(),
                    value.description.trim()
                )
            };
            let mut row = vec![button(
                &format!("acp_option_pick:{index}"),
                &label,
                selected,
                !selected,
                true,
                &tooltip,
            )];
            if value.value != value.name && !value.value.trim().is_empty() {
                row.push(muted_text(&truncate_label(value.value.trim(), 60)));
            }
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": row
            }));
        }
    }
    json!({
        "type": "box",
        "id": ACP_OPTION_LIST_ID,
        "gap": 2,
        "children": children
    })
}

/// Searchable card shown above the composer for an ACP select option with many choices.
fn acp_option_popup_node(picker: &AcpOptionPickerState, locale: UiLocale) -> Value {
    let name = if picker.option.name.trim().is_empty() {
        picker.option.id.trim()
    } else {
        picker.option.name.trim()
    };
    let title = match locale {
        UiLocale::En => format!("Select {name}"),
        UiLocale::Zh => format!("选择{name}"),
    };
    let intro = if !picker.option.description.trim().is_empty() {
        picker.option.description.trim().to_owned()
    } else {
        match locale {
            UiLocale::En => {
                "Choose a value; it is sent to the ACP agent via session/set_config_option."
                    .to_owned()
            }
            UiLocale::Zh => {
                "选择一个值，会通过 session/set_config_option 发送给 ACP Agent。".to_owned()
            }
        }
    };
    let search_placeholder = match locale {
        UiLocale::En => "Search options",
        UiLocale::Zh => "搜索选项",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let children = vec![
        bold_text(&title),
        muted_text(&intro),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "input",
                    "id": ACP_OPTION_SEARCH_ID,
                    "value": picker.query,
                    "placeholder": search_placeholder
                },
                button("acp_option_cancel", cancel_label, false, true, false, cancel_label)
            ]
        }),
        json!({
            "type": "box",
            "id": "acp_option_list_scroll",
            "maxHeight": 280,
            "gap": 2,
            "children": [acp_option_list_node(picker, locale)]
        }),
    ];
    json!({
        "type": "box",
        "id": "acp_option_popup",
        "style": "card",
        "gap": 4,
        "children": children
    })
}

/// Follow-up messages queued while an ACP turn is running.
pub fn acp_queue_card(queue: &[AcpQueuedMessage], streaming: bool, locale: UiLocale) -> Value {
    let empty = json!({
        "type": "box",
        "id": "acp_queue_card",
        "children": []
    });
    if queue.is_empty() {
        return empty;
    }
    let mut rows = vec![muted_text(&match locale {
        UiLocale::En => format!("Queued messages ({})", queue.len()),
        UiLocale::Zh => format!("排队消息（{}）", queue.len()),
    })];
    for item in queue {
        let status = if item.paused {
            match locale {
                UiLocale::En => "Not sent",
                UiLocale::Zh => "未发送",
            }
        } else {
            match locale {
                UiLocale::En => "Queued",
                UiLocale::Zh => "排队中",
            }
        };
        let text = clip_chars(item.text.trim(), 120);
        let mut buttons = Vec::new();
        if item.paused || !streaming {
            let label = match locale {
                UiLocale::En => "Send now",
                UiLocale::Zh => "立即发送",
            };
            buttons.push(button(
                &format!("acp_queue_send:{}", item.id),
                label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Send this queued message now",
                    UiLocale::Zh => "立即发送这条排队消息",
                },
            ));
        } else {
            let label = match locale {
                UiLocale::En => "Stop and send",
                UiLocale::Zh => "停止并发送",
            };
            buttons.push(button(
                &format!("acp_queue_stop_send:{}", item.id),
                label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Stop the current reply and send this message",
                    UiLocale::Zh => "停止当前回复并发送这条消息",
                },
            ));
        }
        let remove = match locale {
            UiLocale::En => "Remove",
            UiLocale::Zh => "移除",
        };
        buttons.push(button(
            &format!("acp_queue_remove:{}", item.id),
            remove,
            false,
            true,
            true,
            remove,
        ));
        rows.push(json!({
            "type": "box",
            "gap": 2,
            "children": [
                muted_text(&format!("{status} · {text}")),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": buttons
                })
            ]
        }));
    }
    json!({
        "type": "box",
        "id": "acp_queue_card",
        "style": "surface",
        "gap": 4,
        "children": rows
    })
}

/// Command palette / `/help` card shown above the composer. The node always exists (with id
/// `slash_panel`) so `winc/update` can refresh it on each input event.
pub fn slash_panel_node(session: &ChatSession, locale: UiLocale) -> Value {
    let empty = json!({
        "type": "box",
        "id": "slash_panel",
        "children": []
    });
    if session.streaming {
        return empty;
    }
    let draft = session.draft.trim_start();
    let show_help = session.show_help && draft.is_empty();
    let command_fragment = draft.starts_with('/') && !draft.contains(char::is_whitespace);
    if !show_help && !command_fragment {
        return empty;
    }
    let mut children = Vec::new();
    let acp_commands = acp_view().map(|view| view.commands).unwrap_or_default();
    let acp_names: Vec<String> = acp_commands
        .iter()
        .map(|command| command.name.to_ascii_lowercase())
        .collect();
    let builtins: Vec<(&'static str, &'static str)> = builtin_command_descriptions(locale)
        .into_iter()
        .filter(|(name, _)| {
            !acp_names
                .iter()
                .any(|acp| acp == &name.to_ascii_lowercase())
        })
        .collect();
    let mcp_prompts = mcp_prompt_entries();
    let prompt_commands: Vec<(String, &crate::mcp::McpPrompt)> = mcp_prompts
        .iter()
        .filter_map(|(server, prompt)| {
            crate::chat::mcp_prompt_command(server, &prompt.name).map(|command| (command, prompt))
        })
        .collect();
    let close_label = match locale {
        UiLocale::En => "Close",
        UiLocale::Zh => "关闭",
    };
    if show_help {
        children.push(bold_text(match locale {
            UiLocale::En => "Slash commands",
            UiLocale::Zh => "斜杠命令",
        }));
        if !acp_commands.is_empty() {
            children.push(bold_text(&match locale {
                UiLocale::En => format!("ACP commands ({})", acp_commands.len()),
                UiLocale::Zh => format!("ACP 命令（{}）", acp_commands.len()),
            }));
            let refs = acp_commands.iter().collect::<Vec<_>>();
            children.push(acp_commands_scroll(&refs, locale, 320));
        }
        for (name, description) in &builtins {
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{name}"),
                        &format!("/{name}"),
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        for (name, description) in &session.custom_command_entries {
            if acp_names
                .iter()
                .any(|acp| acp == &name.to_ascii_lowercase())
            {
                continue;
            }
            let label = if description.trim().is_empty() {
                format!("/{name}")
            } else {
                format!("/{name} — {}", clip_chars(description, 60))
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{name}"),
                        &format!("/{name}"),
                        false,
                        true,
                        true,
                        &label
                    ),
                    muted_text(&label)
                ]
            }));
        }
        if !prompt_commands.is_empty() {
            children.push(bold_text(match locale {
                UiLocale::En => "MCP prompts",
                UiLocale::Zh => "MCP 提示词",
            }));
            for (command, prompt) in prompt_commands.iter().take(12) {
                let description = if prompt.description.trim().is_empty() {
                    "MCP prompt"
                } else {
                    prompt.description.trim()
                };
                let label = format!("{command} — {}", clip_chars(description, 60));
                children.push(json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 6,
                    "children": [
                        button(
                            &format!("insertcmd:{}", command.trim_start_matches('/')),
                            command,
                            false,
                            true,
                            true,
                            &label
                        ),
                        muted_text(&label)
                    ]
                }));
            }
        }
        children.push(muted_text(match locale {
            UiLocale::En => {
                "Mentions: @file:path[:start-end], @symbol:name, @image:path, @prompt:name, @codebase, @terminal, @clipboard. Type / to filter commands."
            }
            UiLocale::Zh => {
                "引用：@file:路径[:起-止]、@symbol:名称、@image:路径、@prompt:名称、@codebase、@terminal、@clipboard。输入 / 可筛选命令。"
            }
        }));
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [button("help_close", close_label, false, true, true, close_label)]
        }));
    } else {
        let query = draft.to_ascii_lowercase();
        let acp_roots = acp_command_tree(&acp_commands);
        let raw_query = query.strip_prefix('/').unwrap_or("");
        let acp_has_matches = match resolve_acp_palette_view(&acp_roots, raw_query) {
            AcpPaletteView::SingleCommand(command) => {
                children.push(muted_text(&match locale {
                    UiLocale::En => "ACP commands (1)".to_owned(),
                    UiLocale::Zh => "ACP 命令（1）".to_owned(),
                }));
                let mut rows = vec![acp_command_row(command, locale)];
                if let Some(choice_row) = acp_argument_choice_row(command, draft, locale) {
                    rows.push(choice_row);
                }
                children.push(acp_palette_scroll(rows, 300));
                true
            }
            AcpPaletteView::Level {
                nodes,
                prefix,
                filter,
                command,
            } => {
                let lower_filter = filter.as_deref().map(str::to_ascii_lowercase);
                let matched = nodes
                    .iter()
                    .filter(|node| {
                        lower_filter.as_ref().is_none_or(|filter| {
                            node.segment.to_ascii_lowercase().starts_with(filter)
                        })
                    })
                    .collect::<Vec<_>>();
                let total: usize = matched.iter().map(|node| node.count).sum::<usize>()
                    + usize::from(command.is_some());
                if total > 0 {
                    let header = if prefix.is_empty() {
                        match locale {
                            UiLocale::En => format!("ACP commands ({total})"),
                            UiLocale::Zh => format!("ACP 命令（{total}）"),
                        }
                    } else {
                        match locale {
                            UiLocale::En => format!("Subcommands · /{prefix} ({total})"),
                            UiLocale::Zh => format!("下一级命令 · /{prefix}（{total}）"),
                        }
                    };
                    children.push(muted_text(&header));
                    let mut rows = Vec::new();
                    if let Some(command) = command {
                        rows.push(acp_command_row(command, locale));
                        if let Some(choice_row) =
                            acp_argument_choice_row(command, draft, locale)
                        {
                            rows.push(choice_row);
                        }
                    }
                    rows.extend(acp_palette_rows(&matched, locale));
                    children.push(acp_palette_scroll(rows, 300));
                }
                total > 0
            }
        };
        let mut shown = 0usize;
        for (name, description) in &session.custom_command_entries {
            if acp_names
                .iter()
                .any(|acp| acp == &name.to_ascii_lowercase())
            {
                continue;
            }
            let full = format!("/{name}");
            if !full.starts_with(&query) {
                continue;
            }
            if shown >= 12 {
                break;
            }
            shown += 1;
            let description = if description.trim().is_empty() {
                match locale {
                    UiLocale::En => "Custom command",
                    UiLocale::Zh => "自定义命令",
                }
            } else {
                description.as_str()
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{name}"),
                        &full,
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        for (full, prompt) in &prompt_commands {
            if !full.to_ascii_lowercase().starts_with(&query) {
                continue;
            }
            if shown >= 12 {
                break;
            }
            shown += 1;
            let description = if prompt.description.trim().is_empty() {
                "MCP prompt"
            } else {
                prompt.description.trim()
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{}", full.trim_start_matches('/')),
                        full,
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        for (name, description) in &builtins {
            let full = format!("/{name}");
            if !full.starts_with(&query) {
                continue;
            }
            if shown >= 12 {
                break;
            }
            shown += 1;
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{name}"),
                        &full,
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        if shown == 0 && !acp_has_matches {
            children.push(muted_text(match locale {
                UiLocale::En => "No matching commands",
                UiLocale::Zh => "没有匹配的命令",
            }));
        }
    }
    json!({
        "type": "box",
        "id": "slash_panel",
        "style": "card",
        "gap": 2,
        "children": children
    })
}

/// `@` mention suggestion palette shown above the composer while typing a mention token.
pub fn mention_panel_node(
    session: &ChatSession,
    workspace_root: Option<&std::path::Path>,
    locale: UiLocale,
) -> Value {
    let empty = json!({
        "type": "box",
        "id": "mention_panel",
        "children": []
    });
    if session.streaming {
        return empty;
    }
    let cursor = session.draft.chars().count();
    let Some((_, _, suggestions)) =
        crate::chat::mentions::mention_suggestions(workspace_root, &session.draft, cursor)
    else {
        return empty;
    };
    if suggestions.is_empty() {
        return empty;
    }
    let mut children = Vec::new();
    for (index, suggestion) in suggestions.iter().take(8).enumerate() {
        let detail = suggestion.detail.trim();
        let detail = if detail.is_empty() {
            match locale {
                UiLocale::En => "Insert mention",
                UiLocale::Zh => "插入引用",
            }
        } else {
            detail
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 6,
            "children": [
                button(
                    &format!("mention:{index}"),
                    &suggestion.label,
                    false,
                    true,
                    true,
                    detail
                ),
                muted_text(detail)
            ]
        }));
    }
    json!({
        "type": "box",
        "id": "mention_panel",
        "style": "card",
        "gap": 2,
        "children": children
    })
}

fn build_bottom(session: &ChatSession, opts: &ChatViewOptions) -> Value {
    let locale = opts.locale;
    let mut children = Vec::new();
    let acp = if opts.agent_mode { acp_view() } else { None };
    let mut acp_controls = Vec::new();

    if !session.attached.is_empty() || !session.attached_images.is_empty() {
        let mut chips = Vec::new();
        for (i, item) in session.attached.iter().enumerate() {
            chips.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": truncate_label(&item.label, 60) },
                    button(&format!("rmctx:{i}"), "×", false, true, true, match locale {
                        UiLocale::En => "Remove",
                        UiLocale::Zh => "移除",
                    })
                ]
            }));
        }
        for (i, image) in session.attached_images.iter().enumerate() {
            let label = if image.name.is_empty() {
                image.path.as_str()
            } else {
                image.name.as_str()
            };
            let mut chip_children = Vec::new();
            if image_previews() {
                chip_children.push(image_preview_node(image, Some(48), locale));
            }
            chip_children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": truncate_label(&format!("🖼 {label}"), 60) },
                    button(&format!("rmimg:{i}"), "×", false, true, true, match locale {
                        UiLocale::En => "Remove image",
                        UiLocale::Zh => "移除图片",
                    })
                ]
            }));
            chips.push(json!({
                "type": "box",
                "gap": 2,
                "children": chip_children
            }));
        }
        children.push(json!({ "type": "box", "gap": 2, "children": chips }));
    }

    if let Some(view) = &acp {
        let mut configs = view
            .config_options
            .iter()
            .filter(|option| {
                matches!(option.kind, crate::acp::ConfigOptionKind::Boolean)
                    || !option.options.is_empty()
            })
            .collect::<Vec<_>>();
        configs.sort_by_key(|option| match option.category.as_deref() {
            Some("model") => 0,
            Some("thought_level") => 1,
            Some("mode") => 2,
            _ => 3,
        });
        let duplicate_modes = view
            .modes
            .as_ref()
            .is_some_and(|modes| acp_modes_duplicate_config(modes, &configs));
        let mut controls: Vec<(u8, Value)> = Vec::new();
        if let Some(modes) = &view.modes {
            if !modes.available_modes.is_empty() && !duplicate_modes {
                let labels = modes
                    .available_modes
                    .iter()
                    .map(|mode| match locale {
                        UiLocale::En => format!("Mode: {}", mode.name),
                        UiLocale::Zh => format!("模式：{}", mode.name),
                    })
                    .collect::<Vec<_>>();
                let selected = modes
                    .available_modes
                    .iter()
                    .position(|mode| mode.id == modes.current_mode_id)
                    .unwrap_or(0);
                let mut select = select_control(
                    "acp_mode",
                    labels,
                    selected,
                    true,
                    match locale {
                        UiLocale::En => "ACP session mode",
                        UiLocale::Zh => "ACP 会话模式",
                    },
                );
                select["disabled"] = json!(session.streaming);
                controls.push((2, select));
            }
        }
        for option in configs.into_iter().take(4) {
            let sort_key = match option.category.as_deref() {
                Some("model") => 0,
                Some("thought_level") => 1,
                Some("mode") => 2,
                _ => 3,
            };
            let tooltip = if option.description.trim().is_empty() {
                option.name.clone()
            } else {
                option.description.clone()
            };
            if matches!(option.kind, crate::acp::ConfigOptionKind::Boolean) {
                let mut checkbox = json!({
                    "type": "checkbox",
                    "id": format!("acp_config:{}", option.id),
                    "label": option.name,
                    "value": option.boolean_value,
                    "tooltip": tooltip
                });
                checkbox["disabled"] = json!(session.streaming);
                controls.push((sort_key, checkbox));
                continue;
            }
            let labels = option
                .options
                .iter()
                .map(|item| acp_option_label(option, &item.name, locale))
                .collect::<Vec<_>>();
            let selected = option
                .options
                .iter()
                .position(|item| item.value == option.current_value)
                .unwrap_or(0);
            if option.options.len() > 12 {
                let current = option
                    .options
                    .get(selected)
                    .map(|item| item.name.as_str())
                    .unwrap_or(option.current_value.as_str());
                let picker_tip = match locale {
                    UiLocale::En => format!("{tooltip} ({} options)", option.options.len()),
                    UiLocale::Zh => format!("{tooltip}（{} 个选项）", option.options.len()),
                };
                let mut trigger = button(
                    &format!("acp_config_pick:{}", option.id),
                    &acp_option_label(option, current, locale),
                    false,
                    true,
                    true,
                    &picker_tip,
                );
                trigger["disabled"] = json!(session.streaming);
                controls.push((sort_key, trigger));
                continue;
            }
            let mut select = select_control(
                &format!("acp_config:{}", option.id),
                labels,
                selected,
                true,
                &tooltip,
            );
            select["disabled"] = json!(session.streaming);
            controls.push((sort_key, select));
        }
        controls.sort_by_key(|(sort_key, _)| *sort_key);
        controls.truncate(4);
        acp_controls = controls.into_iter().map(|(_, control)| control).collect();
    }
    if let Some(usage) = opts.acp_menu.and_then(|menu| menu.usage.as_ref()) {
        let mut parts = Vec::new();
        if usage.size > 0 {
            let percent = ((usage.used as u128 * 100 + (usage.size as u128) / 2)
                / usage.size as u128)
                .min(100);
            parts.push(match locale {
                UiLocale::En => format!(
                    "ACP usage: {} / {} tokens ({}%)",
                    usage.used, usage.size, percent
                ),
                UiLocale::Zh => format!(
                    "ACP 用量：{} / {} Token（{}%）",
                    usage.used, usage.size, percent
                ),
            });
        }
        if let Some(cost) = &usage.cost {
            if !cost.trim().is_empty() {
                parts.push(match locale {
                    UiLocale::En => format!("ACP cost: {cost}"),
                    UiLocale::Zh => format!("ACP 费用：{cost}"),
                });
            }
        }
        if !parts.is_empty() {
            children.push(muted_text(&parts.join(" · ")));
        }
    }

    children.push(json!({
        "type": "box",
        "style": "surface",
        "gap": 2,
        "children": [muted_text(match locale {
            UiLocale::En => {
                "Tip: /help lists commands, @file:path[:lines] and @image:path add context, /clear resets."
            }
            UiLocale::Zh => {
                "提示：/help 查看命令，@file:路径[:行范围] 与 @image:路径 添加上下文，/clear 清空。"
            }
        })]
    }));

    children.push(slash_panel_node(session, locale));
    children.push(mention_panel_node(session, opts.workspace_root, locale));
    children.push(acp_command_bar(session, locale));
    if let Some(picker) = opts
        .acp_option_picker
        .filter(|_| !session.streaming)
    {
        children.push(acp_option_popup_node(picker, locale));
    }
    if let (Some(picker), Some(menu)) = (
        opts.acp_session_picker.filter(|_| !session.streaming),
        opts.acp_menu.filter(|menu| menu.enabled),
    ) {
        children.push(acp_session_popup_node(menu, picker, locale));
    }
    children.push(acp_queue_card(
        opts.acp_queue,
        session.streaming,
        locale,
    ));

    let acp_command_count = acp.as_ref().map(|view| view.commands.len()).unwrap_or(0);
    let placeholder = if session.streaming && acp.is_some() {
        match locale {
            UiLocale::En => {
                "Queue a follow-up… (Enter to queue, Shift+Enter newline)".to_owned()
            }
            UiLocale::Zh => "输入后续消息…（Enter 排队，Shift+Enter 换行）".to_owned(),
        }
    } else if acp_command_count > 0 {
        match locale {
            UiLocale::En => format!(
                "Describe what to build… (Enter to send, Shift+Enter newline; type / for {acp_command_count} ACP commands)"
            ),
            UiLocale::Zh => format!(
                "描述要构建的内容…（Enter 发送，Shift+Enter 换行；输入 / 查看 {acp_command_count} 个 ACP 命令）"
            ),
        }
    } else {
        let mut command_list =
            "/explain /fix /test /doc /refactor /export /compact /clear /help".to_owned();
        if !session.custom_commands.is_empty() {
            let extra = session
                .custom_commands
                .iter()
                .take(4)
                .map(|name| format!("/{name}"))
                .collect::<Vec<_>>()
                .join(" ");
            command_list.push(' ');
            command_list.push_str(&extra);
            if session.custom_commands.len() > 4 {
                command_list.push_str(" …");
            }
        }
        match locale {
            UiLocale::En => {
                format!(
                    "Describe what to build… (Enter to send, Shift+Enter newline; {command_list})"
                )
            }
            UiLocale::Zh => {
                format!("描述要构建的内容…（Enter 发送，Shift+Enter 换行；{command_list}）")
            }
        }
    };
    let mut input_node = json!({
        "type": "input",
        "id": INPUT_ID,
        "multiline": true,
        "minLines": 5,
        "submit": "enter",
        "placeholder": placeholder,
        "value": session.draft
    });
    if image_previews() {
        input_node["images"] = json!(true);
    }
    children.push(input_node);

    let mut actions = vec![
        icon_button(
            "attach",
            "winc:add",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Attach current editor selection (or file) as context",
                UiLocale::Zh => "将当前编辑器选区（无选区时为文件内容）作为上下文",
            },
        ),
        icon_button(
            "attach_open",
            "winc:file-code",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Attach all currently open editor files as context",
                UiLocale::Zh => "将当前打开的所有编辑器文件作为上下文",
            },
        ),
        icon_button(
            "attach_image",
            "winc:preview",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Attach an image (png/jpg/gif/webp) for the model",
                UiLocale::Zh => "附加图片（png/jpg/gif/webp）发送给模型",
            },
        ),
        icon_button(
            "open_terminal",
            "winc:terminal",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Open a Winc terminal and include its output with @terminal",
                UiLocale::Zh => "打开 Winc 终端，其输出可通过 @terminal 引用",
            },
        ),
    ];
    let mode_label = match (opts.agent_mode, locale) {
        (true, UiLocale::En) => "Mode: Agent",
        (false, UiLocale::En) => "Mode: Chat",
        (true, UiLocale::Zh) => "模式：Agent",
        (false, UiLocale::Zh) => "模式：Chat",
    };
    let mode_tip = match locale {
        UiLocale::En => "Chat: plain conversation without tools · Agent: can read/edit files, run commands and use MCP (with approvals)",
        UiLocale::Zh => "Chat：纯对话，不调用工具；Agent：可读写文件、运行命令、使用 MCP（需审批）",
    };
    let mut mode_button = button(
        "mode",
        mode_label,
        opts.agent_mode,
        !opts.agent_mode,
        true,
        mode_tip,
    );
    mode_button["disabled"] = json!(session.streaming);
    actions.push(mode_button);
    let has_acp_controls = !acp_controls.is_empty();
    actions.append(&mut acp_controls);
    if !has_acp_controls {
        if !opts.quick_models.is_empty() {
            let mut options: Vec<Value> = opts
                .quick_models
                .iter()
                .map(|choice| {
                    json!({
                        "label": choice.label,
                        "group": choice.profile_name,
                        "note": choice.model_id
                    })
                })
                .collect();
            options.push(json!({
                "label": match locale {
                    UiLocale::En => "Manage models…",
                    UiLocale::Zh => "管理模型…",
                }
            }));
            let mut quick_select = json!({
                "type": "select",
                "id": "quick_model",
                "kind": "dropdown",
                "options": options,
                "value": opts.quick_model_index.min(opts.quick_models.len() - 1),
                "compact": true,
                "opens": "up",
                "tooltip": match locale {
                    UiLocale::En => "Quick switch model / manage models",
                    UiLocale::Zh => "快速切换模型 / 管理模型",
                }
            });
            quick_select["disabled"] = json!(session.streaming);
            actions.push(quick_select);
        }
        if !opts.reasoning_levels.is_empty() {
            let default_label = match locale {
                UiLocale::En => "Reasoning: default".to_owned(),
                UiLocale::Zh => "推理：默认".to_owned(),
            };
            let mut labels = vec![default_label];
            for level in opts.reasoning_levels {
                let tier = level.tier.trim();
                let tier = if tier.is_empty() {
                    level.api_value.trim()
                } else {
                    tier
                };
                let tier = if tier.is_empty() { "?" } else { tier };
                labels.push(match locale {
                    UiLocale::En => format!("Reasoning: {tier}"),
                    UiLocale::Zh => format!("推理：{tier}"),
                });
            }
            let selected = opts
                .reasoning_effort
                .and_then(|effort| {
                    opts.reasoning_levels
                        .iter()
                        .position(|level| level.api_value == effort)
                })
                .map(|index| index + 1)
                .unwrap_or(0);
            let mut reasoning_select = select_control(
                "reasoning_effort",
                labels,
                selected,
                true,
                match locale {
                    UiLocale::En => {
                        "Reasoning effort sent to the model API (default omits reasoning_effort)"
                    }
                    UiLocale::Zh => "发送给模型 API 的推理等级（默认不传 reasoning_effort）",
                },
            );
            reasoning_select["disabled"] = json!(session.streaming);
            actions.push(reasoning_select);
        }
    }
    if let Some(policy) = opts.approval_policy {
        let mut policy_select = select_control(
            "bar_policy",
            approval_labels(locale),
            value_index(APPROVAL_VALUES, policy),
            true,
            match locale {
                UiLocale::En => "Approval policy",
                UiLocale::Zh => "审批策略",
            },
        );
        policy_select["disabled"] = json!(session.streaming);
        actions.push(policy_select);
    }
    let can_retry = !session.streaming
        && session.last_error.is_none()
        && session
            .current()
            .messages
            .last()
            .is_some_and(|m| m.role == "assistant" && m.tool_calls.is_empty());
    if can_retry {
        actions.push(button(
            "retry",
            match locale {
                UiLocale::En => "Regenerate",
                UiLocale::Zh => "重新生成",
            },
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Regenerate the last reply",
                UiLocale::Zh => "重新生成上一条回复",
            },
        ));
    }
    actions.push(json!({ "type": "box", "grow": true, "children": [] }));
    if session.streaming {
        if opts.agent_mode && acp.is_some() {
            actions.push(button(
                "send",
                match locale {
                    UiLocale::En => "Send",
                    UiLocale::Zh => "发送",
                },
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Queue follow-up message",
                    UiLocale::Zh => "排队发送后续消息",
                },
            ));
        }
        actions.push(button(
            "stop",
            match locale {
                UiLocale::En => "Stop",
                UiLocale::Zh => "停止",
            },
            true,
            false,
            true,
            match locale {
                UiLocale::En => "Stop generating",
                UiLocale::Zh => "停止生成",
            },
        ));
    } else {
        actions.push(button(
            "send",
            match locale {
                UiLocale::En => "Send",
                UiLocale::Zh => "发送",
            },
            true,
            false,
            true,
            match locale {
                UiLocale::En => "Send message",
                UiLocale::Zh => "发送消息",
            },
        ));
    }
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": actions
    }));

    if let Some(err) = &session.last_error {
        children.push(error_text(err));
    }
    if let Some(notice) = &session.notice {
        children.push(notice_text(notice));
    }
    if session.usage.prompt_tokens + session.usage.completion_tokens > 0 {
        let current = session.current();
        let model = opts
            .model_label
            .split_once('/')
            .map(|(_, m)| m)
            .unwrap_or(opts.model_label);
        let conversation_cost: f64 = current
            .messages
            .iter()
            .filter_map(|message| {
                let usage = message.usage.as_ref()?;
                let model = message.model.as_deref().unwrap_or(model);
                let price = cost::price_for(model, opts.pricing_overrides)?;
                Some(cost::estimate_cost_usd(&price, usage))
            })
            .sum();
        let mut label = match locale {
            UiLocale::En => format!(
                "Tokens: {} in / {} out",
                session.usage.prompt_tokens, session.usage.completion_tokens
            ),
            UiLocale::Zh => format!(
                "Token：输入 {} / 输出 {}",
                session.usage.prompt_tokens, session.usage.completion_tokens
            ),
        };
        if conversation_cost > 0.0 {
            label.push_str(&match locale {
                UiLocale::En => {
                    format!(" · est. cost {}", cost::format_cost_usd(conversation_cost))
                }
                UiLocale::Zh => format!(" · 估算费用 {}", cost::format_cost_usd(conversation_cost)),
            });
        }
        children.push(muted_text(&label));
    }
    let used_tokens = session
        .current()
        .messages
        .iter()
        .rev()
        .find_map(|message| message.usage.as_ref())
        .map(|usage| usage.prompt_tokens + usage.completion_tokens)
        .filter(|used| *used > 0)
        .unwrap_or_else(|| {
            session
                .current()
                .messages
                .iter()
                .map(|message| cost::estimate_tokens_text(&message.content))
                .sum()
        });
    if used_tokens > 0 {
        let current_model = opts
            .model_label
            .split_once('/')
            .map(|(_, m)| m)
            .unwrap_or(opts.model_label);
        let status = cost::context_usage(current_model, opts.context_window_override, used_tokens);
        children.push(muted_text(&cost::format_context_hint(
            &status,
            locale == UiLocale::Zh,
        )));
    }

    let mut bottom = json!({ "type": "box", "id": "composer_box", "gap": 4, "children": children });
    if image_previews() {
        bottom["drop"] = json!(true);
    }
    bottom
}

fn has_usage(usage: &TokenUsage) -> bool {
    usage.prompt_tokens + usage.completion_tokens + usage.cache_hit_tokens + usage.cache_miss_tokens
        > 0
}

/// Per-message token usage line shown under an assistant reply.
fn usage_label(usage: &TokenUsage, locale: UiLocale) -> String {
    let base = match locale {
        UiLocale::En => format!(
            "Tokens: {} in / {} out",
            usage.prompt_tokens, usage.completion_tokens
        ),
        UiLocale::Zh => format!(
            "Token：输入 {} / 输出 {}",
            usage.prompt_tokens, usage.completion_tokens
        ),
    };
    if usage.cache_hit_tokens + usage.cache_miss_tokens == 0 {
        return base;
    }
    match locale {
        UiLocale::En => format!(
            "{base} · cache {} hit / {} miss",
            usage.cache_hit_tokens, usage.cache_miss_tokens
        ),
        UiLocale::Zh => format!(
            "{base} · 缓存命中 {} / 未命中 {}",
            usage.cache_hit_tokens, usage.cache_miss_tokens
        ),
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let single_line = text.replace(['\r', '\n'], " ");
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    let mut out: String = single_line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::session::ContextItem;

    static EMPTY_PRICING: std::sync::LazyLock<HashMap<String, ModelPrice>> =
        std::sync::LazyLock::new(HashMap::new);
    static EMPTY_TERMINAL_EXITS: std::sync::LazyLock<HashMap<u64, String>> =
        std::sync::LazyLock::new(HashMap::new);

    fn sample_session() -> ChatSession {
        let mut s = ChatSession::load(std::env::temp_dir().join("winc_complete_page_test.json"));
        s.current_mut().messages.clear();
        s.current_mut()
            .messages
            .push(ChatMessage::new("user", "hello"));
        s.current_mut()
            .messages
            .push(ChatMessage::new("assistant", "```python\nreturn 1\n```"));
        s
    }

    fn base_opts<'a>(model: &'a str, locale: UiLocale) -> ChatViewOptions<'a> {
        ChatViewOptions {
            model_label: model,
            locale,
            history_mode: false,
            settings_mode: false,
            agent_mode: false,
            concise_chat: false,
            pending_approval: None,
            edited_paths: &[],
            settings_draft: None,
            settings_tab: 0,
            session_tabs: &[],
            log_path: None,
            log_text: None,
            model_picker: None,
            acp_option_picker: None,
            acp_session_picker: None,
            acp_queue: &[],
            acp_subagents: &[],
            acp_subagent_open: None,
            has_overrides: false,
            api_key_present: false,
            approval_policy: Some("ask"),
            quick_models: &[],
            quick_model_index: 0,
            reasoning_levels: &[],
            reasoning_effort: None,
            connection_test: None,
            todo_items: &[],
            acp_compaction: None,
            background_terminals: &[],
            background_terminal_exits: &EMPTY_TERMINAL_EXITS,
            mcp_servers: &[],
            pricing_overrides: &EMPTY_PRICING,
            acp_menu: None,
            workspace_root: None,
            context_window_override: 0,
        }
    }

    #[test]
    fn builds_tree_with_messages_attachments_and_buttons() {
        let mut s = sample_session();
        s.attach_context(ContextItem {
            label: "a.py:1".into(),
            code: "return 1".into(),
            target: None,
        });
        s.draft = "next".into();
        let opts = base_opts("deepseek/deepseek-flash", UiLocale::En);
        let nodes = build_nodes(&s, &opts);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("\"markdown\""));
        assert!(text.contains("apply:1"));
        assert!(text.contains("rmctx:0"));
        assert!(text.contains("\"id\":\"input\""));
        assert!(text.contains("\"submit\":\"enter\""));
        assert!(text.contains("\"minLines\":5"));
        assert!(text.contains("\"value\":\"next\""));
        assert!(text.contains("\"id\":\"mode\""));
        assert!(text.contains("\"id\":\"bar_policy\""));
        assert!(text.contains("\"id\":\"retry\""));
        assert!(text.contains("\"id\":\"export\""));
        assert!(!text.contains("\"id\":\"stop\""));

        s.current_mut().summary = Some("Earlier user requests:\n- Ship feature".into());
        let opts = base_opts("m", UiLocale::En);
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"summary_card\""), "{text}");
        assert!(text.contains("Conversation summary"), "{text}");
        assert!(text.contains("Ship feature"), "{text}");

        s.streaming = true;
        let opts = base_opts("m", UiLocale::Zh);
        let nodes = build_nodes(&s, &opts);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("\"id\":\"stop\""));
        assert!(!text.contains("\"id\":\"retry\""));

        let mut opts = base_opts("m", UiLocale::En);
        opts.history_mode = true;
        let hist = build_nodes(&s, &opts);
        let hist_text = serde_json::to_string(&hist).unwrap();
        assert!(hist_text.contains("conv:"));
        assert!(hist_text.contains("history_search"));
        assert!(hist_text.contains("export_all_md"));
        assert!(hist_text.contains("export_json"));
    }

    #[test]
    fn renders_mcp_management_section_with_switches_checks_and_details() {
        let s = sample_session();
        let draft = SettingsDraft::from_config(&crate::config::PluginConfig::default());
        let servers = vec![
            McpServerView {
                name: "winc".into(),
                tools: 4,
                prompts: 0,
                transport: "stdio".into(),
                endpoint: "builtin".into(),
                enabled: true,
                builtin: true,
                status: "ok".into(),
                detail: "read_file, list_directory, search_files, list_workspace_folders".into(),
                open: true,
            },
            McpServerView {
                name: "remote".into(),
                tools: 0,
                prompts: 0,
                transport: "http".into(),
                endpoint: "https://example.com/mcp".into(),
                enabled: false,
                builtin: false,
                status: "disabled".into(),
                detail: String::new(),
                open: false,
            },
        ];
        let mut opts = base_opts("m", UiLocale::En);
        opts.settings_mode = true;
        opts.settings_tab = 3;
        opts.settings_draft = Some(&draft);
        opts.mcp_servers = &servers;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"mcp_servers\""), "{text}");
        assert!(text.contains("mcp_toggle:0"), "{text}");
        assert!(text.contains("mcp_toggle:1"), "{text}");
        assert!(text.contains("mcp_check:0"), "{text}");
        assert!(text.contains("mcp_detail:0"), "{text}");
        assert!(text.contains("Check passed"), "{text}");
        assert!(text.contains("Built-in read-only workspace server"), "{text}");
        assert!(text.contains("list_workspace_folders"), "{text}");
        assert!(text.contains("Disabled"), "{text}");
        assert!(text.contains("https://example.com/mcp"), "{text}");
        assert!(text.contains("mcp_refresh"), "{text}");
        assert!(text.contains("mcp_check_all"), "{text}");
        assert!(text.contains("mcp_edit_config"), "{text}");
    }

    #[test]
    fn builds_model_picker_view_and_filters() {
        let s = sample_session();
        let draft = SettingsDraft::from_config(&crate::config::PluginConfig::default());
        let mut picker = ModelPickerState {
            profile_id: "p1".into(),
            provider_name: "Magpie".into(),
            available: ["group/a", "group/b", "other/c"]
                .into_iter()
                .map(crate::chat::llm::ModelInfo::from_id)
                .collect(),
            selected: ["group/a".to_owned()].into_iter().collect(),
            query: String::new(),
        };
        {
            let mut opts = base_opts("m", UiLocale::Zh);
            opts.settings_mode = true;
            opts.settings_draft = Some(&draft);
            opts.model_picker = Some(&picker);
            let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
            assert!(text.contains("选择模型"), "{text}");
            assert!(text.contains("勾选的模型即为模型列表"), "{text}");
            assert!(text.contains("model_picker_search"), "{text}");
            assert!(text.contains("model_picker_list"), "{text}");
            assert!(text.contains("model_pick:0"), "{text}");
            assert!(text.contains("model_pick:1"), "{text}");
            assert!(text.contains("model_pick:2"), "{text}");
            assert!(text.contains("全选"), "{text}");
            assert!(text.contains("model_picker_apply"), "{text}");
            assert!(text.contains("model_picker_cancel"), "{text}");
            assert!(text.contains("\"float\":\"above\""), "{text}");
            assert!(text.contains("model_picker_popup"), "{text}");
            assert!(text.contains("model_picker_list_scroll"), "{text}");
            assert!(text.contains("settings_tabs"), "{text}");
            assert!(text.contains("prof:0:chat"), "{text}");
            assert_eq!(text.matches("\"id\":\"settings_form\"").count(), 1);
        }

        picker.query = "OTHER".into();
        let filtered = picker.filtered();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0, 2);
        assert_eq!(filtered[0].1, "other/c");
        let node = model_picker_list_node(&picker, UiLocale::En);
        let text = node.to_string();
        assert!(text.contains("model_pick:2"), "{text}");
        assert!(!text.contains("model_pick:0"), "{text}");
        assert!(text.contains("Showing 1"), "{text}");

        picker.query = "missing".into();
        let text = model_picker_list_node(&picker, UiLocale::Zh).to_string();
        assert!(text.contains("没有匹配“missing”的模型"), "{text}");

        picker.query.clear();
        picker.selected = picker
            .available
            .iter()
            .map(|model| model.id.clone())
            .collect();
        assert!(picker.all_selected());
        let mut opts = base_opts("m", UiLocale::Zh);
        opts.settings_mode = true;
        opts.settings_draft = Some(&draft);
        opts.model_picker = Some(&picker);
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("清空"), "{text}");
        assert!(text.contains("已选 3/3 个模型"), "{text}");
    }

    #[test]
    fn renders_composer_reasoning_select_for_active_model_levels() {
        let s = sample_session();
        let levels = vec![
            ReasoningLevel::from_tier("low"),
            ReasoningLevel {
                tier: "high".into(),
                api_value: "high-api".into(),
            },
        ];
        let mut opts = base_opts("m", UiLocale::Zh);
        opts.reasoning_levels = &levels;
        opts.reasoning_effort = Some("high-api");
        let quick = vec![QuickModelChoice {
            profile_id: "p1".into(),
            profile_name: "Service".into(),
            model_id: "group/model".into(),
            label: "Model One · group/model".into(),
        }];
        opts.quick_models = &quick;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"reasoning_effort\""), "{text}");
        assert!(
            text.contains("[\"推理：默认\",\"推理：low\",\"推理：high\"]"),
            "{text}"
        );
        assert!(text.contains("\"value\":2"), "{text}");
        assert!(text.contains("\"id\":\"quick_model\""), "{text}");
        assert!(text.contains("Model One · group/model"), "{text}");
        assert!(text.contains("管理模型…"), "{text}");

        opts.reasoning_levels = &[];
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(!text.contains("reasoning_effort"), "{text}");
    }

    #[test]
    fn shows_per_message_usage_details() {
        let mut s = sample_session();
        s.current_mut().messages.last_mut().unwrap().usage = Some(TokenUsage {
            prompt_tokens: 34,
            completion_tokens: 9,
            cache_hit_tokens: 16,
            cache_miss_tokens: 18,
        });
        let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::En))).unwrap();
        assert!(
            text.contains("Tokens: 34 in / 9 out · cache 16 hit / 18 miss"),
            "{text}"
        );
        let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::Zh))).unwrap();
        assert!(
            text.contains("Token：输入 34 / 输出 9 · 缓存命中 16 / 未命中 18"),
            "{text}"
        );
        s.current_mut().messages.last_mut().unwrap().usage = Some(TokenUsage {
            prompt_tokens: 10,
            completion_tokens: 4,
            ..TokenUsage::default()
        });
        let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::En))).unwrap();
        assert!(text.contains("Tokens: 10 in / 4 out"), "{text}");
        assert!(!text.contains("cache 0 hit"), "{text}");
    }

    #[test]
    fn builds_settings_view_and_relative_time() {
        let s = sample_session();
        let mut draft = SettingsDraft::from_config(&crate::config::PluginConfig::default());
        let text = {
            let mut opts = base_opts("m", UiLocale::En);
            opts.settings_mode = true;
            opts.settings_draft = Some(&draft);
            opts.has_overrides = true;
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("settings_form"));
        assert!(text.contains("settings_tabs"));
        assert!(text.contains("settings_tab:0"));
        assert!(text.contains("settings_tab:5"));
        assert!(text.contains("prof:0:provider"));
        assert!(text.contains("prof:0:base_url"));
        assert!(text.contains("prof:0:chat"));
        assert!(text.contains("prof_add"));
        assert!(text.contains("save_settings"));
        assert!(text.contains("reset_settings"));
        assert!(text.contains("api_key_help"));
        assert!(text.contains("\"id\":\"test_connection\""));
        assert!(!text.contains("\"id\":\"input\""));
        assert!(!text.contains("set_auto_context"));
        assert!(!text.contains("set_acp_command"));

        draft.agent_backend = "acp".into();
        let text = {
            let mut opts = base_opts("m", UiLocale::Zh);
            opts.settings_mode = true;
            opts.settings_tab = 3;
            opts.settings_draft = Some(&draft);
            opts.has_overrides = true;
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("set_backend"));
        assert!(text.contains("set_auto_context"));
        assert!(text.contains("set_auto_title"));
        assert!(text.contains("set_acp_agent"));
        assert!(text.contains("set_acp_command"));
        assert!(text.contains("set_acp_init_command"));
        assert!(text.contains("mcp_refresh"));
        assert!(text.contains("未配置 MCP 服务器"));
        assert!(text.contains("mcp_check_all"));
        assert!(text.contains("mcp_edit_config"));
        assert!(text.contains("正在使用页面设置"));

        let logs = {
            let mut opts = base_opts("m", UiLocale::Zh);
            opts.settings_mode = true;
            opts.settings_tab = 5;
            opts.settings_draft = Some(&draft);
            opts.log_path = Some("/tmp/winc-complete.log");
            opts.log_text = Some("2027-01-01 [DEBUG] acp launch line\nline two");
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(logs.contains("logs_refresh"), "{logs}");
        assert!(logs.contains("logs_clear"), "{logs}");
        assert!(logs.contains("/tmp/winc-complete.log"), "{logs}");
        assert!(logs.contains("logs_view"), "{logs}");
        assert!(logs.contains("acp launch line\\nline two"), "{logs}");

        let error = ConnectionTest::Error("HTTP 401: bad key".into());
        let text = {
            let mut opts = base_opts("m", UiLocale::Zh);
            opts.settings_mode = true;
            opts.settings_draft = Some(&draft);
            opts.has_overrides = true;
            opts.connection_test = Some(&error);
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("正在使用页面设置"));
        assert!(text.contains("连接失败：HTTP 401: bad key"), "{text}");
        assert!(text.contains("\"tone\":\"error\""), "{text}");

        let success = ConnectionTest::Success("HTTP 200 · model m · 12 ms".into());
        let text = {
            let mut opts = base_opts("m", UiLocale::En);
            opts.settings_mode = true;
            opts.settings_draft = Some(&draft);
            opts.connection_test = Some(&success);
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("Connection OK: HTTP 200"), "{text}");
        assert!(text.contains("\"tone\":\"success\""), "{text}");

        let todos = vec![
            TodoItem {
                text: "Read docs".into(),
                status: TodoStatus::Completed,
            },
            TodoItem {
                text: "Implement feature".into(),
                status: TodoStatus::InProgress,
            },
            TodoItem {
                text: "Run tests".into(),
                status: TodoStatus::Pending,
            },
        ];
        let text = {
            let mut opts = base_opts("m", UiLocale::Zh);
            opts.todo_items = &todos;
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("\"id\":\"todo_card\""), "{text}");
        assert!(text.contains("待办 1/3"), "{text}");
        assert!(text.contains("todo_clear"), "{text}");
        assert!(text.contains("✓"), "{text}");
        assert!(text.contains("◐"), "{text}");
        assert!(text.contains("○"), "{text}");

        let terminals = vec![(12u64, "npm run dev".to_owned())];
        let text = {
            let mut opts = base_opts("m", UiLocale::Zh);
            opts.background_terminals = &terminals;
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(
            text.contains("\"id\":\"background_terminals_card\""),
            "{text}"
        );
        assert!(text.contains("后台命令 (1)"), "{text}");
        assert!(text.contains("#12 npm run dev"), "{text}");
        assert!(text.contains("term_show:12"), "{text}");
        assert!(text.contains("term_kill:12"), "{text}");
        assert!(text.contains("term_close:12"), "{text}");
        let empty = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::Zh))).unwrap();
        assert!(!empty.contains("background_terminals_card"), "{empty}");

        let compaction = AcpCompactionState {
            compaction_id: "compact-1".into(),
            status: "in_progress".into(),
            summary: "Draft summary".into(),
            error: String::new(),
        };
        let text = {
            let mut opts = base_opts("m", UiLocale::En);
            opts.acp_compaction = Some(&compaction);
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("\"id\":\"acp_compaction_card\""), "{text}");
        assert!(text.contains("Context: compacting"), "{text}");
        assert!(text.contains("Draft summary"), "{text}");

        let failed = AcpCompactionState {
            compaction_id: "compact-1".into(),
            status: "failed".into(),
            summary: String::new(),
            error: "budget exceeded".into(),
        };
        let text = {
            let mut opts = base_opts("m", UiLocale::En);
            opts.acp_compaction = Some(&failed);
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(text.contains("Context: compaction failed"), "{text}");
        assert!(text.contains("budget exceeded"), "{text}");

        let completed_empty = AcpCompactionState {
            compaction_id: "compact-1".into(),
            status: "completed".into(),
            summary: String::new(),
            error: String::new(),
        };
        let text = {
            let mut opts = base_opts("m", UiLocale::En);
            opts.acp_compaction = Some(&completed_empty);
            serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
        };
        assert!(!text.contains("acp_compaction_card"), "{text}");

        let now = 1_000_000_000_000u64;
        assert_eq!(
            format_relative_time(now - 10, now, UiLocale::En),
            "just now"
        );
        assert_eq!(
            format_relative_time(now - 2 * 3600 * 1000, now, UiLocale::Zh),
            "2 小时前"
        );
        assert_eq!(
            format_relative_time(now - 8 * 30 * 86_400 * 1000, now, UiLocale::Zh),
            "8 个月前"
        );
        assert_eq!(
            format_relative_time(now - 2 * 86_400 * 1000, now, UiLocale::En),
            "2d ago"
        );
    }

    #[test]
    fn notice_and_error_render_full_multiline_logs_without_truncation() {
        let mut s = sample_session();
        s.last_error = Some("ACP agent error (-32099):\ncommand failed\nline three".into());
        s.notice = Some(format!("stderr:\n{}", "x".repeat(1200)));
        let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::En))).unwrap();
        assert!(text.contains("\"mono\":true"), "{text}");
        assert!(text.contains("command failed\\nline three"), "{text}");
        assert!(text.contains(&"x".repeat(1200)), "{text}");
    }

    #[test]
    fn builds_agent_tool_cards_approval_and_review() {
        let mut s = sample_session();
        s.current_mut()
            .messages
            .push(ChatMessage::assistant_tool_calls(
                "",
                vec![ToolCall {
                    id: "call_1".into(),
                    name: "edit_file".into(),
                    arguments: r#"{"path":"src/a.rs","old_string":"a","new_string":"b"}"#.into(),
                }],
            ));
        s.current_mut()
            .messages
            .push(ChatMessage::tool_result("call_1", "Edited src/a.rs"));
        let edited = vec![EditedFile::new(
            "C:/repo/src/a.rs".into(),
            "src/a.rs".into(),
            Some("fn a() {}".into()),
            "fn a() { return 1; }".into(),
        )];
        let mut opts = base_opts("deepseek/deepseek-chat", UiLocale::En);
        opts.agent_mode = true;
        opts.pending_approval = Some(("edit src/a.rs", "{\n  \"path\": \"src/a.rs\"\n}"));
        opts.edited_paths = &edited;
        opts.approval_policy = None;
        let nodes = build_nodes(&s, &opts);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains("Mode: Agent"), "text: {text}");
        assert!(text.contains("edit_file"));
        assert!(text.contains("result"));
        assert!(text.contains("tool_allow"));
        assert!(text.contains("tool_allow_all"));
        assert!(text.contains("tool_deny"));
        assert!(text.contains("agent_keep"));
        assert!(text.contains("agent_reject"));
        assert!(text.contains("diff:0"));
        assert!(text.contains("undohunk:0:0"));
        assert!(text.contains("Undo hunk"));
        let mut reverted = edited.clone();
        reverted[0].hunks[0].active = false;
        let mut opts = base_opts("deepseek/deepseek-chat", UiLocale::En);
        opts.agent_mode = true;
        opts.edited_paths = &reverted;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("redohunk:0:0"), "{text}");
        assert!(text.contains("Redo hunk"), "{text}");
        assert!(text.contains("src/a.rs"));
    }

    #[test]
    fn builds_acp_session_search_popup_and_filters() {
        let menu = AcpMenuView {
            enabled: true,
            current_agent: "mock".into(),
            agent_mode: true,
            sessions: vec![
                AcpSessionView {
                    id: "alpha-1".into(),
                    title: Some("Alpha Session".into()),
                    updated: Some("2026-01-03T00:00:00Z".into()),
                    cwd: "/work".into(),
                },
                AcpSessionView {
                    id: "beta-2".into(),
                    title: Some("Beta Session".into()),
                    updated: Some("2026-01-02T00:00:00Z".into()),
                    cwd: "/work".into(),
                },
                AcpSessionView {
                    id: "gamma-3".into(),
                    title: None,
                    updated: None,
                    cwd: "/work/other".into(),
                },
            ],
            can_load: true,
            can_resume: false,
            can_list: true,
            sessions_next: Some("cursor-2".into()),
            ..Default::default()
        };
        let picker = AcpSessionPickerState {
            query: "beta".into(),
        };
        let list = acp_session_list_node(&menu, &picker, UiLocale::En).to_string();
        assert!(list.contains("acp_session_pick:1"), "{list}");
        assert!(list.contains("Beta Session"), "{list}");
        assert!(!list.contains("acp_session_pick:0"), "{list}");
        assert!(!list.contains("acp_session_pick:2"), "{list}");
        assert!(list.contains("for \\\"beta\\\""), "{list}");

        let s = sample_session();
        let mut opts = base_opts("ACP · Mock", UiLocale::En);
        opts.agent_mode = true;
        opts.acp_menu = Some(&menu);
        opts.acp_session_picker = Some(&picker);
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        for needle in [
            "\"id\":\"acp_session_popup\"",
            "\"id\":\"acp_session_search\"",
            "\"id\":\"acp_session_list\"",
            "\"id\":\"acp_session_cancel\"",
            "\"id\":\"acp_session_refresh\"",
            "\"id\":\"acp_session_more\"",
            "Open ACP session",
        ] {
            assert!(text.contains(needle), "missing {needle}: {text}");
        }
        let zh = acp_session_list_node(&menu, &picker, UiLocale::Zh).to_string();
        assert!(zh.contains("搜索“beta”"), "{zh}");
    }

    #[test]
    fn builds_acp_option_picker_for_many_choices() {
        let option = crate::acp::ConfigOption {
            id: "model".into(),
            name: "Model".into(),
            description: "Model used by the agent".into(),
            category: Some("model".into()),
            kind: crate::acp::ConfigOptionKind::Select,
            current_value: "mock-model-1".into(),
            boolean_value: false,
            options: (1..=20)
                .map(|number| crate::acp::ConfigValue {
                    value: format!("mock-model-{number}"),
                    name: format!("Mock Model {number}"),
                    description: format!("Model {number}"),
                })
                .collect(),
        };
        set_acp_view(Some(AcpView {
            modes: None,
            config_options: vec![option.clone()],
            commands: Vec::new(),
            thought: String::new(),
        }));
        let s = sample_session();
        let mut opts = base_opts("ACP · Mock", UiLocale::En);
        opts.agent_mode = true;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"acp_config_pick:model\""), "{text}");
        assert!(!text.contains("\"id\":\"acp_config:model\""), "{text}");
        assert!(text.contains("Model: Mock Model 1"), "{text}");

        let picker = AcpOptionPickerState {
            option,
            query: "19".into(),
        };
        let list = acp_option_list_node(&picker, UiLocale::En);
        let list_text = list.to_string();
        assert!(list_text.contains("acp_option_pick:18"), "{list_text}");
        assert!(list_text.contains("Model: Mock Model 19"), "{list_text}");
        assert!(
            !list_text.contains("acp_option_pick:0"),
            "query should filter other options: {list_text}"
        );

        opts.acp_option_picker = Some(&picker);
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"acp_option_popup\""), "{text}");
        assert!(text.contains("\"id\":\"acp_option_search\""), "{text}");
        assert!(text.contains("\"id\":\"acp_option_cancel\""), "{text}");
        assert!(text.contains("\"id\":\"acp_option_pick:18\""), "{text}");
        assert!(
            !text.contains("\"id\":\"acp_option_pick:0\""),
            "popup should use the filtered options: {text}"
        );
    }

    #[test]
    fn builds_acp_mode_config_commands_and_thought() {
        set_acp_view(Some(AcpView {
            modes: Some(crate::acp::SessionModes {
                current_mode_id: "code".into(),
                available_modes: vec![
                    crate::acp::ModeOption {
                        id: "ask".into(),
                        name: "Ask".into(),
                        description: String::new(),
                    },
                    crate::acp::ModeOption {
                        id: "code".into(),
                        name: "Code".into(),
                        description: String::new(),
                    },
                ],
            }),
            config_options: vec![
                crate::acp::ConfigOption {
                    id: "model".into(),
                    name: "Model".into(),
                    description: "Model used".into(),
                    category: Some("model".into()),
                    kind: crate::acp::ConfigOptionKind::Select,
                    current_value: "m2".into(),
                    boolean_value: false,
                    options: vec![
                        crate::acp::ConfigValue {
                            value: "m1".into(),
                            name: "Model 1".into(),
                            description: String::new(),
                        },
                        crate::acp::ConfigValue {
                            value: "m2".into(),
                            name: "Model 2".into(),
                            description: String::new(),
                        },
                    ],
                },
                crate::acp::ConfigOption {
                    id: "fast".into(),
                    name: "Fast mode".into(),
                    description: "Faster responses".into(),
                    category: Some("behavior".into()),
                    kind: crate::acp::ConfigOptionKind::Boolean,
                    current_value: "true".into(),
                    boolean_value: true,
                    options: Vec::new(),
                },
            ],
            commands: vec![
                crate::acp::AcpCommand {
                    name: "review".into(),
                    description: "Review changes".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "test".into(),
                    description: "Run tests".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "name".into(),
                    description: "Set session display name".into(),
                    input_hint: Some("<name>".into()),
                },
            ],
            thought: "Checking the files".into(),
        }));
        let mut s = sample_session();
        s.streaming = true;
        let mut opts = base_opts("ACP · Claude", UiLocale::En);
        opts.agent_mode = true;
        let quick = vec![QuickModelChoice {
            profile_id: "p1".into(),
            profile_name: "Service".into(),
            model_id: "m1".into(),
            label: "Model 1".into(),
        }];
        let levels = vec![ReasoningLevel::from_tier("high")];
        opts.quick_models = &quick;
        opts.reasoning_levels = &levels;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"acp_mode\""), "{text}");
        assert!(
            text.contains("\"options\":[\"Mode: Ask\",\"Mode: Code\"]"),
            "{text}"
        );
        assert!(text.contains("\"id\":\"acp_config:model\""), "{text}");
        assert!(text.contains("\"value\":1"), "{text}");
        assert!(text.contains("\"id\":\"acp_config:fast\""), "{text}");
        assert!(!text.contains("\"id\":\"quick_model\""), "{text}");
        assert!(!text.contains("\"id\":\"reasoning_effort\""), "{text}");
        assert!(!text.contains("insertcmd:review"), "{text}");
        assert!(!text.contains("insertcmd:test"), "{text}");
        assert!(text.contains("\"id\":\"acp_thought\""), "{text}");
        assert!(text.contains("Checking the files"), "{text}");
        assert!(text.contains("\"disabled\":true"), "{text}");

        opts.agent_mode = false;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(!text.contains("acp_mode"), "{text}");
        assert!(!text.contains("acp_config:model"), "{text}");
        assert!(!text.contains("acp_thought"), "{text}");

        opts.agent_mode = true;
        s.streaming = false;
        s.show_help = true;
        s.draft.clear();
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"acp_mode\""), "{text}");
        assert!(text.contains("\"disabled\":false"), "{text}");
        assert!(text.contains("ACP commands"), "{text}");
        assert!(text.contains("insertcmd:review"), "{text}");
        assert!(text.contains("insertcmd:test"), "{text}");

        // Typing `/` surfaces the agent commands in the slash palette, not above the input.
        s.show_help = false;
        s.draft = "/".into();
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("insertcmd:review"), "{text}");
        assert!(text.contains("insertcmd:test"), "{text}");
        assert!(text.contains("slash_panel_acp"), "{text}");
        assert!(text.contains("maxHeight"), "{text}");

        // Selecting a command with an input hint shows the argument bar; commands without one
        // do not show the bar.
        s.draft = "/name ".into();
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"acp_command_bar\""), "{text}");
        assert!(
            text.contains("args: <name>") || text.contains("Input: <name>"),
            "{text}"
        );
        assert!(text.contains("acp_cmd_cancel"), "{text}");
        s.draft = "/review".into();
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(!text.contains("Input: <name>"), "{text}");
        assert!(!text.contains("args: <name>"), "{text}");
        set_acp_view(None);
    }

    #[test]
    fn dedupes_acp_thinking_modes_and_localizes_option_labels() {
        set_acp_view(Some(AcpView {
            modes: Some(crate::acp::SessionModes {
                current_mode_id: "high".into(),
                available_modes: vec![
                    crate::acp::ModeOption {
                        id: "low".into(),
                        name: "Thinking: low".into(),
                        description: String::new(),
                    },
                    crate::acp::ModeOption {
                        id: "high".into(),
                        name: "Thinking: high".into(),
                        description: String::new(),
                    },
                ],
            }),
            config_options: vec![
                crate::acp::ConfigOption {
                    id: "model".into(),
                    name: "Model".into(),
                    description: "Select the model".into(),
                    category: Some("model".into()),
                    kind: crate::acp::ConfigOptionKind::Select,
                    current_value: "newapi/deepseek-v4-flash".into(),
                    boolean_value: false,
                    options: vec![
                        crate::acp::ConfigValue {
                            value: "newapi/deepseek-v4-flash".into(),
                            name: "newapi/DeepSeek V4 Flash".into(),
                            description: String::new(),
                        },
                        crate::acp::ConfigValue {
                            value: "deepseek/deepseek-chat".into(),
                            name: "deepseek/DeepSeek Chat".into(),
                            description: String::new(),
                        },
                    ],
                },
                crate::acp::ConfigOption {
                    id: "thought_level".into(),
                    name: "Thinking".into(),
                    description: "Reasoning effort".into(),
                    category: Some("thought_level".into()),
                    kind: crate::acp::ConfigOptionKind::Select,
                    current_value: "high".into(),
                    boolean_value: false,
                    options: vec![
                        crate::acp::ConfigValue {
                            value: "low".into(),
                            name: "Thinking: low".into(),
                            description: String::new(),
                        },
                        crate::acp::ConfigValue {
                            value: "high".into(),
                            name: "Thinking: high".into(),
                            description: String::new(),
                        },
                    ],
                },
            ],
            commands: vec![
                crate::acp::AcpCommand {
                    name: "compact".into(),
                    description: "Compact agent session context".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "test".into(),
                    description: "Run agent tests".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "export".into(),
                    description: "Export agent session".into(),
                    input_hint: None,
                },
            ],
            thought: String::new(),
        }));
        let mut s = sample_session();
        s.show_help = true;
        let mut opts = base_opts("ACP · pi", UiLocale::Zh);
        opts.agent_mode = true;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(!text.contains("\"id\":\"acp_mode\""), "{text}");
        assert!(text.contains("\"id\":\"acp_config:model\""), "{text}");
        assert!(
            text.contains(
                "\"options\":[\"模型：newapi/DeepSeek V4 Flash\",\"模型：deepseek/DeepSeek Chat\"]"
            ),
            "{text}"
        );
        assert!(
            text.contains("\"id\":\"acp_config:thought_level\""),
            "{text}"
        );
        assert!(
            text.contains("\"options\":[\"思考：low\",\"思考：high\"]"),
            "{text}"
        );
        assert!(text.contains("\"value\":1"), "{text}");
        // ACP-owned commands replace colliding local built-ins in the /help card.
        assert!(text.contains("Compact agent session context"), "{text}");
        assert!(text.contains("Run agent tests"), "{text}");
        assert!(text.contains("ACP 命令"), "{text}");
        assert!(!text.contains("本地压缩较早对话为摘要"), "{text}");
        assert!(!text.contains("为附加代码编写单元测试"), "{text}");
        assert!(!text.contains("导出当前对话：/export md"), "{text}");
        set_acp_view(None);
    }

    #[test]
    fn renders_session_tabs_with_active_and_streaming_state() {
        let s = sample_session();
        let tabs = vec![
            SessionTabView {
                id: 1,
                title: "Main chat".into(),
                active: true,
                streaming: true,
                attention: false,
            },
            SessionTabView {
                id: 2,
                title: "Other".into(),
                active: false,
                streaming: false,
                attention: false,
            },
        ];
        let mut opts = base_opts("m", UiLocale::En);
        opts.session_tabs = &tabs;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"session_tabs\""), "{text}");
        assert!(text.contains("\"id\":\"session_tab:1\""), "{text}");
        assert!(text.contains("\"id\":\"session_tab:2\""), "{text}");
        assert!(text.contains("\"id\":\"session_tab_close:1\""), "{text}");
        assert!(text.contains("\"id\":\"session_tab_new\""), "{text}");
        assert!(text.contains("● Main chat"), "{text}");
        assert!(text.contains("\"primary\":true"), "{text}");

        let mut attention = tabs.clone();
        attention[0].streaming = false;
        attention[0].attention = true;
        opts.session_tabs = &attention;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("! Main chat"), "{text}");
        assert!(text.contains("waiting for approval"), "{text}");

        let mut history = tabs.clone();
        history[0].streaming = false;
        history[0].attention = false;
        opts.session_tabs = &history;
        opts.history_mode = true;
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(!text.contains("session_tab:1"), "{text}");
    }

    #[test]
    fn builds_header_new_menu_with_acp_sessions_auth_and_usage() {
        let menu = AcpMenuView {
            enabled: true,
            current_agent: "claude".into(),
            agent_mode: true,
            session_id: Some("s1".into()),
            sessions: vec![
                AcpSessionView {
                    id: "s1".into(),
                    title: Some("Session One".into()),
                    updated: Some("2026-12-31T10:00:00Z".into()),
                    cwd: "/w".into(),
                },
                AcpSessionView {
                    id: "s2".into(),
                    title: None,
                    updated: None,
                    cwd: "/w".into(),
                },
            ],
            auth_methods: vec![AcpAuthMethodView {
                id: "oauth".into(),
                name: "OAuth".into(),
                description: "Sign in".into(),
            }],
            can_load: true,
            can_resume: false,
            can_list: true,
            can_close: true,
            can_delete: true,
            can_fork: true,
            usage: Some(AcpUsageView {
                used: 1000,
                size: 4000,
                cost: Some("0.25 USD".into()),
            }),
            sessions_next: Some("cursor-2".into()),
        };
        let items = new_menu_items(Some(&menu), UiLocale::En);
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels[0], "New chat");
        assert!(labels.contains(&"Built-in Agent"));
        assert!(labels.contains(&"Claude Code"));
        assert!(labels.contains(&"Codex"));
        assert!(labels.contains(&"Gemini CLI"));
        assert!(labels.contains(&"GitHub Copilot"));
        assert!(labels.contains(&"Cursor"));
        assert!(labels.contains(&"OpenCode"));
        assert!(labels.contains(&"pi"));
        assert!(labels.contains(&"Cline"));
        assert!(labels.contains(&"Qwen Code"));
        assert!(labels.contains(&"Kimi Code"));
        assert!(labels.contains(&"goose"));
        assert!(labels.contains(&"Amp"));
        assert!(labels.contains(&"Auggie CLI"));
        assert!(labels.contains(&"Kilo"));
        assert!(labels.contains(&"Google Antigravity"));
        assert!(labels.contains(&"mi"));
        assert!(labels.contains(&"Custom ACP"));
        assert!(labels.contains(&"New ACP conversation"));
        assert!(labels.contains(&"Refresh ACP sessions"));
        assert!(labels.contains(&"Search ACP sessions…"));
        assert!(labels.contains(&"Session One"));
        assert!(labels.contains(&"s2"));
        assert!(labels.contains(&"Load more ACP sessions"));
        assert!(labels.contains(&"Close current ACP session"));
        assert!(labels.contains(&"Delete current ACP session"));
        assert!(labels.contains(&"Fork current ACP session"));
        assert!(labels.contains(&"Sign in to ACP agent…"));
        let claude = items
            .iter()
            .find(|item| item.label == "Claude Code")
            .unwrap();
        assert_eq!(
            claude.action,
            NewMenuAction::UseAcpAgent {
                preset: "claude".into()
            }
        );
        assert_eq!(claude.note.as_deref(), Some("current"));
        assert!(items
            .iter()
            .find(|item| item.label == "Built-in Agent")
            .unwrap()
            .note
            .is_none());
        let load = items
            .iter()
            .find(|item| item.label == "Session One")
            .unwrap();
        assert_eq!(
            load.action,
            NewMenuAction::LoadAcpSession {
                id: "s1".into(),
                cwd: "/w".into(),
                load: true
            }
        );

        let s = sample_session();
        let mut opts = base_opts("ACP · Claude", UiLocale::En);
        opts.acp_menu = Some(&menu);
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"new_menu\""), "{text}");
        assert!(text.contains("\"kind\":\"menu\""), "{text}");
        assert!(text.contains("\"icon\":\"winc:add\""), "{text}");
        assert!(text.contains("ACP sessions"), "{text}");
        assert!(
            text.contains("ACP usage: 1000 / 4000 tokens (25%) · ACP cost: 0.25 USD"),
            "{text}"
        );

        // Agent choices are available even when the backend view is absent.
        let plain = new_menu_items(None, UiLocale::Zh);
        assert_eq!(plain.len(), 19);
        assert_eq!(plain[0].label, "新建聊天");
        assert!(plain.iter().any(|item| item.label == "内置 Agent"));
        assert!(plain.iter().any(|item| item.label == "Claude Code"));
        assert!(plain.iter().any(|item| item.label == "OpenCode"));
        assert!(plain.iter().any(|item| item.label == "pi"));
        assert!(plain.iter().any(|item| item.label == "Kimi Code"));
        assert!(plain.iter().any(|item| item.label == "mi"));
        assert!(plain.iter().any(|item| item.label == "自定义 ACP"));
    }

    #[test]
    fn in_conversation_search_filters_messages_and_renders_input() {
        let mut s = ChatSession::default();
        s.current_mut()
            .messages
            .push(ChatMessage::new("user", "fix the bug in parser"));
        s.current_mut()
            .messages
            .push(ChatMessage::new("assistant", "other answer"));
        s.current_mut()
            .messages
            .push(ChatMessage::new("assistant", "bug fixed with tests"));
        set_chat_search(true, "BUG");
        let text =
            serde_json::to_string(&build_nodes(&s, &base_opts("m/mock", UiLocale::En))).unwrap();
        assert!(text.contains("\"id\":\"chat_search\""), "{text}");
        assert!(text.contains("Showing 2 matching messages for"), "{text}");
        assert!(text.contains("fix the bug in parser"), "{text}");
        assert!(text.contains("bug fixed with tests"), "{text}");
        assert!(!text.contains("other answer"), "{text}");

        set_chat_search(true, "zzz");
        let text =
            serde_json::to_string(&build_nodes(&s, &base_opts("m/mock", UiLocale::Zh))).unwrap();
        assert!(text.contains("没有匹配“zzz”的消息。"), "{text}");
        assert!(!text.contains("other answer"), "{text}");

        set_chat_search(false, "");
        let text =
            serde_json::to_string(&build_nodes(&s, &base_opts("m/mock", UiLocale::En))).unwrap();
        assert!(!text.contains("\"id\":\"chat_search\""), "{text}");
        assert!(text.contains("other answer"), "{text}");
    }

    #[test]
    fn clips_long_acp_command_labels_for_winc_update_limits() {
        let long_description =
            "Detailed agent guidance for a very long command description. ".repeat(20);
        set_acp_view(Some(AcpView {
            commands: vec![crate::acp::AcpCommand {
                name: "longcmd".into(),
                description: long_description.clone(),
                input_hint: Some("arg".into()),
            }],
            ..Default::default()
        }));
        let mut session = sample_session();
        session.draft = "/".into();
        let panel = slash_panel_node(&session, UiLocale::En);
        fn find_button<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
            if node.get("id").and_then(Value::as_str) == Some(id) {
                return Some(node);
            }
            node.get("children")?.as_array()?.iter().find_map(|child| {
                find_button(child, id)
            })
        }
        let button = find_button(&panel, "insertcmd:longcmd").expect("long command button");
        let tooltip = button["tooltip"].as_str().expect("tooltip");
        assert!(
            tooltip.chars().count() <= 500,
            "tooltip must satisfy Winc's strict update limit: {} chars",
            tooltip.chars().count()
        );
        let text = panel.to_string();
        assert!(!text.contains(&long_description), "full description leaked into node");
        assert!(text.contains("args: arg"), "argument hint lost: {text}");
        set_acp_view(None);
    }

    #[test]
    fn builds_grouped_acp_command_palette_and_drills_into_subcommands() {
        set_acp_view(Some(AcpView {
            commands: vec![
                crate::acp::AcpCommand {
                    name: "review".into(),
                    description: "Review changes".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "morph:plan".into(),
                    description: "Plan work".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "morph:work".into(),
                    description: "Execute work".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "mcp:github:list".into(),
                    description: "List GitHub items".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "goal".into(),
                    description: "Start a goal workflow".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "goal-contract".into(),
                    description: "Create a goal contract".into(),
                    input_hint: None,
                },
                crate::acp::AcpCommand {
                    name: "goal-status".into(),
                    description: "Show goal status".into(),
                    input_hint: None,
                },
            ],
            ..Default::default()
        }));
        let mut session = sample_session();

        session.draft = "/".into();
        let root = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(root.contains("ACP commands (7)"), "{root}");
        assert!(root.contains("acp_cmd_group:morph"), "{root}");
        assert!(root.contains("acp_cmd_group:mcp"), "{root}");
        assert!(root.contains("acp_cmd_group:goal"), "{root}");
        assert!(root.contains("insertcmd:review"), "{root}");
        assert!(!root.contains("insertcmd:morph:plan"), "{root}");
        assert!(!root.contains("insertcmd:mcp:github:list"), "{root}");
        assert!(!root.contains("insertcmd:goal-contract"), "{root}");
        assert!(!root.contains("insertcmd:goal"), "{root}");

        session.draft = "/goal".into();
        let goal = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(goal.contains("Subcommands · /goal (3)"), "{goal}");
        assert!(goal.contains("insertcmd:goal"), "{goal}");
        assert!(goal.contains("insertcmd:goal-contract"), "{goal}");
        assert!(goal.contains("insertcmd:goal-status"), "{goal}");

        session.draft = "/goal-c".into();
        let goal_filtered = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(goal_filtered.contains("insertcmd:goal-contract"), "{goal_filtered}");
        assert!(!goal_filtered.contains("insertcmd:goal-status"), "{goal_filtered}");

        session.draft = "/goal-".into();
        let goal_children = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(goal_children.contains("insertcmd:goal-contract"), "{goal_children}");
        assert!(goal_children.contains("insertcmd:goal-status"), "{goal_children}");
        assert!(!goal_children.contains("insertcmd:goal\""), "{goal_children}");

        session.draft = "/morph".into();
        let first = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(first.contains("Subcommands · /morph (2)"), "{first}");
        assert!(first.contains("insertcmd:morph:plan"), "{first}");
        assert!(first.contains("insertcmd:morph:work"), "{first}");

        session.draft = "/morph:".into();
        let first_colon = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(first_colon.contains("insertcmd:morph:plan"), "{first_colon}");

        session.draft = "/morph:p".into();
        let filtered = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(filtered.contains("insertcmd:morph:plan"), "{filtered}");
        assert!(!filtered.contains("insertcmd:morph:work"), "{filtered}");

        session.draft = "/mcp:".into();
        let nested = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(nested.contains("acp_cmd_group:mcp:github"), "{nested}");
        assert!(!nested.contains("insertcmd:mcp:github:list"), "{nested}");

        session.draft = "/mcp:github:".into();
        let nested_leaf = slash_panel_node(&session, UiLocale::En).to_string();
        assert!(nested_leaf.contains("insertcmd:mcp:github:list"), "{nested_leaf}");
        set_acp_view(None);
    }

    #[test]
    fn shows_next_level_argument_choices_for_enumerated_acp_commands() {
        set_acp_view(Some(AcpView {
            commands: vec![
                crate::acp::AcpCommand {
                    name: "autocompact".into(),
                    description: "Toggle automatic compaction".into(),
                    input_hint: Some("on|off|toggle".into()),
                },
                crate::acp::AcpCommand {
                    name: "steering".into(),
                    description: "Steering mode".into(),
                    input_hint: Some("(no args to show) all | one-at-a-time".into()),
                },
                crate::acp::AcpCommand {
                    name: "name".into(),
                    description: "Set session name".into(),
                    input_hint: Some("<name>".into()),
                },
            ],
            ..Default::default()
        }));
        fn find_button<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
            if node.get("id").and_then(Value::as_str) == Some(id) {
                return Some(node);
            }
            node.get("children")?
                .as_array()?
                .iter()
                .find_map(|child| find_button(child, id))
        }
        let mut session = sample_session();

        session.draft = "/autocompact".into();
        let palette = slash_panel_node(&session, UiLocale::En);
        let text = palette.to_string();
        assert!(text.contains("Next options:"), "{text}");
        for (index, label) in ["on", "off", "toggle"].iter().enumerate() {
            let choice = find_button(&palette, &format!("acp_arg:{index}"))
                .unwrap_or_else(|| panic!("missing choice {label}: {text}"));
            assert_eq!(choice["text"], *label, "{text}");
        }
        let early_bar = acp_command_bar(&session, UiLocale::En).to_string();
        assert!(!early_bar.contains("acp_arg:"), "{early_bar}");

        session.draft = "/autocompact off".into();
        let bar = acp_command_bar(&session, UiLocale::En);
        let selected = find_button(&bar, "acp_arg:1").expect("selected choice");
        assert_eq!(selected["primary"], true, "{bar}");
        assert!(bar.to_string().contains("Input: on|off|toggle"), "{bar}");

        session.draft = "/steering ".into();
        let bar = acp_command_bar(&session, UiLocale::En);
        assert_eq!(find_button(&bar, "acp_arg:0").unwrap()["text"], "all");
        assert_eq!(
            find_button(&bar, "acp_arg:1").unwrap()["text"],
            "one-at-a-time"
        );

        session.draft = "/name ".into();
        let bar = acp_command_bar(&session, UiLocale::En).to_string();
        assert!(bar.contains("Input: <name>"), "{bar}");
        assert!(!bar.contains("acp_arg:"), "{bar}");
        set_acp_view(None);
    }

    #[test]
    fn renders_acp_queue_card_with_actions_and_queue_placeholder() {
        let queue = vec![
            crate::chat::AcpQueuedMessage {
                id: 1,
                text: "follow up".into(),
                context: Vec::new(),
                images: Vec::new(),
                paused: false,
            },
            crate::chat::AcpQueuedMessage {
                id: 2,
                text: "not sent".into(),
                context: Vec::new(),
                images: Vec::new(),
                paused: true,
            },
        ];
        let streaming = acp_queue_card(&queue, true, UiLocale::En).to_string();
        assert!(streaming.contains("Queued messages (2)"), "{streaming}");
        assert!(streaming.contains("Queued · follow up"), "{streaming}");
        assert!(streaming.contains("Not sent · not sent"), "{streaming}");
        assert!(streaming.contains("acp_queue_stop_send:1"), "{streaming}");
        assert!(streaming.contains("Stop and send"), "{streaming}");
        assert!(streaming.contains("acp_queue_remove:1"), "{streaming}");
        assert!(streaming.contains("acp_queue_send:2"), "{streaming}");
        assert!(streaming.contains("Send now"), "{streaming}");

        let idle = acp_queue_card(&queue, false, UiLocale::En).to_string();
        assert!(idle.contains("acp_queue_send:1"), "{idle}");
        assert!(!idle.contains("acp_queue_stop_send:1"), "{idle}");

        set_acp_view(Some(AcpView {
            commands: vec![crate::acp::AcpCommand {
                name: "review".into(),
                description: "Review".into(),
                input_hint: None,
            }],
            ..Default::default()
        }));
        let mut session = sample_session();
        session.streaming = true;
        let mut opts = base_opts("ACP · Mock", UiLocale::En);
        opts.agent_mode = true;
        opts.acp_queue = &queue;
        let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
        assert!(text.contains("Queue a follow-up"), "{text}");
        assert!(text.contains("\"id\":\"acp_queue_card\""), "{text}");
        assert!(text.contains("acp_queue_stop_send:1"), "{text}");
        assert!(text.contains("\"id\":\"send\""), "{text}");
        assert!(text.contains("\"id\":\"stop\""), "{text}");
        set_acp_view(None);
    }

    #[test]
    fn renders_acp_subagent_cards_and_expanded_log() {
        let mut sub = AcpSubagent {
            session_id: "child-1".into(),
            title: Some("Research helper".into()),
            description: Some("Inspects repository".into()),
            status: "in_progress".into(),
            error: None,
            can_cancel: true,
            entries: Vec::new(),
        };
        sub.push_message(Some("m1".into()), "Inspecting files.");
        sub.push_thought(Some("t1".into()), "Looking for entry points.");
        sub.push_tool(&crate::acp::ToolReport {
            id: "tool-1".into(),
            title: Some("Read repository".into()),
            status: Some("completed".into()),
            ..Default::default()
        });
        sub.push_directed("a1", "Found 3 files.", false, true);
        let subs = vec![sub];
        let session = sample_session();
        let mut opts = base_opts("ACP · Mock", UiLocale::En);
        opts.agent_mode = true;
        opts.acp_subagents = &subs;
        opts.acp_subagent_open = Some(0);
        let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
        assert!(text.contains("\"id\":\"acp_subagents_card\""), "{text}");
        assert!(text.contains("\"id\":\"acp_subagent:0\""), "{text}");
        assert!(text.contains("Research helper"), "{text}");
        assert!(text.contains("Running"), "{text}");
        assert!(text.contains("acp_subagent_stop:0"), "{text}");
        assert!(text.contains("acp_subagent_toggle:0"), "{text}");
        assert!(text.contains("Hide"), "{text}");
        assert!(text.contains("Inspecting files."), "{text}");
        assert!(text.contains("Looking for entry points."), "{text}");
        assert!(text.contains("Read repository · completed"), "{text}");
        assert!(text.contains("Found 3 files."), "{text}");

        let mut done = subs.clone();
        done[0].status = "cancelled".into();
        done[0].can_cancel = false;
        done[0].error = Some("stopped by user".into());
        opts.acp_subagents = &done;
        opts.acp_subagent_open = None;
        let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
        assert!(text.contains("Cancelled"), "{text}");
        assert!(text.contains("stopped by user"), "{text}");
        assert!(!text.contains("acp_subagent_stop:0"), "{text}");
        assert!(text.contains("View"), "{text}");
    }

    #[test]
    fn renders_winc_image_previews_and_drop_targets() {
        fn count_type(value: &Value, kind: &str) -> usize {
            match value {
                Value::Array(items) => items.iter().map(|item| count_type(item, kind)).sum(),
                Value::Object(map) => {
                    let own = usize::from(map.get("type").and_then(Value::as_str) == Some(kind));
                    own + map
                        .get("children")
                        .map(|children| count_type(children, kind))
                        .unwrap_or(0)
                }
                _ => 0,
            }
        }

        let dir = std::env::temp_dir().join(format!("winc_page_img_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("shot.png");
        std::fs::write(&path, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
        let att = ImageAttachment::from_path(&path).unwrap();

        let mut session = sample_session();
        session.current_mut().messages[0].images.push(att.clone());
        session.attached_images.push(att.clone());
        set_image_previews(true);
        let opts = base_opts("model", UiLocale::En);
        let nodes = build_nodes(&session, &opts);
        let root = &nodes[0];
        let image_nodes: Vec<&Value> = {
            fn collect<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
                match v {
                    Value::Array(items) => items.iter().for_each(|i| collect(i, out)),
                    Value::Object(map) => {
                        if map.get("type").and_then(Value::as_str) == Some("image") {
                            out.push(v);
                        }
                        if let Some(children) = map.get("children") {
                            collect(children, out);
                        }
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            collect(root, &mut out);
            out
        };
        assert_eq!(image_nodes.len(), 2, "{root}");
        assert_eq!(image_nodes[0]["key"], att.winc_key().unwrap());
        assert_eq!(image_nodes[0]["height"], 96);
        assert_eq!(count_type(root, "input"), 1);
        assert!(find_by_id(root, "input").unwrap()["images"] == true);
        assert_eq!(find_by_id(root, CHAT_ROOT_ID).unwrap()["drop"], true);
        assert_eq!(find_by_id(root, "composer_box").unwrap()["drop"], true);

        set_image_previews(false);
        let disabled = build_nodes(&session, &opts);
        assert_eq!(count_type(&disabled[0], "image"), 0);
        assert!(find_by_id(&disabled[0], "input").unwrap().get("images").is_none());
        let _ = std::fs::remove_dir_all(&dir);

        fn find_by_id<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
            match v {
                Value::Array(items) => items.iter().find_map(|item| find_by_id(item, id)),
                Value::Object(map) => {
                    if map.get("id").and_then(Value::as_str) == Some(id) {
                        return Some(v);
                    }
                    map.get("children").and_then(|c| find_by_id(c, id))
                }
                _ => None,
            }
        }
    }

    #[test]
    fn concise_chat_hides_thoughts_tool_calls_and_results() {
        let mut session = sample_session();
        session.current_mut().messages.push(ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "call-hidden".into(),
                name: "hidden tool name".into(),
                arguments: "{}".into(),
            }],
        ));
        session
            .current_mut()
            .messages
            .push(ChatMessage::tool_result("call-hidden", "hidden tool result"));
        session
            .current_mut()
            .messages
            .push(ChatMessage::new("assistant", "Visible assistant answer."));
        set_acp_view(Some(AcpView {
            thought: "secret thought text".into(),
            ..Default::default()
        }));
        let mut opts = base_opts("model", UiLocale::En);
        opts.agent_mode = true;
        opts.concise_chat = true;
        let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
        assert!(text.contains("Visible assistant answer."), "{text}");
        assert!(!text.contains("hidden tool name"), "{text}");
        assert!(!text.contains("hidden tool result"), "{text}");
        assert!(!text.contains("secret thought text"), "{text}");
        assert!(!text.contains("acp_thought"), "{text}");
        set_acp_view(None);
    }
}
