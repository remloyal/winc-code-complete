use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::acp::{
    choose_permission_option, permission_request, AcpError, Connection, PermissionDecision, INTERNAL,
    INVALID_PARAMS, METHOD_NOT_FOUND,
};
use crate::chat::{tools, AcpPermission};

use super::{
    terminals::{
        acp_terminal_create, acp_terminal_kill, acp_terminal_output, acp_terminal_release,
        format_tool_content, kill_terminals, terminal_lookup,
    },
    Engine, PendingRpcEntry, PendingRpcRequest,
};

impl Engine {
    pub(super) fn acp_request(&mut self, id: Value, method: &str, params: &Value) {
        let Some((conn, owner)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.conn_id))
        else {
            return;
        };
        match method {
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
                if let Some(rt) = self.chat.acp.as_ref() {
                    if let Some(current) = &rt.session_id {
                        if !session.is_empty() && current != session && subagent_name.is_none() {
                            conn.respond(&id, Ok(json!({ "outcome": { "outcome": "cancelled" } })));
                            return;
                        }
                    }
                }
                if let Some(old) = self.chat.acp_permission.take() {
                    old.conn.respond(
                        &old.request_id,
                        Ok(json!({ "outcome": { "outcome": "cancelled" } })),
                    );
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
                self.chat.acp_permission = Some(AcpPermission {
                    request_id: id,
                    conn,
                    session_id: (!session.is_empty()).then(|| session.to_owned()),
                    summary,
                    detail,
                    options,
                });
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
                let content = params
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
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
                let result = acp_terminal_create(owner, self.workspace_root.as_deref(), params);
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

    pub(in crate::host) fn answer_acp_permission(&mut self, decision: PermissionDecision) {
        let Some(pending) = self.chat.acp_permission.take() else {
            return;
        };
        let result = match choose_permission_option(&pending.options, decision) {
            Some(option) => {
                json!({ "outcome": { "outcome": "selected", "optionId": option.id } })
            }
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        };
        pending.conn.respond(&pending.request_id, Ok(result));
        self.render_chat_full();
    }

    pub(super) fn acp_cancel_request(&mut self, params: &Value) {
        let Some(request_id) = params.get("requestId") else {
            return;
        };
        let matches = self
            .chat
            .acp_permission
            .as_ref()
            .is_some_and(|pending| &pending.request_id == request_id);
        if !matches {
            return;
        }
        if let Some(pending) = self.chat.acp_permission.take() {
            pending.conn.respond(
                &pending.request_id,
                Ok(json!({ "outcome": { "outcome": "cancelled" } })),
            );
            self.render_chat_full();
        }
    }

    /// Cancels a running ACP turn: answers a pending permission as cancelled and sends
    /// `session/cancel`; the agent process stays alive for the next prompt.
    pub(in crate::host) fn stop_acp_turn(&mut self) {
        if let Some(pending) = self.chat.acp_permission.take() {
            pending.conn.respond(
                &pending.request_id,
                Ok(json!({ "outcome": { "outcome": "cancelled" } })),
            );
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
