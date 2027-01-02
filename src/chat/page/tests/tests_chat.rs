use super::*;

use crate::autocomplete::generate::TokenUsage;
use crate::chat::session::{ChatMessage, ContextItem, GoalPhase, GoalState, ToolCall};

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
    opts.work_mode = WorkMode::Agent;
    opts.pending_approval = Some(("edit src/a.rs", "{\n  \"path\": \"src/a.rs\"\n}"));
    opts.edited_paths = &edited;
    opts.approval_policy = None;
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("Mode: Agent"), "text: {text}");
    assert!(text.contains("edited 1 file"), "{text}");
    assert!(text.contains("tool_group:"), "{text}");
    assert!(!text.contains("edit_file"), "collapsed group hides calls: {text}");
    assert!(!text.contains("Edited src/a.rs"), "paired result is folded: {text}");
    assert!(text.contains("tool_allow"));
    assert!(text.contains("tool_allow_all"));
    assert!(text.contains("tool_deny"));
    assert!(text.contains("agent_keep"));
    assert!(text.contains("agent_reject"));
    assert!(text.contains("diff:0"));
    assert!(text.contains("undohunk:0:0"));
    assert!(text.contains("Undo hunk"));

    // Expanding the group and then the tool card reveals args and the folded result.
    let conv_id = s.current().id;
    let msg_idx = s
        .current()
        .messages
        .iter()
        .position(|m| !m.tool_calls.is_empty())
        .unwrap();
    let group_key = format!("{conv_id}:{msg_idx}:group");
    let detail_key = format!("{conv_id}:{msg_idx}:0");
    let group_open = std::collections::HashSet::from([group_key]);
    opts.tool_details_open = &group_open;
    let expanded_group = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(expanded_group.contains("edit_file"), "{expanded_group}");
    assert!(expanded_group.contains(&format!("tool_detail:{detail_key}")), "{expanded_group}");
    assert!(expanded_group.contains("Show"), "{expanded_group}");
    assert!(!expanded_group.contains("Edited src/a.rs"), "{expanded_group}");
    let both_open = std::collections::HashSet::from([detail_key, format!("{conv_id}:{msg_idx}:group")]);
    opts.tool_details_open = &both_open;
    let expanded_detail = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(expanded_detail.contains("Edited src/a.rs"), "{expanded_detail}");
    assert!(expanded_detail.contains("result"), "{expanded_detail}");

    let mut reverted = edited.clone();
    reverted[0].hunks[0].active = false;
    let mut opts = base_opts("deepseek/deepseek-chat", UiLocale::En);
    opts.work_mode = WorkMode::Agent;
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
    session.current_mut().messages.last_mut().unwrap().thought =
        "secret persisted thought".into();
    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("call-hidden", "hidden tool result"));
    let mut visible = ChatMessage::new("assistant", "Visible assistant answer.");
    visible.thought = "secret final thought".into();
    session.current_mut().messages.push(visible);
    set_acp_view(Some(AcpView {
        thought: "secret thought text".into(),
        ..Default::default()
    }));
    let mut opts = base_opts("model", UiLocale::En);
    opts.work_mode = WorkMode::Agent;
    opts.concise_chat = true;
    let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(text.contains("Visible assistant answer."), "{text}");
    // Concise mode keeps a compact tool row + Details toggle, with result body collapsed.
    assert!(text.contains("hidden tool name"), "{text}");
    assert!(text.contains("tool_detail:"), "{text}");
    assert!(!text.contains("hidden tool result"), "{text}");
    assert!(!text.contains("secret thought text"), "{text}");
    assert!(!text.contains("secret persisted thought"), "{text}");
    assert!(!text.contains("secret final thought"), "{text}");
    assert!(!text.contains("thought_head:"), "{text}");
    assert!(!text.contains("acp_thought"), "{text}");
    set_acp_view(None);
}

