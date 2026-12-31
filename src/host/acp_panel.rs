//! External ACP agent backend for the chat panel: spawns an ACP agent process, runs
//! `initialize` / `session/new` / `session/prompt`, streams `session/update` notifications into
//! the existing chat session, maps permission requests to the approval card, and routes
//! `fs/read_text_file` / `fs/write_text_file` through the editor and staged writes.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::acp::{
    choose_permission_option, launch_for_command, permission_request, update, AcpError, AcpEvent,
    Connection, Content, Incoming, PermissionDecision, Update, INTERNAL, INVALID_PARAMS,
    METHOD_NOT_FOUND,
};
use crate::autocomplete::WorkerEvent;
use crate::chat::session::{ChatMessage, ToolCall};
use crate::chat::tools;
use crate::chat::{AcpPermission, AcpRuntime, CHAT_FLUSH_INTERVAL};
use crate::i18n::UiLocale;
use crate::{log_debug, log_warn};

use super::{Engine, PendingRpcEntry, PendingRpcRequest};

impl Engine {
    fn acp_text(&self, en: &str, zh: &str) -> String {
        match self.locale {
            UiLocale::En => en.to_owned(),
            UiLocale::Zh => zh.to_owned(),
        }
    }

    /// Stops the ACP agent process (if any) and clears ACP state. Called when a conversation is
    /// reset/switched, the mode changes, settings change, the workspace changes, or on exit.
    pub fn chat_reset_acp(&mut self) {
        self.chat.acp_permission = None;
        self.chat.todo_items.clear();
        self.chat.symbol_lookup = None;
        if let Some(rt) = self.chat.acp.take() {
            rt.conn.stop(rt.session_id);
        }
    }

    /// Sends a prompt to the ACP agent, starting it (and a new session) on first use.
    pub(super) fn start_acp_prompt(&mut self, seq: u64, blocks: Vec<Value>) -> bool {
        let Some(command) = self.config.acp_command_line() else {
            let message = self.acp_text(
                "ACP agent command is not configured (set acpAgent or acpCommand in plugin settings).",
                "未配置 ACP agent 命令（请在插件设置中选择 acpAgent 或填写 acpCommand）。",
            );
            self.finish_chat_error(message);
            return false;
        };
        let cwd = self
            .workspace_root
            .as_ref()
            .map(|root| root.to_string_lossy().into_owned())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|dir| dir.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| ".".to_owned());

