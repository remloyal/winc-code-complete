use super::*;
use crate::chat::session::ChatMessage;
use crate::chat::subagent::{
    bound_subagent_history, persisted_subagent_task, push_subagent_step, MAX_SUBAGENT_TASKS,
};
use crate::chat::{SubagentHandle, SubagentSession, SubagentTask};
use std::collections::HashSet;

mod approval;
mod patch;
mod terminal;

impl Engine {
    pub(super) fn execute_fetch_tool(&mut self, call: ToolCall, args: Value) {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if url.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: url is required.");
            self.process_next_tool_call();
            return;
        }
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let seq = self.chat.stream_seq;
        let call_id = call.id.clone();
        let handle = tokio::spawn(async move {
            let result = crate::chat::fetch::fetch_url(&url).await;
            let _ = tx.send(WorkerEvent::AgentFetch {
                tab_id,
                seq,
                call_id,
                result,
            });
        });
        self.chat.tool_abort_handles.push(handle.abort_handle());
    }

    pub(super) fn execute_subagent_tool(&mut self, call: ToolCall, args: Value) {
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
        let session = args
            .get("session")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|session| !session.is_empty())
            .map(str::to_owned);
        let max_steps = args
            .get("max_steps")
            .and_then(Value::as_u64)
            .unwrap_or(4)
            .clamp(1, 8) as usize;
        let task_id = self.chat.next_subagent_id.wrapping_add(1).max(1);
        self.chat.next_subagent_id = task_id;
        self.chat.subagent_tasks.push(SubagentTask {
            id: task_id,
            call_id: call.id.clone(),
            session,
            task: task.clone(),
            status: "running".to_owned(),
            ..Default::default()
        });
        self.sync_subagent_tasks();
        if self.chat.open {
            self.render_chat_full();
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::AgentSubagentGetSecret {
                            seq: self.chat.stream_seq,
                            call_id: call.id.clone(),
                            cfg,
                            task,
                            max_steps,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => {
                let seq = self.chat.stream_seq;
                self.spawn_subagent_task(seq, call.id.clone(), cfg, String::new(), task, max_steps);
            }
        }
    }

    pub(super) fn spawn_subagent_task(
        &mut self,
        seq: u64,
        call_id: String,
        cfg: ChatModelConfig,
        key: String,
        task: String,
        max_steps: usize,
    ) {
        let existing = self
            .chat
            .subagent_tasks
            .iter()
            .position(|entry| entry.call_id == call_id);
        let (task_id, session_name) = match existing {
            Some(index) => {
                if self.chat.subagent_tasks[index].status != "running" {
                    return;
                }
                (
                    self.chat.subagent_tasks[index].id,
                    self.chat.subagent_tasks[index].session.clone(),
                )
            }
            None => {
                let id = self.chat.next_subagent_id.wrapping_add(1).max(1);
                self.chat.next_subagent_id = id;
                self.chat.subagent_tasks.push(SubagentTask {
                    id,
                    call_id: call_id.clone(),
                    session: None,
                    task: task.clone(),
                    status: "running".to_owned(),
                    ..Default::default()
                });
                self.sync_subagent_tasks();
                (id, None)
            }
        };
        let Some(client) = self.chat_client.clone() else {
            self.fail_subagent_task(&call_id, "Error: chat HTTP client unavailable.");
            return;
        };
        let history = session_name
            .as_deref()
            .map(|name| {
                self.chat
                    .session
                    .current()
                    .subagent_sessions
                    .iter()
                    .find(|session| session.name == name)
                    .map(|session| bound_subagent_history(session.messages.clone()))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let reasoning_effort = self.reasoning_effort_for_request();
        let workspace_root = self.workspace_root.clone();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let event_call_id = call_id.clone();
        let history_slot: std::sync::Arc<std::sync::Mutex<Vec<ChatMessage>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let worker_history = history_slot.clone();
        let progress = SubagentProgress {
            tx: tx.clone(),
            tab_id,
            seq,
            call_id: call_id.clone(),
        };
        let handle = tokio::spawn(async move {
            let outcome = run_subagent_loop(
                client,
                cfg,
                key,
                task,
                max_steps,
                reasoning_effort,
                workspace_root,
                history,
                &progress,
            )
            .await;
            if let Ok(mut slot) = worker_history.lock() {
                *slot = outcome.messages;
            }
            let _ = tx.send(WorkerEvent::AgentSubagent {
                tab_id,
                seq,
                call_id: event_call_id,
                result: outcome.result,
            });
        });
        let abort = handle.abort_handle();
        self.chat.subagent_handles.push(SubagentHandle {
            task_id,
            call_id,
            parent_seq: seq,
            abort: abort.clone(),
            history: Some(history_slot),
        });
        self.chat.tool_abort_handles.push(abort);
    }

    pub(super) fn execute_todo_tool(&mut self, call: ToolCall, args: Value) {
        match tools::parse_todo_items(&args) {
            Ok(items) => {
                let summary = tools::todo_summary(&items);
                self.chat.todo_items = items;
                self.append_agent_tool_result(&call.id, &summary);
            }
            Err(err) => self.append_agent_tool_result(&call.id, &format!("Error: {err}")),
        }
        self.process_next_tool_call();
    }

    pub(super) fn execute_write_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let input_path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = match tools::resolve_path(&root, input_path) {
            Ok(path) => path,
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
                return;
            }
        };
        let display = tools::display_rel(&root, &resolved);
        let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
        let check_path = root.join(rel);
        let name = check_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check_path), name) {
            self.append_agent_tool_result(&call.id, "Error: blocked by privacy policy.");
            self.process_next_tool_call();
            return;
        }
        let (before, new_text) = match call.name.as_str() {
            "edit_file" => {
                if !resolved.exists() {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: file does not exist (use create_file to create it).",
                    );
                    self.process_next_tool_call();
                    return;
                }
                let current = match tools::read_file_text(&root, &resolved, &self.docs) {
                    Ok(text) => text,
                    Err(err) => {
                        self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                        self.process_next_tool_call();
                        return;
                    }
                };
                let old = args.get("old_string").and_then(Value::as_str).unwrap_or("");
                let new = args.get("new_string").and_then(Value::as_str).unwrap_or("");
                let replace_all = args
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                match tools::apply_edit_text(&current, old, new, replace_all) {
                    Ok(text) => (Some(current), text),
                    Err(err) => {
                        self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                        self.process_next_tool_call();
                        return;
                    }
                }
            }
            _ => {
                if resolved.exists() {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: file already exists (use edit_file to modify it).",
                    );
                    self.process_next_tool_call();
                    return;
                }
                (
                    None,
                    args.get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                )
            }
        };

        self.stage_write(call, &resolved, &display, before, new_text);
    }

    pub(super) fn execute_codebase_search_tool(&mut self, call: ToolCall, args: Value) {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if query.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: query is required.");
            self.process_next_tool_call();
            return;
        }
        let top_k = args
            .get("top_k")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 10) as usize;
        if let (Some(cfg), Some(index)) = (self.embedding_config(), self.embeddings_index.clone()) {
            let tx = self.worker_tx.clone();
            let tab_id = self.active_tab_id;
            let seq = self.chat.stream_seq;
            let call_id = call.id.clone();
            let handle = tokio::spawn(async move {
                let result = async {
                    let client = reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .timeout(Duration::from_secs(30))
                        .build()
                        .map_err(|e| e.to_string())?;
                    let mut vectors =
                        crate::autocomplete::embeddings::fetch_embeddings(&client, &cfg, &[query])
                            .await?;
                    let vector = vectors
                        .pop()
                        .ok_or_else(|| "embedding response was empty".to_owned())?;
                    let results = crate::autocomplete::embeddings::search(&index, &vector, top_k);
                    if results.is_empty() {
                        Ok("No matching codebase chunks found.".to_owned())
                    } else {
                        Ok(crate::autocomplete::embeddings::format_results(
                            &results, 12_000,
                        ))
                    }
                }
                .await;
                let _ = tx.send(WorkerEvent::AgentCodebase {
                    tab_id,
                    seq,
                    call_id,
                    result,
                });
            });
            self.chat.tool_abort_handles.push(handle.abort_handle());
            return;
        }
        // Lexical fallback when no embedding index is configured.
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let pattern = query
            .split_whitespace()
            .find(|word| word.chars().count() >= 3)
            .unwrap_or(query.as_str())
            .to_owned();
        let text = match tools::execute_read_tool(
            "grep_search",
            &json!({ "pattern": pattern, "case_sensitive": false }),
            &root,
            &self.docs,
            &self.sensitive,
        ) {
            Ok(matches) => format!(
                "Semantic index unavailable (configure embeddingModel for @codebase); text search results for `{pattern}`:\n{matches}"
            ),
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call.id, &text);
        self.process_next_tool_call();
    }

    pub(super) fn execute_editor_command_tool(&mut self, call: ToolCall, args: Value) {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if command.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: command is required.");
            self.process_next_tool_call();
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::EditorCommand {
                        seq: self.chat.stream_seq,
                    call_id: call.id.clone(),
                    command: command.clone(),
                },
            },
        );
        self.rpc
            .request(id, "winc/runCommand", json!({ "command": command }));
    }

    pub(super) fn execute_editor_keys_tool(&mut self, call: ToolCall, args: Value) {
        let keys = args
            .get("keys")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if keys.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: keys is required.");
            self.process_next_tool_call();
            return;
        }
        if keys.len() > 256 {
            self.append_agent_tool_result(&call.id, "Error: keys is too long (max 256 bytes).");
            self.process_next_tool_call();
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::EditorKeys {
                        seq: self.chat.stream_seq,
                    call_id: call.id.clone(),
                    keys: keys.clone(),
                },
            },
        );
        self.rpc
            .request(id, "winc/sendKeys", json!({ "keys": keys }));
    }

    pub(super) fn execute_lsp_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let (Some(root), Ok(root_canon)) = (
            self.workspace_root.clone(),
            self.workspace_root
                .as_ref()
                .map(|p| p.canonicalize())
                .unwrap_or(Err(std::io::Error::other("no workspace"))),
        ) else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let Some((document, doc_path)) = self.resolve_agent_document(&root, &root_canon, &args)
        else {
            self.append_agent_tool_result(
                &call.id,
                "Error: file is not open in the editor (LSP tools require an open document).",
            );
            self.process_next_tool_call();
            return;
        };
        let revision = self.docs.get(document).map(|d| d.revision).unwrap_or(0);
        let uri = file_uri_from_path(&doc_path);
        match call.name.as_str() {
            "get_symbols" => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::AgentSymbols {
                            seq: self.chat.stream_seq,
                            call_id: call.id.clone(),
                        },
                    },
                );
                self.rpc.request(
                    id,
                    "winc/getSymbols",
                    json!({ "document": document, "revision": revision }),
                );
            }
            "get_diagnostics" | "find_references" => {
                if !self.has_attached_lsp(document) {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: no language server is attached to this document.",
                    );
                    self.process_next_tool_call();
                    return;
                }
                let kind = if call.name == "get_diagnostics" {
                    AgentLspKind::Diagnostics
                } else {
                    AgentLspKind::References
                };
                let params = if kind == AgentLspKind::Diagnostics {
                    json!({ "textDocument": { "uri": uri } })
                } else {
                    let line = args.get("line").and_then(Value::as_u64).unwrap_or(0);
                    let column = args.get("column").and_then(Value::as_u64).unwrap_or(0);
                    let Some(doc) = self.docs.get(document) else {
                        self.append_agent_tool_result(&call.id, "Error: document unavailable.");
                        self.process_next_tool_call();
                        return;
                    };
                    let encoding = self
                        .lsp
                        .get(&document)
                        .and_then(|v| v.as_ref().copied())
                        .unwrap_or(LspEncoding::Utf16);
                    let Some((lsp_line, lsp_char)) = to_lsp_position(
                        doc,
                        Position {
                            line: line.min(usize::MAX as u64) as usize,
                            column: column.min(usize::MAX as u64) as usize,
                        },
                        encoding,
                    ) else {
                        self.append_agent_tool_result(&call.id, "Error: invalid line/column.");
                        self.process_next_tool_call();
                        return;
                    };
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": lsp_line, "character": lsp_char },
                        "context": {
                            "includeDeclaration": args.get("include_declaration")
                                .and_then(Value::as_bool).unwrap_or(false)
                        }
                    })
                };
                let method = if kind == AgentLspKind::Diagnostics {
                    "textDocument/diagnostic"
                } else {
                    "textDocument/references"
                };
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::AgentLsp {
                            seq: self.chat.stream_seq,
                            call_id: call.id.clone(),
                            kind,
                        },
                    },
                );
                self.rpc.lsp_request(id, document, revision, method, params);
            }
            other => {
                self.append_agent_tool_result(&call.id, &format!("Unknown tool: {other}"));
                self.process_next_tool_call();
            }
        }
    }

    /// Resolves the open editor document targeted by an LSP-backed agent tool.
    pub(super) fn resolve_agent_document(
        &self,
        root: &std::path::Path,
        root_canon: &std::path::Path,
        args: &Value,
    ) -> Option<(u64, std::path::PathBuf)> {
        let input = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if input.is_empty() {
            let document = self
                .cursor
                .as_ref()
                .map(|c| c.document)
                .or_else(|| self.docs.iter().next().map(|(id, _)| *id))?;
            let path = self.docs.get(document)?.path.clone()?;
            return Some((document, path));
        }
        let resolved = tools::resolve_path(root, input).ok()?;
        let rel = resolved.strip_prefix(root_canon).unwrap_or(&resolved);
        let check_path = root.join(rel);
        let name = check_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check_path), name) {
            return None;
        }
        let (id, doc) = self.docs.iter().find(|(_, d)| {
            d.path
                .as_ref()
                .and_then(|p| p.canonicalize().ok())
                .is_some_and(|p| p == resolved)
        })?;
        Some((*id, doc.path.clone()?))
    }

    pub(super) fn active_display_path(&self) -> String {
        self.cursor
            .as_ref()
            .map(|c| c.document)
            .or_else(|| self.docs.iter().next().map(|(id, _)| *id))
            .and_then(|id| self.docs.get(id))
            .and_then(|d| d.path.as_deref())
            .map(|p| {
                crate::autocomplete::lsp_context::format_display_path(
                    p,
                    self.workspace_root.as_deref(),
                )
            })
            .unwrap_or_else(|| "editor".to_owned())
    }
}

