use std::path::Path;

use serde_json::json;

use super::*;

#[test]
fn parses_image_message_and_tool_image_blocks() {
    let Update::Image(img) = update(&json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "image", "mimeType": "image/png", "data": "AAE=" }
    })) else {
        panic!("expected image update");
    };
    assert_eq!(img.mime, "image/png");
    assert_eq!(img.data, "AAE=");

    let Update::UserImage(user_img) = update(&json!({
        "sessionUpdate": "user_message_chunk",
        "content": { "type": "image", "mimeType": "image/jpeg", "data": "data:image/jpeg;base64,/9j/AA==" }
    })) else {
        panic!("expected user image update");
    };
    assert_eq!(user_img.mime, "image/jpeg");
    assert_eq!(user_img.data, "/9j/AA==");

    let Update::Tool(report) = update(&json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "t-img",
        "status": "completed",
        "content": [
            { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": "AAE=" } },
            { "type": "content", "content": { "type": "text", "text": "captured" } }
        ]
    })) else {
        panic!("expected tool image report");
    };
    assert_eq!(report.images.len(), 1);
    assert_eq!(report.images[0].data, "AAE=");
    assert_eq!(report.content, Some(vec![Content::Text("captured".into())]));
}

#[test]
fn parses_subagent_and_directed_updates() {
    let Update::Subagent(report) = update(&json!({
        "sessionUpdate": "subagent_update",
        "sessionId": "child-1",
        "title": "Worker",
        "description": "Does work",
        "cwd": "/tmp",
        "capabilities": { "cancel": {} },
        "state": { "state": "running" }
    })) else {
        panic!("expected subagent update");
    };
    assert_eq!(report.session, "child-1");
    assert_eq!(report.title, Some(Some("Worker".into())));
    assert_eq!(report.description, Some(Some("Does work".into())));
    assert_eq!(report.cwd, Some(Some("/tmp".into())));
    assert_eq!(report.cancel, Some(true));
    assert_eq!(report.work, Some(("in_progress".into(), None)));

    let Update::Subagent(failed) = update(&json!({
        "sessionUpdate": "subagent_update",
        "sessionId": "child-1",
        "title": null,
        "state": {
            "state": "idle",
            "stopReason": "error",
            "error": { "message": "boom" }
        }
    })) else {
        panic!("expected failed subagent update");
    };
    assert_eq!(failed.title, Some(None));
    assert_eq!(failed.work, Some(("failed".into(), Some("boom".into()))));

    let Update::Directed {
        id,
        sender,
        recipient,
        text,
        more,
    } = update(&json!({
        "sessionUpdate": "session_message",
        "messageId": "m1",
        "senderSessionId": "child-1",
        "recipientSessionId": "parent-1",
        "content": { "type": "text", "text": "Found 3 files." }
    }))
    else {
        panic!("expected directed message");
    };
    assert_eq!(id, "m1");
    assert_eq!(sender.as_deref(), Some("child-1"));
    assert_eq!(recipient.as_deref(), Some("parent-1"));
    assert_eq!(text, "Found 3 files.");
    assert!(!more);

    let Update::Directed { more, text, .. } = update(&json!({
        "sessionUpdate": "session_message_chunk",
        "messageId": "m1",
        "content": [
            { "type": "text", "text": "part 1" },
            { "type": "text", "text": "part 2" }
        ]
    })) else {
        panic!("expected directed chunk");
    };
    assert!(more);
    assert_eq!(text, "part 1\npart 2");
}