#[test]
fn persisted_thought_is_collapsible_with_header_ids() {
    let mut session = sample_session();
    let thought = format!("first thought line\n{}", "long reasoning ".repeat(30));
    session.current_mut().messages.last_mut().unwrap().thought = thought.clone();
    let conv_id = session.current().id;
    let msg_idx = session.current().messages.len() - 1;
    let key = format!("{conv_id}:{msg_idx}");
    let mut opts = base_opts("m", UiLocale::En);
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(
        collapsed.contains(&format!("\"id\":\"thought_head:{key}\"")),
        "{collapsed}"
    );
    assert!(collapsed.contains(&format!("thought_toggle:{key}")), "{collapsed}");
    assert!(collapsed.contains("Thought"), "{collapsed}");
    assert!(collapsed.contains("first thought line long reasoning"), "{collapsed}");
    assert!(
        !collapsed.contains(&"long reasoning ".repeat(30)),
        "preview should be clipped: {collapsed}"
    );
    assert!(!collapsed.contains("first thought line\\n"), "{collapsed}");

    let open_keys = std::collections::HashSet::from([format!("thought:{key}")]);
    opts.tool_details_open = &open_keys;
    let expanded = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(
        expanded.contains(&format!("\"id\":\"thought_head:{key}\"")),
        "{expanded}"
    );
    assert!(expanded.contains("first thought line\\nlong reasoning"), "{expanded}");
    assert!(expanded.contains("\"maxHeight\":240"), "{expanded}");
    assert!(expanded.contains("Hide"), "{expanded}");

    opts.locale = UiLocale::Zh;
    let closed_keys = std::collections::HashSet::new();
    opts.tool_details_open = &closed_keys;
    let zh = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(zh.contains("思考"), "{zh}");
    assert!(zh.contains("展开"), "{zh}");
    assert!(zh.contains(&format!("thought_head:{key}")), "{zh}");

    // A tool-only assistant message (no content) still shows its persisted thought.
    let mut tool_only = ChatMessage::assistant_tool_calls(
        "",
        vec![ToolCall {
            id: "call_t".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"src/main.rs"}"#.into(),
        }],
    );
    tool_only.thought = "plan before tools".into();
    session.current_mut().messages.push(tool_only);
    let idx = session.current().messages.len() - 1;
    let mut opts = base_opts("m", UiLocale::En);
    opts.work_mode = WorkMode::Agent;
    let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(
        text.contains(&format!("thought_head:{conv_id}:{idx}")),
        "{text}"
    );
    assert!(text.contains("plan before tools"), "{text}");
}

#[test]
fn expanded_thought_shows_long_reasoning_beyond_old_limits() {
    let mut session = sample_session();
    let tail = "THOUGHT_TAIL_MARKER";
    let long = format!("start {} {tail}", "word ".repeat(15_000));
    assert!(long.len() > 64_000);
    session.current_mut().messages.last_mut().unwrap().thought = long;
    let conv_id = session.current().id;
    let idx = session.current().messages.len() - 1;
    let open_keys = std::collections::HashSet::from([format!("thought:{conv_id}:{idx}")]);
    let mut opts = base_opts("m", UiLocale::En);
    opts.tool_details_open = &open_keys;
    let expanded = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(expanded.contains(tail), "long thought tail should be rendered");
    assert!(expanded.contains("\"maxHeight\":240"), "{expanded}");
    assert!(!expanded.contains("(truncated)"), "within safety bound should be complete");
}

#[test]
fn streaming_thought_is_rendered_only_when_present() {
    set_acp_view(None);
    let session = sample_session();
    let mut opts = base_opts("m", UiLocale::En);
    opts.work_mode = WorkMode::Agent;
    let empty = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(!empty.contains("stream_thought"), "{empty}");
    assert!(!empty.contains("Thinking…"), "{empty}");

    let thought = format!("live thinking\n{}", "step ".repeat(40));
    opts.stream_thought = &thought;
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(collapsed.contains("\"id\":\"stream_thought\""), "{collapsed}");
    assert!(collapsed.contains("stream_thought_toggle"), "{collapsed}");
    assert!(collapsed.contains("Thinking…"), "{collapsed}");
    assert!(collapsed.contains("live thinking step step"), "{collapsed}");
    assert!(!collapsed.contains("live thinking\\nstep"), "{collapsed}");

    let open = std::collections::HashSet::from(["stream_thought".to_owned()]);
    opts.tool_details_open = &open;
    let expanded = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(expanded.contains("live thinking\\nstep step"), "{expanded}");
    assert!(expanded.contains("\"maxHeight\":260"), "{expanded}");
    assert!(expanded.contains("Hide"), "{expanded}");

    opts.concise_chat = true;
    let concise = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(!concise.contains("stream_thought"), "{concise}");
}

