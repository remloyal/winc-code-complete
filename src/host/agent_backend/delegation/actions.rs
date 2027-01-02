//! Delegated ACP task card actions: persistence, restore, cancel, retry/resume and open-as-tab.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::chat::routing::AcpRouteAgent;
use crate::chat::session::ChatMessage;
use crate::chat::{DelegatedAcpHandle, DelegatedAcpTask};
use crate::config::normalize_acp_agent_preset;
use crate::host::Engine;

use super::delegation_stream::{clip_text, persisted_task_snapshot, push_step};
use super::{cancel_delegated_run, cancel_pending_permissions, cancel_tab_delegated_handles};

const MAX_PERSISTED_TASKS: usize = 20;
const PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_millis(800);
/// Sentinel parent sequence for user-initiated retry/resume tasks: it never matches a live
/// `stream_seq`, so streamed updates never append to (or finish) an unrelated chat turn.
const USER_TASK_PARENT_SEQ: u64 = u64::MAX;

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

impl Engine {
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

    pub(super) fn persist_delegated_progress(&mut self, task_id: u64) {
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

    /// Handles delegation card actions: `deleg_detail:<id>` (toggle detail), `deleg_cancel:<id>`
    /// (cancel one task), `deleg_retry:<id>` (retry in a new session), `deleg_resume:<id>`
    /// (resume the stored session, falling back to a new one) and `deleg_open_tab:<id>` (open
    /// the task transcript in a new conversation tab). Returns `false` when `id` is unrelated.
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
        if let Some(rest) = id.strip_prefix("deleg_retry:") {
            if let Ok(task_id) = rest.trim().parse::<u64>() {
                self.restart_delegated_task(task_id, false);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("deleg_resume:") {
            if let Ok(task_id) = rest.trim().parse::<u64>() {
                self.restart_delegated_task(task_id, true);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("deleg_open_tab:") {
            if let Ok(task_id) = rest.trim().parse::<u64>() {
                self.open_delegated_task_tab(task_id);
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
                cancel_delegated_run(&handle.conn);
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

    fn resolve_delegated_task_route(
        &self,
        task: &DelegatedAcpTask,
    ) -> Result<AcpRouteAgent, String> {
        let routing = self.acp_routing();
        let enabled = routing.enabled_agents();
        let query = task
            .preset
            .as_deref()
            .map(str::trim)
            .filter(|preset| !preset.is_empty())
            .map(normalize_acp_agent_preset)
            .unwrap_or_else(|| task.agent.trim().to_owned());
        if let Some(agent) = enabled
            .iter()
            .copied()
            .find(|agent| agent.matches(&query))
            .or_else(|| {
                enabled
                    .iter()
                    .copied()
                    .find(|agent| agent.matches(task.agent.trim()))
            })
        {
            return Ok(agent.clone());
        }
        Err(format!("No enabled ACP routing agent matches `{query}`."))
    }

    fn fail_delegated_restart(&mut self, task_id: u64, message: &str, action: &str) {
        if let Some(task) = self
            .chat
            .delegated_acp
            .iter_mut()
            .find(|task| task.id == task_id)
        {
            task.status = "error".to_owned();
            task.error = Some(message.to_owned());
            push_step(task, &format!("{action} failed: {message}"));
        }
        self.persist_delegated_tasks();
        self.render_chat_full();
    }

    /// Restarts a finished/failed/cancelled task card in place. In resume mode the stored ACP
    /// session id is passed to setup so it can try `session/resume` / `session/load` first;
    /// otherwise a fresh session is created. Always starts with `call_id: None` and a sentinel
    /// parent sequence so completion never touches a parent turn or chat stream.
    fn restart_delegated_task(&mut self, task_id: u64, resume: bool) {
        let Some(index) = self
            .chat
            .delegated_acp
            .iter()
            .position(|task| task.id == task_id)
        else {
            return;
        };
        let task = self.chat.delegated_acp[index].clone();
        if task.status == "running"
            || self
                .chat
                .delegated_acp_handles
                .iter()
                .any(|handle| handle.task_id == task_id)
        {
            return;
        }
        let prompt = task
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| task.task.trim().to_owned());
        let stored_session = if resume {
            task.session_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        let resuming = stored_session.is_some();
        let action = if resuming { "Resume" } else { "Retry" };
        if prompt.is_empty() {
            self.fail_delegated_restart(task_id, "No stored task prompt.", action);
            return;
        }
        let route = match self.resolve_delegated_task_route(&task) {
            Ok(route) => route,
            Err(err) => {
                self.fail_delegated_restart(task_id, &err, action);
                return;
            }
        };
        let prepared = match self.prepare_delegated_launch(&route) {
            Ok(prepared) => prepared,
            Err(err) => {
                self.fail_delegated_restart(task_id, &err, action);
                return;
            }
        };
        let tab_id = self.active_tab_id;
        self.chat.next_acp_conn_id = self.chat.next_acp_conn_id.wrapping_add(1);
        let owner = self.chat.next_acp_conn_id;
        let text_buf = Arc::new(Mutex::new(String::new()));
        let (conn, token) =
            match self.spawn_delegated_connection(&prepared, task_id, tab_id, text_buf.clone()) {
                Ok(pair) => pair,
                Err(err) => {
                    self.fail_delegated_restart(task_id, &err, action);
                    return;
                }
            };
        {
            let task = &mut self.chat.delegated_acp[index];
            task.status = "running".to_owned();
            task.error = None;
            task.text.clear();
            task.agent = prepared.route_name.clone();
            task.preset = Some(prepared.route_preset.clone());
            task.prompt = Some(prompt.clone());
            if resuming {
                // Keep the stored session id until setup reports the resumed/fallback id so a
                // failed attempt still offers Resume with the previous session.
                push_step(task, "Resuming session…");
            } else {
                task.session_id = None;
                task.thought.clear();
                task.images.clear();
                push_step(task, "Retry requested");
            }
        }
        self.chat.delegated_acp_handles.push(DelegatedAcpHandle {
            task_id,
            conn: conn.clone(),
            owner,
            session_id: None,
            call_id: None,
            parent_seq: USER_TASK_PARENT_SEQ,
        });
        self.persist_delegated_tasks();
        self.render_chat_full();
        let blocks = vec![json!({ "type": "text", "text": prompt })];
        self.spawn_delegated_session_thread(
            prepared,
            conn,
            token,
            task_id,
            tab_id,
            blocks,
            text_buf,
            stored_session,
        );
    }

    /// Opens a delegated task snapshot as its own conversation tab.
    fn open_delegated_task_tab(&mut self, task_id: u64) {
        let Some(task) = self
            .chat
            .delegated_acp
            .iter()
            .find(|task| task.id == task_id)
            .cloned()
        else {
            return;
        };
        let prompt = task
            .prompt
            .as_deref()
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| task.task.clone());
        let output = if !task.text.trim().is_empty() {
            task.text.clone()
        } else if !task.steps.is_empty() {
            let start = task.steps.len().saturating_sub(8);
            task.steps[start..].join("\n")
        } else if !task.thought.trim().is_empty() {
            task.thought.clone()
        } else {
            "(no output yet)".to_owned()
        };
        let agent_label = task.agent.trim();
        let title = clip_text(
            &if agent_label.is_empty() {
                "Delegated task".to_owned()
            } else {
                format!("Delegated: {agent_label}")
            },
            60,
        );
        let agent_choice = task
            .preset
            .as_deref()
            .map(str::trim)
            .filter(|preset| !preset.is_empty())
            .map(|preset| ("acp".to_owned(), normalize_acp_agent_preset(preset)));
        let acp_session_id = if task.status == "done" {
            task.session_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        } else {
            None
        };
        let mut assistant = ChatMessage::new("assistant", output);
        assistant.images = task.images.clone();
        let messages = vec![ChatMessage::new("user", prompt), assistant];
        let agent_mode = self.chat.agent_mode;
        let old_tab = self.capture_active_tab();
        self.tabs.push(old_tab);
        self.chat.session.push_empty_conversation();
        let conversation_id = self.chat.session.current().id;
        {
            let conversation = self.chat.session.current_mut();
            conversation.title = title;
            conversation.title_locked = true;
            conversation.messages = messages;
            if let Some((backend, acp_agent)) = agent_choice {
                conversation.agent_backend = Some(backend);
                conversation.acp_agent = Some(acp_agent);
            }
            if let Some(session_id) = acp_session_id {
                conversation.acp_session_id = Some(session_id);
            }
        }
        let new_tab_id = self.alloc_tab_id();
        self.active_tab_id = new_tab_id;
        self.tab_order.push(new_tab_id);
        self.chat.tab = crate::chat::TabState::default();
        self.chat.tab.agent_mode = agent_mode;
        self.chat.session.save();
        self.save_tabs_state();
        self.sync_acp_view();
        self.open_conversation_tab(conversation_id);
        self.render_chat_full();
    }

    /// Cancels and clears all delegated ACP tasks of the active tab (used on Stop/reset).
    pub(in crate::host) fn cancel_delegated_acp_tasks(&mut self) {
        cancel_tab_delegated_handles(&mut self.chat.tab);
        self.persist_delegated_tasks();
    }
}