#[test]
fn parses_updates_and_permission_requests() {
    let message = update(&json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "hello" }
    }));
    assert_eq!(message, Update::Message("hello".into()));

    let tool = update(&json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "t1",
        "title": "Edit file",
        "kind": "edit",
        "status": "completed",
        "locations": [{ "path": "src/main.rs", "line": 12 }],
        "rawInput": { "path": "src/main.rs" },
        "content": [
            { "type": "content", "content": { "type": "text", "text": "done" } },
            { "type": "diff", "path": "src/main.rs", "oldText": "a", "newText": "b" }
        ]
    }));
    let Update::Tool(report) = tool else {
        panic!("expected tool update, got {tool:?}");
    };
    assert_eq!(report.id, "t1");
    assert_eq!(report.title.as_deref(), Some("Edit file"));
    assert_eq!(report.target.as_deref(), Some("src/main.rs:12"));
    let content = report.content.unwrap();
    assert_eq!(content[0], Content::Text("done".into()));
    assert_eq!(
        content[1],
        Content::Diff {
            path: "src/main.rs".into(),
            old: Some("a".into()),
            new: "b".into()
        }
    );

    let Update::Tool(terminal) = update(&json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "t2",
        "content": [{ "type": "terminal", "terminalId": "term-1" }]
    })) else {
        panic!("expected terminal tool update");
    };
    assert_eq!(
        terminal.content,
        Some(vec![Content::Terminal("term-1".into())])
    );

    let (tool, options) = permission_request(&json!({
        "sessionId": "s1",
        "toolCall": {
            "toolCallId": "t2",
            "title": "Run command",
            "kind": "execute",
            "rawInput": { "command": "cargo test" }
        },
        "options": [
            { "optionId": "a1", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "a2", "name": "Always", "kind": "allow_always" },
            { "optionId": "r1", "name": "Reject", "kind": "reject_once" }
        ]
    }))
    .unwrap();
    assert_eq!(tool.title.as_deref(), Some("Run command"));
    assert_eq!(
        choose_permission_option(&options, PermissionDecision::AllowOnce)
            .unwrap()
            .id,
        "a1"
    );
    assert_eq!(
        choose_permission_option(&options, PermissionDecision::AllowAlways)
            .unwrap()
            .id,
        "a2"
    );
    assert_eq!(
        choose_permission_option(&options, PermissionDecision::Deny)
            .unwrap()
            .id,
        "r1"
    );
    assert!(choose_permission_option(&options[..2], PermissionDecision::Deny).is_none());

    assert_eq!(
        parse_command_line(r#""C:\Program Files\agent.exe" --acp --flag 'two words'"#),
        vec![
            r"C:\Program Files\agent.exe".to_owned(),
            "--acp".to_owned(),
            "--flag".to_owned(),
            "two words".to_owned()
        ]
    );
    let launch = launch_for_command(r#""C:\Program Files\agent.exe" --acp"#).unwrap();
    assert_eq!(launch.program, r"C:\Program Files\agent.exe");
    assert_eq!(launch.args, vec!["--acp".to_owned()]);
    #[cfg(windows)]
    {
        let npx = launch_for_command("npx -y @agentclientprotocol/claude-agent-acp").unwrap();
        assert_eq!(npx.program, "cmd");
        assert_eq!(npx.args[0], "/C");
    }
}

#[test]
fn parses_notice_and_compaction_updates() {
    assert_eq!(
        update(&json!({
            "sessionUpdate": "notice",
            "severity": "warning",
            "title": "Workspace warning"
        })),
        Update::Notice {
            severity: "warning".into(),
            title: "Workspace warning".into(),
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "notice",
            "message": "Fallback message"
        })),
        Update::Notice {
            severity: "info".into(),
            title: "Fallback message".into(),
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compaction-1",
            "status": "in_progress"
        })),
        Update::Compaction {
            id: "compaction-1".into(),
            status: "in_progress".into(),
            summary: None,
            error: None,
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compaction-1",
            "status": "completed",
            "summary": [{ "type": "text", "text": "Summary line" }]
        })),
        Update::Compaction {
            id: "compaction-1".into(),
            status: "completed".into(),
            summary: Some(Some("Summary line".into())),
            error: None,
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compaction-1",
            "status": "completed",
            "summary": null,
            "error": null
        })),
        Update::Compaction {
            id: "compaction-1".into(),
            status: "completed".into(),
            summary: Some(None),
            error: Some(None),
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "compaction_update",
            "compactionId": "compaction-1",
            "status": "failed",
            "error": "budget exceeded"
        })),
        Update::Compaction {
            id: "compaction-1".into(),
            status: "failed".into(),
            summary: None,
            error: Some(Some("budget exceeded".into())),
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "compaction-1",
            "content": { "type": "text", "text": "more summary" }
        })),
        Update::CompactionSummary {
            id: "compaction-1".into(),
            text: "more summary".into(),
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "compaction_summary_chunk",
            "compactionId": "compaction-1",
            "content": null
        })),
        Update::Ignored
    );
}

