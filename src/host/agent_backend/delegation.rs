//! Plugin-initiated ACP task delegation: one dedicated ACP process/session per delegated task.

#[path = "delegation_overrides.rs"]
mod delegation_overrides;
#[path = "delegation_stream.rs"]
mod delegation_stream;
mod actions;
mod session;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::acp::{Incoming, Update};
use crate::autocomplete::WorkerEvent;
use crate::chat::routing::{AcpRouteAgent, AcpRoutingConfig};
use crate::chat::session::ToolCall;
use crate::chat::{AcpPermission, DelegatedAcpHandle, DelegatedAcpTask};
use crate::host::Engine;

use delegation_overrides::{RouteOverrides, STEP_METHOD};
use delegation_stream::{apply_session_update, clip_text, push_step};

/// Per-connection cancellation tokens keyed by connection pointer. Stopped connections keep
/// draining output for a short grace period; their late updates/completion must never clobber
/// a restarted task card with the same id.
fn delegated_run_tokens() -> &'static Mutex<HashMap<usize, Arc<AtomicBool>>> {
    static TOKENS: OnceLock<Mutex<HashMap<usize, Arc<AtomicBool>>>> = OnceLock::new();
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_delegated_run(conn: &Arc<crate::acp::Connection>, token: Arc<AtomicBool>) {
    let key = Arc::as_ptr(conn) as usize;
    delegated_run_tokens()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, token);
}

fn cancel_delegated_run(conn: &Arc<crate::acp::Connection>) {
    let key = Arc::as_ptr(conn) as usize;
    let token = delegated_run_tokens()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned();
    if let Some(token) = token {
        token.store(true, Ordering::Release);
    }
}

fn forget_delegated_run(conn: &Arc<crate::acp::Connection>) {
    let key = Arc::as_ptr(conn) as usize;
    delegated_run_tokens()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&key);
}

fn cancel_pending_permissions(
    permissions: &mut Vec<AcpPermission>,
    conn: &Arc<crate::acp::Connection>,
) {
    let mut kept = Vec::new();
    let mut cancelled = Vec::new();
    for permission in permissions.drain(..) {
        if Arc::ptr_eq(&permission.conn, conn) {
            cancelled.push(permission);
        } else {
            kept.push(permission);
        }
    }
    *permissions = kept;
    for permission in cancelled {
        permission.conn.respond(
            &permission.request_id,
            Ok(json!({ "outcome": { "outcome": "cancelled" } })),
        );
    }
}

/// Shared cleanup for delegated handles + tasks of one tab: cancels pending permissions,
/// notifies `session/cancel`, stops processes, kills owner terminals and marks running tasks
/// cancelled. Used by tab close/reset cleanup, Stop, and `cancel_delegated_acp_tasks`.
fn cancel_tab_delegated_handles(tab: &mut crate::chat::TabState) {
    let handles = std::mem::take(&mut tab.delegated_acp_handles);
    for handle in handles {
        cancel_delegated_run(&handle.conn);
        if let Some(session_id) = handle.session_id.as_deref() {
            handle
                .conn
                .notify("session/cancel", json!({ "sessionId": session_id }));
        }
        cancel_pending_permissions(&mut tab.acp_permissions, &handle.conn);
        crate::host::acp_panel::cleanup_terminals(handle.owner);
        handle.conn.stop(handle.session_id.clone());
    }
    for task in &mut tab.delegated_acp {
        if task.status == "running" {
            task.status = "cancelled".to_owned();
        }
    }
}

pub(in crate::host) fn cleanup_delegated_tab_state(tab: &mut crate::chat::TabState) {
    cancel_tab_delegated_handles(tab);
}

struct DelegatedSessionArgs {
    conn: Arc<crate::acp::Connection>,
    cwd: String,
    blocks: Vec<Value>,
    additional_dirs: Vec<String>,
    mcp_disabled: Vec<String>,
    workspace_root: Option<PathBuf>,
    workspace_folders: Vec<PathBuf>,
    timeout: Duration,
    text_buf: Arc<Mutex<String>>,
    worker_tx: UnboundedSender<WorkerEvent>,
    tab_id: u64,
    task_id: u64,
    overrides: RouteOverrides,
    system_prompt: String,
    system_prompt_mode: String,
    /// Stored session id to attempt `session/resume` / `session/load` before fallback new.
    resume_session_id: Option<String>,
    /// Set when this run's connection is stopped/replaced; suppresses late events.
    cancelled: Arc<AtomicBool>,
}

/// Prepared launch data shared by fresh tasks, retries and session resumes.
struct DelegatedLaunch {
    route_name: String,
    route_preset: String,
    launch: crate::acp::Launch,
    display_line: String,
    cwd: String,
    additional_dirs: Vec<String>,
    mcp_disabled: Vec<String>,
    workspace_folders: Vec<PathBuf>,
    workspace_root: Option<PathBuf>,
    timeout: Duration,
    overrides: RouteOverrides,
    system_prompt: String,
    system_prompt_mode: String,
}