#[test]
fn formats_duration_ms_with_english_and_chinese_labels() {
    for (ms, en, zh) in [
        (999, "1s", "1 秒"),
        (1000, "1s", "1 秒"),
        (1500, "2s", "2 秒"),
        (1_001, "2s", "2 秒"),
        (12_000, "12s", "12 秒"),
        (61_000, "1m 1s", "1 分 1 秒"),
        (83_000, "1m 23s", "1 分 23 秒"),
        (3_661_000, "1h 1m", "1 小时 1 分"),
        (3_720_000, "1h 2m", "1 小时 2 分"),
    ] {
        assert_eq!(format_duration_ms(ms, UiLocale::En), en, "en {ms}");
        assert_eq!(format_duration_ms(ms, UiLocale::Zh), zh, "zh {ms}");
    }
}

#[test]
fn shows_message_work_duration_and_tool_group_duration() {
    let mut session = sample_session();
    session.current_mut().messages.last_mut().unwrap().duration_ms = Some(12_000);
    let mut opts = base_opts("m", UiLocale::En);
    let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(text.contains("Worked 12s"), "{text}");
    opts.locale = UiLocale::Zh;
    let zh = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(zh.contains("已工作 12 秒"), "{zh}");

    let mut plain = sample_session();
    plain.current_mut().messages.last_mut().unwrap().duration_ms = None;
    let plain_text =
        serde_json::to_string(&build_nodes(&plain, &base_opts("m", UiLocale::En))).unwrap();
    assert!(!plain_text.contains("Worked"), "{plain_text}");

    let make_batch = |duration_ms: Option<u64>| {
        let mut session = sample_session();
        let mut batch = ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "call_d".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"src/main.rs"}"#.into(),
            }],
        );
        batch.duration_ms = duration_ms;
        session.current_mut().messages.push(batch);
        session
            .current_mut()
            .messages
            .push(ChatMessage::tool_result("call_d", "body"));
        session
    };
    let with_duration = make_batch(Some(12_000));
    let en = serde_json::to_string(&build_nodes(
        &with_duration,
        &base_opts("m", UiLocale::En),
    ))
    .unwrap();
    assert!(en.contains("read 1 · 12s"), "{en}");
    assert!(!en.contains("Worked"), "{en}");
    let zh = serde_json::to_string(&build_nodes(
        &with_duration,
        &base_opts("m", UiLocale::Zh),
    ))
    .unwrap();
    assert!(zh.contains("已查阅 1 项 · 12 秒"), "{zh}");

    let no_duration = make_batch(None);
    let en = serde_json::to_string(&build_nodes(
        &no_duration,
        &base_opts("m", UiLocale::En),
    ))
    .unwrap();
    assert!(en.contains("read 1"), "{en}");
    assert!(!en.contains(" · 12s"), "{en}");
}

