use super::*;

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
                archived: false,
            },
            AcpSessionView {
                id: "beta-2".into(),
                title: Some("Beta Session".into()),
                updated: Some("2026-01-02T00:00:00Z".into()),
                cwd: "/work".into(),
                archived: false,
            },
            AcpSessionView {
                id: "gamma-3".into(),
                title: None,
                updated: None,
                cwd: "/work/other".into(),
                archived: false,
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
    opts.work_mode = WorkMode::Agent;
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
    opts.work_mode = WorkMode::Agent;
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
    opts.work_mode = WorkMode::Agent;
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

    opts.work_mode = WorkMode::Chat;
    let text = serde_json::to_string(&build_nodes(&s, &opts)).unwrap();
    assert!(!text.contains("acp_mode"), "{text}");
    assert!(!text.contains("acp_config:model"), "{text}");
    assert!(!text.contains("acp_thought"), "{text}");

    opts.work_mode = WorkMode::Agent;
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
    opts.work_mode = WorkMode::Agent;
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
                archived: false,
            },
            AcpSessionView {
                id: "s2".into(),
                title: None,
                updated: None,
                cwd: "/w".into(),
                archived: false,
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
        can_options: false,
        can_archive: false,
        can_providers: false,
        can_auth_status: false,
        can_logout: false,
        can_quota: false,
        showing_archived: false,
    };
    let items = new_menu_items(Some(&menu), UiLocale::En);
    let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels[0], "New chat");
    assert!(labels.contains(&"Default Agent (rig-agent)"));
    assert!(labels.contains(&"Choose ACP agent…"));
    assert!(!labels.contains(&"ACP Agent · Claude Code"));
    assert!(!labels.contains(&"Codex"));
    assert!(!labels.contains(&"OpenCode"));
    assert!(!labels.contains(&"Custom ACP"));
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
    assert!(items
        .iter()
        .find(|item| item.label == "Default Agent (rig-agent)")
        .unwrap()
        .note
        .is_none());
    let choose = items
        .iter()
        .find(|item| item.label == "Choose ACP agent…")
        .unwrap();
    assert_eq!(choose.action, NewMenuAction::ChooseAcpAgent);
    assert_eq!(choose.note, None);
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

    // The compact menu still offers built-in, current ACP and the ACP preset picker.
    let plain = new_menu_items(None, UiLocale::Zh);
    assert_eq!(plain.len(), 3);
    assert_eq!(plain[0].label, "新建聊天");
    assert!(plain.iter().any(|item| item.label == "默认 Agent（rig-agent）"));
    let choose = plain
        .iter()
        .find(|item| item.label == "选择 ACP Agent…")
        .unwrap();
    assert_eq!(choose.action, NewMenuAction::ChooseAcpAgent);
}