impl Engine {
    pub(in crate::host) fn acp_routing(&self) -> AcpRoutingConfig {
        self.panel_settings
            .as_ref()
            .and_then(|saved| saved.acp_routing.clone())
            .unwrap_or_default()
            .normalized()
    }

    pub(in crate::host) fn delegated_acp_available(&self) -> bool {
        self.acp_routing().has_configured_agents()
    }

    /// Resolves and validates the configured route for a delegation request.
    pub(in crate::host) fn resolve_delegated_route(
        &self,
        requested_agent: Option<&str>,
        requested_role: Option<&str>,
    ) -> Result<AcpRouteAgent, String> {
        let routing = self.acp_routing();
        if let Some(query) = requested_agent.map(str::trim).filter(|q| !q.is_empty()) {
            return routing
                .enabled_agents()
                .into_iter()
                .find(|agent| agent.matches(query))
                .cloned()
                .ok_or_else(|| format!("No enabled ACP routing agent matches `{query}`."));
        }
        if let Some(role) = requested_role.map(str::trim).filter(|r| !r.is_empty()) {
            let matching: Vec<&AcpRouteAgent> = routing
                .enabled_agents()
                .into_iter()
                .filter(|agent| agent.has_role(role))
                .collect();
            let picked = matching
                .iter()
                .find(|agent| agent.is_default)
                .or_else(|| matching.first())
                .copied();
            return picked
                .cloned()
                .ok_or_else(|| format!("No enabled ACP routing agent has role `{role}`."));
        }
        routing
            .resolve(None, None)
            .cloned()
            .ok_or_else(|| "No enabled ACP routing agents are configured.".to_owned())
    }

    /// Starts a delegated ACP task and registers its UI/runtime state. Returns the task id.
    pub(in crate::host) fn start_delegated_acp_task(
        &mut self,
        agent_query: Option<&str>,
        role_query: Option<&str>,
        display_task: String,
        blocks: Vec<Value>,
        call_id: Option<String>,
    ) -> Result<u64, String> {
        let route = self.resolve_delegated_route(agent_query, role_query)?;
        let prepared = self.prepare_delegated_launch(&route)?;
        let role_label = role_query
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .map(str::to_owned);

        let tab_id = self.active_tab_id;
        let max_existing_id = self
            .chat
            .delegated_acp
            .iter()
            .map(|task| task.id)
            .chain(
                self.chat
                    .delegated_acp_handles
                    .iter()
                    .map(|handle| handle.task_id),
            )
            .max()
            .unwrap_or(0);
        self.chat.next_delegated_acp_id = self
            .chat
            .next_delegated_acp_id
            .max(max_existing_id)
            .wrapping_add(1)
            .max(1);
        let task_id = self.chat.next_delegated_acp_id;
        self.chat.next_acp_conn_id = self.chat.next_acp_conn_id.wrapping_add(1);
        let owner = self.chat.next_acp_conn_id;
        let text_buf = Arc::new(Mutex::new(String::new()));
        let (conn, token) =
            self.spawn_delegated_connection(&prepared, task_id, tab_id, text_buf.clone())?;

        let prompt = display_task.clone();
        self.chat.delegated_acp.push(DelegatedAcpTask {
            id: task_id,
            agent: prepared.route_name.clone(),
            role: role_label,
            task: clip_text(&display_task, 2000),
            status: "running".to_owned(),
            preset: Some(prepared.route_preset.clone()),
            prompt: Some(prompt),
            ..Default::default()
        });
        let parent_seq = self.chat.stream_seq;
        self.chat.delegated_acp_handles.push(DelegatedAcpHandle {
            task_id,
            conn: conn.clone(),
            owner,
            session_id: None,
            call_id,
            parent_seq,
        });
        self.persist_delegated_tasks();
        self.render_chat_full();
        self.spawn_delegated_session_thread(
            prepared,
            conn,
            token,
            task_id,
            tab_id,
            blocks,
            text_buf,
            None,
        );
        Ok(task_id)
    }