#[test]
fn parses_plan_updates_and_removals() {
    assert_eq!(
        update(&json!({
            "sessionUpdate": "plan_update",
            "plan": {
                "type": "items",
                "planId": "plan-1",
                "entries": [
                    { "content": "Inspect files", "status": "completed", "priority": "high" },
                    { "content": "Implement change", "status": "in_progress", "priority": "high" }
                ]
            }
        })),
        Update::PlanEntries {
            plan_id: "plan-1".into(),
            entries: vec![
                ("Inspect files".into(), "completed".into()),
                ("Implement change".into(), "in_progress".into())
            ],
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "plan_update",
            "plan": {
                "type": "markdown",
                "planId": "plan-md",
                "content": "# Plan\n- [x] Done item\n- [ ] Next item\n"
            }
        })),
        Update::PlanEntries {
            plan_id: "plan-md".into(),
            entries: vec![
                ("Done item".into(), "completed".into()),
                ("Next item".into(), "pending".into())
            ],
        }
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "plan_update",
            "plan": { "type": "file", "planId": "plan-file", "uri": "file:///plan.md" }
        })),
        Update::PlanEntries {
            plan_id: "plan-file".into(),
            entries: vec![("Plan file: file:///plan.md".into(), "pending".into())],
        }
    );
    assert_eq!(
        update(&json!({ "sessionUpdate": "plan_removed", "planId": " plan-1 " })),
        Update::PlanRemoved("plan-1".into())
    );
    assert_eq!(
        update(&json!({ "sessionUpdate": "plan_removed" })),
        Update::Ignored
    );
}

#[test]
fn parses_user_message_chunk_and_auth_errors() {
    assert_eq!(
        update(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "Previous question" }
        })),
        Update::UserMessage("Previous question".into())
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "user_message_chunk",
            "content": "Replayed prompt"
        })),
        Update::UserMessage("Replayed prompt".into())
    );
    assert_eq!(
        update(&json!({ "sessionUpdate": "user_message_chunk" })),
        Update::Ignored
    );
    assert!(auth_error(&AcpError::new(
        -32000,
        "Authentication required"
    )));
    assert!(auth_error(&AcpError::new(AUTH_REQUIRED, "Nope")));
    assert!(auth_error(&AcpError::new(-32000, "Please sign in first")));
    assert!(!auth_error(&AcpError::new(-32000, "unsupported method")));
    assert!(!auth_error(&AcpError::new(
        METHOD_NOT_FOUND,
        "unsupported method session/foo"
    )));
}

#[test]
fn parses_auth_method_env_object_and_array() {
    let methods = auth_methods(&json!([
        {
            "id": "obj",
            "name": "Object env",
            "env": { "A": "1", "BAD=KEY": "x", "N": 2 }
        },
        {
            "id": "arr",
            "name": "Array env",
            "type": "terminal",
            "env": [
                { "name": "B", "value": "2" },
                { "name": " A ", "value": "1" },
                { "name": "BAD=KEY", "value": "x" },
                { "name": "", "value": "x" },
                { "name": "N", "value": 3 },
                { "value": "missing-name" }
            ]
        }
    ]));
    assert_eq!(methods.len(), 2);
    assert_eq!(methods[0].env, vec![("A".to_owned(), "1".to_owned())]);
    assert_eq!(
        methods[1].env,
        vec![
            ("B".to_owned(), "2".to_owned()),
            ("A".to_owned(), "1".to_owned())
        ]
    );
}

#[test]
fn validates_initialize_protocol_version() {
    let validate = super::parse::validate_protocol_version;
    assert!(validate(&json!({ "protocolVersion": 1 })).is_ok());
    assert!(validate(&json!({ "protocolVersion": 2 })).is_err());
    assert!(validate(&json!({})).is_err());
    assert!(validate(&json!({ "protocolVersion": "1" })).is_err());
}