#[test]
fn tool_cards_expose_reveal_header_ids() {
    let mut session = sample_session();
    session.current_mut().messages.push(ChatMessage::assistant_tool_calls(
        "",
        vec![ToolCall {
            id: "call_h".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"a.rs"}"#.into(),
        }],
    ));
    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("call_h", "body"));
    let conv_id = session.current().id;
    let msg_idx = session
        .current()
        .messages
        .iter()
        .position(|m| !m.tool_calls.is_empty())
        .unwrap();
    let group_key = format!("{conv_id}:{msg_idx}:group");
    let detail_key = format!("{conv_id}:{msg_idx}:0");
    let mut opts = base_opts("m", UiLocale::En);
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(
        collapsed.contains(&format!("\"id\":\"tool_group_head:{group_key}\"")),
        "{collapsed}"
    );
    assert!(!collapsed.contains(&format!("tool_head:{detail_key}")), "{collapsed}");

    let open_group = std::collections::HashSet::from([group_key]);
    opts.tool_details_open = &open_group;
    let opened = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(
        opened.contains(&format!("\"id\":\"tool_head:{detail_key}\"")),
        "{opened}"
    );

    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("missing_call", "orphan body"));
    let idx = session.current().messages.len() - 1;
    let result_key = format!("{conv_id}:{idx}:result");
    let empty = std::collections::HashSet::new();
    opts.tool_details_open = &empty;
    let orphan = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(
        orphan.contains(&format!("\"id\":\"tool_result_head:{result_key}\"")),
        "{orphan}"
    );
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
    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("call_b", "small result"));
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
    let group_key = format!("{conv_id}:{msg_idx}:group");
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(collapsed.contains("read 1 · edited 1 file"), "{collapsed}");
    assert!(collapsed.contains(&format!("tool_group:{group_key}")), "{collapsed}");
    assert!(!collapsed.contains(&format!("tool_detail:{key0}")), "{collapsed}");
    assert!(!collapsed.contains("Arguments"), "{collapsed}");
    assert!(
        !collapsed.contains("\\\"path\\\": \\\"src/main.rs\\\""),
        "{collapsed}"
    );
    assert!(!collapsed.contains("Running…"), "{collapsed}");
    assert!(!collapsed.contains("file content body 12345"), "{collapsed}");

    // Expanding the group shows compact tool rows; result bodies stay folded in Details.
    let group_open = std::collections::HashSet::from([group_key.clone()]);
    opts.tool_details_open = &group_open;
    let opened_group = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(opened_group.contains(&format!("tool_detail:{key0}")), "{opened_group}");
    assert!(opened_group.contains(&format!("tool_detail:{key1}")), "{opened_group}");
    assert!(!opened_group.contains("Arguments"), "{opened_group}");
    assert!(!opened_group.contains("file content body 12345"), "{opened_group}");

    // In concise mode the result body is hidden until the detail box is expanded.
    opts.concise_chat = true;
    let empty_open = std::collections::HashSet::new();
    opts.tool_details_open = &empty_open;
    let concise_collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(concise_collapsed.contains(&format!("tool_detail:{key0}")), "{concise_collapsed}");
    assert!(!concise_collapsed.contains("Arguments"), "{concise_collapsed}");
    assert!(!concise_collapsed.contains("file content body 12345"), "{concise_collapsed}");
    assert!(!concise_collapsed.contains("Running…"), "{concise_collapsed}");

    opts.concise_chat = false;
    let open = std::collections::HashSet::from([group_key.clone(), key0.clone()]);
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
    assert!(
        expanded.contains("\"maxHeight\":360"),
        "expanded details scroll inside a bounded box: {expanded}"
    );
    // Second call stays collapsed until its own Details button is expanded.
    assert_eq!(expanded.matches("\"Arguments\"").count(), 1, "{expanded}");
    assert!(!expanded.contains("small result"), "{expanded}");
    assert!(!expanded.contains("Running…"), "{expanded}");

    let both_open = std::collections::HashSet::from([group_key, key0, key1]);
    opts.tool_details_open = &both_open;
    let both = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert_eq!(both.matches("\"Arguments\"").count(), 2, "{both}");
    assert!(both.contains("small result"), "{both}");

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
fn pending_tool_batch_auto_expands_until_results_arrive() {
    let mut session = sample_session();
    session.current_mut().messages.push(ChatMessage::assistant_tool_calls(
        "",
        vec![ToolCall {
            id: "pending_call".into(),
            name: "run_command".into(),
            arguments: r#"{"command":"echo hi"}"#.into(),
        }],
    ));
    let conv_id = session.current().id;
    let msg_idx = session.current().messages.len() - 1;
    let key = format!("{conv_id}:{msg_idx}:0");
    let mut opts = base_opts("m", UiLocale::En);
    let pending = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(pending.contains("ran 1 command"), "{pending}");
    assert!(pending.contains(&format!("tool_detail:{key}")), "{pending}");

    let open = std::collections::HashSet::from([key.clone()]);
    opts.tool_details_open = &open;
    let detail = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(detail.contains("Running…"), "{detail}");

    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("pending_call", "done result"));
    let empty_open = std::collections::HashSet::new();
    opts.tool_details_open = &empty_open;
    let done = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(!done.contains(&format!("tool_detail:{key}")), "{done}");
    assert!(!done.contains("done result"), "{done}");
    assert!(done.contains("tool_group:"), "{done}");
}

#[test]
fn orphan_tool_results_collapse_and_search_reveals_them() {
    let mut session = sample_session();
    session
        .current_mut()
        .messages
        .push(ChatMessage::tool_result("missing_call", "orphan result body"));
    let conv_id = session.current().id;
    let msg_idx = session.current().messages.len() - 1;
    let result_key = format!("{conv_id}:{msg_idx}:result");
    let mut opts = base_opts("m", UiLocale::En);
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(collapsed.contains(&format!("tool_result:{result_key}")), "{collapsed}");
    assert!(collapsed.contains("result"), "{collapsed}");
    assert!(!collapsed.contains("orphan result body"), "{collapsed}");

    let open = std::collections::HashSet::from([result_key]);
    opts.tool_details_open = &open;
    let expanded = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(expanded.contains("orphan result body"), "{expanded}");

    let none_open = std::collections::HashSet::new();
    opts.tool_details_open = &none_open;
    set_chat_search(true, "orphan");
    let searched = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(searched.contains("orphan result body"), "{searched}");
    set_chat_search(false, "");
}