        if self.chat.acp.is_none() {
            let launch = match launch_for_command(&command) {
                Ok(launch) => launch,
                Err(err) => {
                    let message = match self.locale {
                        UiLocale::En => format!("Invalid ACP agent command: {err}"),
                        UiLocale::Zh => format!("ACP agent 命令无效：{err}"),
                    };
                    self.finish_chat_error(message);
                    return false;
                }
            };
            let worker_tx = self.worker_tx.clone();
            let conn = match Connection::spawn(&launch, &cwd, move |incoming| {
                let _ = worker_tx.send(WorkerEvent::Acp {
                    event: AcpEvent::Incoming { incoming },
                });
            }) {
                Ok(conn) => conn,
                Err(err) => {
                    let message = match self.locale {
                        UiLocale::En => format!("Could not start ACP agent `{command}`: {err}"),
                        UiLocale::Zh => format!("无法启动 ACP agent `{command}`：{err}"),
                    };
                    self.finish_chat_error(message);
                    return false;
                }
            };
            self.chat.acp = Some(AcpRuntime {
                conn: conn.clone(),
                session_id: None,
            });
            let worker_tx = self.worker_tx.clone();
            let thread_conn = conn.clone();
            let thread_cwd = cwd.clone();
            std::thread::spawn(move || {
                let started = (|| -> Result<String, AcpError> {
                    let init = thread_conn.request(
                        "initialize",
                        json!({
                            "protocolVersion": 1,
                            "clientCapabilities": {
                                "fs": { "readTextFile": true, "writeTextFile": true }
                            },
                            "clientInfo": {
                                "name": "winc-complete",
                                "version": env!("CARGO_PKG_VERSION")
                            }
                        }),
                    )?;
                    log_debug!("acp initialize: {}", init);
                    let session = thread_conn.request(
                        "session/new",
                        json!({ "cwd": thread_cwd, "mcpServers": [] }),
                    )?;
                    let session_id = session
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            AcpError::new(INTERNAL, "session/new did not return a sessionId")
                        })?;
                    let _ = worker_tx.send(WorkerEvent::Acp {
                        event: AcpEvent::SessionReady {
                            seq,
                            session_id: session_id.clone(),
                        },
                    });
                    Ok(session_id)
                })();
                match started {
                    Ok(session_id) => {
                        let result = thread_conn.request(
                            "session/prompt",
                            json!({ "sessionId": session_id, "prompt": blocks }),
                        );
                        let _ = worker_tx.send(WorkerEvent::Acp {
                            event: AcpEvent::PromptDone { seq, result },
                        });
                    }
                    Err(err) => {
                        let _ = worker_tx.send(WorkerEvent::Acp {
                            event: AcpEvent::PromptDone {
                                seq,
                                result: Err(err),
                            },
                        });
                    }
                }
            });
            self.chat.session.notice =
                Some(self.acp_text("Connecting to the ACP agent…", "正在连接 ACP agent…"));
            self.render_chat_full();
            return true;
        }

        let Some(rt) = self.chat.acp.as_ref() else {
            return false;
        };
        let Some(session_id) = rt.session_id.clone() else {
            let message = self.acp_text(
                "ACP session is not ready yet; try again in a moment.",
                "ACP 会话尚未就绪，请稍后重试。",
            );
            self.finish_chat_error(message);
            return false;
        };
        let conn = rt.conn.clone();
        let worker_tx = self.worker_tx.clone();
        std::thread::spawn(move || {
            let result = conn.request(
                "session/prompt",
                json!({ "sessionId": session_id, "prompt": blocks }),
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                event: AcpEvent::PromptDone { seq, result },
            });
        });
        true
    }

    pub fn chat_acp_event(&mut self, event: AcpEvent) {
        match event {
            AcpEvent::SessionReady { seq, session_id } => {
                if seq == self.chat.stream_seq {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        rt.session_id = Some(session_id);
                    }
                    if self.chat.session.streaming {
                        self.chat.session.notice = None;
                        self.render_chat_full();
                    }
                }
            }
            AcpEvent::PromptDone { seq, result } => self.acp_prompt_done(seq, result),
            AcpEvent::Incoming { incoming } => match incoming {
                Incoming::Notification { method, params } => {
                    self.acp_notification(&method, &params);
                }
                Incoming::Request { id, method, params } => {
                    self.acp_request(id, &method, &params);
                }
                Incoming::Closed => self.acp_closed(),
            },
        }
    }

    fn acp_prompt_done(&mut self, seq: u64, result: Result<Value, AcpError>) {
        if seq != self.chat.stream_seq || !self.chat.session.streaming {
            return;
        }
        self.chat.acp_permission = None;
        match result {
            Ok(value) => {
                let stop = value
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .unwrap_or("end_turn");
                match stop {
                    "end_turn" => {
                        if self.chat.session.stream_buf.trim().is_empty() {
                            let message = self.acp_text(
                                "ACP agent returned an empty reply.",
                                "ACP agent 返回了空回复。",
                            );
                            self.chat.session.finish_stream(Err(message));
                        } else {
                            self.chat.session.finish_stream(Ok(String::new()));
                        }
                    }
                    "cancelled" => {
                        self.chat.session.stop_stream();
                        self.chat.session.notice = Some(self.acp_text("Stopped.", "已停止。"));
                    }
                    other => {
                        let message = match self.locale {
                            UiLocale::En => format!("ACP agent stopped: {other}"),
                            UiLocale::Zh => format!("ACP agent 已停止：{other}"),
                        };
                        self.chat.session.finish_stream(Err(message));
                    }
                }
                self.render_chat_full();
            }
            Err(err) => {
                if err.code == crate::acp::CLOSED {
                    self.chat_reset_acp();
                }
                let message = match self.locale {
                    UiLocale::En => format!("ACP agent error ({}): {}", err.code, err.message),
                    UiLocale::Zh => format!("ACP agent 错误（{}）：{}", err.code, err.message),
                };
                self.finish_chat_error(message);
            }
        }
    }

    fn acp_notification(&mut self, method: &str, params: &Value) {
        if method != "session/update" {
            return;
        }
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let Some(rt) = self.chat.acp.as_ref() else {
            return;
        };
        match &rt.session_id {
            Some(current) if !session.is_empty() && current != session => return,
            None if !session.is_empty() => {
                if let Some(rt) = self.chat.acp.as_mut() {
                    rt.session_id = Some(session.to_owned());
                }
            }
            _ => {}
        }
        let Some(update_value) = params.get("update") else {
            return;
        };
        match update(update_value) {
            Update::Message(text) => {
                if !self.chat.session.streaming || text.is_empty() {
                    return;
                }
                self.chat.session.append_delta(&text);
                if self.chat.open {
                    self.chat.dirty_stream = true;
                    if self.chat.flush_at.is_none() {
                        self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
                    }
                }
            }
            Update::Tool(report) => self.acp_record_tool(&report),
            Update::Plan(entries) => {
                self.chat.todo_items = entries
                    .iter()
                    .filter(|(content, _)| !content.trim().is_empty())
                    .map(|(content, status)| crate::chat::TodoItem {
                        text: content.trim().chars().take(160).collect(),
                        status: match status.as_str() {
                            "completed" => crate::chat::TodoStatus::Completed,
                            "in_progress" | "in-progress" => crate::chat::TodoStatus::InProgress,
                            _ => crate::chat::TodoStatus::Pending,
                        },
                    })
                    .collect();
                self.render_chat_full();
            }
            Update::Thought(_) | Update::Commands(_) | Update::Ignored => {}
        }
    }

    fn acp_record_tool(&mut self, report: &crate::acp::ToolReport) {
        if report.id.is_empty() {
            return;
        }
        let id = report.id.clone();
        let title = report
            .title
            .clone()
            .or_else(|| report.target.clone())
            .or_else(|| report.kind.clone())
            .unwrap_or_else(|| "tool".to_owned());
        let known = self
            .chat
            .session
            .current()
            .messages
            .iter()
            .any(|message| message.tool_calls.iter().any(|call| call.id == id));
        if !known {
            self.chat
                .session
                .current_mut()
                .messages
                .push(ChatMessage::assistant_tool_calls(
                    "",
                    vec![ToolCall {
                        id: id.clone(),
                        name: title,
                        arguments: report.input.clone().unwrap_or_default(),
                    }],
                ));
            self.chat.session.save();
        }
        if let Some(items) = &report.content {
            let mut parts = Vec::new();
            for item in items {
                match item {
                    Content::Text(text) => parts.push(text.clone()),
                    Content::Diff { path, new, .. } => parts.push(format!(
                        "diff {path} ({} lines)",
                        new.lines().count().max(1)
                    )),
                }
            }
            let text = parts.join("\n");
            if !text.trim().is_empty() {
                let duplicate = self
                    .chat
                    .session
                    .current()
                    .messages
                    .iter()
                    .rev()
                    .any(|message| {
                        message.role == "tool"
                            && message.tool_call_id.as_deref() == Some(id.as_str())
                            && message.content == text
                    });
                if !duplicate {
                    let clipped = tools::truncate_output(&text, tools::MAX_TOOL_RESULT_CHARS);
                    self.chat.session.push_tool_result(&id, &clipped);
                }
            }
        }
        self.render_chat_full();
    }

    fn acp_request(&mut self, id: Value, method: &str, params: &Value) {
        let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) else {
            return;
        };
        match method {
            "session/request_permission" => {
                let session = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(rt) = self.chat.acp.as_ref() {
                    if let Some(current) = &rt.session_id {
                        if !session.is_empty() && current != session {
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
                let summary = tool
                    .title
                    .clone()
                    .or_else(|| tool.target.clone())
                    .or_else(|| tool.kind.clone())
                    .unwrap_or_else(|| "tool".to_owned());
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
            other if other.starts_with("terminal/") => {
                conn.respond(
                    &id,
                    Err(AcpError::new(
                        METHOD_NOT_FOUND,
                        "terminal is not supported by this client",
                    )),
                );
            }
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

    pub(super) fn acp_write_response(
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

    pub(super) fn answer_acp_permission(&mut self, decision: PermissionDecision) {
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

    /// Cancels a running ACP turn: answers a pending permission as cancelled and sends
    /// `session/cancel`; the agent process stays alive for the next prompt.
    pub(super) fn stop_acp_turn(&mut self) {
        if let Some(pending) = self.chat.acp_permission.take() {
            pending.conn.respond(
                &pending.request_id,
                Ok(json!({ "outcome": { "outcome": "cancelled" } })),
            );
        }
        if let Some(rt) = &self.chat.acp {
            if let Some(session_id) = &rt.session_id {
                rt.conn
                    .notify("session/cancel", json!({ "sessionId": session_id }));
            }
        }
    }

    fn acp_closed(&mut self) {
        let Some(rt) = self.chat.acp.take() else {
            return;
        };
        let stderr = rt.conn.error_output();
        self.chat.acp_permission = None;
        let detail = if stderr.trim().is_empty() {
            self.acp_text("the agent closed its output", "agent 已关闭输出")
        } else {
            let last = stderr.lines().last().unwrap_or("").trim();
            match self.locale {
                UiLocale::En => format!("agent exited: {last}"),
                UiLocale::Zh => format!("agent 已退出：{last}"),
            }
        };
        log_warn!("acp agent closed: {}", detail);
        if self.chat.session.streaming {
            let message = match self.locale {
                UiLocale::En => format!("ACP agent disconnected ({detail})."),
                UiLocale::Zh => format!("ACP agent 已断开（{detail}）。"),
            };
            self.finish_chat_error(message);
        } else if self.chat.open {
            self.render_chat_full();
        }
    }
}
