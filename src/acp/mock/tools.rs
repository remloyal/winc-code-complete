use serde_json::{json, Value};

use super::Mock;

pub(super) fn subagent(mock: &mut Mock<'_>, prompt: &str) {
    mock.subagent_count += 1;
    let child = format!("mock-subagent-{}", mock.subagent_count);
    mock.subagent_session = Some(child.clone());
    mock.subagent_active = true;
    let session = mock.session.clone();
    let cwd = mock.cwd.clone();
    mock.update(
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
    mock.update(
        &child,
        json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": "sub-msg-a",
            "content": { "type": "text", "text": "Inspecting files." }
        }),
    );
    mock.update(
        &child,
        json!({
            "sessionUpdate": "agent_thought_chunk",
            "messageId": "sub-thought-a",
            "content": { "type": "text", "text": "Looking for entry points." }
        }),
    );
    mock.update(
        &child,
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "sub-tool-1",
            "title": "Read repository",
            "kind": "read",
            "status": "in_progress"
        }),
    );
    mock.update(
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
    mock.update(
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
        let rid = mock.next_request_id();
        mock.send(json!({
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
        }));
        let response = mock.wait_reply(rid);
        mock.log(&format!("subagent permission response: {response}"));
    }
    if !prompt.contains("ACP_SUBAGENT_HOLD") {
        mock.subagent_active = false;
        mock.update(
            &session,
            json!({
                "sessionUpdate": "subagent_update",
                "sessionId": child,
                "state": { "state": "idle", "stopReason": "end_turn" }
            }),
        );
    }
}