#[test]
fn acp_thought_is_collapsed_with_single_line_preview_and_expands() {
    let thought = format!("first line\n{}", "detailed reasoning ".repeat(30));
    set_acp_view(Some(AcpView {
        thought: thought.clone(),
        ..Default::default()
    }));
    let mut session = sample_session();
    session.streaming = true;
    let mut opts = base_opts("model", UiLocale::En);

    opts.work_mode = WorkMode::Agent;
    let collapsed = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(collapsed.contains("\"id\":\"acp_thought\""), "{collapsed}");
    assert!(collapsed.contains("acp_thought_toggle"), "{collapsed}");
    assert!(collapsed.contains("first line detailed reasoning"), "{collapsed}");
    assert!(
        !collapsed.contains(&"detailed reasoning ".repeat(6)),
        "preview should be clipped to one short line: {collapsed}"
    );

    let open = std::collections::HashSet::from(["acp_thought".to_owned()]);
    opts.tool_details_open = &open;
    let expanded = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(expanded.contains("first line\\ndetailed reasoning"), "{expanded}");
    assert!(expanded.contains("Hide"), "{expanded}");
    assert!(
        expanded.contains("\"maxHeight\":260"),
        "expanded thought scrolls under its header: {expanded}"
    );
    set_acp_view(None);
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
    opts.work_mode = WorkMode::Agent;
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

#[test]
fn renders_four_work_modes_with_menu_tooltip_and_picker() {
    fn find_node<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
        if value.get("id").and_then(Value::as_str) == Some(id) {
            return Some(value);
        }
        match value {
            Value::Object(map) => map.values().find_map(|child| find_node(child, id)),
            Value::Array(items) => items.iter().find_map(|child| find_node(child, id)),
            _ => None,
        }
    }

    let session = sample_session();
    for (mode, label, primary) in [
        (WorkMode::Chat, "Mode: Chat", false),
        (WorkMode::Agent, "Mode: Agent", false),
        (WorkMode::Plan, "Mode: Plan", false),
        (WorkMode::Goal, "Mode: Goal", false),
    ] {
        let mut opts = base_opts("mock/m", UiLocale::En);
        opts.work_mode = mode;
        let nodes = build_nodes(&session, &opts);
        let text = serde_json::to_string(&nodes).unwrap();
        assert!(text.contains(&format!("\"text\":\"{label}\"")), "missing {label}: {text}");
        assert!(!text.contains("\"id\":\"mode_menu\""), "menu should start closed: {text}");
        let button = find_node(&nodes[0], "mode").expect("mode button");
        assert_eq!(button["primary"], json!(primary), "mode {mode:?}: {button}");
        assert_eq!(button["disabled"], json!(false), "mode {mode:?}: {button}");
        let tip = button["tooltip"].as_str().unwrap_or("");
        assert!(tip.contains("Choose work mode: Chat, Agent, Plan or Goal"), "{tip}");
        assert!(
            tip.contains("Plan: read-only exploration and a plan for approval before editing"),
            "{tip}"
        );
        assert!(tip.contains("Goal: goal-driven agent workflow"), "{tip}");
    }
    let mut zh_opts = base_opts("mock/m", UiLocale::Zh);
    zh_opts.work_mode = WorkMode::Goal;
    let zh = serde_json::to_string(&build_nodes(&session, &zh_opts)).unwrap();
    assert!(zh.contains("\"text\":\"模式：Goal\""), "{zh}");
    assert!(zh.contains("选择工作模式：Chat、Agent、Plan 或 Goal"), "{zh}");

    let mut open_opts = base_opts("mock/m", UiLocale::En);
    open_opts.work_mode = WorkMode::Plan;
    open_opts.mode_menu_open = true;
    let nodes = build_nodes(&session, &open_opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("\"id\":\"mode_menu\""), "{text}");
    for mode in ["chat", "agent", "plan", "goal"] {
        assert!(
            text.contains(&format!("\"id\":\"mode_set:{mode}\"")),
            "missing mode option {mode}: {text}"
        );
    }
    let menu = find_node(&nodes[0], "mode_menu").expect("mode menu");
    let menu_text = menu.to_string();
    assert!(menu_text.contains("\"id\":\"mode_set:plan\""), "{menu_text}");
    let current = find_node(menu, "mode_set:plan").expect("current mode option");
    assert_eq!(current["primary"], json!(true), "{current}");
    assert_eq!(current["subtle"], json!(false), "{current}");

    let mut acp_opts = base_opts("mock/m", UiLocale::En);
    acp_opts.mode_menu_open = true;
    acp_opts.acp_backend = true;
    let acp_text = serde_json::to_string(&build_nodes(&session, &acp_opts)).unwrap();
    assert!(acp_text.contains("\"id\":\"mode_set:chat\""), "{acp_text}");
    assert!(acp_text.contains("\"id\":\"mode_set:agent\""), "{acp_text}");
    assert!(!acp_text.contains("\"id\":\"mode_set:plan\""), "{acp_text}");
    assert!(!acp_text.contains("\"id\":\"mode_set:goal\""), "{acp_text}");
}