    pub(in crate::host) fn execute_delegated_acp_tool(&mut self, call: ToolCall, args: Value) {
        let task = args
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if task.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: task is required.");
            self.process_next_tool_call();
            return;
        }
        let agent = args.get("agent").and_then(Value::as_str).map(str::to_owned);
        let role = args.get("role").and_then(Value::as_str).map(str::to_owned);
        let blocks = vec![json!({ "type": "text", "text": task.clone() })];
        match self.start_delegated_acp_task(
            agent.as_deref(),
            role.as_deref(),
            task,
            blocks,
            Some(call.id.clone()),
        ) {
            Ok(_) => {}
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
            }
        }
    }

    pub(in crate::host) fn delegated_acp_session(&mut self, task_id: u64, session_id: String) {
        if let Some(handle) = self
            .chat
            .delegated_acp_handles
            .iter_mut()
            .find(|handle| handle.task_id == task_id)
        {
            handle.session_id = Some(session_id.clone());
        }
        if let Some(task) = self
            .chat
            .delegated_acp
            .iter_mut()
            .find(|task| task.id == task_id)
        {
            if task.session_id.as_deref() != Some(session_id.as_str()) {
                task.session_id = Some(session_id);
                self.persist_delegated_tasks();
            }
        }
    }

    pub(in crate::host) fn delegated_acp_incoming(&mut self, task_id: u64, incoming: Incoming) {
        let Some((conn, owner, session_id, routed, parent_seq)) = self
            .chat
            .delegated_acp_handles
            .iter()
            .find(|handle| handle.task_id == task_id)
            .map(|handle| {
                (
                    handle.conn.clone(),
                    handle.owner,
                    handle.session_id.clone(),
                    handle.call_id.is_none(),
                    handle.parent_seq,
                )
            })
        else {
            return;
        };
        match incoming {
            Incoming::Notification { method, params } => {
                if method == "$/cancel_request" {
                    self.acp_cancel_request(&conn, &params);
                    return;
                }
                if method == STEP_METHOD {
                    let line = params
                        .get("line")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if !line.trim().is_empty() {
                        if let Some(task) = self
                            .chat
                            .delegated_acp
                            .iter_mut()
                            .find(|task| task.id == task_id && task.status == "running")
                        {
                            push_step(task, &line);
                        }
                        self.persist_delegated_progress(task_id);
                        self.render_chat_full();
                    }
                    return;
                }
                if method != "session/update" {
                    return;
                }
                let session = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if let Some(current) = session_id.as_deref() {
                    if !session.is_empty() && current != session {
                        return;
                    }
                }
                let Some(update_value) = params.get("update") else {
                    return;
                };
                let update = crate::acp::update(update_value);
                if let Update::Message(text) = &update {
                    if !text.is_empty()
                        && routed
                        && parent_seq == self.chat.stream_seq
                        && self.chat.session.streaming
                    {
                        self.chat.session.append_delta(text);
                    }
                }
                let mut changed = false;
                if let Some(task) = self
                    .chat
                    .delegated_acp
                    .iter_mut()
                    .find(|task| task.id == task_id && task.status == "running")
                {
                    changed = apply_session_update(task, &update);
                }
                if changed {
                    self.persist_delegated_progress(task_id);
                    self.render_chat_full();
                }
            }
            Incoming::Request { id, method, params } => {
                self.acp_request_from(conn, owner, id, &method, &params);
            }
            Incoming::Closed => {
                self.delegated_acp_done(task_id, Err("ACP agent disconnected.".to_owned()));
            }
        }
    }

    pub(in crate::host) fn delegated_acp_done(
        &mut self,
        task_id: u64,
        result: Result<String, String>,
    ) {
        let Some(handle_index) = self
            .chat
            .delegated_acp_handles
            .iter()
            .position(|handle| handle.task_id == task_id)
        else {
            return;
        };
        let handle = self.chat.delegated_acp_handles.remove(handle_index);
        cancel_delegated_run(&handle.conn);
        cancel_pending_permissions(&mut self.chat.acp_permissions, &handle.conn);
        crate::host::acp_panel::cleanup_terminals(handle.owner);
        handle.conn.stop(None);
        let Some(task_index) = self
            .chat
            .delegated_acp
            .iter()
            .position(|task| task.id == task_id)
        else {
            self.persist_delegated_tasks();
            return;
        };
        let call_id = handle.call_id.clone();
        let parent_seq = handle.parent_seq;
        match result {
            Ok(text) => {
                {
                    let task = &mut self.chat.delegated_acp[task_index];
                    task.status = "done".to_owned();
                    task.text = text.clone();
                    task.error = None;
                }
                self.persist_delegated_tasks();
                match call_id {
                    Some(call_id) => {
                        // Ignore late results from a stopped/replaced parent turn.
                        if self.is_current_tool_call(parent_seq, &call_id) {
                            self.append_agent_tool_result(&call_id, &text);
                            self.process_next_tool_call();
                        }
                    }
                    None => {
                        if self.chat.session.streaming && parent_seq == self.chat.stream_seq {
                            self.chat.session.finish_stream(Ok(text));
                            self.chat.agent_turn_active = false;
                            self.chat.pending_apply_target = None;
                        }
                    }
                }
            }
            Err(err) => {
                let cancelled = err == "cancelled";
                {
                    let task = &mut self.chat.delegated_acp[task_index];
                    task.status = if cancelled { "cancelled" } else { "error" }.to_owned();
                    if cancelled {
                        task.error = None;
                    } else {
                        task.error = Some(err.clone());
                    }
                }
                self.persist_delegated_tasks();
                match call_id {
                    Some(call_id) => {
                        if self.is_current_tool_call(parent_seq, &call_id) {
                            let message = if cancelled {
                                "Error: delegated task cancelled.".to_owned()
                            } else {
                                format!("Error: {err}")
                            };
                            self.append_agent_tool_result(&call_id, &message);
                            self.process_next_tool_call();
                        }
                    }
                    None => {
                        if self.chat.session.streaming && parent_seq == self.chat.stream_seq {
                            if cancelled {
                                self.chat.session.stop_stream();
                            } else {
                                self.chat.session.finish_stream(Err(err));
                            }
                            self.chat.agent_turn_active = false;
                            self.chat.pending_apply_target = None;
                        }
                    }
                }
            }
        }
        self.render_chat_full();
    }
}
