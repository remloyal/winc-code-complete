use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

use super::Mock;

pub(super) fn handle(mock: &mut Mock<'_>, id: &Value, params: &Value) {
    if let Some(s) = params.get("sessionId").and_then(Value::as_str) {
        mock.session = s.to_owned();
    }
    let session = mock.session.clone();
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
    mock.log(&format!("prompt: {prompt}"));
    mock.log(&format!("prompt blocks: {block_types}"));
    if prompt.contains("ACP_DISCONNECT") {
        mock.log("disconnect trigger");
        let _ = mock.out.flush();
        std::process::exit(0);
    }
    if prompt.contains("ACP_MODES") {
        let long_description =
            "Detailed agent guidance for a very long command description. ".repeat(20);
        mock.update(
            &session,
            json!({
                "sessionUpdate": "agent_thought_chunk",
                "content": { "type": "text", "text": "Inspecting modes and options." }
            }),
        );
        mock.update(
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
        mock.verbosity_current = "high".to_owned();
        let config_options = super::session::config_payload(
            &mock.model_current,
            &mock.verbosity_current,
            mock.fast_current,
        );
        mock.update(
            &session,
            json!({
                "sessionUpdate": "config_option_update",
                "configOptions": config_options
            }),
        );
    }
    if prompt.contains("ACP_PLAN_REMOVE") {
        mock.update(
            &session,
            json!({
                "sessionUpdate": "plan_removed",
                "planId": "mock-plan"
            }),
        );
    } else if prompt.contains("ACP_PLAN") {
        mock.update(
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
        mock.update(
            &session,
            json!({
                "sessionUpdate": "notice",
                "severity": "warning",
                "title": "Notice from mock"
            }),
        );
    }
    if prompt.contains("ACP_COMPACT") {
        mock.update(
            &session,
            json!({
                "sessionUpdate": "compaction_update",
                "compactionId": "mock-compact",
                "status": "in_progress"
            }),
        );
        mock.update(
            &session,
            json!({
                "sessionUpdate": "compaction_summary_chunk",
                "compactionId": "mock-compact",
                "content": { "type": "text", "text": "Draft summary" }
            }),
        );
        mock.update(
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
        mock.update(
            &session,
            json!({
                "sessionUpdate": "session_info_update",
                "title": "ACP Named Session",
                "updatedAt": "2027-01-01T00:00:00Z"
            }),
        );
    }
    if prompt.contains("ACP_QUOTA_UPDATE") {
        let quota = json!({
            "pools": [{
                "poolId": "mock-pool",
                "label": "Updated Plan",
                "state": "warning",
                "meters": [{
                    "meterId": "requests",
                    "label": "Requests",
                    "unit": "requests",
                    "used": 900,
                    "limit": 1000,
                    "percent": 90,
                    "status": "warning"
                }]
            }]
        });
        mock.log(&format!("quota/status_update: {quota}"));
        mock.send(json!({
            "jsonrpc": "2.0",
            "method": "quota/status_update",
            "params": quota
        }));
    }
    if prompt.contains("ACP_USAGE") {
        let usage = json!({
            "sessionUpdate": "usage_update",
            "used": 12000,
            "size": 200000,
            "cost": { "amount": 0.25, "currency": "USD" }
        });
        mock.log(&format!("usage_update: {usage}"));
        mock.update(&session, usage);
    }
    if prompt.contains("ACP_CURRENT_MODE") {
        mock.mode_current = "code".to_owned();
        let current = mock.mode_current.clone();
        mock.update(
            &session,
            json!({
                "sessionUpdate": "current_mode_update",
                "currentModeId": current
            }),
        );
    }
    if prompt.contains("ACP_SUBAGENT") {
        super::tools::subagent(mock, &prompt);
    }
    if prompt.contains("ACP_IMAGE") {
        let png = crate::chat::image::base64_encode(&[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4,
        ]);
        mock.update(
            &session,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "image", "mimeType": "image/png", "data": png }
            }),
        );
        mock.update(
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
        mock.log("stuck trigger");
        mock.chunk(&session, "Stuck working.");
        thread::sleep(Duration::from_secs(60));
        mock.log("stuck done");
    }
    if prompt.contains("ACP_SLOW") {
        mock.log("slow trigger");
        thread::sleep(Duration::from_millis(mock.slow_ms));
        mock.log("slow done");
    }
    mock.chunk(&session, "Hello from ACP.");
    if prompt.contains("ACP_MULTI_PERMISSION") {
        super::tools::multi_permission(mock);
    }
    if prompt.contains("permission") {
        super::tools::permission(mock);
    }
    if prompt.contains("write") {
        super::tools::write_file(mock);
    }
    if prompt.contains("read") {
        super::tools::read_file(mock);
    }
    if prompt.contains("ACP_TERMINAL") {
        super::tools::terminal(mock);
    }
    if mock.mcp_acp {
        super::tools::mcp(mock, &prompt);
    }
    mock.chunk(&session, " Done.");
    mock.reply(id, json!({ "stopReason": "end_turn" }));
}
