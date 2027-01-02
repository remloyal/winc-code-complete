use super::*;

use crate::chat::TodoStatus;

#[test]
fn renders_mcp_management_section_with_switches_and_refresh() {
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
            status: "connected".into(),
            detail: String::new(),
            tool_names: Vec::new(),
            oauth: false,
            authorized: false,
        },
        McpServerView {
            name: "remote".into(),
            tools: 0,
            prompts: 0,
            transport: "http".into(),
            endpoint: "https://example.com/mcp".into(),
            enabled: false,
            status: "disabled".into(),
            detail: String::new(),
            tool_names: Vec::new(),
            oauth: false,
            authorized: false,
        },
    ];
    let mut opts = base_opts("m", UiLocale::En);
    opts.settings_mode = true;
    opts.settings_tab = crate::chat::SettingsTab::Agent;
    opts.settings_draft = Some(&draft);
    opts.mcp_servers = &servers;
    let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(text.contains("\"id\":\"mcp_servers\""), "{text}");
    assert!(text.contains("mcp_toggle:0"), "{text}");
    assert!(text.contains("mcp_toggle:1"), "{text}");
    assert!(text.contains("Connected"), "{text}");
    assert!(text.contains("Disabled"), "{text}");
    assert!(text.contains("https://example.com/mcp"), "{text}");
    assert!(text.contains("mcp_refresh"), "{text}");
    assert!(text.contains("mcp_edit_config"), "{text}");
    assert!(!text.contains("mcp_check"), "{text}");
    assert!(!text.contains("mcp_detail"), "{text}");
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
    assert!(text.contains("settings_tab:3"));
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
        opts.settings_tab = crate::chat::SettingsTab::Agent;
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
    assert!(text.contains("mcp_edit_config"));
    assert!(text.contains("正在使用页面设置"));

    let completion = {
        let mut opts = base_opts("m", UiLocale::Zh);
        opts.settings_mode = true;
        opts.settings_tab = crate::chat::SettingsTab::Completion;
        opts.settings_draft = Some(&draft);
        serde_json::to_string(&build_nodes(&s, &opts)).unwrap()
    };
    assert!(completion.contains("set_template"), "{completion}");
    assert!(completion.contains("set_embedding_model"), "{completion}");
    assert!(completion.contains("set_embedding_base_url"), "{completion}");

    let logs = {
        let mut opts = base_opts("m", UiLocale::Zh);
        opts.settings_mode = true;
        opts.settings_tab = crate::chat::SettingsTab::Diagnostics;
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

    assert!(text.contains("set_rules_file"), "{text}");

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
