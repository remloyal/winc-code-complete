use super::*;
use crate::chat::session::ChatMessage;
use crate::chat::WorkMode;

mod tests_acp;
mod tests_chat;
mod tests_images;
mod tests_settings;
mod tests_subagents;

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
        work_mode: WorkMode::Chat,
        mode_menu_open: false,
        acp_backend: false,
        concise_chat: false,
        pending_approval: None,
        pending_plan_review: None,
        goal: None,
        tab_close_confirm: None,
        edited_paths: &[],
        settings_draft: None,
        settings_tab: crate::chat::SettingsTab::Model,
        session_tabs: &[],
        log_path: None,
        log_text: None,
        model_picker: None,
        acp_option_picker: None,
        acp_session_picker: None,
        acp_queue: &[],
        acp_subagents: &[],
        acp_subagent_open: None,
        delegated_acp: &[],
        pending_route: None,
        has_overrides: false,
        api_key_present: false,
        approval_policy: Some("ask"),
        quick_models: &[],
        quick_model_index: 0,
        reasoning_levels: &[],
        reasoning_effort: None,
        stream_thought: "",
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
        tool_details_open: Box::leak(Box::new(std::collections::HashSet::new())),
        mcp_browser: Box::leak(Box::new(crate::chat::mcp_browse::McpBrowserState::default())),
        agent_subagent_tasks: &[],
    }
}
