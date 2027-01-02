use super::*;

use crate::autocomplete::generate::TokenUsage;
use crate::chat::session::{ChatMessage, ContextItem, ToolCall};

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
fn in_conversation_search_filters_messages_and_renders_input() {
    let path = std::env::temp_dir().join(format!(
        "winc_complete_page_search_{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let mut s = ChatSession::load(path.clone());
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
    let _ = std::fs::remove_file(&path);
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