#[test]
fn parses_capabilities_modes_and_config_options() {
    let caps = capabilities(&json!({
        "agentCapabilities": {
            "loadSession": true,
            "sessionCapabilities": {
                "list": {},
                "resume": true,
                "close": { "supported": true },
                "delete": false,
                "fork": {},
                "additionalDirectories": {},
                "status": {},
                "title": {},
                "systemPrompt": { "mode": { "override": {} } },
                "options": {},
                "archive": {}
            },
            "promptCapabilities": { "image": true, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": false, "acp": true },
            "providers": {},
            "auth": { "status": {}, "logout": {} },
            "quota": {}
        }
    }));
    assert_eq!(
        caps,
        Capabilities {
            load: true,
            list: true,
            resume: true,
            close: true,
            delete: false,
            fork: true,
            additional_directories: true,
            image: true,
            embedded_context: true,
            mcp_http: true,
            mcp_sse: false,
            mcp_acp: true,
            status: true,
            title: true,
            system_prompt: true,
            system_prompt_override: true,
            options: true,
            archive: true,
            providers: true,
            auth_status: true,
            auth_logout: true,
            quota: true,
        }
    );
    assert_eq!(capabilities(&json!({})), Capabilities::default());
    let no_override = capabilities(&json!({
        "agentCapabilities": {
            "sessionCapabilities": { "systemPrompt": true },
            "mcpCapabilities": { "acp": false }
        }
    }));
    assert!(no_override.system_prompt);
    assert!(!no_override.system_prompt_override);
    assert!(!no_override.mcp_acp);

    let methods = auth_methods(&json!([
        { "id": "login", "name": "Login", "description": "Sign in" },
        {
            "id": "term",
            "name": "",
            "type": "terminal",
            "args": ["--terminal-login", "two words"],
            "env": { "MOCK_LOGIN": "1", "BAD=KEY": "x" }
        },
        { "name": "missing id" }
    ]));
    assert_eq!(methods.len(), 2);
    assert_eq!(methods[0].id, "login");
    assert_eq!(methods[0].kind, "agent");
    assert!(methods[0].args.is_empty());
    assert!(methods[0].env.is_empty());
    assert_eq!(methods[1].name, "term");
    assert_eq!(methods[1].kind, "terminal");
    assert_eq!(
        methods[1].args,
        vec!["--terminal-login".to_owned(), "two words".to_owned()]
    );
    assert_eq!(
        methods[1].env,
        vec![("MOCK_LOGIN".to_owned(), "1".to_owned())]
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "session_info_update",
            "title": "  Named session  ",
            "updatedAt": "2027-01-01T00:00:00Z"
        })),
        Update::SessionInfo {
            title: Some("Named session".to_owned()),
            updated: Some("2027-01-01T00:00:00Z".to_owned()),
        }
    );
    assert_eq!(
        update(&json!({ "sessionUpdate": "session_info_update", "title": null })),
        Update::SessionInfo {
            title: None,
            updated: None,
        }
    );

    let modes = session_modes(&json!({
        "currentModeId": "code",
        "availableModes": [
            { "id": "ask", "name": "Ask", "description": "Ask first" },
            { "id": "code", "name": "Code" }
        ]
    }))
    .unwrap();
    assert_eq!(modes.current_mode_id, "code");
    assert_eq!(modes.available_modes.len(), 2);
    assert_eq!(modes.available_modes[0].description, "Ask first");
    assert_eq!(modes.available_modes[1].name, "Code");
    assert!(session_modes(&json!({})).is_none());
    let fallback = session_modes(&json!({
        "availableModes": [{ "id": "ask", "name": "Ask" }]
    }))
    .unwrap();
    assert_eq!(fallback.current_mode_id, "ask");

    let configs = config_options(&json!([
        {
            "id": "model",
            "name": "Model",
            "description": "Model used",
            "category": "model",
            "type": "select",
            "currentValue": "m2",
            "options": [
                { "group": "g", "name": "Group", "options": [
                    { "value": "m1", "name": "M1", "description": "fast" },
                    { "value": "m2", "name": "M2" }
                ] },
                { "value": "m3", "name": "M3" }
            ]
        },
        { "id": "fast", "name": "Fast", "type": "boolean", "currentValue": true }
    ]));
    assert_eq!(configs.len(), 2);
    assert_eq!(configs[0].id, "model");
    assert_eq!(configs[0].kind, ConfigOptionKind::Select);
    assert_eq!(configs[0].category.as_deref(), Some("model"));
    assert_eq!(configs[0].current_value, "m2");
    assert_eq!(configs[0].options.len(), 3);
    assert_eq!(configs[0].options[0].value, "m1");
    assert_eq!(configs[0].options[0].description, "fast");
    assert_eq!(configs[1].id, "fast");
    assert_eq!(configs[1].kind, ConfigOptionKind::Boolean);
    assert!(configs[1].boolean_value);
    assert_eq!(configs[1].current_value, "true");
    assert!(configs[1].options.is_empty());

    let (sessions, next) = listed_sessions(&json!({
        "sessions": [
            { "sessionId": "s1", "cwd": "/w", "title": "One", "updatedAt": "2026-01-01T00:00:00Z" },
            { "sessionId": "s2", "cwd": "/w", "title": "Archived", "archived": true },
            { "sessionId": "s3", "cwd": "/w", "sessionInfo": { "archived": {} } },
            { "sessionId": "" }
        ],
        "nextCursor": "c2"
    }));
    assert_eq!(sessions.len(), 3);
    assert_eq!(sessions[0].title.as_deref(), Some("One"));
    assert!(!sessions[0].archived);
    assert!(sessions[1].archived);
    assert!(sessions[2].archived);
    assert_eq!(next.as_deref(), Some("c2"));

    assert_eq!(
        update(&json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "hmm" }
        })),
        Update::Thought("hmm".into())
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                { "name": "review", "description": "Review" },
                {
                    "name": "name",
                    "description": "Set session display name",
                    "input": { "hint": "<name>" }
                }
            ]
        })),
        Update::Commands(vec![
            AcpCommand {
                name: "review".into(),
                description: "Review".into(),
                input_hint: None,
            },
            AcpCommand {
                name: "name".into(),
                description: "Set session display name".into(),
                input_hint: Some("<name>".into()),
            },
        ])
    );
    let Update::ConfigOptions(options) = update(&json!({
        "sessionUpdate": "config_option_update",
        "configOptions": [{
            "id": "model", "name": "Model", "type": "select",
            "currentValue": "m1", "options": [{ "value": "m1", "name": "M1" }]
        }]
    })) else {
        panic!("expected config option update");
    };
    assert_eq!(options[0].current_value, "m1");
    assert_eq!(
        update(&json!({ "sessionUpdate": "current_mode_update", "currentModeId": "code" })),
        Update::Mode("code".into())
    );
    assert_eq!(
        update(&json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 })),
        Update::Usage(AcpUsage {
            used: 1,
            size: 2,
            cost: None,
            currency: None,
        })
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "usage_update",
            "used": 12000,
            "size": 200000,
            "cost": { "amount": 0.25, "currency": "USD" }
        })),
        Update::Usage(AcpUsage {
            used: 12000,
            size: 200000,
            cost: Some(0.25),
            currency: Some("USD".into()),
        })
    );
    assert_eq!(
        update(&json!({
            "sessionUpdate": "usage_update",
            "used": 5,
            "size": 10,
            "cost": 1.5
        })),
        Update::Usage(AcpUsage {
            used: 5,
            size: 10,
            cost: Some(1.5),
            currency: None,
        })
    );

    assert_eq!(session_list_params("/w", None), json!({ "cwd": "/w" }));
    assert_eq!(
        session_list_params("/w", Some("next")),
        json!({ "cwd": "/w", "cursor": "next" })
    );
    assert_eq!(
        session_list_params_with_archived("/w", None, false),
        session_list_params("/w", None)
    );
    assert_eq!(
        session_list_params_with_archived("/w", Some("next"), true),
        json!({ "cwd": "/w", "cursor": "next", "archived": "include" })
    );
    assert_eq!(
        session_options_params("/w", &[], None),
        json!({ "cwd": "/w" })
    );
    assert_eq!(
        session_options_params("/w", &["/extra".to_owned()], Some(" s1 ")),
        json!({
            "cwd": "/w",
            "additionalDirectories": ["/extra"],
            "sessionId": "s1"
        })
    );
    let mcp = vec![json!({
        "name": "fs",
        "command": "npx",
        "args": ["-y", "server-fs"]
    })];
    assert_eq!(
        session_new_params("/w", &[]),
        json!({ "cwd": "/w", "mcpServers": [] })
    );
    assert_eq!(
        session_new_params("/w", &mcp),
        json!({ "cwd": "/w", "mcpServers": mcp })
    );
    assert_eq!(
        session_load_params("s1", "/w", &[]),
        json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": [] })
    );
    assert_eq!(
        session_load_params("s1", "/w", &mcp),
        json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": mcp })
    );
    assert_eq!(
        session_resume_params("s1", "/w", &mcp),
        json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": mcp })
    );
    assert_eq!(
        session_fork_params("s1", "/w", &mcp),
        json!({ "sessionId": "s1", "cwd": "/w", "mcpServers": mcp })
    );
    let extra = vec!["/extra-a".to_owned(), "/extra-b".to_owned()];
    assert_eq!(
        session_new_params_with_dirs("/w", &mcp, &extra),
        json!({
            "cwd": "/w",
            "mcpServers": mcp,
            "additionalDirectories": ["/extra-a", "/extra-b"]
        })
    );
    assert_eq!(
        session_resume_params_with_dirs("s1", "/w", &mcp, &extra),
        json!({
            "sessionId": "s1",
            "cwd": "/w",
            "mcpServers": mcp,
            "additionalDirectories": ["/extra-a", "/extra-b"]
        })
    );
    assert_eq!(
        session_load_params_with_dirs("s1", "/w", &mcp, &[]),
        session_load_params("s1", "/w", &mcp)
    );
    assert_eq!(
        session_fork_params_with_dirs("s1", "/w", &mcp, &extra)["additionalDirectories"],
        json!(["/extra-a", "/extra-b"])
    );
    let no_system_prompt = Capabilities::default();
    assert_eq!(
        with_system_prompt(session_new_params("/w", &mcp), &no_system_prompt, "Be brief.", "override"),
        session_new_params("/w", &mcp)
    );
    let prompt_caps = Capabilities {
        system_prompt: true,
        ..Default::default()
    };
    assert_eq!(
        with_system_prompt(session_new_params("/w", &mcp), &prompt_caps, "   ", "append"),
        session_new_params("/w", &mcp)
    );
    assert_eq!(
        with_system_prompt(session_new_params("/w", &mcp), &prompt_caps, "Be brief.", "append"),
        json!({
            "cwd": "/w",
            "mcpServers": mcp,
            "systemPrompt": {
                "mode": "append",
                "content": [{ "type": "text", "text": "Be brief." }]
            }
        })
    );
    assert_eq!(
        with_system_prompt(session_new_params("/w", &mcp), &prompt_caps, "Be brief.", "override")["systemPrompt"]["mode"],
        json!("append")
    );
    let override_caps = Capabilities {
        system_prompt: true,
        system_prompt_override: true,
        ..Default::default()
    };
    assert_eq!(
        with_system_prompt(session_load_params("s1", "/w", &mcp), &override_caps, "Be brief.", "override")["systemPrompt"],
        json!({
            "mode": "override",
            "content": [{ "type": "text", "text": "Be brief." }]
        })
    );
    assert_eq!(
        session_set_mode_params("s1", "code"),
        json!({ "sessionId": "s1", "modeId": "code" })
    );
    assert_eq!(
        session_set_config_option_params("s1", "model", &json!("m2")),
        json!({ "sessionId": "s1", "configId": "model", "value": "m2" })
    );
    assert_eq!(
        session_set_config_option_params("s1", "fast", &json!(true)),
        json!({
            "sessionId": "s1",
            "configId": "fast",
            "type": "boolean",
            "value": true
        })
    );
    assert_eq!(
        context_resource_uri("codebase", Some(Path::new("C:/tmp/proj"))),
        "winc-complete://context/codebase"
    );
    assert_eq!(
        context_resource_block("symbol:foo", "fn foo() {}", None),
        json!({
            "type": "resource",
            "resource": {
                "uri": "winc-complete://context/symbol%3Afoo",
                "mimeType": "text/plain",
                "text": "fn foo() {}"
            }
        })
    );
    let file = std::env::temp_dir().join(format!(
        "winc_complete_context_uri_{}.rs",
        std::process::id()
    ));
    let _ = std::fs::write(&file, "fn main() {}\n");
    let uri = context_resource_uri(&format!("{}:2-4", file.to_string_lossy()), None);
    assert!(uri.starts_with("file://"), "{uri}");
    assert!(uri.ends_with(".rs#L2-L4"), "{uri}");
    let _ = std::fs::remove_file(&file);
    assert_eq!(session_id_params("s1"), json!({ "sessionId": "s1" }));
    assert_eq!(authenticate_params("login"), json!({ "methodId": "login" }));
}

