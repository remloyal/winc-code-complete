use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::acp::{
    choose_permission_option, permission_request, AcpError, Connection, PermissionDecision, INTERNAL,
    INVALID_PARAMS, METHOD_NOT_FOUND,
};
use crate::chat::{tools, AcpPermission, AcpSubagent};
use crate::log_debug;

use super::{
    terminals::{
        acp_terminal_create, acp_terminal_kill, acp_terminal_output, acp_terminal_release,
        format_tool_content, kill_terminals, terminal_lookup,
    },
    Engine, PendingRpcEntry, PendingRpcRequest,
};

/// True when `session` is empty (legacy), the active main session, or a known subagent child.
fn acp_session_known(
    current_session: Option<&str>,
    subagents: &[AcpSubagent],
    session: &str,
) -> bool {
    session.is_empty()
        || current_session == Some(session)
        || subagents
            .iter()
            .any(|sub| !sub.session_id.is_empty() && sub.session_id == session)
}

/// True when a pending permission belongs to `conn` and matches the JSON-RPC request `id`.
fn acp_permission_matches(pending: &AcpPermission, conn: &Arc<Connection>, id: &Value) -> bool {
    Arc::ptr_eq(&pending.conn, conn) && &pending.request_id == id
}

/// Removes and answers as cancelled only the permissions belonging to `conn`.
pub(super) fn cancel_permissions_for_conn(
    permissions: &mut Vec<AcpPermission>,
    conn: &Arc<Connection>,
) {
    let mut kept = Vec::with_capacity(permissions.len());
    let mut cancelled = Vec::new();
    for pending in permissions.drain(..) {
        if Arc::ptr_eq(&pending.conn, conn) {
            cancelled.push(pending);
        } else {
            kept.push(pending);
        }
    }
    *permissions = kept;
    for pending in cancelled {
        pending.conn.respond(
            &pending.request_id,
            Ok(json!({ "outcome": { "outcome": "cancelled" } })),
        );
    }
}

fn acp_validate_session(
    current_session: Option<&str>,
    subagents: &[AcpSubagent],
    session: &str,
) -> Result<(), AcpError> {
    if acp_session_known(current_session, subagents, session) {
        Ok(())
    } else {
        Err(AcpError::new(INVALID_PARAMS, "Unknown session."))
    }
}

/// Handles an `mcp/message` request for the built-in workspace MCP server. The outer ACP
/// response is a success carrying the inner MCP outcome (`{ "result": ... }` or
/// `{ "error": {...} }`), while an unknown `serverId` is an outer invalid-params error.
fn acp_mcp_message_response(
    root: Option<&std::path::Path>,
    extra: &[PathBuf],
    params: &Value,
) -> Result<Value, AcpError> {
    let server_id = params.get("serverId").and_then(Value::as_str).unwrap_or("");
    let method = params.get("method").and_then(Value::as_str).unwrap_or("");
    log_debug!("acp mcp/message serverId={} method={}", server_id, method);
    if server_id != crate::workspace_mcp::ACP_SERVER_ID {
        return Err(AcpError::new(
            INVALID_PARAMS,
            format!("Unknown MCP server: {server_id}"),
        ));
    }
    let Some(root) = root else {
        return Ok(json!({
            "error": { "code": INTERNAL, "message": "no workspace folder is open" }
        }));
    };
    let inner_params = params.get("params").cloned().unwrap_or(Value::Null);
    Ok(crate::workspace_mcp::handle_inner_request(
        root,
        extra,
        method,
        &inner_params,
    ))
}