impl Engine {
    pub(in crate::host) fn chat_agent_subagent_progress_event(
        &mut self,
        seq: u64,
        call_id: String,
        step: String,
    ) {
        if seq != self.chat.stream_seq || !self.chat.agent_turn_active {
            return;
        }
        let (count, done) = {
            let Some(task) = self
                .chat
                .subagent_tasks
                .iter_mut()
                .find(|task| task.call_id == call_id && task.status == "running")
            else {
                return;
            };
            push_subagent_step(task, &step);
            (
                task.steps.len(),
                task.steps.last().is_some_and(|last| last == "done"),
            )
        };
        if count % 5 == 0 || done {
            self.sync_subagent_tasks();
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(in crate::host) fn handle_subagent_action(&mut self, id: &str) -> bool {
        if let Some(rest) = id.strip_prefix("subagent_detail:") {
            if let Ok(task_id) = rest.trim().parse::<u64>() {
                self.toggle_subagent_task_detail(task_id);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("subagent_cancel:") {
            if let Ok(task_id) = rest.trim().parse::<u64>() {
                self.cancel_subagent_task(task_id);
            }
            return true;
        }
        false
    }

    fn toggle_subagent_task_detail(&mut self, task_id: u64) {
        let Some(task) = self
            .chat
            .subagent_tasks
            .iter_mut()
            .find(|task| task.id == task_id)
        else {
            return;
        };
        task.expanded = !task.expanded;
        self.sync_subagent_tasks();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn cancel_subagent_task(&mut self, task_id: u64) {
        let Some(task_index) = self
            .chat
            .subagent_tasks
            .iter()
            .position(|task| task.id == task_id)
        else {
            return;
        };
        if self.chat.subagent_tasks[task_index].status != "running" {
            return;
        }
        let task_call_id = self.chat.subagent_tasks[task_index].call_id.clone();
        let handle = self
            .chat
            .subagent_handles
            .iter()
            .position(|handle| handle.task_id == task_id)
            .map(|index| self.chat.subagent_handles.remove(index));
        let (call_id, parent_seq) = match handle {
            Some(handle) => {
                handle.abort.abort();
                let call_id = if handle.call_id.is_empty() {
                    task_call_id
                } else {
                    handle.call_id
                };
                (call_id, Some(handle.parent_seq))
            }
            None => (task_call_id, None),
        };
        {
            let task = &mut self.chat.subagent_tasks[task_index];
            task.status = "cancelled".to_owned();
            task.error = None;
            push_subagent_step(task, "cancelled by user");
        }
        self.sync_subagent_tasks();
        if !call_id.is_empty() {
            let current = match parent_seq {
                Some(parent_seq) => self.is_current_tool_call(parent_seq, &call_id),
                None => self.is_current_tool_call(self.chat.stream_seq, &call_id),
            };
            if current {
                self.append_agent_tool_result(&call_id, "Error: subagent cancelled by user.");
                self.process_next_tool_call();
            }
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(in crate::host) fn cancel_default_subagent_tasks(&mut self) {
        let handles = std::mem::take(&mut self.chat.subagent_handles);
        for handle in handles {
            handle.abort.abort();
        }
        let mut changed = false;
        for task in &mut self.chat.subagent_tasks {
            if task.status == "running" {
                task.status = "cancelled".to_owned();
                task.error = None;
                changed = true;
            }
        }
        if changed {
            self.sync_subagent_tasks();
        }
    }

    pub(in crate::host) fn fail_subagent_task(&mut self, call_id: &str, message: &str) {
        let mut changed = false;
        if let Some(task) = self
            .chat
            .subagent_tasks
            .iter_mut()
            .find(|task| task.call_id == call_id && task.status == "running")
        {
            task.status = "error".to_owned();
            task.error = Some(message.to_owned());
            changed = true;
        }
        if changed {
            self.sync_subagent_tasks();
        }
        self.append_agent_tool_result(call_id, message);
        self.process_next_tool_call();
    }

    /// Syncs the active tab's subagent task cards into the active conversation and saves history.
    pub(in crate::host) fn sync_subagent_tasks(&mut self) {
        let start = self
            .chat
            .subagent_tasks
            .len()
            .saturating_sub(MAX_SUBAGENT_TASKS);
        let stored: Vec<SubagentTask> = self.chat.subagent_tasks[start..]
            .iter()
            .map(persisted_subagent_task)
            .collect();
        self.chat.session.current_mut().subagent_tasks = stored;
        self.chat.session.save();
    }

    /// Upserts a named persistent subagent conversation into the active conversation.
    pub(super) fn update_subagent_session(&mut self, name: &str, messages: Vec<ChatMessage>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let messages = bound_subagent_history(messages);
        let conversation = self.chat.session.current_mut();
        if let Some(session) = conversation
            .subagent_sessions
            .iter_mut()
            .find(|session| session.name == name)
        {
            session.messages = messages;
        } else {
            conversation.subagent_sessions.push(SubagentSession {
                name: name.to_owned(),
                messages,
            });
        }
    }

    /// Loads persisted subagent task cards for the active conversation (called on tab switch,
    /// history conversation open, and startup after tabs restore). Live runtime entries with a
    /// handle win; stale `running` entries without a live handle are marked `cancelled`.
    pub(in crate::host) fn restore_subagent_tasks_for_conversation(&mut self) {
        let stored = self.chat.session.current().subagent_tasks.clone();
        let mut restored: Vec<SubagentTask> = Vec::new();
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
                .subagent_handles
                .iter()
                .any(|handle| handle.task_id == task.id);
            if live {
                restored.push(
                    self.chat
                        .subagent_tasks
                        .iter()
                        .find(|runtime| runtime.id == task.id)
                        .cloned()
                        .unwrap_or(task),
                );
            } else {
                if task.status == "running" {
                    task.status = "cancelled".to_owned();
                    task.error = None;
                    changed = true;
                }
                task.call_id.clear();
                restored.push(task);
            }
        }
        for handle in &self.chat.subagent_handles {
            if !seen.insert(handle.task_id) {
                continue;
            }
            let Some(runtime) = self
                .chat
                .subagent_tasks
                .iter()
                .find(|task| task.id == handle.task_id)
            else {
                continue;
            };
            max_id = max_id.max(runtime.id);
            restored.push(runtime.clone());
        }
        restored.sort_by_key(|task| task.id);
        self.chat.next_subagent_id = self.chat.next_subagent_id.max(max_id);
        self.chat.subagent_tasks = restored;
        if changed {
            self.sync_subagent_tasks();
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }
}