#[test]
fn parses_extended_status_providers_and_options() {
    let auth = auth_status(&json!({
        "state": "authenticated",
        "accounts": [{
            "label": "Account label",
            "description": "desc",
            "active": true,
            "name": "User Name",
            "email": "a@example.test",
            "organization": "Org"
        }]
    }));
    assert_eq!(auth.state, "authenticated");
    assert_eq!(auth.accounts.len(), 1);
    assert_eq!(auth.accounts[0].label, "Account label");
    assert!(auth.accounts[0].active);
    assert_eq!(
        auth_status_text(&json!({
            "state": "authenticated",
            "accounts": [{ "label": "Account label", "active": true }]
        })),
        "Authenticated · Account label (active)"
    );
    assert_eq!(
        auth_status_text(&json!({ "state": "unauthenticated", "accounts": [] })),
        "Unauthenticated"
    );

    let quota = quota_status(&json!({
        "pools": [{
            "poolId": "p1",
            "label": "Plan",
            "state": "ok",
            "meters": [{
                "meterId": "m1",
                "label": "Requests",
                "unit": "requests",
                "used": 120,
                "limit": 1000,
                "remaining": 880,
                "percent": 12,
                "status": "ok",
                "resetAt": "2027-01-03T00:00:00Z"
            }]
        }]
    }));
    assert_eq!(quota.pools.len(), 1);
    assert_eq!(quota.pools[0].meters[0].used, Some(120.0));
    let text = quota_status_text(&json!({
        "pools": [{
            "poolId": "p1",
            "label": "Plan",
            "state": "ok",
            "meters": [{
                "meterId": "m1",
                "label": "Requests",
                "unit": "requests",
                "used": 120,
                "limit": 1000,
                "percent": 12,
                "status": "ok"
            }]
        }]
    }));
    assert!(text.contains("Plan"), "{text}");
    assert!(text.contains("Requests"), "{text}");
    assert!(text.contains("120/1000 requests"), "{text}");
    assert!(text.contains("(12%)"), "{text}");
    assert!(text.contains("ok"), "{text}");

    let list = providers(&json!({
        "providers": [
            {
                "providerId": "p1",
                "supported": ["api-key", "oauth", "api-key"],
                "required": true,
                "current": {
                    "apiType": "api-key",
                    "baseUrl": "https://api.test",
                    "headers": { "X-Test": "1" }
                }
            },
            {
                "providerId": "p2",
                "supported": ["api-key"],
                "required": false,
                "current": null
            }
        ]
    }));
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].supported, vec!["api-key", "oauth"]);
    assert!(list[0].required);
    assert!(list[0].is_enabled());
    assert_eq!(
        list[0].current.as_ref().unwrap().base_url.as_deref(),
        Some("https://api.test")
    );
    assert_eq!(
        list[0].current.as_ref().unwrap().headers,
        vec![("X-Test".to_owned(), "1".to_owned())]
    );
    assert!(!list[1].is_enabled());

    let options = session_options(&json!({
        "modes": {
            "currentModeId": "code",
            "availableModes": [{ "id": "ask", "name": "Ask" }, { "id": "code", "name": "Code" }]
        },
        "configOptions": [{
            "id": "model",
            "name": "Model",
            "type": "select",
            "currentValue": "m1",
            "options": [{ "value": "m1", "name": "M1" }]
        }]
    }));
    assert_eq!(options.modes.unwrap().current_mode_id, "code");
    assert_eq!(options.config_options.len(), 1);
    assert_eq!(options.config_options[0].id, "model");
}

#[test]
fn parses_enumerated_argument_choices_from_input_hints() {
    let command = |hint: Option<&str>| AcpCommand {
        name: "demo".into(),
        description: "Demo".into(),
        input_hint: hint.map(str::to_owned),
    };
    assert_eq!(
        command_argument_choices(&command(Some("on|off|toggle"))),
        vec!["on", "off", "toggle"]
    );
    assert_eq!(
        command_argument_choices(&command(Some("(no args to show) all | one-at-a-time"))),
        vec!["all", "one-at-a-time"]
    );
    assert!(command_argument_choices(&command(Some("<name>"))).is_empty());
    assert!(command_argument_choices(&command(Some("optional arguments"))).is_empty());
    assert!(command_argument_choices(&command(None)).is_empty());
}