#[test]
fn builds_extended_acp_menu_items_and_archived_tags() {
    let mut menu = AcpMenuView {
        enabled: true,
        current_agent: "mock".into(),
        agent_mode: true,
        session_id: Some("s1".into()),
        sessions: vec![
            AcpSessionView {
                id: "s1".into(),
                title: Some("Active Session".into()),
                updated: None,
                cwd: "/w".into(),
                archived: false,
            },
            AcpSessionView {
                id: "s2".into(),
                title: Some("Old Session".into()),
                updated: None,
                cwd: "/w".into(),
                archived: true,
            },
        ],
        can_load: true,
        can_resume: true,
        can_list: true,
        can_close: true,
        can_delete: true,
        can_fork: true,
        can_options: true,
        can_archive: true,
        can_providers: true,
        can_auth_status: true,
        can_logout: true,
        can_quota: true,
        showing_archived: false,
        ..Default::default()
    };
    let items = new_menu_items(Some(&menu), UiLocale::En);
    let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"ACP status…"), "{labels:?}");
    assert!(labels.contains(&"Sign out of ACP agent"), "{labels:?}");
    assert!(labels.contains(&"Configure ACP provider…"), "{labels:?}");
    assert!(labels.contains(&"Disable ACP provider…"), "{labels:?}");
    assert!(labels.contains(&"ACP session options…"), "{labels:?}");
    assert!(labels.contains(&"Show archived ACP sessions"), "{labels:?}");
    assert!(labels.contains(&"Archive current ACP session"), "{labels:?}");
    assert!(labels.contains(&"Old Session (archived)"), "{labels:?}");
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpStatus));
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpLogout));
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpConfigureProvider));
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpDisableProvider));
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpSessionOptions));
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpToggleArchivedSessions));
    assert!(items
        .iter()
        .any(|item| item.action == NewMenuAction::AcpArchiveSession));

    menu.showing_archived = true;
    let items = new_menu_items(Some(&menu), UiLocale::En);
    assert!(items
        .iter()
        .any(|item| item.label == "Hide archived ACP sessions"));
    assert!(items
        .iter()
        .any(|item| item.label == "Old Session (archived)"));

    let picker = AcpSessionPickerState { query: String::new() };
    let picker_text = acp_session_list_node(&menu, &picker, UiLocale::En).to_string();
    assert!(picker_text.contains("Old Session (archived)"), "{picker_text}");
    let zh_items = new_menu_items(Some(&menu), UiLocale::Zh);
    assert!(zh_items
        .iter()
        .any(|item| item.label == "隐藏已归档 ACP 会话"));
    assert!(zh_items.iter().any(|item| item.label == "Old Session（已归档）"));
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
fn slash_palette_keyboard_targets_selection_and_close() {
    fn button<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
        let object = node.as_object()?;
        if object.get("type").and_then(Value::as_str) == Some("button")
            && object.get("id").and_then(Value::as_str) == Some(id)
        {
            return Some(node);
        }
        object
            .get("children")
            .and_then(Value::as_array)?
            .iter()
            .find_map(|child| button(child, id))
    }
    set_acp_view(Some(AcpView {
        commands: vec![
            crate::acp::AcpCommand {
                name: "goal".into(),
                description: "Start a goal".into(),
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
    session.draft = "/goal".into();
    let ids = slash_button_ids(&session, UiLocale::En);
    assert_eq!(ids, vec!["insertcmd:goal", "insertcmd:goal-status"]);
    assert!(slash_keys_active(&session, UiLocale::En));
    let input = composer_input_node(&session, UiLocale::En);
    assert_eq!(
        input["keys"],
        json!(["up", "down", "tab", "enter", "escape"])
    );

    session.slash_selected = 1;
    let node = slash_panel_node(&session, UiLocale::En);
    assert_eq!(button(&node, "insertcmd:goal").unwrap()["primary"], false);
    assert_eq!(
        button(&node, "insertcmd:goal-status").unwrap()["primary"],
        true
    );
    assert_eq!(
        button(&node, "insertcmd:goal-status").unwrap()["subtle"],
        false
    );

    session.slash_closed = true;
    assert!(!slash_keys_active(&session, UiLocale::En));
    let closed = slash_panel_node(&session, UiLocale::En);
    assert_eq!(closed["children"], json!([]));
    assert!(composer_input_node(&session, UiLocale::En)
        .get("keys")
        .is_none());

    session.slash_closed = false;
    session.draft = "/zzz".into();
    assert!(!slash_keys_active(&session, UiLocale::En));
    set_acp_view(None);
}

#[test]
fn renders_attachment_only_acp_queue_items() {
    let queue = vec![
        crate::chat::AcpQueuedMessage {
            id: 3,
            text: String::new(),
            context: vec![crate::chat::session::ContextItem {
                label: "notes.txt".into(),
                code: "notes content\n".into(),
                target: None,
            }],
            images: Vec::new(),
            paused: false,
        },
    ];
    let en = acp_queue_card(&queue, true, UiLocale::En).to_string();
    assert!(en.contains("Queued · 1 context item(s)"), "{en}");
    assert!(en.contains("acp_queue_stop_send:3"), "{en}");
    let zh = acp_queue_card(&queue, true, UiLocale::Zh).to_string();
    assert!(zh.contains("排队中 · 1 个上下文"), "{zh}");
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
    opts.work_mode = WorkMode::Agent;
    opts.acp_queue = &queue;
    let text = serde_json::to_string(&build_nodes(&session, &opts)).unwrap();
    assert!(text.contains("Queue a follow-up"), "{text}");
    assert!(text.contains("\"id\":\"acp_queue_card\""), "{text}");
    assert!(text.contains("acp_queue_stop_send:1"), "{text}");
    assert!(text.contains("\"id\":\"send\""), "{text}");
    assert!(text.contains("\"id\":\"stop\""), "{text}");
    set_acp_view(None);
}