#[test]
fn goal_round_user_messages_render_as_non_editable_muted_rows() {
    let mut session = sample_session();
    let mut continuation = ChatMessage::new(
        "user",
        "Goal round 2 — continue working autonomously toward the goal objective:\nShip it",
    );
    continuation.goal_round = Some(2);
    session.current_mut().messages.push(continuation);

    let mut opts = base_opts("mock/m", UiLocale::En);
    opts.work_mode = WorkMode::Goal;
    let nodes = build_nodes(&session, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("\"id\":\"goal_round:2\""), "{text}");
    assert!(text.contains("Goal round 2 — auto-continuation"), "{text}");
    assert!(
        !text.contains("\"id\":\"edit:2\""),
        "continuation should not be editable: {text}"
    );
    assert!(!text.contains("\"id\":\"pinmsg:2\""), "{text}");
    assert!(!text.contains("\"id\":\"branch:2\""), "{text}");
    // Normal user messages keep their actions.
    assert!(text.contains("\"id\":\"edit:0\""), "{text}");
    assert!(text.contains("\"id\":\"pinmsg:0\""), "{text}");
    assert!(text.contains("\"id\":\"branch:0\""), "{text}");

    let mut zh_opts = base_opts("mock/m", UiLocale::Zh);
    zh_opts.work_mode = WorkMode::Goal;
    let zh = serde_json::to_string(&build_nodes(&session, &zh_opts)).unwrap();
    assert!(zh.contains("目标第 2 轮 — 自动续跑"), "{zh}");
}

#[test]
fn composer_hint_is_not_persistent_and_controls_are_split_into_two_rows() {
    let session = sample_session();
    let quick = vec![crate::chat::panel_settings::QuickModelChoice {
        profile_id: "p1".into(),
        profile_name: "Service".into(),
        model_id: "m1".into(),
        label: "Model 1".into(),
    }];
    let mut opts = base_opts("mock/m", UiLocale::Zh);
    opts.quick_models = &quick;
    let nodes = Value::Array(build_nodes(&session, &opts));
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(!text.contains("提示：/help"), "{text}");
    assert!(!text.contains("Tip: /help"), "{text}");
    assert!(text.contains("描述要构建的内容…（Enter 发送，Shift+Enter 换行；/ 查看命令，@ 添加上下文）"), "{text}");
    fn find_node<'a>(value: &'a Value, id: &str) -> Option<&'a Value> {
        if value.get("id").and_then(Value::as_str) == Some(id) {
            return Some(value);
        }
        match value {
            Value::Object(map) => map.values().find_map(|child| find_node(child, id)),
            Value::Array(items) => items.iter().find_map(|child| find_node(child, id)),
            _ => None,
        }
    }
    fn find_row_parent<'a>(value: &'a Value, id: &str, parent: Option<&'a Value>) -> Option<&'a Value> {
        if value.get("id").and_then(Value::as_str) == Some(id) {
            return parent;
        }
        match value {
            Value::Object(map) => map.values().find_map(|child| find_row_parent(child, id, Some(value))),
            Value::Array(items) => items.iter().find_map(|child| find_row_parent(child, id, parent)),
            _ => None,
        }
    }
    let attach = find_node(&nodes, "attach").expect("attach button");
    let mode = find_node(&nodes, "mode").expect("mode button");
    let quick = find_node(&nodes, "quick_model").expect("quick model select");
    assert_eq!(mode["primary"], json!(false), "{mode}");
    assert_eq!(mode["subtle"], json!(true), "{mode}");
    let attach_row = find_row_parent(&nodes, "attach", None).expect("attach row");
    let mode_row = find_row_parent(&nodes, "mode", None).expect("mode row");
    let quick_row = find_row_parent(&nodes, "quick_model", None).expect("quick row");
    assert_eq!(attach_row, mode_row, "attach icons and mode share the primary row");
    assert_ne!(attach_row, quick_row, "model selection is on the secondary row");
    assert!(find_node(&nodes, "send").is_some());
    let _ = attach;
    let _ = quick;
}

