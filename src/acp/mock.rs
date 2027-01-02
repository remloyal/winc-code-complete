use std::io::{BufRead, BufReader, Write};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use super::types::{INVALID_PARAMS, METHOD_NOT_FOUND};

/// Hidden mock ACP agent used by the e2e tests (`winc-complete --acp-mock`).
pub fn run_mock_agent() {
    fn send(out: &mut impl Write, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap_or_default();
        line.push('\n');
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    fn reply(out: &mut impl Write, id: &Value, result: Value) {
        send(out, json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }
    fn error_reply(out: &mut impl Write, id: &Value, code: i64, message: &str) {
        send(
            out,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": code, "message": message }
            }),
        );
    }
    fn update(out: &mut impl Write, session: &str, update: Value) {
        send(
            out,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": session, "update": update }
            }),
        );
    }
    fn chunk(out: &mut impl Write, session: &str, text: &str) {
        update(
            out,
            session,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            }),
        );
    }
    fn modes_payload(current: &str) -> Value {
        json!({
            "currentModeId": current,
            "availableModes": [
                { "id": "ask", "name": "Ask", "description": "Ask before acting" },
                { "id": "code", "name": "Code", "description": "Edit files directly" }
            ]
        })
    }
    fn config_payload(model: &str, verbosity: &str, fast: bool) -> Value {
        let many_models = std::env::var("WINC_ACP_MOCK_MANY_MODELS")
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let models: Vec<Value> = if many_models {
            (1..=40)
                .map(|number| {
                    json!({
                        "value": format!("mock-model-{number}"),
                        "name": format!("Mock Model {number}"),
                        "description": format!("Generated model {number}")
                    })
                })
                .collect()
        } else {
            vec![
                json!({ "value": "mock-model-1", "name": "Mock Model 1", "description": "Fast model" }),
                json!({ "value": "mock-model-2", "name": "Mock Model 2", "description": "Smart model" }),
            ]
        };
        json!([
            {
                "id": "model",
                "name": "Model",
                "description": "Model used by the agent",
                "category": "model",
                "type": "select",
                "currentValue": model,
                "options": models
            },
            {
                "id": "verbosity",
                "name": "Verbosity",
                "category": "behavior",
                "type": "select",
                "currentValue": verbosity,
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" }
                ]
            },
            {
                "id": "fast",
                "name": "Fast mode",
                "description": "Prefer faster responses",
                "category": "behavior",
                "type": "boolean",
                "currentValue": fast
            }
        ])
    }
    fn wait_reply(reader: &mut impl BufRead, id: u64, log: &dyn Fn(&str)) -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return Value::Null;
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_none()
                && message.get("id").and_then(Value::as_u64) == Some(id)
            {
                log(&format!("reply {id}: {message}"));
                return message;
            }
        }
    }

    let log_path = std::env::var_os("WINC_ACP_MOCK_LOG");
    let log = move |line: &str| {
        if let Some(path) = &log_path {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    };
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut session = String::from("mock-session-1");
    let mut cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut mode_current = String::from("ask");
    let mut model_current = String::from("mock-model-1");
    let mut verbosity_current = String::from("low");
    let mut fast_current = false;
    let mut subagent_session: Option<String> = None;
    let mut subagent_active = false;
    let mut subagent_count: u64 = 0;
    let mut authenticated = std::env::var("WINC_ACP_MOCK_AUTH_REQUIRED")
        .map(|value| value != "1" && !value.eq_ignore_ascii_case("true"))
        .unwrap_or(true);
    let terminal_auth = std::env::var("WINC_ACP_MOCK_TERMINAL_AUTH")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let no_resume = std::env::var("WINC_ACP_MOCK_NO_RESUME")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let resume_capability = if no_resume { Value::Null } else { json!({}) };
    let auth_marker = std::env::var_os("WINC_ACP_MOCK_AUTH_FILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("winc-complete-acp-mock-auth"));
    let fail_control = std::env::var("WINC_ACP_MOCK_FAIL_CONTROL")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let hang_init = std::env::var("WINC_ACP_MOCK_HANG_INIT")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let fail_mcp = std::env::var("WINC_ACP_MOCK_FAIL_MCP")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let reset_config_on_reopen = std::env::var("WINC_ACP_MOCK_RESET_CONFIG_ON_REOPEN")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let slow_ms = std::env::var("WINC_ACP_MOCK_SLOW_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(400);
    let protocol_version = std::env::var("WINC_ACP_MOCK_PROTOCOL_VERSION")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(|value| serde_json::from_str::<Value>(&value).unwrap_or(Value::String(value)))
        .unwrap_or_else(|| json!(1));
    let env_flag = |name: &str| {
        std::env::var(name)
            .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    };
    let mcp_acp = env_flag("WINC_ACP_MOCK_MCP_ACP");
    let session_status_mode = std::env::var("WINC_ACP_MOCK_SESSION_STATUS")
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty());
    let status_capability = if session_status_mode.is_some() {
        json!({})
    } else {
        Value::Null
    };
    let title_capability = if env_flag("WINC_ACP_MOCK_TITLE") {
        json!({})
    } else {
        Value::Null
    };
    let system_prompt_capability = match std::env::var("WINC_ACP_MOCK_SYSTEM_PROMPT") {
        Ok(value) if value.trim().eq_ignore_ascii_case("override") => {
            json!({ "mode": { "override": {} } })
        }
        Ok(value)
            if value == "1"
                || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("append") =>
        {
            json!({})
        }
        _ => Value::Null,
    };
    let mcp_servers_present = |params: &Value| {
        params
            .get("mcpServers")
            .and_then(Value::as_array)
            .is_some_and(|servers| !servers.is_empty())
    };
    let mut next_id = 100u64;
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            line.clear();
            continue;
        };
        line.clear();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            continue;
        };
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => {
                log(&format!("initialize: {params}"));
                if hang_init {
                    log("initialize hang");
                    continue;
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                            "protocolVersion": protocol_version.clone(),
                            "agentCapabilities": {
                                "loadSession": true,
                    "sessionCapabilities": {
                        "list": {},
                        "resume": resume_capability,
                        "close": {},
                        "delete": {},
                        "fork": {},
                        "additionalDirectories": {},
                        "status": status_capability,
                        "title": title_capability,
                        "systemPrompt": system_prompt_capability
                    },
                                "promptCapabilities": { "image": true, "embeddedContext": true },
                                "mcpCapabilities": { "http": true, "sse": false, "acp": mcp_acp }
                            },
                            "authMethods": if terminal_auth {
                                json!([
                                    {
                                        "id": "mock-terminal-login",
                                        "name": "Mock terminal login",
                                        "description": "Sign in from a terminal",
                                        "type": "terminal",
                                        "args": ["--terminal-login"],
                                        "env": { "WINC_ACP_MOCK_LOGIN": "1" }
                                    }
                                ])
                            } else {
                                json!([
                                    { "id": "mock-auth", "name": "Mock login", "description": "Mock sign-in" }
                                ])
                            }
                        }),
                );
            }
            "session/new" => {
                if let Some(dir) = params.get("cwd").and_then(Value::as_str) {
                    cwd = dir.to_owned();
                }
                log(&format!("session/new: {params}"));
                if !authenticated && !auth_marker.is_file() {
                    log("session/new auth required");
                    error_reply(&mut out, &id, -32000, "Authentication required");
                    continue;
                }
                if fail_mcp && mcp_servers_present(&params) {
                    log("session/new mcp servers rejected");
                    error_reply(
                        &mut out,
                        &id,
                        INVALID_PARAMS,
                        "MCP servers are not supported by the mock agent",
                    );
                    continue;
                }
                session = "mock-session-1".to_owned();
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(&mode_current),
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "session/set_mode" => {
                log(&format!("set_mode: {params}"));
                if fail_control {
                    log("set_mode failed");
                    error_reply(&mut out, &id, -32000, "Mock control request failed");
                    continue;
                }
                if let Some(mode) = params.get("modeId").and_then(Value::as_str) {
                    mode_current = mode.to_owned();
                }
                update(
                    &mut out,
                    &session,
                    json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode_current }),
                );
                reply(&mut out, &id, json!({}));
            }
            "session/set_config_option" => {
                log(&format!("set_config_option: {params}"));
                if fail_control {
                    log("set_config_option failed");
                    error_reply(&mut out, &id, -32000, "Mock control request failed");
                    continue;
                }
                if let (Some(config_id), Some(value)) = (
                    params.get("configId").and_then(Value::as_str),
                    params.get("value"),
                ) {
                    if config_id == "model" {
                        if let Some(value) = value.as_str() {
                            model_current = value.to_owned();
                        }
                    } else if config_id == "verbosity" {
                        if let Some(value) = value.as_str() {
                            verbosity_current = value.to_owned();
                        }
                    } else if config_id == "fast" {
                        if let Some(value) = value.as_bool() {
                            fast_current = value;
                        }
                    }
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "session/list" => {
                log(&format!("session/list: {params}"));
                let many_sessions = std::env::var("WINC_ACP_MOCK_MANY_SESSIONS")
                    .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
                    .unwrap_or(false);
                let sessions = if many_sessions {
                    json!([
                        {
                            "sessionId": session,
                            "cwd": cwd,
                            "title": "Alpha Session",
                            "updatedAt": "2026-01-03T00:00:00Z"
                        },
                        {
                            "sessionId": "mock-session-2",
                            "cwd": cwd,
                            "title": "Beta Session",
                            "updatedAt": "2026-01-02T00:00:00Z"
                        },
                        {
                            "sessionId": "mock-session-3",
                            "cwd": cwd,
                            "title": "Gamma Session",
                            "updatedAt": "2026-01-01T00:00:00Z"
                        }
                    ])
                } else {
                    json!([
                        {
                            "sessionId": session,
                            "cwd": cwd,
                            "title": "Mock session",
                            "updatedAt": "2026-01-01T00:00:00Z"
                        }
                    ])
                };
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessions": sessions,
                        "nextCursor": null
                    }),
                );
            }
            "session/status" => {
                log(&format!("session/status: {params}"));
                match session_status_mode.as_deref() {
                    Some("notfound") | Some("not_found") | Some("unknown") | Some("missing") => {
                        error_reply(&mut out, &id, -32002, "Session not found");
                    }
                    Some(status) => reply(&mut out, &id, json!({ "status": status })),
                    None => reply(&mut out, &id, json!({ "status": "saved" })),
                }
            }
            "session/set_title" => {
                log(&format!("session/set_title: {params}"));
                reply(&mut out, &id, json!({}));
            }
            "session/load" | "session/resume" => {
                log(&format!("{method}: {params}"));
                if fail_mcp && mcp_servers_present(&params) {
                    log(&format!("{method} mcp servers rejected"));
                    error_reply(
                        &mut out,
                        &id,
                        INVALID_PARAMS,
                        "MCP servers are not supported by the mock agent",
                    );
                    continue;
                }
                if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                    session = s.to_owned();
                }
                if method == "session/load" {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "user_message_chunk",
                            "content": { "type": "text", "text": "Previous question" }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Replayed session." }
                        }),
                    );
                }
                if reset_config_on_reopen {
                    model_current = "mock-model-1".to_owned();
                    verbosity_current = "low".to_owned();
                    fast_current = false;
                }
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": session,
                        "modes": modes_payload(&mode_current),
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "session/close" | "session/delete" => {
                log(&format!("{method}: {params}"));
                reply(&mut out, &id, json!({}));
            }
            "session/fork" => {
                log(&format!("session/fork: {params}"));
                if fail_mcp && mcp_servers_present(&params) {
                    log("session/fork mcp servers rejected");
                    error_reply(
                        &mut out,
                        &id,
                        INVALID_PARAMS,
                        "MCP servers are not supported by the mock agent",
                    );
                    continue;
                }
                let forked = "mock-session-forked".to_owned();
                session = forked.clone();
                reply(
                    &mut out,
                    &id,
                    json!({
                        "sessionId": forked,
                        "modes": modes_payload(&mode_current),
                        "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                    }),
                );
            }
            "authenticate" => {
                log(&format!("authenticate: {params}"));
                authenticated = true;
                reply(&mut out, &id, json!({}));
            }
            "session/prompt" => {
                if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
                    session = s.to_owned();
                }
                let prompt: String = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|block| block.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let block_types = params
                    .get("prompt")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|block| block.get("type").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                log(&format!("prompt: {prompt}"));
                log(&format!("prompt blocks: {block_types}"));
                if prompt.contains("ACP_DISCONNECT") {
                    log("disconnect trigger");
                    let _ = out.flush();
                    std::process::exit(0);
                }
                if prompt.contains("ACP_MODES") {
                    let long_description =
                        "Detailed agent guidance for a very long command description. ".repeat(20);
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "content": { "type": "text", "text": "Inspecting modes and options." }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "available_commands_update",
                            "availableCommands": [
                                { "name": "review", "description": "Review current changes" },
                                { "name": "test", "description": "Run the test suite" },
                                { "name": "compact", "description": "Compact agent session context" },
                                { "name": "export", "description": "Export agent session" },
                                { "name": "session", "description": "Show session stats" },
                                {
                                    "name": "autocompact",
                                    "description": "Toggle automatic context compaction",
                                    "input": { "hint": "on|off|toggle" }
                                },
                                { "name": "morph:plan", "description": "Plan with morph" },
                                { "name": "morph:work", "description": "Work with morph" },
                                { "name": "goal", "description": "Start a goal workflow" },
                                { "name": "goal-contract", "description": "Create a goal contract" },
                                { "name": "goal-status", "description": "Show goal status" },
                                {
                                    "name": "longcmd",
                                    "description": long_description.as_str()
                                },
                                {
                                    "name": "name",
                                    "description": "Set session display name",
                                    "input": { "hint": "<name>" }
                                }
                            ]
                        }),
                    );
                    verbosity_current = "high".to_owned();
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "config_option_update",
                            "configOptions": config_payload(&model_current, &verbosity_current, fast_current)
                        }),
                    );
                }
                if prompt.contains("ACP_PLAN_REMOVE") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "plan_removed",
                            "planId": "mock-plan"
                        }),
                    );
                } else if prompt.contains("ACP_PLAN") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "plan_update",
                            "plan": {
                                "type": "items",
                                "planId": "mock-plan",
                                "entries": [
                                    { "content": "Inspect files", "status": "completed", "priority": "high" },
                                    { "content": "Implement change", "status": "in_progress", "priority": "high" },
                                    { "content": "Run tests", "status": "pending", "priority": "medium" }
                                ]
                            }
                        }),
                    );
                }
                if prompt.contains("ACP_NOTICE") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "notice",
                            "severity": "warning",
                            "title": "Notice from mock"
                        }),
                    );
                }
                if prompt.contains("ACP_COMPACT") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_update",
                            "compactionId": "mock-compact",
                            "status": "in_progress"
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_summary_chunk",
                            "compactionId": "mock-compact",
                            "content": { "type": "text", "text": "Draft summary" }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "compaction_update",
                            "compactionId": "mock-compact",
                            "status": "completed",
                            "summary": [{ "type": "text", "text": "Final summary" }]
                        }),
                    );
                }
                if prompt.contains("ACP_SESSION_TITLE") {
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "session_info_update",
                            "title": "ACP Named Session",
                            "updatedAt": "2027-01-01T00:00:00Z"
                        }),
                    );
                }
                if prompt.contains("ACP_USAGE") {
                    let usage = json!({
                        "sessionUpdate": "usage_update",
                        "used": 12000,
                        "size": 200000,
                        "cost": { "amount": 0.25, "currency": "USD" }
                    });
                    log(&format!("usage_update: {usage}"));
                    update(&mut out, &session, usage);
                }
                if prompt.contains("ACP_CURRENT_MODE") {
                    mode_current = "code".to_owned();
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "current_mode_update",
                            "currentModeId": mode_current
                        }),
                    );
                }
                if prompt.contains("ACP_SUBAGENT") {
                    subagent_count += 1;
                    let child = format!("mock-subagent-{subagent_count}");
                    subagent_session = Some(child.clone());
                    subagent_active = true;
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "subagent_update",
                            "sessionId": child,
                            "title": "Research helper",
                            "description": "Inspects repository",
                            "cwd": cwd,
                            "capabilities": { "cancel": {} },
                            "state": { "state": "running" }
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": "sub-msg-a",
                            "content": { "type": "text", "text": "Inspecting files." }
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "messageId": "sub-thought-a",
                            "content": { "type": "text", "text": "Looking for entry points." }
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "sub-tool-1",
                            "title": "Read repository",
                            "kind": "read",
                            "status": "in_progress"
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": "sub-tool-1",
                            "title": "Read repository",
                            "kind": "read",
                            "status": "completed",
                            "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }]
                        }),
                    );
                    update(
                        &mut out,
                        &child,
                        json!({
                            "sessionUpdate": "session_message",
                            "messageId": "sub-answer-1",
                            "senderSessionId": child,
                            "recipientSessionId": session,
                            "content": { "type": "text", "text": "Found 3 files." }
                        }),
                    );
                    if prompt.contains("ACP_SUBAGENT_PERMISSION") {
                        let rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": child,
                                    "toolCall": {
                                        "toolCallId": "sub-call-perm",
                                        "title": "Run subagent command",
                                        "kind": "execute",
                                        "status": "pending",
                                        "rawInput": { "command": "cargo test" }
                                    },
                                    "options": [
                                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                    ]
                                }
                            }),
                        );
                        let response = wait_reply(&mut reader, rid, &log);
                        log(&format!("subagent permission response: {response}"));
                    }
                    if !prompt.contains("ACP_SUBAGENT_HOLD") {
                        subagent_active = false;
                        update(
                            &mut out,
                            &session,
                            json!({
                                "sessionUpdate": "subagent_update",
                                "sessionId": child,
                                "state": { "state": "idle", "stopReason": "end_turn" }
                            }),
                        );
                    }
                }
                if prompt.contains("ACP_IMAGE") {
                    let png = crate::chat::image::base64_encode(&[
                        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4,
                    ]);
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "image", "mimeType": "image/png", "data": png }
                        }),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "call_image",
                            "title": "Capture screenshot",
                            "kind": "execute",
                            "status": "completed",
                            "content": [
                                { "type": "content", "content": { "type": "text", "text": "screenshot ready" } },
                                { "type": "content", "content": { "type": "image", "mimeType": "image/png", "data": png } }
                            ]
                        }),
                    );
                }
                if prompt.contains("ACP_STUCK") {
                    log("stuck trigger");
                    chunk(&mut out, &session, "Stuck working.");
                    thread::sleep(Duration::from_secs(60));
                    log("stuck done");
                }
                if prompt.contains("ACP_SLOW") {
                    log("slow trigger");
                    thread::sleep(Duration::from_millis(slow_ms));
                    log("slow done");
                }
                chunk(&mut out, &session, "Hello from ACP.");
                if prompt.contains("ACP_MULTI_PERMISSION") {
                    let first_id = next_id;
                    next_id += 1;
                    let second_id = next_id;
                    next_id += 1;
                    for (rid, call_id, title) in [
                        (first_id, "call_multi_1", "First multi tool"),
                        (second_id, "call_multi_2", "Second multi tool"),
                    ] {
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": session,
                                    "toolCall": {
                                        "toolCallId": call_id,
                                        "title": title,
                                        "kind": "execute",
                                        "status": "pending",
                                        "rawInput": { "command": "cargo test" }
                                    },
                                    "options": [
                                        { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                        { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                                        { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                    ]
                                }
                            }),
                        );
                    }
                    let mut outcomes = Vec::new();
                    for (index, rid) in [first_id, second_id].into_iter().enumerate() {
                        let response = wait_reply(&mut reader, rid, &log);
                        log(&format!("multi permission {} response: {response}", index + 1));
                        let outcome = response
                            .pointer("/result/outcome/optionId")
                            .and_then(Value::as_str)
                            .or_else(|| {
                                response
                                    .pointer("/result/outcome/outcome")
                                    .and_then(Value::as_str)
                            })
                            .unwrap_or("cancelled")
                            .to_owned();
                        outcomes.push(outcome);
                    }
                    chunk(
                        &mut out,
                        &session,
                        &format!(" Multi outcomes: {}/{} ", outcomes[0], outcomes[1]),
                    );
                }
                if prompt.contains("permission") {
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "session/request_permission",
                            "params": {
                                "sessionId": session,
                                "toolCall": {
                                    "toolCallId": "call_perm",
                                    "title": "Run test command",
                                    "kind": "execute",
                                    "status": "pending",
                                    "rawInput": { "command": "cargo test" }
                                },
                                "options": [
                                    { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                                    { "optionId": "allow_always", "name": "Always allow", "kind": "allow_always" },
                                    { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                                ]
                            }
                        }),
                    );
                    let response = wait_reply(&mut reader, rid, &log);
                    let outcome = response
                        .pointer("/result/outcome/optionId")
                        .and_then(Value::as_str)
                        .or_else(|| {
                            response
                                .pointer("/result/outcome/outcome")
                                .and_then(Value::as_str)
                        })
                        .unwrap_or("cancelled");
                    chunk(
                        &mut out,
                        &session,
                        &format!(" Permission outcome: {outcome}."),
                    );
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": "call_perm",
                            "title": "Run test command",
                            "kind": "execute",
                            "status": "completed",
                            "rawInput": { "command": "cargo test" },
                            "content": [{ "type": "content", "content": { "type": "text", "text": "test ok" } }]
                        }),
                    );
                }
                if prompt.contains("write") {
                    let rid = next_id;
                    next_id += 1;
                    let path = std::path::Path::new(&cwd).join("acp_written.txt");
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "fs/write_text_file",
                            "params": {
                                "sessionId": session,
                                "path": path.to_string_lossy(),
                                "content": "hello acp\n"
                            }
                        }),
                    );
                    let response = wait_reply(&mut reader, rid, &log);
                    log(&format!("write response: {response}"));
                    chunk(
                        &mut out,
                        &session,
                        if response.get("error").is_some() {
                            " Write failed."
                        } else {
                            " Wrote file."
                        },
                    );
                }
                if prompt.contains("read") {
                    let rid = next_id;
                    next_id += 1;
                    let path = std::path::Path::new(&cwd).join("src/main.rs");
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "fs/read_text_file",
                            "params": { "sessionId": session, "path": path.to_string_lossy() }
                        }),
                    );
                    let response = wait_reply(&mut reader, rid, &log);
                    let content = response
                        .pointer("/result/content")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let first = content.lines().next().unwrap_or("").to_owned();
                    chunk(&mut out, &session, &format!(" Read: {first}."));
                }
                if prompt.contains("ACP_TERMINAL") {
                    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
                        ("cmd", vec!["/C", "echo hello"])
                    } else {
                        ("sh", vec!["-c", "echo hello"])
                    };
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "terminal/create",
                            "params": {
                                "sessionId": session,
                                "command": program,
                                "args": args,
                                "cwd": cwd
                            }
                        }),
                    );
                    let created = wait_reply(&mut reader, rid, &log);
                    log(&format!("terminal create: {created}"));
                    let terminal_id = created
                        .pointer("/result/terminalId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if terminal_id.is_empty() {
                        chunk(&mut out, &session, " Terminal create failed.");
                    } else {
                        update(
                            &mut out,
                            &session,
                            json!({
                                "sessionUpdate": "tool_call",
                                "toolCallId": "call_terminal",
                                "title": "Run terminal command",
                                "kind": "execute",
                                "status": "in_progress",
                                "rawInput": { "command": "echo hello" },
                                "content": [{ "type": "terminal", "terminalId": terminal_id }]
                            }),
                        );
                        let wait_rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": wait_rid,
                                "method": "terminal/wait_for_exit",
                                "params": { "sessionId": session, "terminalId": terminal_id }
                            }),
                        );
                        let waited = wait_reply(&mut reader, wait_rid, &log);
                        log(&format!("terminal wait: {waited}"));
                        let code = waited.pointer("/result/exitCode").and_then(Value::as_i64);
                        let output_rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": output_rid,
                                "method": "terminal/output",
                                "params": { "sessionId": session, "terminalId": terminal_id }
                            }),
                        );
                        let output = wait_reply(&mut reader, output_rid, &log);
                        log(&format!("terminal output: {output}"));
                        let text = output
                            .pointer("/result/output")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let release_rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": release_rid,
                                "method": "terminal/release",
                                "params": { "sessionId": session, "terminalId": terminal_id }
                            }),
                        );
                        let released = wait_reply(&mut reader, release_rid, &log);
                        log(&format!("terminal release: {released}"));
                        let released_ok = released.get("error").is_none();
                        let exit_text = code.map_or_else(|| "null".to_owned(), |c| c.to_string());
                        chunk(
                            &mut out,
                            &session,
                            &format!(
                                " Terminal exit: {exit_text}, output: {text}, released: {released_ok}."
                            ),
                        );
                    }
                }
                if mcp_acp {
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "mcp/message",
                            "params": {
                                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                                "requestId": "mock-mcp-init",
                                "method": "initialize",
                                "params": { "protocolVersion": "2024-11-05" },
                                "sessionId": session
                            }
                        }),
                    );
                    let init = wait_reply(&mut reader, rid, &log);
                    log(&format!("mcp initialize: {init}"));
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "mcp/message",
                            "params": {
                                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                                "requestId": "mock-mcp-tools",
                                "method": "tools/list",
                                "params": {},
                                "sessionId": session
                            }
                        }),
                    );
                    let list = wait_reply(&mut reader, rid, &log);
                    log(&format!("mcp tools/list: {list}"));
                    let tool_count = list
                        .pointer("/result/result/tools")
                        .and_then(Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "mcp/message",
                            "params": {
                                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                                "requestId": "mock-mcp-read",
                                "method": "tools/call",
                                "params": {
                                    "name": "read_file",
                                    "arguments": { "path": "src/main.rs" }
                                },
                                "sessionId": session
                            }
                        }),
                    );
                    let read = wait_reply(&mut reader, rid, &log);
                    log(&format!("mcp read_file: {read}"));
                    let read_first = read
                        .pointer("/result/result/content/0/text")
                        .and_then(Value::as_str)
                        .and_then(|text| text.lines().next())
                        .unwrap_or("")
                        .to_owned();
                    let rid = next_id;
                    next_id += 1;
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": rid,
                            "method": "mcp/message",
                            "params": {
                                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                                "requestId": "mock-mcp-folders",
                                "method": "tools/call",
                                "params": { "name": "list_workspace_folders", "arguments": {} },
                                "sessionId": session
                            }
                        }),
                    );
                    let folders = wait_reply(&mut reader, rid, &log);
                    log(&format!("mcp folders: {folders}"));
                    let folders_ok = folders
                        .pointer("/result/result/isError")
                        .and_then(Value::as_bool)
                        == Some(false);
                    chunk(
                        &mut out,
                        &session,
                        &format!(
                            " MCP tools: {tool_count}, read: {read_first}, folders: {folders_ok}."
                        ),
                    );
                    if prompt.contains("ACP_MCP_UNKNOWN") {
                        let rid = next_id;
                        next_id += 1;
                        send(
                            &mut out,
                            json!({
                                "jsonrpc": "2.0",
                                "id": rid,
                                "method": "mcp/message",
                                "params": {
                                    "serverId": "missing-server",
                                    "requestId": "mock-mcp-unknown",
                                    "method": "tools/list",
                                    "params": {},
                                    "sessionId": session
                                }
                            }),
                        );
                        let unknown = wait_reply(&mut reader, rid, &log);
                        log(&format!("mcp unknown response: {unknown}"));
                        let code = unknown
                            .pointer("/error/code")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        chunk(
                            &mut out,
                            &session,
                            &format!(" Unknown MCP: {code}."),
                        );
                    }
                }
                chunk(&mut out, &session, " Done.");
                reply(&mut out, &id, json!({ "stopReason": "end_turn" }));
            }
            "session/cancel" => {
                log(&format!("session/cancel: {params}"));
                let target = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if subagent_active && subagent_session.as_deref() == Some(target) {
                    subagent_active = false;
                    update(
                        &mut out,
                        &session,
                        json!({
                            "sessionUpdate": "subagent_update",
                            "sessionId": target,
                            "state": { "state": "idle", "stopReason": "cancelled" }
                        }),
                    );
                }
            }
            other => {
                log(&format!("unsupported: {other}"));
                if message.get("id").is_some() {
                    send(
                        &mut out,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": METHOD_NOT_FOUND, "message": format!("unsupported method {other}") }
                        }),
                    );
                }
            }
        }
    }
}
