use super::*;

use crate::chat::TodoStatus;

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

fn assert_new_control_tooltips(node: &Value) {
    match node {
        Value::Array(items) => items.iter().for_each(assert_new_control_tooltips),
        Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(Value::as_str) {
                if id.starts_with("acp_agent")
                    || id.starts_with("acp_agents")
                    || id.starts_with("acp_custom")
                {
                    if let Some(tip) = map.get("tooltip").and_then(Value::as_str) {
                        assert!(
                            tip.chars().count() <= 500,
                            "{id} tooltip exceeds Winc limit: {} chars",
                            tip.chars().count()
                        );
                    }
                }
            }
            if let Some(children) = map.get("children") {
                assert_new_control_tooltips(children);
            }
        }
        _ => {}
    }
}

#[test]
fn renders_agent_registry_catalog_with_readiness_current_and_actions() {
    let s = sample_session();
    let mut draft = SettingsDraft::from_config(&crate::config::PluginConfig::default());
    draft.agent_backend = "acp".into();
    draft.acp_agent = "custom:demo".into();
    let long_description = "Registry agent description that must be clipped. ".repeat(10);
    let entries = vec![
        crate::chat::AgentCatalogEntry {
            id: "demo".into(),
            name: "Demo Registry".into(),
            description: long_description.clone(),
            version: "1.2.3".into(),
            source_kind: "binary".into(),
            source_detail: "https://example.test/demo.tar.gz".into(),
            command: "./demo acp".into(),
            readiness: "downloads".into(),
            custom: false,
        },
        crate::chat::AgentCatalogEntry {
            id: "custom:demo".into(),
            name: "My Custom".into(),
            description: "Local custom agent".into(),
            version: String::new(),
            source_kind: "custom".into(),
            source_detail: "/opt/agent".into(),
            command: "/opt/agent --acp".into(),
            readiness: "on_path".into(),
            custom: true,
        },
    ];
    let mut opts = base_opts("m", UiLocale::En);
    opts.settings_mode = true;
    opts.settings_tab = 3;
    opts.settings_draft = Some(&draft);
    opts.agent_catalog = &entries;
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("ACP agents / Agent registry"), "{text}");
    assert!(text.contains("acp_agents_refresh"), "{text}");
    assert!(text.contains("acp_agent_use:0"), "{text}");
    assert!(text.contains("acp_agent_install:0"), "{text}");
    assert!(text.contains("acp_agent_use:1"), "{text}");
    assert!(text.contains("acp_custom_edit:1"), "{text}");
    assert!(text.contains("acp_custom_delete:1"), "{text}");
    assert!(!text.contains("acp_agent_install:1"), "{text}");
    assert!(text.contains("Demo Registry"), "{text}");
    assert!(text.contains("v1.2.3"), "{text}");
    assert!(text.contains("Needs download"), "{text}");
    assert!(text.contains("Binary"), "{text}");
    assert!(text.contains("https://example.test/demo.tar.gz"), "{text}");
    assert!(text.contains("My Custom"), "{text}");
    assert!(text.contains("OnPath"), "{text}");
    assert!(text.contains("current"), "{text}");
    assert!(text.contains("acp_custom_new"), "{text}");
    assert!(!text.contains(&long_description), "{text}");
    for node in &nodes {
        assert_new_control_tooltips(node);
    }
}

#[test]
fn renders_agent_registry_install_confirmation_progress_and_errors() {
    let s = sample_session();
    let draft = SettingsDraft::from_config(&crate::config::PluginConfig::default());
    let entries = vec![crate::chat::AgentCatalogEntry {
        id: "demo".into(),
        name: "Demo Registry".into(),
        description: "Demo".into(),
        version: "1.0.0".into(),
        source_kind: "binary".into(),
        source_detail: "https://example.test/demo.tar.gz".into(),
        command: "./demo acp".into(),
        readiness: "cached".into(),
        custom: false,
    }];
    let mut opts = base_opts("m", UiLocale::En);
    opts.settings_mode = true;
    opts.settings_tab = 3;
    opts.settings_draft = Some(&draft);
    opts.agent_catalog = &entries;
    opts.agents_install_confirm = Some("demo");
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("Update"), "{text}");
    assert!(text.contains("acp_agent_install:0"), "{text}");
    assert!(text.contains("Confirm installation"), "{text}");
    assert!(text.contains("acp_agent_confirm_install:0"), "{text}");
    assert!(text.contains("acp_agent_cancel_install"), "{text}");
    assert!(
        text.contains("Source: https://example.test/demo.tar.gz"),
        "{text}"
    );
    assert!(text.contains("Command: ./demo acp"), "{text}");
    for node in &nodes {
        assert_new_control_tooltips(node);
    }

    opts.agents_install_confirm = None;
    opts.agents_installing = Some("demo");
    opts.agents_install_progress = Some("Downloading Demo · 50%");
    opts.agents_error = Some("install failed: offline");
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(
        text.contains("Installing Demo Registry: Downloading Demo · 50%"),
        "{text}"
    );
    assert!(text.contains("install failed: offline"), "{text}");
    assert!(text.contains("\"tone\":\"error\""), "{text}");

    opts.agents_installing = None;
    opts.agents_install_progress = None;
    opts.agents_loading = true;
    opts.agents_error = None;
    opts.custom_agents_error = Some("custom agent name is empty");
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("Refreshing agent registry…"), "{text}");
    assert!(text.contains("custom agent name is empty"), "{text}");
    for node in &nodes {
        assert_new_control_tooltips(node);
    }
}

#[test]
fn renders_custom_agent_form_and_errors() {
    let s = sample_session();
    let draft = SettingsDraft::from_config(&crate::config::PluginConfig::default());
    let form = crate::chat::CustomAgentDraft {
        editing_id: Some("custom:demo".into()),
        name: "Demo".into(),
        command: "/opt/agent".into(),
        args: "--acp\n--verbose".into(),
    };
    let mut opts = base_opts("m", UiLocale::Zh);
    opts.settings_mode = true;
    opts.settings_tab = 3;
    opts.settings_draft = Some(&draft);
    opts.custom_agent_draft = Some(&form);
    opts.custom_agents_error = Some("custom agent already exists: custom:demo");
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("acp_custom_form"), "{text}");
    assert!(text.contains("编辑自定义 Agent（custom:demo）"), "{text}");
    assert!(text.contains("\"id\":\"acp_custom_name\""), "{text}");
    assert!(text.contains("\"value\":\"Demo\""), "{text}");
    assert!(text.contains("\"id\":\"acp_custom_command\""), "{text}");
    assert!(text.contains("\"value\":\"/opt/agent\""), "{text}");
    assert!(text.contains("\"id\":\"acp_custom_args\""), "{text}");
    assert!(text.contains("\"multiline\":true"), "{text}");
    assert!(text.contains("--acp\\n--verbose"), "{text}");
    assert!(text.contains("acp_custom_save"), "{text}");
    assert!(text.contains("acp_custom_cancel"), "{text}");
    assert!(!text.contains("acp_custom_new"), "{text}");
    assert!(
        text.contains("custom agent already exists: custom:demo"),
        "{text}"
    );
    for node in &nodes {
        assert_new_control_tooltips(node);
    }

    let add_form = crate::chat::CustomAgentDraft::default();
    opts.locale = UiLocale::En;
    opts.custom_agent_draft = Some(&add_form);
    opts.custom_agents_error = None;
    let nodes = build_nodes(&s, &opts);
    let text = serde_json::to_string(&nodes).unwrap();
    assert!(text.contains("Add custom agent"), "{text}");
    assert!(text.contains("acp_custom_form"), "{text}");
}