#[test]
fn renders_plan_review_card_and_plan_empty_state() {
    let mut s = sample_session();
    s.current_mut().messages.clear();
    let mut opts = base_opts("mock/m", UiLocale::En);
    opts.work_mode = WorkMode::Plan;
    let empty = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(
        empty.contains("Plan mode: explore read-only and present a plan before editing."),
        "{empty}"
    );
    assert!(!empty.contains("Ask about your code."), "{empty}");

    let mut zh_opts = base_opts("mock/m", UiLocale::Zh);
    zh_opts.work_mode = WorkMode::Plan;
    let zh_empty = serde_json::to_string(&build_nodes(&s, &zh_opts)).unwrap();
    assert!(
        zh_empty.contains("Plan 模式：只读探索，在修改前提交计划供审阅。"),
        "{zh_empty}"
    );

    let plan = "# Plan\n\n- Change greeting";
    let mut opts = base_opts("mock/m", UiLocale::En);
    opts.work_mode = WorkMode::Plan;
    opts.pending_plan_review = Some(plan);
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("\"id\":\"plan_review_card\""), "{text}");
    assert!(text.contains("\"id\":\"plan_review_plan\""), "{text}");
    assert!(text.contains("Plan review"), "{text}");
    assert!(text.contains("Approve & execute"), "{text}");
    assert!(text.contains("Keep planning"), "{text}");
    assert!(text.contains("plan_approve"), "{text}");
    assert!(text.contains("plan_keep"), "{text}");
    assert!(text.contains("Change greeting"), "{text}");
    assert!(text.contains("switches to Agent mode"), "{text}");

    // The card lives inside chat_root so in-place root updates keep it.
    let open = std::collections::HashSet::new();
    let root = chat_root_node(
        &s,
        UiLocale::En,
        WorkMode::Plan,
        false,
        None,
        Some(plan),
        None,
        &[],
        &[],
        None,
        &[],
        &EMPTY_TERMINAL_EXITS,
        &[],
        None,
        "mock/m",
        &EMPTY_PRICING,
        &open,
    );
    let root_text = serde_json::to_string(&root).unwrap();
    assert!(root_text.contains("\"id\":\"plan_review_card\""), "{root_text}");
    assert!(root_text.contains("plan_approve"), "{root_text}");
    assert!(root_text.contains("plan_keep"), "{root_text}");

    let mut zh_opts = base_opts("mock/m", UiLocale::Zh);
    zh_opts.work_mode = WorkMode::Plan;
    zh_opts.pending_plan_review = Some(plan);
    let zh = serde_json::to_string(&build_nodes(&s, &zh_opts)).unwrap();
    assert!(zh.contains("计划审阅"), "{zh}");
    assert!(zh.contains("批准并执行"), "{zh}");
    assert!(zh.contains("继续规划"), "{zh}");
    assert!(zh.contains("切换到 Agent 模式"), "{zh}");
}

