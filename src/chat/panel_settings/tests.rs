use super::*;
use crate::chat::llm::ModelInfo;
use crate::chat::routing::{join_roles, parse_roles, AcpRouteAgent, AcpRoutingConfig, RoutingMode};
use crate::config::{AgentBackend, ApprovalPolicy, ContextSize, MultilineMode, PluginConfig, Provider};
use std::fs;

    #[test]
    fn merges_picked_model_metadata_and_backfills_existing() {
        let existing = vec![
            ModelProfile {
                id: "group/a".into(),
                display_name: "group/a".into(),
                context_window: 0,
                max_output_tokens: 0,
                input_text: true,
                input_image: false,
                reasoning: false,
                reasoning_levels: vec![],
                reasoning_selected: None,
                supported_parameters: vec![],
            },
            ModelProfile {
                id: "custom".into(),
                display_name: "My Name".into(),
                context_window: 4096,
                max_output_tokens: 1024,
                input_text: true,
                input_image: false,
                reasoning: true,
                reasoning_levels: vec![ReasoningLevel::from_tier("medium")],
                reasoning_selected: Some("medium".into()),
                supported_parameters: vec!["tools".into()],
            },
        ];
        let picked = vec![
            ModelInfo {
                id: "group/a".into(),
                display_name: "Model A".into(),
                context_window: 1_000_000,
                max_output_tokens: 393_216,
                input_text: true,
                input_image: true,
                reasoning: true,
                reasoning_levels: vec![
                    ReasoningLevel::from_tier("low"),
                    ReasoningLevel::from_tier("high"),
                    ReasoningLevel::from_tier("max"),
                ],
                supported_parameters: vec![
                    "tools".into(),
                    "tool_choice".into(),
                    "reasoning".into(),
                ],
            },
            ModelInfo {
                id: "custom".into(),
                display_name: "API Name".into(),
                context_window: 8192,
                max_output_tokens: 0,
                input_text: true,
                input_image: false,
                reasoning: false,
                reasoning_levels: vec![],
                supported_parameters: vec![],
            },
            ModelInfo {
                id: "new/b".into(),
                display_name: String::new(),
                context_window: 0,
                max_output_tokens: 2048,
                input_text: true,
                input_image: false,
                reasoning: true,
                reasoning_levels: vec![ReasoningLevel::from_tier("high")],
                supported_parameters: vec!["tools".into()],
            },
        ];
        let merged = merge_picked_models(&existing, &picked);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, "group/a");
        assert_eq!(merged[0].display_name, "Model A");
        assert_eq!(merged[0].context_window, 1_000_000);
        assert_eq!(merged[0].max_output_tokens, 393_216);
        assert!(merged[0].input_image);
        assert!(merged[0].reasoning);
        assert_eq!(
            merged[0].reasoning_levels,
            vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("high"),
                ReasoningLevel::from_tier("max"),
            ]
        );
        assert_eq!(
            merged[0].supported_parameters,
            vec!["tools", "tool_choice", "reasoning"]
        );
        // User display name is kept, API context window backfills, omitted max output stays.
        assert_eq!(merged[1].display_name, "My Name");
        assert_eq!(merged[1].context_window, 8192);
        assert_eq!(merged[1].max_output_tokens, 1024);
        assert!(merged[1].reasoning);
        assert_eq!(
            merged[1].reasoning_levels,
            vec![ReasoningLevel::from_tier("medium")]
        );
        assert_eq!(merged[1].reasoning_selected.as_deref(), Some("medium"));
        assert_eq!(merged[1].supported_parameters, vec!["tools"]);
        // New model falls back to its id and uses the API values.
        assert_eq!(merged[2].display_name, "new/b");
        assert_eq!(merged[2].max_output_tokens, 2048);
        assert_eq!(merged[2].context_window, 0);
        assert!(merged[2].input_text);
        assert!(!merged[2].input_image);
        assert!(merged[2].reasoning);
        assert_eq!(
            merged[2].reasoning_levels,
            vec![ReasoningLevel::from_tier("high")]
        );
        assert_eq!(merged[2].supported_parameters, vec!["tools"]);
    }

    #[test]
    fn applies_model_metadata_to_config_and_validates_reasoning_selection() {
        let profile = ProviderProfile {
            id: "p1".into(),
            name: "svc".into(),
            provider: "custom".into(),
            base_url: "http://localhost:1/v1".into(),
            chat_model: "m1".into(),
            completion_model: String::new(),
            models: vec![ModelProfile {
                id: "m1".into(),
                display_name: "Model One".into(),
                context_window: 128_000,
                max_output_tokens: 8192,
                input_text: false,
                input_image: true,
                reasoning: true,
                reasoning_levels: vec![
                    ReasoningLevel::from_tier("low"),
                    ReasoningLevel::from_tier("high"),
                ],
                reasoning_selected: Some("high".into()),
                supported_parameters: vec!["tools".into(), "reasoning".into()],
            }],
        };
        let mut config = PluginConfig::default();
        apply_profile_to_config(&profile, &mut config);
        assert_eq!(config.context_window, 128_000);
        assert_eq!(config.max_output_tokens, 8192);
        assert!(!config.input_text);
        assert!(config.input_image);
        assert_eq!(config.supported_parameters, vec!["tools", "reasoning"]);
        assert_eq!(config.reasoning_effort.as_deref(), Some("high"));
        assert!(config.supports_tools());

        let mut invalid = profile.clone();
        invalid.models[0].reasoning_selected = Some("max".into());
        let mut config = PluginConfig::default();
        apply_profile_to_config(&invalid, &mut config);
        assert_eq!(config.reasoning_effort, None);

        let mut disabled = profile;
        disabled.models[0].reasoning = false;
        let mut config = PluginConfig::default();
        apply_profile_to_config(&disabled, &mut config);
        assert_eq!(config.reasoning_effort, None);
    }

    #[test]
    fn parses_and_formats_metadata_tag_lists() {
        assert_eq!(
            parse_tag_list(" Low, HIGH, low ,  max "),
            vec!["low", "high", "max"]
        );
        assert!(parse_tag_list(" , ").is_empty());
        assert_eq!(
            format_tag_list(&["low".into(), "high".into(), "max".into()]),
            "low, high, max"
        );
    }

    #[test]
    fn reasoning_levels_support_legacy_strings_and_custom_api_values() {
        let legacy: ModelProfile = serde_json::from_value(serde_json::json!({
            "id": "m",
            "reasoning_levels": ["low", "high"]
        }))
        .unwrap();
        assert!(legacy.reasoning);
        assert_eq!(
            legacy.reasoning_levels,
            vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("high")
            ]
        );

        let custom: ModelProfile = serde_json::from_value(serde_json::json!({
            "id": "m",
            "reasoning": true,
            "reasoning_levels": [{"tier": "high", "api_value": "high-2025"}]
        }))
        .unwrap();
        assert!(custom.reasoning);
        assert_eq!(custom.reasoning_levels[0].tier, "high");
        assert_eq!(custom.reasoning_levels[0].api_value, "high-2025");

        let serialized = serde_json::to_string(&custom).unwrap();
        assert!(serialized.contains("\"api_value\":\"high-2025\""));

        let disabled: ModelProfile = serde_json::from_value(serde_json::json!({
            "id": "m",
            "reasoning": false,
            "reasoning_levels": [{"tier": "low", "api_value": "low"}]
        }))
        .unwrap();
        assert!(!disabled.reasoning);

        let options = reasoning_tier_options(&[ReasoningLevel::from_tier("ultra")]);
        assert!(options.contains(&"off".to_owned()));
        assert!(options.contains(&"xhigh".to_owned()));
        assert!(options.contains(&"ultra".to_owned()));
        assert!(options.ends_with(&["ultra".to_owned()]));
        assert_eq!(
            default_reasoning_levels(),
            vec![
                ReasoningLevel::from_tier("low"),
                ReasoningLevel::from_tier("medium"),
                ReasoningLevel::from_tier("high"),
            ]
        );
    }

    #[test]
    fn diff_overrides_only_changed_fields_and_apply() {
        let base = PluginConfig::default();
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());

        let profile = &mut draft.profiles[0];
        profile.provider = "custom".into();
        profile.base_url = "http://127.0.0.1:1234/v1".into();
        profile.chat_model = "mock-model".into();
        profile.completion_model = "mock-model".into();
        profile.models[0].id = "mock-model".into();
        profile.models[0].display_name = "mock-model".into();
        draft.approval_policy = "auto".into();
        draft.auto_context = false;
        draft.agent_backend = "acp".into();
        draft.acp_command = "my-agent --acp".into();
        draft.acp_init_command = "fnm use 26".into();
        let overrides = draft.to_overrides(&base);
        assert!(overrides.provider_profiles.is_some());
        assert_eq!(overrides.active_profile.as_deref(), Some("p1"));
        assert_eq!(overrides.approval_policy.as_deref(), Some("auto"));
        assert_eq!(overrides.auto_context, Some(false));
        assert_eq!(overrides.agent_backend.as_deref(), Some("acp"));
        assert_eq!(overrides.acp_command.as_deref(), Some("my-agent --acp"));
        assert_eq!(overrides.acp_init_command.as_deref(), Some("fnm use 26"));
        assert!(overrides.provider.is_none());
        assert!(overrides.base_url.is_none());
        assert!(overrides.rules_file.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.provider, Provider::Custom);
        assert_eq!(merged.base_url, "http://127.0.0.1:1234/v1");
        assert_eq!(merged.chat_model, "mock-model");
        assert_eq!(merged.model_override, "mock-model");
        assert_eq!(merged.approval_policy, ApprovalPolicy::Auto);
        assert!(!merged.auto_context);
        assert_eq!(merged.agent_backend, AgentBackend::Acp);
        assert_eq!(merged.acp_command, "my-agent --acp");
        assert_eq!(merged.acp_init_command, "fnm use 26");
        // Untouched fields keep the Winc settings.
        assert_eq!(merged.rules_file, base.rules_file);
    }

    #[test]
    fn saves_and_loads_override_file_roundtrip() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_panel_settings_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);

        assert!(SavedPanelSettings::load_from(&path).is_none());
        let saved = SavedPanelSettings {
            approval_policy: Some("edits".into()),
            ..Default::default()
        };
        saved.save_to(&path).unwrap();
        assert_eq!(SavedPanelSettings::load_from(&path), Some(saved));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("edits"), "{text}");
        assert!(!text.contains("chat_model"), "{text}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn diff_saves_extended_fields_and_applies_consistently() {
        let base = PluginConfig::default();
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());

        draft.context_size = "large".into();
        draft.template = " Qwen-Coder ".into();
        draft.multiline = "always".into();
        draft.debounce_ms = "10".into();
        draft.candidates = "9".into();
        draft.context_window = "32768".into();
        draft.disabled_languages = " JSON, Markdown ".into();
        draft.config_file = " models.json ".into();
        draft.embedding_model = " nomic-embed-text ".into();
        draft.embedding_base_url = " http://localhost:11434/v1/ ".into();
        draft.terminal_context = false;
        draft.clipboard_context = true;

        let overrides = draft.to_overrides(&base);
        assert!(!overrides.is_empty());
        assert_eq!(overrides.context_size.as_deref(), Some("large"));
        assert_eq!(overrides.template.as_deref(), Some("qwen-coder"));
        assert_eq!(overrides.multiline.as_deref(), Some("always"));
        assert_eq!(overrides.debounce_ms, Some(50));
        assert_eq!(overrides.candidates, Some(4));
        assert_eq!(overrides.context_window, Some(32_768));
        assert_eq!(
            overrides.disabled_languages.as_deref(),
            Some("json, markdown")
        );
        assert_eq!(overrides.config_file.as_deref(), Some("models.json"));
        assert_eq!(
            overrides.embedding_model.as_deref(),
            Some("nomic-embed-text")
        );
        assert_eq!(
            overrides.embedding_base_url.as_deref(),
            Some("http://localhost:11434/v1")
        );
        assert_eq!(overrides.terminal_context, Some(false));
        assert_eq!(overrides.clipboard_context, Some(true));
        // Existing fields stay untouched when unchanged.
        assert!(overrides.provider.is_none());
        assert!(overrides.chat_model.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.context_size, ContextSize::Large);
        assert_eq!(merged.template, "qwen-coder");
        assert_eq!(merged.multiline, MultilineMode::Always);
        assert_eq!(merged.debounce_ms, 50);
        assert_eq!(merged.candidate_count, 4);
        assert_eq!(merged.context_window, 32_768);
        assert_eq!(merged.disabled_languages, vec!["json", "markdown"]);
        assert_eq!(merged.config_file, "models.json");
        assert_eq!(merged.embedding_model, "nomic-embed-text");
        assert_eq!(merged.embedding_base_url, "http://localhost:11434/v1");
        assert!(!merged.terminal_context);
        assert!(merged.clipboard_context);

        // Applying the saved draft directly onto config yields the same values.
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied, merged);
        // A roundtripped draft still reports no further differences.
        assert!(SettingsDraft::from_config(&applied)
            .to_overrides(&applied)
            .is_empty());
    }

    #[test]
    fn applied_config_keeps_untouched_extended_fields() {
        let base = PluginConfig::from_settings(&serde_json::json!({
            "template": "codestral",
            "contextSize": "compact",
            "multiline": "never",
            "debounceMs": 500,
            "candidates": 2,
            "contextWindow": 16384,
            "disabledLanguages": "markdown, json",
            "configFile": "base.json",
            "embeddingModel": "embed-a",
            "embeddingBaseUrl": "http://base/",
            "terminalContext": false,
            "clipboardContext": true
        }));
        let mut draft = SettingsDraft::from_config(&base);
        assert!(draft.to_overrides(&base).is_empty());
        draft.candidates = "3".into();
        draft.clipboard_context = false;
        let overrides = draft.to_overrides(&base);
        assert_eq!(overrides.candidates, Some(3));
        assert_eq!(overrides.clipboard_context, Some(false));
        assert!(overrides.context_size.is_none());
        assert!(overrides.template.is_none());
        assert!(overrides.multiline.is_none());
        assert!(overrides.debounce_ms.is_none());
        assert!(overrides.context_window.is_none());
        assert!(overrides.disabled_languages.is_none());
        assert!(overrides.config_file.is_none());
        assert!(overrides.embedding_model.is_none());
        assert!(overrides.embedding_base_url.is_none());
        assert!(overrides.terminal_context.is_none());

        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(merged, applied);
        assert_eq!(merged.candidate_count, 3);
        assert!(!merged.clipboard_context);
        assert_eq!(merged.template, "codestral");
        assert_eq!(merged.debounce_ms, 500);
        assert_eq!(merged.context_window, 16_384);
    }

    #[test]
    fn clamps_enums_and_ranges_when_saving_and_applying() {
        let base = PluginConfig::from_settings(&serde_json::json!({ "candidates": 2 }));
        let mut draft = SettingsDraft::from_config(&base);
        draft.context_size = "nonsense".into();
        draft.multiline = "sometimes".into();
        draft.debounce_ms = "99999".into();
        draft.candidates = "0".into();
        draft.context_window = "not-a-number".into();
        let overrides = draft.to_overrides(&base);
        assert!(overrides.context_size.is_none());
        assert!(overrides.multiline.is_none());
        assert_eq!(overrides.debounce_ms, Some(3000));
        assert_eq!(overrides.candidates, Some(1));
        assert!(overrides.context_window.is_none());

        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied.context_size, ContextSize::Balanced);
        assert_eq!(applied.multiline, MultilineMode::Auto);
        assert_eq!(applied.debounce_ms, 3000);
        assert_eq!(applied.candidate_count, 1);
        assert_eq!(applied.context_window, 0);

        // Raw SavedPanelSettings values are clamped too.
        let raw = SavedPanelSettings {
            context_size: Some("LARGE".into()),
            multiline: Some("Never".into()),
            debounce_ms: Some(1),
            candidates: Some(99),
            context_window: Some(65_536),
            ..Default::default()
        };
        let mut config = base;
        raw.apply_to(&mut config);
        assert_eq!(config.context_size, ContextSize::Large);
        assert_eq!(config.multiline, MultilineMode::Never);
        assert_eq!(config.debounce_ms, 50);
        assert_eq!(config.candidate_count, 4);
        assert_eq!(config.context_window, 65_536);
    }

    #[test]
    fn extended_override_file_roundtrips() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_panel_ext_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let saved = SavedPanelSettings {
            context_size: Some("compact".into()),
            template: Some("deepseek".into()),
            multiline: Some("always".into()),
            debounce_ms: Some(750),
            candidates: Some(3),
            context_window: Some(131_072),
            disabled_languages: Some("markdown".into()),
            config_file: Some("cfg.json".into()),
            embedding_model: Some("embed".into()),
            embedding_base_url: Some("http://localhost:1234/v1".into()),
            terminal_context: Some(true),
            clipboard_context: Some(true),
            ..Default::default()
        };
        saved.save_to(&path).unwrap();
        assert_eq!(SavedPanelSettings::load_from(&path), Some(saved.clone()));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("context_window"), "{text}");
        assert!(text.contains("clipboard_context"), "{text}");
        assert!(!text.contains("provider"), "{text}");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn always_allow_tools_diff_apply_and_clear() {
        let base = PluginConfig::from_settings(&serde_json::json!({
            "alwaysAllowTools": ["read_file", "run_command"]
        }));
        let mut draft = SettingsDraft::from_config(&base);
        assert_eq!(draft.always_allow_tools, "read_file, run_command");
        assert!(draft.to_overrides(&base).is_empty());

        // Whitespace or duplicate edits normalize to the same list and save nothing.
        draft.always_allow_tools = " read_file , run_command, READ_FILE ".into();
        assert!(draft.to_overrides(&base).is_empty());

        // Adding a tool saves only the normalized list.
        draft.always_allow_tools = " read_file , edit_file, BAD TOOL, edit_file ".into();
        let overrides = draft.to_overrides(&base);
        assert_eq!(
            overrides.always_allow_tools,
            Some(vec!["read_file".to_owned(), "edit_file".to_owned()])
        );
        assert!(overrides.provider.is_none());
        assert!(overrides.disabled_languages.is_none());
        let mut merged = base.clone();
        overrides.apply_to(&mut merged);
        assert_eq!(merged.always_allow_tools, vec!["read_file", "edit_file"]);
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied.always_allow_tools, merged.always_allow_tools);
        assert!(SettingsDraft::from_config(&merged)
            .to_overrides(&merged)
            .is_empty());

        // Clearing the text field stores an empty list override that clears the base.
        draft.always_allow_tools = "  ".into();
        let cleared = draft.to_overrides(&base);
        assert_eq!(cleared.always_allow_tools, Some(vec![]));
        let mut cleared_config = base.clone();
        cleared.apply_to(&mut cleared_config);
        assert!(cleared_config.always_allow_tools.is_empty());

        // An empty field against a base without tools saves no override.
        let base_empty = PluginConfig::default();
        let mut empty_draft = SettingsDraft::from_config(&base_empty);
        empty_draft.always_allow_tools = "".into();
        assert!(empty_draft
            .to_overrides(&base_empty)
            .always_allow_tools
            .is_none());
    }

    #[test]
    fn always_allow_tools_saved_settings_roundtrip() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_panel_always_allow_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let saved = SavedPanelSettings {
            always_allow_tools: Some(vec!["run_command".into(), "edit_file".into()]),
            ..Default::default()
        };
        assert!(!saved.is_empty());
        saved.save_to(&path).unwrap();
        assert_eq!(SavedPanelSettings::load_from(&path), Some(saved.clone()));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("always_allow_tools"), "{text}");
        let _ = fs::remove_file(&path);

        let mut config = PluginConfig::default();
        saved.apply_to(&mut config);
        assert_eq!(config.always_allow_tools, vec!["run_command", "edit_file"]);

        // An explicit empty list is persisted and clears the config.
        let empty = SavedPanelSettings {
            always_allow_tools: Some(vec![]),
            ..Default::default()
        };
        assert!(!empty.is_empty());
        let mut config = PluginConfig::from_settings(&serde_json::json!({
            "alwaysAllowTools": ["read_file"]
        }));
        empty.apply_to(&mut config);
        assert!(config.always_allow_tools.is_empty());

        // Saved entries are normalized on apply.
        let raw = SavedPanelSettings {
            always_allow_tools: Some(vec![
                " Run_Command ".into(),
                "bad tool".into(),
                "run_command".into(),
            ]),
            ..Default::default()
        };
        let mut config = PluginConfig::default();
        raw.apply_to(&mut config);
        assert_eq!(config.always_allow_tools, vec!["run_command"]);

        // A saved file without the field leaves the configured list untouched.
        let mut config = PluginConfig::from_settings(&serde_json::json!({
            "alwaysAllowTools": ["read_file"]
        }));
        SavedPanelSettings::default().apply_to(&mut config);
        assert_eq!(config.always_allow_tools, vec!["read_file"]);
    }

    #[test]
    fn routing_mode_parse_and_roles_roundtrip() {
        assert_eq!(RoutingMode::parse("manual"), RoutingMode::Manual);
        assert_eq!(RoutingMode::parse(" AUTO "), RoutingMode::Auto);
        assert_eq!(RoutingMode::parse("suggest"), RoutingMode::Suggest);
        assert_eq!(RoutingMode::parse("nonsense"), RoutingMode::Suggest);
        assert_eq!(RoutingMode::default(), RoutingMode::Suggest);
        assert_eq!(RoutingMode::Manual.as_str(), "manual");
        assert_eq!(RoutingMode::Suggest.as_str(), "suggest");
        assert_eq!(RoutingMode::Auto.as_str(), "auto");

        assert_eq!(
            parse_roles(" Dev, review ,DEV, , test "),
            vec!["dev".to_owned(), "review".to_owned(), "test".to_owned()]
        );
        assert!(parse_roles(" , ").is_empty());
        assert_eq!(
            join_roles(&["dev".to_owned(), "review".to_owned()]),
            "dev, review"
        );
    }

    #[test]
    fn routing_agent_normalizes_and_matches() {
        let mut agent = AcpRouteAgent::new(" Claude-Code ");
        assert_eq!(agent.preset, "claude");
        assert!(agent.enabled);
        assert!(!agent.is_default);
        assert!(agent.roles.is_empty());
        assert_eq!(agent.display_name(), "claude");
        assert!(agent.matches("claude"));
        assert!(agent.matches(" CLAUDE "));
        assert!(agent.matches("claude-code"));
        assert!(!agent.matches("codex"));
        assert!(!agent.matches("  "));

        agent.label = Some("  My Claude  ".into());
        assert_eq!(agent.display_name(), "My Claude");
        assert!(agent.matches(" my claude "));
        agent.roles = vec![" Dev ".into(), "review".into(), "DEV".into()];
        agent.command = Some("   ".into());
        agent.init_command = Some(" fnm use 26 ".into());
        let config = AcpRoutingConfig {
            mode: RoutingMode::Manual,
            decision_model: Some("   ".into()),
            agents: vec![agent],
        };
        let normalized = config.normalized();
        let agent = &normalized.agents[0];
        assert_eq!(agent.label.as_deref(), Some("My Claude"));
        assert_eq!(agent.roles, vec!["dev".to_owned(), "review".to_owned()]);
        assert_eq!(agent.command, None);
        assert_eq!(agent.init_command.as_deref(), Some("fnm use 26"));
        assert!(agent.has_role("DEV"));
        assert!(agent.has_role(" review "));
        assert!(!agent.has_role("test"));
        assert!(!agent.has_role("  "));
        assert_eq!(normalized.decision_model, None);

        let custom = AcpRouteAgent::new("Custom:MyAgent");
        assert_eq!(custom.preset, "custom");
        assert!(custom.matches("custom:MyAgent"));
    }

    #[test]
    fn routing_config_resolves_requested_role_and_default() {
        let mut claude = AcpRouteAgent::new("claude");
        claude.roles = vec!["dev".into()];
        let mut codex = AcpRouteAgent::new("codex");
        codex.is_default = true;
        codex.roles = vec!["review".into(), "dev".into()];
        let mut gemini = AcpRouteAgent::new("gemini");
        gemini.label = Some("Backup".into());
        gemini.enabled = false;
        let config = AcpRoutingConfig {
            mode: RoutingMode::Auto,
            decision_model: Some(" active ".into()),
            agents: vec![claude, codex, gemini],
        }
        .normalized();
        assert_eq!(config.mode, RoutingMode::Auto);
        assert_eq!(config.decision_model.as_deref(), Some("active"));
        assert_eq!(config.enabled_agents().len(), 2);
        assert!(config.has_configured_agents());
        assert_eq!(config.default_agent().unwrap().preset, "codex");

        // Explicit requested agent matches preset/alias for enabled agents only.
        assert_eq!(config.resolve(Some("claude"), None).unwrap().preset, "claude");
        assert_eq!(
            config.resolve(Some("CLAUDE-CODE"), None).unwrap().preset,
            "claude"
        );
        assert_eq!(config.resolve(Some("backup"), None).unwrap().preset, "codex");
        assert_eq!(config.resolve(Some("unknown"), None).unwrap().preset, "codex");
        // Role match prefers the default agent, else the first matching agent.
        assert_eq!(
            config.resolve(None, Some("review")).unwrap().preset,
            "codex"
        );
        assert_eq!(config.resolve(None, Some("DEV")).unwrap().preset, "codex");
        assert_eq!(config.resolve(None, Some("other")).unwrap().preset, "codex");
        // Requested agent wins over role.
        assert_eq!(
            config.resolve(Some("claude"), Some("review")).unwrap().preset,
            "claude"
        );

        // Without a default flag, the first enabled agent is the default.
        let mut first = AcpRouteAgent::new("qwen");
        first.roles = vec!["review".into()];
        let mut second = AcpRouteAgent::new("kimi");
        second.roles = vec!["review".into()];
        let no_default = AcpRoutingConfig {
            agents: vec![first, second],
            ..Default::default()
        };
        assert_eq!(no_default.default_agent().unwrap().preset, "qwen");
        assert_eq!(
            no_default.resolve(None, Some("review")).unwrap().preset,
            "qwen"
        );

        // No enabled agents resolves to None.
        let mut disabled = AcpRouteAgent::new("claude");
        disabled.enabled = false;
        let empty = AcpRoutingConfig {
            agents: vec![disabled],
            ..Default::default()
        };
        assert!(!empty.has_configured_agents());
        assert!(empty.default_agent().is_none());
        assert!(empty.resolve(Some("claude"), Some("dev")).is_none());
    }

    #[test]
    fn routing_saved_settings_and_draft_roundtrip() {
        let mut claude = AcpRouteAgent::new("claude");
        claude.roles = vec!["dev".into(), "review".into()];
        let mut codex = AcpRouteAgent::new("codex");
        codex.label = Some("Codex Reviewer".into());
        codex.is_default = true;
        codex.command = Some("codex-acp".into());
        codex.init_command = Some("fnm use 26".into());
        let routing = AcpRoutingConfig {
            mode: RoutingMode::Auto,
            decision_model: Some("active".into()),
            agents: vec![claude, codex],
        };

        let saved = SavedPanelSettings {
            acp_routing: Some(routing.clone()),
            ..Default::default()
        };
        assert!(!saved.is_empty());
        let json = serde_json::to_string(&saved).unwrap();
        assert!(json.contains("\"acp_routing\""), "{json}");
        assert!(json.contains("\"mode\":\"auto\""), "{json}");
        let decoded: SavedPanelSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, saved);
        assert_eq!(decoded.acp_routing, Some(routing.clone()));

        // Missing fields deserialize to defaults.
        let legacy: SavedPanelSettings = serde_json::from_str("{}").unwrap();
        assert!(legacy.is_empty());
        assert!(legacy.acp_routing.is_none());
        let partial: AcpRoutingConfig =
            serde_json::from_value(serde_json::json!({ "agents": [{ "preset": "claude" }] }))
                .unwrap();
        assert_eq!(partial.mode, RoutingMode::Suggest);
        assert_eq!(partial.decision_model, None);
        assert_eq!(partial.agents[0], AcpRouteAgent::new("claude"));
        let default_agent: AcpRouteAgent = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(default_agent.preset, "claude");
        assert!(default_agent.enabled);
        assert!(!default_agent.is_default);

        // Draft picks routing from saved settings and persists it via overrides.
        let base = PluginConfig::default();
        let draft = SettingsDraft::from_config_with_saved(&base, Some(&saved));
        assert_eq!(draft.routing, routing);
        // apply_to stays untouched by routing.
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert_eq!(applied, base);
        let overrides = draft.to_overrides(&base);
        assert_eq!(overrides.acp_routing, Some(routing.clone()));
        assert!(!overrides.is_empty());
        let reloaded = SettingsDraft::from_config_with_saved(&base, Some(&overrides));
        assert_eq!(reloaded.routing, routing);
        assert_eq!(reloaded.to_overrides(&base).acp_routing, Some(routing));

        // Default routing is not persisted.
        let empty_draft = SettingsDraft::from_config(&base);
        assert_eq!(empty_draft.routing, AcpRoutingConfig::default());
        assert!(empty_draft.to_overrides(&base).acp_routing.is_none());
        assert!(empty_draft.to_overrides(&base).is_empty());
    }

    #[test]
    fn prompt_caching_default_override_and_roundtrip() {
        let base = PluginConfig::default();
        assert!(!base.prompt_caching);
        let default_draft = SettingsDraft::from_config(&base);
        assert!(!default_draft.prompt_caching);
        assert!(default_draft.to_overrides(&base).is_empty());
        assert!(default_draft.to_overrides(&base).prompt_caching.is_none());

        let mut draft = default_draft.clone();
        draft.prompt_caching = true;
        let mut applied = base.clone();
        draft.apply_to(&mut applied);
        assert!(applied.prompt_caching);

        let overrides = draft.to_overrides(&base);
        assert_eq!(overrides.prompt_caching, Some(true));
        assert!(!overrides.is_empty());

        let mut from_saved = base.clone();
        overrides.apply_to(&mut from_saved);
        assert!(from_saved.prompt_caching);

        let dir = std::env::temp_dir().join(format!(
            "winc_panel_caching_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let path = dir.join("panel-settings.json");
        overrides.save_to(&path).unwrap();
        let loaded = SavedPanelSettings::load_from(&path).unwrap();
        assert_eq!(loaded.prompt_caching, Some(true));
        assert_eq!(loaded, overrides);
        let _ = fs::remove_dir_all(&dir);

        // Plugin config default true also round-trips through from_config and to_overrides.
        let enabled_base = PluginConfig {
            prompt_caching: true,
            ..Default::default()
        };
        let enabled_draft = SettingsDraft::from_config(&enabled_base);
        assert!(enabled_draft.prompt_caching);
        assert!(enabled_draft.to_overrides(&enabled_base).is_empty());
        let mut override_draft = enabled_draft;
        override_draft.prompt_caching = false;
        assert_eq!(
            override_draft.to_overrides(&enabled_base).prompt_caching,
            Some(false)
        );
    }
