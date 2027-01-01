use super::*;
use super::provider::{acp_preset_command_for, acp_preset_command_with, strip_verbatim_prefix};
use serde_json::json;

    #[test]
    fn validates_provider_rules_and_clamping() {
        let custom_empty = PluginConfig::from_settings(&json!({ "provider": "custom" }));
        assert_eq!(
            custom_empty.config_issue(true),
            Some(ConfigIssue::MissingBaseUrl)
        );
        let custom_no_model = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": "http://localhost:8000/v1/"
        }));
        assert_eq!(
            custom_no_model.effective_base_url(),
            Some("http://localhost:8000/v1")
        );
        assert_eq!(
            custom_no_model.config_issue(false),
            Some(ConfigIssue::MissingModel)
        );

        assert_eq!(
            Provider::DeepSeek.api_key_secret_key(),
            Some("deepseekApiKey")
        );
        assert_eq!(Provider::Ollama.api_key_secret_key(), None);
        assert_eq!(
            PluginConfig::from_settings(&json!({ "provider": "ollama" })).config_issue(false),
            None
        );
        assert_eq!(Provider::parse("anthropic"), Provider::Anthropic);
        assert_eq!(
            Provider::Anthropic.api_key_secret_key(),
            Some("anthropicApiKey")
        );
        let anthropic = PluginConfig::from_settings(&json!({ "provider": "anthropic" }));
        assert_eq!(anthropic.effective_base_url(), Some(ANTHROPIC_DEFAULT_BASE));
        assert_eq!(
            anthropic.config_issue(false),
            Some(ConfigIssue::MissingApiKey)
        );
        assert_eq!(anthropic.config_issue(true), None);
        assert!(ALLOWED_SECRET_KEYS.contains(&"anthropicApiKey"));

        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": "http://localhost:11434/v1/",
            "model": "qwen2.5-coder:7b",
            "template": "Qwen-Coder",
            "contextSize": "large",
            "multiline": "never",
            "debounceMs": 10,
            "disabledLanguages": "Markdown, JSON",
            "rulesFile": " docs/rules.md ",
            "approvalPolicy": "edits",
        }));
        assert_eq!(cfg.debounce_ms, 50);
        assert_eq!(cfg.max_tokens(), 512);
        assert_eq!(cfg.template, "qwen-coder");
        assert_eq!(cfg.multiline, MultilineMode::Never);
        assert!(cfg.is_language_disabled("json"));
        assert_eq!(cfg.config_issue(false), None);
        assert_eq!(cfg.cross_file_chars(), 8192);
        assert_eq!(cfg.rules_file, "docs/rules.md");
        assert_eq!(cfg.approval_policy, ApprovalPolicy::Edits);
        assert!(cfg.approval_policy.allows("edit_file"));
        assert!(cfg.approval_policy.allows("create_file"));
        assert!(!cfg.approval_policy.allows("run_command"));
        assert!(!ApprovalPolicy::Ask.allows("edit_file"));
        assert!(ApprovalPolicy::Auto.allows("run_command"));
        assert_eq!(ApprovalPolicy::parse("ALL"), ApprovalPolicy::Auto);
        assert_eq!(ApprovalPolicy::parse("unknown"), ApprovalPolicy::Ask);
    }

    #[test]
    fn applies_continue_style_autocomplete_role() {
        let path =
            std::env::temp_dir().join(format!("winc_complete_role_{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{
                "models": [
                    { "roles": ["chat"], "provider": "ollama", "model": "chat-model" },
                    {
                        "roles": ["autocomplete"],
                        "provider": "custom",
                        "model": "qwen2.5-coder:7b",
                        "baseUrl": "http://localhost:8000/v1/",
                        "template": "qwen-coder",
                        "apiKey": "customApiKey"
                    }
                ]
            }"#,
        )
        .unwrap();
        let mut cfg = PluginConfig::from_settings(&json!({
            "provider": "deepseek",
            "configFile": path.to_string_lossy()
        }));
        let key = apply_autocomplete_role(&mut cfg);
        assert_eq!(cfg.provider, Provider::Custom);
        assert_eq!(cfg.effective_model(), Some("qwen2.5-coder:7b"));
        assert_eq!(cfg.effective_base_url(), Some("http://localhost:8000/v1"));
        assert_eq!(cfg.template, "qwen-coder");
        assert_eq!(key.as_deref(), Some("customApiKey"));
        let _ = std::fs::remove_file(&path);

        // Unknown apiKey names fall back to the provider's declared secret key.
        let path = std::env::temp_dir().join(format!(
            "winc_complete_role_badkey_{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"models":[{"roles":["autocomplete"],"provider":"deepseek","apiKey":"notDeclared"}]}"#,
        )
        .unwrap();
        let mut cfg = PluginConfig::from_settings(&json!({
            "configFile": path.to_string_lossy()
        }));
        let key = apply_autocomplete_role(&mut cfg);
        assert_eq!(cfg.provider, Provider::DeepSeek);
        assert_eq!(key.as_deref(), Some("deepseekApiKey"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn accepts_continue_style_api_base_alias() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_role_apibase_{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"models":[{"roles":["chat"],"provider":"custom","apiBase":"http://localhost:9000/v1/"}]}"#,
        )
        .unwrap();
        let role = load_role(&path.to_string_lossy(), "chat")
            .unwrap()
            .expect("chat role");
        assert_eq!(role.base_url.as_deref(), Some("http://localhost:9000/v1/"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parses_agent_engine_setting() {
        assert_eq!(PluginConfig::default().agent_engine, AgentEngine::Rig);
        let rig = PluginConfig::from_settings(&json!({ "agentEngine": "rig" }));
        assert_eq!(rig.agent_engine, AgentEngine::Rig);
        let builtin = PluginConfig::from_settings(&json!({ "agentEngine": "builtin" }));
        assert_eq!(builtin.agent_engine, AgentEngine::Builtin);
        assert_eq!(
            PluginConfig::from_settings(&json!({ "agentEngine": "unknown" })).agent_engine,
            AgentEngine::Builtin
        );
    }

    #[test]
    fn parses_acp_agent_settings() {
        let cfg = PluginConfig::from_settings(&json!({
            "agentBackend": "acp",
            "acpAgent": "custom",
            "acpCommand": "npx -y @agentclientprotocol/claude-agent-acp"
        }));
        assert_eq!(cfg.agent_backend, AgentBackend::Acp);
        assert_eq!(cfg.acp_agent, "custom");
        assert_eq!(
            cfg.acp_command_line().as_deref(),
            Some("npx -y @agentclientprotocol/claude-agent-acp")
        );
        assert_eq!(cfg.acp_label(), "npx");

        let codex = PluginConfig::from_settings(&json!({ "acpAgent": "codex" }));
        let codex_cmd = codex.acp_command_line().expect("codex command");
        assert!(
            codex_cmd.contains("@agentclientprotocol/codex-acp"),
            "{codex_cmd}"
        );
        assert_eq!(codex.acp_label(), "codex");
        let default_cmd = PluginConfig::default().acp_command_line().unwrap();
        assert!(
            default_cmd.contains("@agentclientprotocol/claude-agent-acp"),
            "{default_cmd}"
        );
        assert_eq!(
            PluginConfig::from_settings(&json!({ "acpAgent": "custom" })).acp_command_line(),
            None
        );
        assert!(PluginConfig::default().auto_context);
        assert!(!PluginConfig::from_settings(&json!({ "autoContext": false })).auto_context);
        assert!(PluginConfig::default().auto_title);
        assert!(!PluginConfig::from_settings(&json!({ "autoTitle": false })).auto_title);
    }

    #[test]
    fn parses_acp_init_command_and_builds_launch_line() {
        let cfg = PluginConfig::from_settings(&json!({
            "acpAgent": "pi",
            "acpInitCommand": "  fnm use 26  "
        }));
        assert_eq!(cfg.acp_init_command, "fnm use 26");
        let line = cfg.acp_launch_line("npx -y pi-acp").expect("launch line");
        if cfg!(windows) {
            assert!(
                line.starts_with(r#"(for /f "delims=" %i in ('fnm env --shell cmd') do @%i) && "#),
                "{line}"
            );
        } else {
            assert!(
                line.starts_with(r#"eval "$(fnm env --shell bash)" && "#),
                "{line}"
            );
        }
        assert!(line.ends_with("fnm use 26 && npx -y pi-acp"), "{line}");

        let claude = PluginConfig {
            acp_agent: "claude".to_owned(),
            acp_init_command: "fnm use 26".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            claude.acp_command_line().as_deref(),
            Some("npx -y @agentclientprotocol/claude-agent-acp")
        );

        let placeholder = PluginConfig {
            acp_init_command: "set FOO=1 && {command}".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            placeholder.acp_launch_line("agent --acp").as_deref(),
            Some("set FOO=1 && agent --acp")
        );

        let explicit = PluginConfig {
            acp_init_command: r#"eval "$(fnm env)" && fnm use 26"#.to_owned(),
            ..Default::default()
        };
        let line = explicit.acp_launch_line("npx -y pi-acp").unwrap();
        assert!(!line.contains("fnm env --shell cmd"), "{line}");
        assert!(line.ends_with("fnm use 26 && npx -y pi-acp"), "{line}");
        assert!(PluginConfig::default().acp_launch_line("agent").is_none());
    }

    #[test]
    fn builds_terminal_auth_launch_with_args_env_and_init() {
        let cfg = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: r#""C:\Program Files\agent.exe" --acp"#.to_owned(),
            ..Default::default()
        };
        let launch = cfg
            .acp_terminal_auth_launch(
                &["--login".to_owned(), "two words".to_owned()],
                &[
                    ("FOO".to_owned(), "bar".to_owned()),
                    ("PATH".to_owned(), "/tmp/bin".to_owned()),
                ],
            )
            .unwrap();
        assert_eq!(launch.argv[0], r"C:\Program Files\agent.exe");
        assert_eq!(launch.argv[1], "--acp");
        assert_eq!(launch.argv[2], "--login");
        assert_eq!(launch.argv[3], "two words");
        assert_eq!(launch.env, vec![("FOO".to_owned(), "bar".to_owned())]);

        let with_init = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: "agent --acp".to_owned(),
            acp_init_command: "set FOO=1 && {command}".to_owned(),
            ..Default::default()
        };
        let launch = with_init
            .acp_terminal_auth_launch(&["--login".to_owned()], &[])
            .unwrap();
        let line = "set FOO=1 && agent --acp --login";
        assert_eq!(launch.display, line);
        if cfg!(windows) {
            assert_eq!(launch.argv, vec!["cmd.exe", "/C", line]);
        } else {
            assert_eq!(launch.argv, vec!["sh", "-c", line]);
        }
    }

    #[test]
    fn resolves_registry_acp_presets_and_aliases() {
        let none = |_: &str| false;
        assert_eq!(
            acp_preset_command_for("opencode", &none).as_deref(),
            Some("npx -y opencode-ai acp")
        );
        assert_eq!(
            acp_preset_command_for("opencode", &|program| program == "opencode").as_deref(),
            Some("opencode acp")
        );
        assert_eq!(
            acp_preset_command_for("pi", &none).as_deref(),
            Some("npx -y pi-acp")
        );
        assert_eq!(
            acp_preset_command_for("pi", &|program| program == "pi-acp").as_deref(),
            Some("pi-acp")
        );
        assert_eq!(
            acp_preset_command_for("kimi", &|program| program == "kimi").as_deref(),
            Some("kimi acp")
        );
        assert_eq!(
            acp_preset_command_for("kimi", &none).as_deref(),
            Some("npx -y @moonshot-ai/kimi-code acp")
        );
        assert_eq!(
            acp_preset_command_for("copilot", &none).as_deref(),
            Some("npx -y @github/copilot --acp")
        );
        assert_eq!(
            acp_preset_command_for("cursor", &none).as_deref(),
            Some("cursor-agent acp")
        );
        assert_eq!(
            acp_preset_command_for("goose", &none).as_deref(),
            Some("goose acp")
        );
        assert_eq!(
            acp_preset_command_for("amp", &none).as_deref(),
            Some("amp-acp")
        );
        assert_eq!(
            acp_preset_command_for("auggie", &none).as_deref(),
            Some("npx -y @augmentcode/auggie --acp")
        );
        assert_eq!(
            acp_preset_command_for("kilo", &|program| program == "kilo").as_deref(),
            Some("kilo acp")
        );
        assert_eq!(
            acp_preset_command_for("antigravity", &none).as_deref(),
            Some("agy acp --process-per-session")
        );
        assert_eq!(
            acp_preset_command_for("mi", &none).as_deref(),
            Some("mi acp")
        );
        assert!(acp_preset_command_for("missing", &none).is_none());

        assert_eq!(normalize_acp_agent_preset("pi-acp"), "pi");
        assert_eq!(normalize_acp_agent_preset("mi-agent"), "mi");
        assert_eq!(normalize_acp_agent_preset("miyu-agent"), "mi");
        assert_eq!(normalize_acp_agent_preset("opencode-v2"), "opencode");
        assert_eq!(normalize_acp_agent_preset("kimi-code"), "kimi");
        assert_eq!(normalize_acp_agent_preset("antigravity-acp"), "antigravity");
        assert_eq!(normalize_acp_agent_preset("github-copilot-cli"), "copilot");
        assert_eq!(normalize_acp_agent_preset("custom:legacy-agent"), "custom");
        let legacy = PluginConfig::from_settings(&json!({
            "acpAgent": "custom:legacy-agent",
            "acpCommand": "my-agent --acp"
        }));
        assert_eq!(legacy.acp_agent, "custom");
        assert_eq!(legacy.acp_command_line().as_deref(), Some("my-agent --acp"));
        let parsed = PluginConfig::from_settings(&json!({ "acpAgent": "opencode-v2" }));
        assert_eq!(parsed.acp_agent, "opencode");
        assert_eq!(parsed.acp_label(), "opencode");
    }

    #[test]
    fn resolves_npx_prefix_for_bundled_node_and_strips_verbatim_paths() {
        let none = |_: &str| false;
        let command = acp_preset_command_with("pi", &none, &|args| format!("node npx-cli {args}"));
        assert_eq!(command.as_deref(), Some("node npx-cli pi-acp"));

        #[cfg(windows)]
        {
            assert_eq!(
                strip_verbatim_prefix(std::path::PathBuf::from(r"\\?\D:\node")),
                std::path::PathBuf::from(r"D:\node")
            );
            assert_eq!(
                strip_verbatim_prefix(std::path::PathBuf::from(r"\\?\UNC\server\share\node")),
                std::path::PathBuf::from(r"\\server\share\node")
            );
        }
    }

    #[test]
    fn custom_acp_agent_has_no_injected_environment() {
        let cfg = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: "my-agent --acp".to_owned(),
            ..Default::default()
        };
        assert!(cfg.acp_environment().is_empty());
    }

    #[test]
    fn parses_context_window_and_clipboard_context() {
        let defaults = PluginConfig::default();
        assert_eq!(defaults.context_window, 0);
        assert!(!defaults.clipboard_context);
        assert_eq!(MultilineMode::Auto.as_str(), "auto");
        assert_eq!(MultilineMode::Always.as_str(), "always");
        assert_eq!(MultilineMode::Never.as_str(), "never");

        let cfg = PluginConfig::from_settings(&json!({
            "contextWindow": 32000,
            "clipboardContext": true
        }));
        assert_eq!(cfg.context_window, 32_000);
        assert!(cfg.clipboard_context);

        let cfg = PluginConfig::from_settings(&json!({ "contextWindow": " 4096 " }));
        assert_eq!(cfg.context_window, 4_096);
        let cfg = PluginConfig::from_settings(&json!({ "contextWindow": "bogus" }));
        assert_eq!(cfg.context_window, 0);
        assert!(PluginConfig::default().always_allow_tools.is_empty());
    }

    #[test]
    fn parses_always_allow_tools_from_array_and_csv() {
        let long = "a".repeat(65);
        let max = "b".repeat(64);
        let from_array = PluginConfig::from_settings(&json!({
            "alwaysAllowTools": [
                " run_command ",
                "edit_file",
                "Run_Command",
                "",
                "bad tool",
                "bad/name",
                "tool-1",
                long.clone(),
                max.clone()
            ]
        }));
        assert_eq!(
            from_array.always_allow_tools,
            vec!["run_command", "edit_file", "tool-1", max.as_str()]
        );

        let from_csv = PluginConfig::from_settings(&json!({
            "alwaysAllowTools": " read_file, run_command , READ_FILE, bad name, tool-2, tool-2 "
        }));
        assert_eq!(
            from_csv.always_allow_tools,
            vec!["read_file", "run_command", "tool-2"]
        );

        let invalid = PluginConfig::from_settings(&json!({ "alwaysAllowTools": 42 }));
        assert!(invalid.always_allow_tools.is_empty());

        assert_eq!(
            parse_always_allow_tools(" Read_File , run-command , x, !!! "),
            vec!["read_file", "run-command", "x"]
        );
        assert_eq!(
            format_always_allow_tools(&["read_file".to_owned(), "run_command".to_owned()]),
            "read_file, run_command"
        );
    }
