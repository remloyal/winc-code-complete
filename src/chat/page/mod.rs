//! Builds the Winc page node tree for the Chat/Agent panel and computes incremental
//! node updates while streaming. Pure functions — no I/O or RPC here.


mod acp;
mod chat;
mod commands;
mod agent_subagents;
mod composer;
mod delegation;
mod helpers;
mod history;
mod images;
mod models;
mod settings;
mod subagents;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;

use serde_json::{json, Value};

use crate::chat::cost::ModelPrice;
use crate::chat::panel_settings::{QuickModelChoice, ReasoningLevel, SettingsDraft};
use crate::chat::session::ChatSession;
use crate::chat::{
    AcpCompactionState, AcpOptionPickerState, AcpQueuedMessage, AcpSessionPickerState,
    AcpSubagent, ConnectionTest, EditedFile, ModelPickerState, TodoItem,
};
use crate::i18n::UiLocale;

use helpers::*;

pub use acp::{
    acp_agent_label, acp_command_bar, acp_option_list_node, acp_queue_card,
    acp_session_list_node, new_menu_items, NewMenuAction,
};
#[allow(unused_imports)]
pub use acp::NewMenuItem;
pub use chat::chat_root_node;
pub use commands::{
    mention_panel_node, slash_button_ids, slash_keys_active, slash_panel_node,
};
pub use composer::input_node as composer_input_node;
pub use delegation::{delegation_card, route_suggest_card};
#[allow(unused_imports)]
pub use history::format_relative_time;
pub use history::history_list_node;
pub(crate) use chat::format_duration_ms;
pub use models::{model_picker_list_node, model_picker_select_all_button};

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
    pub archived: bool,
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
    pub can_options: bool,
    pub can_archive: bool,
    pub can_providers: bool,
    pub can_auth_status: bool,
    pub can_logout: bool,
    pub can_quota: bool,
    pub showing_archived: bool,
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
    /// `connected` / `failed` / `disabled` / `not_connected`.
    pub status: String,
    pub detail: String,
    /// Exposed MCP tool names with their enabled state (default Agent).
    pub tool_names: Vec<(String, bool)>,
    /// True when the server is configured with OAuth 2.1.
    pub oauth: bool,
    /// True when a cached OAuth token exists for this server.
    pub authorized: bool,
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
    pub work_mode: crate::chat::WorkMode,
    /// Whether the work-mode picker menu is open above the composer.
    pub mode_menu_open: bool,
    /// Whether the active backend is ACP (only Chat and Agent modes are available).
    pub acp_backend: bool,
    /// Hide thoughts and tool calls in the main chat transcript.
    pub concise_chat: bool,
    pub pending_approval: Option<(&'a str, &'a str)>,
    /// Plan submitted through `exit_plan_mode` awaiting user approval in Plan mode.
    pub pending_plan_review: Option<&'a str>,
    /// Persistent goal shown in the Goal card.
    pub goal: Option<&'a crate::chat::session::GoalState>,
    /// Title of the active tab when closing it needs confirmation because work is running.
    pub tab_close_confirm: Option<&'a str>,
    pub edited_paths: &'a [EditedFile],
    pub settings_draft: Option<&'a SettingsDraft>,
    /// Active category tab in the in-page settings view.
    pub settings_tab: crate::chat::SettingsTab,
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
    /// Plugin-initiated delegated ACP tasks for the active tab.
    pub delegated_acp: &'a [crate::chat::DelegatedAcpTask],
    /// Pending routing suggestion/confirmation for the default agent.
    pub pending_route: Option<&'a crate::chat::PendingRoute>,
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
    /// Streaming model reasoning for the active default-agent/chat turn.
    pub stream_thought: &'a str,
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
    pub tool_details_open: &'a std::collections::HashSet<String>,
    pub mcp_browser: &'a crate::chat::mcp_browse::McpBrowserState,
    /// Default-agent subagent task cards for the active tab.
    pub agent_subagent_tasks: &'a [crate::chat::SubagentTask],
}


pub fn stream_markdown_node(source: &str) -> Value {
    markdown(STREAM_NODE_ID, source)
}

fn tab_close_confirm_card(title: &str, locale: UiLocale) -> Value {
    let clipped = clip_chars(title, 40);
    let (heading, body, confirm_label, cancel_label, confirm_tip, cancel_tip) = match locale {
        UiLocale::En => (
            "Close session tab?",
            format!(
                "“{clipped}” is still running. Closing it stops the active agent, queued messages and subagents."
            ),
            "Close tab",
            "Keep open",
            "Close the tab and discard running work",
            "Keep the session tab open",
        ),
        UiLocale::Zh => (
            "关闭会话标签页？",
            format!("“{clipped}” 仍在运行。关闭会停止当前 Agent、排队消息和子代理。"),
            "关闭标签页",
            "保留",
            "关闭标签页并丢弃正在运行的任务",
            "保留会话标签页",
        ),
    };
    json!({
        "type": "box",
        "id": "tab_close_card",
        "style": "card",
        "gap": 8,
        "children": [
            {
                "type": "text",
                "spans": [
                    { "text": heading, "bold": true },
                    { "text": format!(" {body}") }
                ]
            },
            {
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button("tab_close_confirm", confirm_label, true, false, false, confirm_tip),
                    button("tab_close_cancel", cancel_label, false, true, false, cancel_tip)
                ]
            }
        ]
    })
}


pub fn build_nodes(session: &ChatSession, opts: &ChatViewOptions) -> Vec<Value> {
    let head = build_header(session, opts);
    let body = if opts.settings_mode {
        settings::build_settings(opts, session)
    } else if opts.history_mode {
        history::build_history(session, opts.locale)
    } else {
        chat::build_chat(
            session,
            opts.locale,
            opts.work_mode,
            opts.concise_chat,
            opts.pending_approval,
            opts.pending_plan_review,
            opts.goal,
            opts.edited_paths,
            opts.todo_items,
            opts.acp_compaction,
            opts.background_terminals,
            opts.background_terminal_exits,
            opts.acp_subagents,
            opts.acp_subagent_open,
            opts.model_label,
            opts.pricing_overrides,
            opts.tool_details_open,
            opts.stream_thought,
        )
    };
    let mut children = vec![head];
    if let Some(title) = opts.tab_close_confirm {
        children.push(tab_close_confirm_card(title, opts.locale));
    }
    children.push(body);
    if !opts.settings_mode {
        children.push(composer::build_bottom(session, opts));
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

