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
            cache_write_tokens: 0,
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
            cache_write_tokens: 0,
        prompt_tokens: 10,
        completion_tokens: 4,
        ..TokenUsage::default()
    });
    let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::En))).unwrap();
    assert!(text.contains("Tokens: 10 in / 4 out"), "{text}");
    assert!(!text.contains("cache 0 hit"), "{text}");

    // Cache writes append a write bucket to the cache summary.
    s.current_mut().messages.last_mut().unwrap().usage = Some(TokenUsage {
        cache_write_tokens: 12,
        prompt_tokens: 34,
        completion_tokens: 9,
        cache_hit_tokens: 16,
        cache_miss_tokens: 18,
    });
    let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::En))).unwrap();
    assert!(
        text.contains("Tokens: 34 in / 9 out · cache 16 hit / 18 miss / 12 write"),
        "{text}"
    );
    let text = serde_json::to_string(&build_nodes(&s, &base_opts("m", UiLocale::Zh))).unwrap();
    assert!(
        text.contains("Token：输入 34 / 输出 9 · 缓存命中 16 / 未命中 18 / 写入 12"),
        "{text}"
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
    // Concise mode keeps a compact tool row + Details toggle, with result body collapsed.
    assert!(text.contains("hidden tool name"), "{text}");
    assert!(text.contains("tool_detail:"), "{text}");
    assert!(!text.contains("hidden tool result"), "{text}");
    assert!(!text.contains("secret thought text"), "{text}");
    assert!(!text.contains("acp_thought"), "{text}");
    set_acp_view(None);
}

#[test]
fn tool_call_details_expand_on_demand_with_args_and_result() {
    let mut session = sample_session();
    session.current_mut().messages.push(ChatMessage::assistant_tool_calls(
        "",
        vec![
            ToolCall {
                id: "call_a".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"src/main.rs"}"#.into(),
            },
            ToolCall {
                id: "call_b".into(),
                name: "delete_file".into(),
                arguments: r#"{"path":"old.txt"}"#.into(),
            },
        ],
    ));
    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("call_a", "file content body 12345"));
    let conv_id = session.current().id;
    // Messages: [0] user, [1] assistant, so assistant index is 1.
    let msg_idx = session
        .current()
        .messages
        .iter()
        .position(|m| !m.tool_calls.is_empty())
        .unwrap();
    let key0 = format!("{conv_id}:{msg_idx}:0");
    let key1 = format!("{conv_id}:{msg_idx}:1");

    let mut opts = base_opts("m", UiLocale::En);
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(collapsed.contains(&format!("tool_detail:{key0}")), "{collapsed}");
    assert!(collapsed.contains(&format!("tool_detail:{key1}")), "{collapsed}");
    assert!(!collapsed.contains("Arguments"), "{collapsed}");
    assert!(
        !collapsed.contains("\\\"path\\\": \\\"src/main.rs\\\""),
        "{collapsed}"
    );
    assert!(!collapsed.contains("Running…"), "{collapsed}");
    // Non-concise mode still shows the standalone tool result card once.
    assert_eq!(collapsed.matches("file content body 12345").count(), 1, "{collapsed}");

    // In concise mode the result body is hidden until the detail box is expanded.
    opts.concise_chat = true;
    let concise_collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(concise_collapsed.contains(&format!("tool_detail:{key0}")), "{concise_collapsed}");
    assert!(!concise_collapsed.contains("Arguments"), "{concise_collapsed}");
    assert!(!concise_collapsed.contains("file content body 12345"), "{concise_collapsed}");
    assert!(!concise_collapsed.contains("Running…"), "{concise_collapsed}");

    let open = std::collections::HashSet::from([key0.clone()]);
    opts.tool_details_open = &open;
    let expanded = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(expanded.contains("Arguments"), "{expanded}");
    assert!(
        expanded.contains("\\\"path\\\": \\\"src/main.rs\\\""),
        "{expanded}"
    );
    assert!(expanded.contains("file content body 12345"), "{expanded}");
    assert!(expanded.contains("Result"), "{expanded}");
    assert!(expanded.contains("Hide"), "{expanded}");
    // Second call is still collapsed and running (no result recorded).
    assert_eq!(expanded.matches("\"Arguments\"").count(), 1, "{expanded}");
    assert!(!expanded.contains("Running…"), "{expanded}");

    let both_open = std::collections::HashSet::from([key0, key1]);
    opts.tool_details_open = &both_open;
    let both = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(both.contains("Running…"), "{both}");

    // Large payloads are chunked under the 2000-char text node limit and truncated cleanly.
    let big = "x".repeat(40_000);
    session.current_mut().messages.push(ChatMessage::tool_result("call_b", &big));
    let text_with_big = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(text_with_big.contains("truncated"), "{text_with_big}");
    let node: serde_json::Value = serde_json::from_str(&text_with_big).unwrap();
    fn assert_text_limits(v: &serde_json::Value) {
        if v.get("type").and_then(|t| t.as_str()) == Some("text") {
            if let Some(s) = v.get("text").and_then(|t| t.as_str()) {
                assert!(s.chars().count() <= 2000, "text node too long: {}", s.len());
            }
        }
        if let Some(arr) = v.get("children").and_then(|c| c.as_array()) {
            for child in arr {
                assert_text_limits(child);
            }
        }
    }
    assert_text_limits(&node);
}

#[test]
fn review_card_renders_deleted_and_moved_with_file_undo_only() {
    let deleted = crate::chat::EditedFile::deleted(
        "C:/repo/a.txt".into(),
        "a.txt".into(),
        "old a\n".into(),
    );
    let moved = crate::chat::EditedFile::moved(
        "C:/repo/old_b.txt".into(),
        "old_b.txt".into(),
        "old b\n".into(),
        "C:/repo/new_b.txt".into(),
        "new_b.txt".into(),
        None,
        "old b\n".into(),
    );
    let modified = crate::chat::EditedFile::new(
        "C:/repo/m.rs".into(),
        "m.rs".into(),
        Some("fn a() {}\n".into()),
        "fn a() {}\nfn b() {}\n".into(),
    );
    let edited = vec![deleted, moved, modified];
    let mut opts = base_opts("m", UiLocale::En);
    opts.agent_mode = true;
    opts.edited_paths = &edited;
    let text = serde_json::to_string(&build_nodes(&sample_session(), &opts)).unwrap();
    assert!(text.contains("Deleted · a.txt"), "{text}");
    assert!(text.contains("Moved old_b.txt -&gt; new_b.txt") || text.contains("Moved old_b.txt -> new_b.txt"), "{text}");
    for i in 0..3 {
        assert!(text.contains(&format!("edit_undo_file:{i}")), "{text}");
        assert!(text.contains(&format!("diff:{i}")), "{text}");
    }
    // Only the Modified entry (index 2) gets hunk undo/redo buttons.
    assert!(!text.contains("undohunk:0:"), "{text}");
    assert!(!text.contains("undohunk:1:"), "{text}");
    assert!(text.contains("undohunk:2:0"), "{text}");
    assert!(text.contains("agent_keep"), "{text}");
    assert!(text.contains("agent_reject"), "{text}");

    opts.locale = UiLocale::Zh;
    let zh = serde_json::to_string(&build_nodes(&sample_session(), &opts)).unwrap();
    assert!(zh.contains("已删除"), "{zh}");
    assert!(zh.contains("edit_undo_file:0"), "{zh}");
}