#[test]
fn renders_goal_card_phases_and_goal_empty_state() {
    let mut s = sample_session();
    s.current_mut().messages.clear();
    let mut opts = base_opts("mock/m", UiLocale::En);
    opts.work_mode = WorkMode::Goal;
    let empty = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(
        empty.contains(
            "Goal mode: type an objective (or use /goal <objective>); the agent continues autonomously until the goal is complete or paused."
        ),
        "{empty}"
    );
    assert!(!empty.contains("Agent mode:"), "{empty}");

    let mut zh_opts = base_opts("mock/m", UiLocale::Zh);
    zh_opts.work_mode = WorkMode::Goal;
    let zh_empty = serde_json::to_string(&build_nodes(&s, &zh_opts)).unwrap();
    assert!(
        zh_empty.contains(
            "Goal 模式：输入目标（或使用 /goal <目标>）；智能体会自动持续推进，直到目标完成或暂停。"
        ),
        "{zh_empty}"
    );

    for (phase, expected_phase, expect_pause, expect_resume) in [
        (GoalPhase::Active, "Phase: Active", true, false),
        (GoalPhase::Paused, "Phase: Paused", false, true),
        (GoalPhase::Blocked, "Phase: Blocked", false, true),
        (GoalPhase::Complete, "Phase: Complete", false, false),
    ] {
        let mut goal = GoalState::new("Ship the feature");
        goal.phase = phase;
        goal.rounds = 3;
        goal.max_rounds = Some(50);
        if phase == GoalPhase::Blocked {
            goal.blocker = Some("Missing credentials".into());
        }
        let mut opts = base_opts("mock/m", UiLocale::En);
        opts.work_mode = WorkMode::Goal;
        opts.goal = Some(&goal);
        let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
        assert!(text.contains("\"id\":\"goal_card\""), "{text}");
        assert!(text.contains("\"id\":\"goal_objective\""), "{text}");
        assert!(text.contains("Ship the feature"), "{text}");
        assert!(text.contains(expected_phase), "{text}");
        assert!(text.contains("Round 3/50"), "{text}");
        assert!(text.contains("\"id\":\"goal_clear\""), "{text}");
        assert_eq!(
            text.contains("\"id\":\"goal_pause\""),
            expect_pause,
            "{text}"
        );
        assert_eq!(
            text.contains("\"id\":\"goal_resume\""),
            expect_resume,
            "{text}"
        );
        if phase == GoalPhase::Blocked {
            assert!(text.contains("Blocked: Missing credentials"), "{text}");
        }
    }

    // Reaching the round limit disables Resume on the card.
    let goal = GoalState {
        objective: "Ship the feature".into(),
        phase: GoalPhase::Blocked,
        rounds: 50,
        max_rounds: Some(50),
        blocker: Some("Round limit reached.".into()),
        updated_at: 0,
    };
    let mut opts = base_opts("mock/m", UiLocale::En);
    opts.work_mode = WorkMode::Goal;
    opts.goal = Some(&goal);
    let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(text.contains("Blocked: Round limit reached."), "{text}");
    assert!(!text.contains("\"id\":\"goal_resume\""), "{text}");
    assert!(text.contains("\"id\":\"goal_clear\""), "{text}");

    let mut zh_goal = GoalState::new("发布功能");
    zh_goal.phase = GoalPhase::Complete;
    zh_goal.rounds = 2;
    let mut zh_opts = base_opts("mock/m", UiLocale::Zh);
    zh_opts.work_mode = WorkMode::Goal;
    zh_opts.goal = Some(&zh_goal);
    let zh = serde_json::to_string(&build_nodes(&s, &zh_opts)).unwrap();
    assert!(zh.contains("\"id\":\"goal_card\""), "{zh}");
    assert!(zh.contains("目标"), "{zh}");
    assert!(zh.contains("阶段：已完成"), "{zh}");
    assert!(zh.contains("轮次 2"), "{zh}");
    assert!(!zh.contains("轮次 2/"), "{zh}");
    assert!(zh.contains("清除"), "{zh}");
    assert!(!zh.contains("\"id\":\"goal_pause\""), "{zh}");
    assert!(!zh.contains("\"id\":\"goal_resume\""), "{zh}");

    let mut zh_paused = GoalState::new("发布功能");
    zh_paused.phase = GoalPhase::Paused;
    zh_paused.rounds = 3;
    let mut zh_paused_opts = base_opts("mock/m", UiLocale::Zh);
    zh_paused_opts.work_mode = WorkMode::Goal;
    zh_paused_opts.goal = Some(&zh_paused);
    let zh = serde_json::to_string(&build_nodes(&s, &zh_paused_opts)).unwrap();
    assert!(zh.contains("阶段：已暂停"), "{zh}");
    assert!(zh.contains("继续"), "{zh}");
    assert!(zh.contains("\"id\":\"goal_resume\""), "{zh}");
    assert!(!zh.contains("\"id\":\"goal_pause\""), "{zh}");

    // The card lives inside chat_root so in-place root updates keep it.
    let open = std::collections::HashSet::new();
    let root = chat_root_node(
        &s,
        UiLocale::En,
        WorkMode::Goal,
        false,
        None,
        None,
        Some(&goal),
        &[],
        &[],
        None,
        &[],
        &EMPTY_TERMINAL_EXITS,
        &[],
        None,
        "mock/m",
        &EMPTY_PRICING,
        &open,
    );
    let root_text = serde_json::to_string(&root).unwrap();
    assert!(root_text.contains("\"id\":\"goal_card\""), "{root_text}");
    assert!(root_text.contains("Ship the feature"), "{root_text}");
}
