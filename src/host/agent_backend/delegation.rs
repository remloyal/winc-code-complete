//! Plugin-initiated ACP task delegation: one dedicated ACP process/session per delegated task.

#[path = "delegation_overrides.rs"]
mod delegation_overrides;
#[path = "delegation_stream.rs"]
mod delegation_stream;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::acp::{auth_error, Incoming, Update, AUTH_REQUIRED, CLOSED, TIMEOUT};
use crate::autocomplete::WorkerEvent;
use crate::chat::routing::{AcpRouteAgent, AcpRoutingConfig};
use crate::chat::session::ToolCall;
use crate::chat::{AcpPermission, DelegatedAcpHandle, DelegatedAcpTask};
use crate::config::{AgentBackend, PluginConfig};
use crate::host::Engine;
use crate::{log_debug, log_warn};

use delegation_overrides::{
    apply_route_launch, apply_route_overrides, send_step_event, RouteOverrides, STEP_METHOD,
};
use delegation_stream::{
    apply_session_update, clip_text, persisted_task_snapshot, push_step, MAX_DELEGATED_TEXT,
};

const MAX_BUFFER_BYTES: usize = 200_000;
const MAX_PERSISTED_TASKS: usize = 20;
const PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_millis(800);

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

/// Throttles history writes during streamed task progress (at most one save per task
/// per `PROGRESS_PERSIST_INTERVAL`), keyed by `(conversation_id, task_id)`.
fn should_persist_progress(conversation_id: u64, task_id: u64) -> bool {
    static TIMES: std::sync::OnceLock<Mutex<HashMap<(u64, u64), Instant>>> =
        std::sync::OnceLock::new();
    let times = TIMES.get_or_init(|| Mutex::new(HashMap::new()));
    let now = Instant::now();
    let mut guard = times
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.len() > 256 {
        guard.retain(|_, at| now.saturating_duration_since(*at) < Duration::from_secs(60));
    }
    let key = (conversation_id, task_id);
    let due = guard
        .get(&key)
        .is_none_or(|last| now.saturating_duration_since(*last) >= PROGRESS_PERSIST_INTERVAL);
    if due {
        guard.insert(key, now);
    }
    due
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
}