impl Engine {
    /// Reads and validates `params.sessionId`; empty ids stay accepted for compatibility.
    fn acp_request_session(&self, params: &Value) -> Result<String, AcpError> {
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let current = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| rt.session_id.as_deref());
        if let Err(err) = acp_validate_session(current, &self.chat.acp_subagents, session) {
            let delegated = !session.is_empty()
                && self
                    .chat
                    .delegated_acp_handles
                    .iter()
                    .any(|handle| handle.session_id.as_deref() == Some(session));
            if !delegated {
                return Err(err);
            }
        }
        Ok(session.to_owned())
    }

    /// Working directory reported by a subagent child session, when `session` is one.
    fn acp_subagent_cwd(&self, session: &str) -> Option<String> {
        if session.is_empty() {
            return None;
        }
        self.chat
            .acp_subagents
            .iter()
            .find(|sub| !sub.session_id.is_empty() && sub.session_id == session)
            .and_then(|sub| sub.cwd.clone())
            .filter(|cwd| !cwd.trim().is_empty())
    }

    pub(super) fn acp_request(&mut self, id: Value, method: &str, params: &Value) {
        let Some((conn, owner)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.conn_id))
        else {
            return;
        };
        self.acp_request_from(conn, owner, id, method, params);
    }

    /// Handles a client request from either the tab's main ACP connection or a delegated task
    /// connection. `owner` tags terminals so each connection is isolated.
    pub(in crate::host) fn acp_request_from(
        &mut self,
        conn: Arc<Connection>,
        owner: u64,
        id: Value,
        method: &str,
        params: &Value,
    ) {
        let request_session = if matches!(method, "fs/read_text_file" | "fs/write_text_file")
            || method.starts_with("terminal/")
        {
            match self.acp_request_session(params) {
                Ok(session) => Some(session),
                Err(err) => {
                    conn.respond(&id, Err(err));
                    return;
                }
            }
        } else {
            None
        };
        match method {
            "mcp/message" => {
                let extra: Vec<PathBuf> = self
                    .workspace_folders
                    .iter()
                    .filter(|folder| folder.is_dir())
                    .cloned()
                    .collect();
                match acp_mcp_message_response(self.workspace_root.as_deref(), &extra, params) {
                    Ok(inner) => conn.respond(&id, Ok(inner)),
                    Err(err) => conn.respond(&id, Err(err)),
                }
            }
            "session/request_permission" => {
                let session = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let subagent_name = if session.is_empty() {
                    None
                } else {
                    self.chat
                        .acp_subagents
                        .iter()
                        .find(|sub| !sub.session_id.is_empty() && sub.session_id == session)
                        .map(crate::chat::AcpSubagent::name)
                };
                let delegated_name = if session.is_empty() {
                    None
                } else {
                    self.chat
                        .delegated_acp_handles
                        .iter()
                        .find(|handle| {
                            handle.owner == owner && handle.session_id.as_deref() == Some(session)
                        })
                        .and_then(|handle| {
                            self.chat
                                .delegated_acp
                                .iter()
                                .find(|task| task.id == handle.task_id)
                                .map(|task| task.agent.clone())
                        })
                };
                if let Some(rt) = self.chat.acp.as_ref() {
                    if let Some(current) = &rt.session_id {
                        if !session.is_empty()
                            && current != session
                            && subagent_name.is_none()
                            && delegated_name.is_none()
                        {
                            conn.respond(&id, Ok(json!({ "outcome": { "outcome": "cancelled" } })));
                            return;
                        }
                    }
                }
                let Some((tool, options)) = permission_request(params) else {
                    conn.respond(
                        &id,
                        Err(AcpError::new(INVALID_PARAMS, "invalid permission request")),
                    );
                    return;
                };
                let mut summary = tool
                    .title
                    .clone()
                    .or_else(|| tool.target.clone())
                    .or_else(|| tool.kind.clone())
                    .unwrap_or_else(|| "tool".to_owned());
                if let Some(name) = &subagent_name {
                    summary = format!("{name} · {summary}");
                } else if let Some(name) = &delegated_name {
                    summary = format!("{name} · {summary}");
                }
                let mut detail = String::new();
                if let Some(kind) = &tool.kind {
                    detail.push_str(&format!("kind: {kind}\n"));
                }
                if let Some(target) = &tool.target {
                    detail.push_str(&format!("target: {target}\n"));
                }
                if let Some(input) = &tool.input {
                    detail.push_str(input);
                    detail.push('\n');
                }
                if let Some(items) = &tool.content {
                    let content = format_tool_content(items).join("\n");
                    if !content.trim().is_empty() {
                        detail.push_str("content: ");
                        detail.push_str(&tools::truncate_output(&content, 4000));
                        detail.push('\n');
                    }
                }
                detail.push_str("options: ");
                detail.push_str(
                    &options
                        .iter()
                        .map(|option| option.name.clone())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
                if !self
                    .chat
                    .acp_permissions
                    .iter()
                    .any(|pending| acp_permission_matches(pending, &conn, &id))
                {
                    self.chat.acp_permissions.push(AcpPermission {
                        request_id: id,
                        conn,
                        session_id: (!session.is_empty()).then(|| session.to_owned()),
                        summary,
                        detail,
                        options,
                    });
                }
                self.render_chat_full();
            }
            "fs/read_text_file" => {
                let result = self.acp_read_text_file(params);
                match result {
                    Ok(content) => conn.respond(&id, Ok(json!({ "content": content }))),
                    Err(err) => conn.respond(&id, Err(err)),
                }
            }
            "fs/write_text_file" => {
                let path = params
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let Some(content) = params
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                else {
                    conn.respond(
                        &id,
                        Err(AcpError::new(INVALID_PARAMS, "content is required.")),
                    );
                    return;
                };
                match self.acp_resolve_path(&path) {
                    Ok((resolved, display)) => {
                        let root = self.workspace_root.clone().unwrap_or_default();
                        let before = tools::read_file_text(&root, &resolved, &self.docs).ok();
                        let abs_path = resolved.to_string_lossy().replace('\\', "/");
                        let id_rpc = self.alloc_id();
                        self.pending.insert(
                            id_rpc,
                            PendingRpcEntry {
                                sent_at: Instant::now(),
                                tab_id: self.active_tab_id,
                                request: PendingRpcRequest::AcpWrite {
                                    request_id: id,
                                    conn,
                                    abs_path: abs_path.clone(),
                                    display_path: display,
                                    before,
                                    after: content.clone(),
                                },
                            },
                        );
                        self.rpc.request(
                            id_rpc,
                            "winc/writeFile",
                            json!({ "path": abs_path, "text": content }),
                        );
                    }
                    Err(message) => {
                        conn.respond(&id, Err(AcpError::new(INVALID_PARAMS, message)));
                    }
                }
            }
            "terminal/create" => {
                let session = request_session.as_deref().unwrap_or("");
                let subagent_cwd = self.acp_subagent_cwd(session);
                let result = acp_terminal_create(
                    owner,
                    self.workspace_root.as_deref(),
                    session,
                    subagent_cwd.as_deref().map(std::path::Path::new),
                    params,
                );
                match result {
                    Ok(value) => conn.respond(&id, Ok(value)),
                    Err(err) => conn.respond(&id, Err(err)),
                }
            }
            "terminal/output" => match acp_terminal_output(owner, params) {
                Ok(value) => conn.respond(&id, Ok(value)),
                Err(err) => conn.respond(&id, Err(err)),
            },
            "terminal/wait_for_exit" => match terminal_lookup(params, owner) {
                Ok(entry) => {
                    let conn = conn.clone();
                    let id = id.clone();
                    thread::spawn(move || {
                        let code = entry.wait_for_exit();
                        conn.respond(&id, Ok(json!({ "exitCode": code, "signal": null })));
                    });
                }
                Err(err) => conn.respond(&id, Err(err)),
            },
            "terminal/kill" => match acp_terminal_kill(owner, params) {
                Ok(value) => conn.respond(&id, Ok(value)),
                Err(err) => conn.respond(&id, Err(err)),
            },
            "terminal/release" => match acp_terminal_release(owner, params) {
                Ok(value) => conn.respond(&id, Ok(value)),
                Err(err) => conn.respond(&id, Err(err)),
            },
            other => {
                conn.respond(
                    &id,
                    Err(AcpError::new(
                        METHOD_NOT_FOUND,
                        format!("unsupported method {other}"),
                    )),
                );
            }
        }
    }

    fn acp_resolve_path(&mut self, input: &str) -> Result<(PathBuf, String), String> {
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            return Err("no workspace folder is open".to_owned());
        };
        let root_canon = root
            .canonicalize()
            .map_err(|e| format!("workspace root unavailable: {e}"))?;
        let resolved = tools::resolve_path(&root, input)?;
        let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
        let check = root.join(rel);
        let name = check.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check), name) {
            return Err("blocked by privacy policy".to_owned());
        }
        let display = tools::display_rel(&root, &resolved);
        Ok((resolved, display))
    }

    fn acp_read_text_file(&mut self, params: &Value) -> Result<String, AcpError> {
        let path = params.get("path").and_then(Value::as_str).unwrap_or("");
        if path.trim().is_empty() {
            return Err(AcpError::new(INVALID_PARAMS, "path is required."));
        }
        let (resolved, _) = self
            .acp_resolve_path(path)
            .map_err(|message| AcpError::new(INVALID_PARAMS, message))?;
        let root = self.workspace_root.clone().unwrap_or_default();
        let text = tools::read_file_text(&root, &resolved, &self.docs)
            .map_err(|message| AcpError::new(INTERNAL, message))?;
        let line = params
            .get("line")
            .and_then(Value::as_u64)
            .map(|n| n.max(1) as usize);
        let limit = params
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        if line.is_none() && limit.is_none() {
            return Ok(text);
        }
        let start = line.unwrap_or(1);
        let take = limit.unwrap_or(usize::MAX);
        Ok(text
            .lines()
            .skip(start - 1)
            .take(take)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    pub(in crate::host) fn acp_write_response(
        &mut self,
        request_id: &Value,
        conn: &Arc<Connection>,
        target: (&str, &str),
        staged: (Option<String>, String),
        msg: &Value,
    ) {
        let (abs_path, display_path) = target;
        let (before, after) = staged;
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            conn.respond(
                request_id,
                Err(AcpError::new(
                    INTERNAL,
                    format!("failed to write {display_path}: {detail}"),
                )),
            );
            return;
        }
        if let Some(existing) = self
            .chat
            .edited_paths
            .iter_mut()
            .find(|file| file.abs == abs_path)
        {
            existing.before = before;
            existing.after = after;
            existing.refresh_hunks();
        } else {
            self.chat.edited_paths.push(crate::chat::EditedFile::new(
                abs_path.to_owned(),
                display_path.to_owned(),
                before,
                after,
            ));
        }
        conn.respond(request_id, Ok(json!({})));
        self.render_chat_full();
    }

    /// Answers the pending ACP permission shown on the approval card (the oldest queued entry);
    /// later requests stay queued. Each entry responds on its own connection.
    pub(in crate::host) fn answer_acp_permission(&mut self, decision: PermissionDecision) {
        if self.chat.acp_permissions.is_empty() {
            return;
        }
        let pending = self.chat.acp_permissions.remove(0);
        let result = match choose_permission_option(&pending.options, decision) {
            Some(option) => {
                json!({ "outcome": { "outcome": "selected", "optionId": option.id } })
            }
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        };
        pending.conn.respond(&pending.request_id, Ok(result));
        self.render_chat_full();
    }

    pub(in crate::host) fn acp_cancel_request(
        &mut self,
        conn: &std::sync::Arc<crate::acp::Connection>,
        params: &Value,
    ) {
        let Some(request_id) = params.get("requestId") else {
            return;
        };
        let Some(index) = self
            .chat
            .acp_permissions
            .iter()
            .position(|pending| acp_permission_matches(pending, conn, request_id))
        else {
            return;
        };
        let pending = self.chat.acp_permissions.remove(index);
        pending.conn.respond(
            &pending.request_id,
            Ok(json!({ "outcome": { "outcome": "cancelled" } })),
        );
        self.render_chat_full();
    }

    /// Cancels a running main ACP turn: answers its connection's pending permissions as cancelled
    /// and sends `session/cancel`; delegated connections' permissions stay intact.
    pub(in crate::host) fn stop_acp_turn(&mut self) {
        if let Some(main_conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) {
            cancel_permissions_for_conn(&mut self.chat.acp_permissions, &main_conn);
        }
        if let Some(owner) = self.chat.acp.as_ref().map(|rt| rt.conn_id) {
            kill_terminals(owner);
        }
        if let Some(rt) = &self.chat.acp {
            if let Some(session_id) = &rt.session_id {
                rt.conn
                    .notify("session/cancel", json!({ "sessionId": session_id }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subagent(session_id: &str) -> AcpSubagent {
        AcpSubagent {
            session_id: session_id.to_owned(),
            ..Default::default()
        }
    }

    fn test_connection() -> Arc<Connection> {
        let launch = crate::acp::Launch {
            program: if cfg!(windows) { "cmd" } else { "sh" }.to_owned(),
            args: if cfg!(windows) {
                vec!["/C".to_owned(), "exit 0".to_owned()]
            } else {
                vec!["-c".to_owned(), "exit 0".to_owned()]
            },
            env: Vec::new(),
            raw_args: Vec::new(),
        };
        Connection::spawn(&launch, ".", |_| {}).expect("spawn test connection")
    }

    fn permission(conn: Arc<Connection>, request_id: Value) -> AcpPermission {
        AcpPermission {
            request_id,
            conn,
            session_id: Some("session".to_owned()),
            summary: "tool".to_owned(),
            detail: String::new(),
            options: Vec::new(),
        }
    }

    #[test]
    fn permissions_with_same_id_on_different_connections_do_not_collide() {
        let conn_a = test_connection();
        let conn_b = test_connection();
        let id = json!(7);
        let mut permissions = vec![permission(conn_a.clone(), id.clone())];
        assert!(!acp_permission_matches(&permissions[0], &conn_b, &id));
        assert!(acp_permission_matches(&permissions[0], &conn_a, &id));
        assert!(!acp_permission_matches(&permissions[0], &conn_a, &json!(8)));

        // Same JSON-RPC id from another connection is a distinct pending request.
        permissions.push(permission(conn_b.clone(), id.clone()));
        assert_eq!(permissions.len(), 2);

        // Cancelling for one connection leaves the other connection's request queued.
        cancel_permissions_for_conn(&mut permissions, &conn_a);
        assert_eq!(permissions.len(), 1);
        assert!(Arc::ptr_eq(&permissions[0].conn, &conn_b));
        assert_eq!(permissions[0].request_id, id);

        cancel_permissions_for_conn(&mut permissions, &conn_b);
        assert!(permissions.is_empty());
    }

    #[test]
    fn session_validation_accepts_empty_main_and_known_subagents() {
        let subagents = vec![subagent("child-1")];
        assert!(acp_session_known(None, &subagents, ""));
        assert!(acp_session_known(Some("main"), &subagents, "main"));
        assert!(acp_session_known(Some("main"), &subagents, "child-1"));
        assert!(!acp_session_known(Some("main"), &subagents, "child-2"));
        assert!(!acp_session_known(None, &subagents, "main"));
        assert!(!acp_session_known(
            Some("main"),
            &[subagent("")],
            "child-1"
        ));
    }

    #[test]
    fn unknown_session_maps_to_invalid_params() {
        let subagents = vec![subagent("child-1")];
        assert!(acp_validate_session(Some("main"), &subagents, "").is_ok());
        assert!(acp_validate_session(Some("main"), &subagents, "child-1").is_ok());
        let err = acp_validate_session(Some("main"), &subagents, "unknown").unwrap_err();
        assert_eq!(err.code, INVALID_PARAMS);
        assert_eq!(err.message, "Unknown session.");
    }

    #[test]
    fn mcp_message_builtin_workspace_server_outcomes() {
        let dir = std::env::temp_dir().join(format!(
            "winc_acp_mcp_message_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1\n").unwrap();

        let init = acp_mcp_message_response(
            Some(&dir),
            &[],
            &json!({
                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                "requestId": "r1",
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "winc", "{init}");

        let read = acp_mcp_message_response(
            Some(&dir),
            &[],
            &json!({
                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                "requestId": "r2",
                "method": "tools/call",
                "params": {
                    "name": "read_file",
                    "arguments": { "path": "src/main.rs" }
                }
            }),
        )
        .unwrap();
        assert_eq!(read["result"]["isError"], false, "{read}");
        assert_eq!(read["result"]["content"][0]["text"], "fn main() {}");

        let blocked = acp_mcp_message_response(
            Some(&dir),
            &[],
            &json!({
                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                "requestId": "r3",
                "method": "tools/call",
                "params": { "name": "read_file", "arguments": { "path": ".env" } }
            }),
        )
        .unwrap();
        assert_eq!(blocked["result"]["isError"], true, "{blocked}");

        let no_root = acp_mcp_message_response(
            None,
            &[],
            &json!({
                "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                "requestId": "r4",
                "method": "tools/list"
            }),
        )
        .unwrap();
        assert_eq!(no_root["error"]["code"], INTERNAL, "{no_root}");

        let unknown = acp_mcp_message_response(
            Some(&dir),
            &[],
            &json!({
                "serverId": "other-server",
                "requestId": "r5",
                "method": "tools/list"
            }),
        )
        .unwrap_err();
        assert_eq!(unknown.code, INVALID_PARAMS);
        assert!(unknown.message.contains("Unknown MCP server"), "{unknown:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