pub(super) fn multi_permission(mock: &mut Mock<'_>) {
    let session = mock.session.clone();
    let first_id = mock.next_request_id();
    let second_id = mock.next_request_id();
    for (rid, call_id, title) in [
        (first_id, "call_multi_1", "First multi tool"),
        (second_id, "call_multi_2", "Second multi tool"),
    ] {
        mock.send(json!({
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
        }));
    }
    let mut outcomes = Vec::new();
    for (index, rid) in [first_id, second_id].into_iter().enumerate() {
        let response = mock.wait_reply(rid);
        mock.log(&format!("multi permission {} response: {response}", index + 1));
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
    mock.chunk(
        &session,
        &format!(" Multi outcomes: {}/{} ", outcomes[0], outcomes[1]),
    );
}

pub(super) fn permission(mock: &mut Mock<'_>) {
    let session = mock.session.clone();
    let rid = mock.next_request_id();
    mock.send(json!({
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
    }));
    let response = mock.wait_reply(rid);
    let outcome = response
        .pointer("/result/outcome/optionId")
        .and_then(Value::as_str)
        .or_else(|| {
            response
                .pointer("/result/outcome/outcome")
                .and_then(Value::as_str)
        })
        .unwrap_or("cancelled");
    mock.chunk(
        &session,
        &format!(" Permission outcome: {outcome}."),
    );
    mock.update(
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

pub(super) fn write_file(mock: &mut Mock<'_>) {
    let session = mock.session.clone();
    let cwd = mock.cwd.clone();
    let rid = mock.next_request_id();
    let path = std::path::Path::new(&cwd).join("acp_written.txt");
    mock.send(json!({
        "jsonrpc": "2.0",
        "id": rid,
        "method": "fs/write_text_file",
        "params": {
            "sessionId": session,
            "path": path.to_string_lossy(),
            "content": "hello acp\n"
        }
    }));
    let response = mock.wait_reply(rid);
    mock.log(&format!("write response: {response}"));
    mock.chunk(
        &session,
        if response.get("error").is_some() {
            " Write failed."
        } else {
            " Wrote file."
        },
    );
}

pub(super) fn read_file(mock: &mut Mock<'_>) {
    let session = mock.session.clone();
    let cwd = mock.cwd.clone();
    let rid = mock.next_request_id();
    let path = std::path::Path::new(&cwd).join("src/main.rs");
    mock.send(json!({
        "jsonrpc": "2.0",
        "id": rid,
        "method": "fs/read_text_file",
        "params": { "sessionId": session, "path": path.to_string_lossy() }
    }));
    let response = mock.wait_reply(rid);
    let content = response
        .pointer("/result/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let first = content.lines().next().unwrap_or("").to_owned();
    mock.chunk(&session, &format!(" Read: {first}."));
}

pub(super) fn terminal(mock: &mut Mock<'_>) {
    let session = mock.session.clone();
    let cwd = mock.cwd.clone();
    let (program, args): (&str, Vec<&str>) = if cfg!(windows) {
        ("cmd", vec!["/C", "echo hello"])
    } else {
        ("sh", vec!["-c", "echo hello"])
    };
    let rid = mock.next_request_id();
    mock.send(json!({
        "jsonrpc": "2.0",
        "id": rid,
        "method": "terminal/create",
        "params": {
            "sessionId": session,
            "command": program,
            "args": args,
            "cwd": cwd
        }
    }));
    let created = mock.wait_reply(rid);
    mock.log(&format!("terminal create: {created}"));
    let terminal_id = created
        .pointer("/result/terminalId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if terminal_id.is_empty() {
        mock.chunk(&session, " Terminal create failed.");
    } else {
        mock.update(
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
        let wait_rid = mock.next_request_id();
        mock.send(json!({
            "jsonrpc": "2.0",
            "id": wait_rid,
            "method": "terminal/wait_for_exit",
            "params": { "sessionId": session, "terminalId": terminal_id }
        }));
        let waited = mock.wait_reply(wait_rid);
        mock.log(&format!("terminal wait: {waited}"));
        let code = waited.pointer("/result/exitCode").and_then(Value::as_i64);
        let output_rid = mock.next_request_id();
        mock.send(json!({
            "jsonrpc": "2.0",
            "id": output_rid,
            "method": "terminal/output",
            "params": { "sessionId": session, "terminalId": terminal_id }
        }));
        let output = mock.wait_reply(output_rid);
        mock.log(&format!("terminal output: {output}"));
        let text = output
            .pointer("/result/output")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        let release_rid = mock.next_request_id();
        mock.send(json!({
            "jsonrpc": "2.0",
            "id": release_rid,
            "method": "terminal/release",
            "params": { "sessionId": session, "terminalId": terminal_id }
        }));
        let released = mock.wait_reply(release_rid);
        mock.log(&format!("terminal release: {released}"));
        let released_ok = released.get("error").is_none();
        let exit_text = code.map_or_else(|| "null".to_owned(), |c| c.to_string());
        mock.chunk(
            &session,
            &format!(" Terminal exit: {exit_text}, output: {text}, released: {released_ok}."),
        );
    }
}

pub(super) fn mcp(mock: &mut Mock<'_>, prompt: &str) {
    let session = mock.session.clone();
    let rid = mock.next_request_id();
    mock.send(json!({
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
    }));
    let init = mock.wait_reply(rid);
    mock.log(&format!("mcp initialize: {init}"));
    let rid = mock.next_request_id();
    mock.send(json!({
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
    }));
    let list = mock.wait_reply(rid);
    mock.log(&format!("mcp tools/list: {list}"));
    let tool_count = list
        .pointer("/result/result/tools")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let rid = mock.next_request_id();
    mock.send(json!({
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
    }));
    let read = mock.wait_reply(rid);
    mock.log(&format!("mcp read_file: {read}"));
    let read_first = read
        .pointer("/result/result/content/0/text")
        .and_then(Value::as_str)
        .and_then(|text| text.lines().next())
        .unwrap_or("")
        .to_owned();
    let rid = mock.next_request_id();
    mock.send(json!({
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
    }));
    let folders = mock.wait_reply(rid);
    mock.log(&format!("mcp folders: {folders}"));
    let folders_ok = folders
        .pointer("/result/result/isError")
        .and_then(Value::as_bool)
        == Some(false);
    mock.chunk(
        &session,
        &format!(" MCP tools: {tool_count}, read: {read_first}, folders: {folders_ok}."),
    );
    if prompt.contains("ACP_MCP_UNKNOWN") {
        let rid = mock.next_request_id();
        mock.send(json!({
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
        }));
        let unknown = mock.wait_reply(rid);
        mock.log(&format!("mcp unknown response: {unknown}"));
        let code = unknown
            .pointer("/error/code")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        mock.chunk(&session, &format!(" Unknown MCP: {code}."));
    }
}