fn initialize_params() -> Value {
    json!({
        "protocolVersion": 1,
        "clientCapabilities": {
            "fs": { "readTextFile": true, "writeTextFile": true },
            "terminal": true,
            "auth": { "terminal": true },
            "plan": {},
            "subagents": {},
            "session": {
                "notices": {},
                "compaction": {},
                "configOptions": { "boolean": {} }
            }
        },
        "clientInfo": {
            "name": "winc-complete",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

fn validate_protocol(init: &Value) -> Result<(), String> {
    match init.get("protocolVersion").and_then(Value::as_u64) {
        Some(1) => Ok(()),
        Some(version) => Err(format!(
            "Unsupported ACP protocolVersion {version} (expected 1)"
        )),
        None => Err("Missing ACP protocolVersion (expected 1)".to_owned()),
    }
}

fn filter_prompt_blocks(
    blocks: Vec<Value>,
    capabilities: &crate::acp::Capabilities,
) -> Vec<Value> {
    let keep_images = capabilities.image;
    let keep_resources = capabilities.embedded_context;
    if keep_images && keep_resources {
        return blocks;
    }
    blocks
        .into_iter()
        .map(|block| match block.get("type").and_then(Value::as_str) {
            Some("image") if !keep_images => json!({
                "type": "text",
                "text": "[image omitted: ACP agent does not advertise image prompt support]"
            }),
            Some("resource") if !keep_resources => {
                let uri = block
                    .pointer("/resource/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("context");
                let text = block
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                json!({
                    "type": "text",
                    "text": format!("<code uri=\"{uri}\">\n{text}\n</code>")
                })
            }
            _ => block,
        })
        .collect()
}

fn delegated_mcp_servers(
    root: Option<&Path>,
    disabled: &[String],
    extra_folders: &[PathBuf],
    capabilities: &crate::acp::Capabilities,
) -> Vec<Value> {
    let Some(root) = root else {
        return Vec::new();
    };
    let mut servers: Vec<Value> =
        crate::mcp::workspace_mcp_servers_for_capabilities(root, capabilities.mcp_http, capabilities.mcp_sse)
            .into_iter()
            .filter(|server| {
                let name = server.get("name").and_then(Value::as_str).unwrap_or("");
                !disabled.iter().any(|off| off == name)
            })
            .collect();
    let builtin_name = crate::workspace_mcp::SERVER_NAME;
    if !disabled.iter().any(|off| off == builtin_name)
        && !servers
            .iter()
            .any(|server| server.get("name").and_then(Value::as_str) == Some(builtin_name))
    {
        let extra: Vec<PathBuf> = extra_folders
            .iter()
            .filter(|folder| folder.is_dir())
            .cloned()
            .collect();
        if let Some(entry) = crate::mcp::builtin_winc_server_entry(root, &extra) {
            servers.insert(0, entry);
        }
    }
    servers
}

fn acp_error_text(conn: &crate::acp::Connection, err: &crate::acp::AcpError) -> String {
    let stderr = conn.error_output();
    let base = format!("{} ({})", err.message, err.code);
    if stderr.trim().is_empty() {
        base
    } else {
        format!(
            "{base}\n{}",
            crate::chat::tools::truncate_output(stderr.trim(), 4000)
        )
    }
}

fn run_delegated_session(args: DelegatedSessionArgs) -> Result<String, String> {
    let init = args
        .conn
        .request_timeout("initialize", initialize_params(), args.timeout)
        .map_err(|err| acp_error_text(&args.conn, &err))?;
    validate_protocol(&init)?;
    let capabilities = crate::acp::capabilities(&init);
    let mcp_servers = delegated_mcp_servers(
        args.workspace_root.as_deref(),
        &args.mcp_disabled,
        &args.workspace_folders,
        &capabilities,
    );
    let additional = if capabilities.additional_directories {
        args.additional_dirs
    } else {
        Vec::new()
    };
    let params = |servers: &[Value]| {
        crate::acp::session_new_params_with_dirs(&args.cwd, servers, &additional)
    };
    let created = match args
        .conn
        .request_timeout("session/new", params(&mcp_servers), args.timeout)
    {
        Ok(value) => value,
        Err(err)
            if !mcp_servers.is_empty()
                && err.code != AUTH_REQUIRED
                && err.code != CLOSED
                && err.code != TIMEOUT
                && !auth_error(&err) =>
        {
            log_warn!(
                "delegated acp session/new failed with {} MCP server(s) ({}): {}; retrying without MCP servers",
                mcp_servers.len(),
                err.code,
                err.message
            );
            args.conn
                .request_timeout("session/new", params(&[]), args.timeout)
                .map_err(|err| acp_error_text(&args.conn, &err))?
        }
        Err(err) => return Err(acp_error_text(&args.conn, &err)),
    };
    let session_id = created
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| "ACP agent did not return a sessionId.".to_owned())?;
    let _ = args.worker_tx.send(WorkerEvent::DelegatedAcpSession {
        tab_id: args.tab_id,
        task_id: args.task_id,
        session_id: session_id.clone(),
    });
    if !args.overrides.is_empty() {
        apply_route_overrides(
            &args.conn,
            &session_id,
            &created,
            &args.overrides,
            args.timeout,
            &|line| send_step_event(&args.worker_tx, args.tab_id, args.task_id, &line),
        );
    }
    let blocks = filter_prompt_blocks(args.blocks, &capabilities);
    let result = args
        .conn
        .request(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": blocks }),
        )
        .map_err(|err| acp_error_text(&args.conn, &err))?;
    let stop = result
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn");
    match stop {
        "end_turn" => {
            let text = args
                .text_buf
                .lock()
                .map(|mut buffer| std::mem::take(&mut *buffer))
                .unwrap_or_default();
            if text.trim().is_empty() {
                Err("ACP agent returned an empty reply.".to_owned())
            } else {
                Ok(crate::chat::tools::truncate_output(
                    &text,
                    MAX_DELEGATED_TEXT,
                ))
            }
        }
        "cancelled" => Err("cancelled".to_owned()),
        other => Err(format!("ACP agent stopped: {other}")),
    }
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
        let route_name = route.display_name();
        let role_label = role_query
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .map(str::to_owned);
        let mut config: PluginConfig = self.config.clone();
        config.agent_backend = AgentBackend::Acp;
        apply_route_launch(&mut config, &route);
        let command = config.acp_command_line().ok_or_else(|| {
            format!(
                "ACP agent `{}` command is not configured (set a command in the routing entry or acpCommand).",
                route.display_name()
            )
        })?;
        let launch_line = config.acp_launch_line(&command);
        let mut launch = if let Some(line) = &launch_line {
            crate::acp::launch_for_shell_line(line)
        } else {
            crate::acp::launch_for_command(&command)
                .map_err(|err| format!("Invalid ACP agent command: {err}"))?
        };
        launch.env.extend(config.acp_environment());
        let display_line = launch_line.unwrap_or(command);
        let overrides = RouteOverrides::from_route(&route);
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
        let additional_dirs = self.acp_additional_directories();
        let mcp_disabled = self.chat.mcp_disabled.clone();
        let workspace_folders = self.workspace_folders.clone();
        let workspace_root = self.workspace_root.clone();
        let timeout = crate::host::acp_panel::acp_setup_timeout();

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
        let sink_buf = text_buf.clone();
        let worker_tx = self.worker_tx.clone();
        log_debug!(
            "delegated acp launch: task={} agent={} command={} cwd={}",
            task_id,
            route_name,
            display_line,
            cwd
        );
        let conn = crate::acp::Connection::spawn(&launch, &cwd, move |incoming| {
            if let Incoming::Notification { method, params } = &incoming {
                if method == "session/update" {
                    if let Some(update_value) = params.get("update") {
                        if let Update::Message(text) = crate::acp::update(update_value) {
                            if let Ok(mut buffer) = sink_buf.lock() {
                                if buffer.len() < MAX_BUFFER_BYTES {
                                    buffer.push_str(&text);
                                }
                            }
                        }
                    }
                }
            }
            let _ = worker_tx.send(WorkerEvent::DelegatedAcp {
                tab_id,
                task_id,
                incoming,
            });
        })
        .map_err(|err| format!("Could not start ACP agent `{display_line}`: {err}"))?;

        let task_display = clip_text(&display_task, 2000);
        self.chat.delegated_acp.push(DelegatedAcpTask {
            id: task_id,
            agent: route_name,
            role: role_label,
            task: task_display,
            status: "running".to_owned(),
            text: String::new(),
            error: None,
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

        let thread_conn = conn.clone();
        let thread_tx = self.worker_tx.clone();
        thread::spawn(move || {
            let result = run_delegated_session(DelegatedSessionArgs {
                conn: thread_conn,
                cwd,
                blocks,
                additional_dirs,
                mcp_disabled,
                workspace_root,
                workspace_folders,
                timeout,
                text_buf,
                worker_tx: thread_tx.clone(),
                tab_id,
                task_id,
                overrides,
            });
            let _ = thread_tx.send(WorkerEvent::DelegatedAcpDone {
                tab_id,
                task_id,
                result,
            });
        });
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
            handle.session_id = Some(session_id);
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

    /// Syncs the active tab's delegated task cards into the active conversation and saves history.
    pub(in crate::host) fn persist_delegated_tasks(&mut self) {
        let start = self
            .chat
            .delegated_acp
            .len()
            .saturating_sub(MAX_PERSISTED_TASKS);
        let stored: Vec<DelegatedAcpTask> = self.chat.delegated_acp[start..]
            .iter()
            .map(persisted_task_snapshot)
            .collect();
        self.chat.session.current_mut().delegated_tasks = stored;
        self.chat.session.save();
    }

    fn persist_delegated_progress(&mut self, task_id: u64) {
        let conversation_id = self.chat.session.current().id;
        if should_persist_progress(conversation_id, task_id) {
            self.persist_delegated_tasks();
        }
    }

    /// Loads persisted delegated task cards for the active conversation (called on tab switch,
    /// history conversation open, and startup after tabs restore). Live runtime entries with a
    /// handle win; stale `running` entries without a live handle are marked `cancelled`.
    pub(in crate::host) fn restore_delegated_tasks_for_conversation(&mut self) {
        let stored = self.chat.session.current().delegated_tasks.clone();
        let mut restored: Vec<DelegatedAcpTask> = Vec::new();
        let mut seen: HashSet<u64> = HashSet::new();
        let mut changed = false;
        let mut max_id = 0u64;
        for mut task in stored.into_iter().rev() {
            if !seen.insert(task.id) {
                continue;
            }
            max_id = max_id.max(task.id);
            let live = self
                .chat
                .delegated_acp_handles
                .iter()
                .any(|handle| handle.task_id == task.id);
            if live {
                restored.push(
                    self.chat
                        .delegated_acp
                        .iter()
                        .find(|runtime| runtime.id == task.id)
                        .cloned()
                        .unwrap_or(task),
                );
            } else {
                if task.status == "running" {
                    task.status = "cancelled".to_owned();
                    changed = true;
                }
                restored.push(task);
            }
        }
        // Preserve live in-memory tasks that were not persisted yet.
        for handle in &self.chat.delegated_acp_handles {
            if !seen.insert(handle.task_id) {
                continue;
            }
            let Some(runtime) = self
                .chat
                .delegated_acp
                .iter()
                .find(|task| task.id == handle.task_id)
            else {
                continue;
            };
            max_id = max_id.max(runtime.id);
            restored.push(runtime.clone());
        }
        restored.sort_by_key(|task| task.id);
        self.chat.next_delegated_acp_id = self.chat.next_delegated_acp_id.max(max_id);
        self.chat.delegated_acp = restored;
        if changed {
            self.persist_delegated_tasks();
        }
        self.render_chat_full();
    }

    /// Handles `deleg_detail:<task_id>` (toggle detail) and `deleg_cancel:<task_id>` (cancel
    /// one delegated task) actions. Returns `false` when `id` is not a delegation action.
    pub(in crate::host) fn handle_delegation_action(&mut self, id: &str) -> bool {
        if let Some(rest) = id.strip_prefix("deleg_detail:") {
            self.toggle_delegated_task_detail(rest);
            return true;
        }
        if let Some(rest) = id.strip_prefix("deleg_cancel:") {
            if let Ok(task_id) = rest.trim().parse::<u64>() {
                self.cancel_delegated_task(task_id);
            }
            return true;
        }
        false
    }

    fn toggle_delegated_task_detail(&mut self, raw_id: &str) {
        let Ok(task_id) = raw_id.trim().parse::<u64>() else {
            return;
        };
        let Some(index) = self
            .chat
            .delegated_acp
            .iter()
            .position(|task| task.id == task_id)
        else {
            return;
        };
        self.chat.delegated_acp[index].expanded = !self.chat.delegated_acp[index].expanded;
        self.persist_delegated_tasks();
        self.render_chat_full();
    }

    /// Cancels a single delegated task without touching other in-flight tasks: sends
    /// `session/cancel` to its connection, kills its terminals/process, drops only its handle,
    /// marks the task cancelled and unblocks its parent tool call if the turn is still current.
    fn cancel_delegated_task(&mut self, task_id: u64) {
        let Some(task_index) = self
            .chat
            .delegated_acp
            .iter()
            .position(|task| task.id == task_id)
        else {
            return;
        };
        if self.chat.delegated_acp[task_index].status != "running" {
            return;
        }
        let handle = self
            .chat
            .delegated_acp_handles
            .iter()
            .position(|handle| handle.task_id == task_id)
            .map(|index| self.chat.delegated_acp_handles.remove(index));
        let (call_id, parent_seq) = match handle {
            Some(handle) => {
                if let Some(session_id) = handle.session_id.as_deref() {
                    handle
                        .conn
                        .notify("session/cancel", json!({ "sessionId": session_id }));
                }
                cancel_pending_permissions(&mut self.chat.acp_permissions, &handle.conn);
                crate::host::acp_panel::cleanup_terminals(handle.owner);
                handle.conn.stop(handle.session_id.clone());
                (handle.call_id, Some(handle.parent_seq))
            }
            None => (None, None),
        };
        {
            let task = &mut self.chat.delegated_acp[task_index];
            task.status = "cancelled".to_owned();
            task.error = None;
            push_step(task, "cancelled by user");
        }
        self.persist_delegated_tasks();
        let Some(call_id) = call_id else {
            // Routed turn: end an active delegated stream cleanly (partial text is kept).
            let current_parent = parent_seq
                .is_some_and(|seq| seq == self.chat.stream_seq && self.chat.session.streaming);
            if current_parent {
                self.chat.session.stop_stream();
                self.chat.session.notice = Some(match self.locale {
                    crate::i18n::UiLocale::En => "Delegated task cancelled by user.".to_owned(),
                    crate::i18n::UiLocale::Zh => "已取消委派的 ACP 任务。".to_owned(),
                });
                self.chat.agent_turn_active = false;
                self.chat.pending_apply_target = None;
            }
            self.render_chat_full();
            return;
        };
        let current = parent_seq.is_some_and(|seq| self.is_current_tool_call(seq, &call_id));
        if current {
            self.append_agent_tool_result(&call_id, "Delegated task cancelled by user.");
            self.process_next_tool_call();
        }
        self.render_chat_full();
    }

    /// Cancels and clears all delegated ACP tasks of the active tab (used on Stop/reset).
    pub(in crate::host) fn cancel_delegated_acp_tasks(&mut self) {
        cancel_tab_delegated_handles(&mut self.chat.tab);
        self.persist_delegated_tasks();
    }
}
