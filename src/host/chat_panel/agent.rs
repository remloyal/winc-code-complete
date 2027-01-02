use super::*;
use crate::host::agent_backend::ApprovalAction;

impl Engine {
    /// Builds the system prompt, history window, and tool schemas shared by built-in and rig
    /// model requests.
    pub(in crate::host) fn prepare_chat_model_messages(
        &self,
        cfg: &ChatModelConfig,
    ) -> (Vec<ChatMessage>, Option<Value>) {
        let base_system = if self.chat.agent_mode {
            tools::agent_system_prompt(self.workspace_root.as_deref())
        } else {
            CHAT_SYSTEM_PROMPT.to_owned()
        };
        let active_rel = self.active_workspace_rel();
        let loaded_rules = rules::load_rules(
            self.workspace_root.as_deref(),
            &self.config.rules_file,
            active_rel.as_deref(),
        );
        let system = rules::append_rules(base_system, loaded_rules.as_ref());
        let (max_messages, tools) = if self.chat.agent_mode {
            let tools_supported = cfg.supported_parameters.is_empty()
                || cfg
                    .supported_parameters
                    .iter()
                    .any(|parameter| parameter.eq_ignore_ascii_case("tools"));
            if tools_supported {
                let mut schemas = tools::tool_schemas();
                if let Some(array) = schemas.as_array_mut() {
                    if !self.delegated_acp_available() {
                        array.retain(|tool| {
                            tool.pointer("/function/name").and_then(Value::as_str)
                                != Some("delegate_to_acp")
                        });
                    }
                    for tool in &self.chat.mcp_tools {
                        array.push(crate::mcp::tool_schema(tool));
                    }
                }
                (60usize, Some(schemas))
            } else {
                (60usize, None)
            }
        } else {
            (20usize, None)
        };
        let mut messages = self.chat.session.build_model_messages(
            &system,
            max_messages,
            &self.chat.turn_context,
            &self.chat.turn_expanded,
        );
        // Keep the request inside the model window (with room for the response). System
        // messages and the newest turn are preserved; older turns are dropped whole.
        let window =
            crate::chat::cost::context_window_for_model(&cfg.model, self.config.context_window);
        if window > 0 {
            let reserve = (window / 5).max(1024);
            let budget = window.saturating_sub(reserve).max(512) as usize;
            crate::chat::session::trim_messages_to_budget(&mut messages, budget);
        }
        (messages, tools)
    }

    pub(in crate::host) fn dispatch_chat_model(&mut self, seq: u64, cfg: ChatModelConfig) {
        self.chat.stream_model = Some(cfg.model.clone());
        let (messages, tools) = self.prepare_chat_model_messages(&cfg);
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatGetSecret {
                            seq,
                            cfg,
                            messages,
                            tools,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_chat_task(seq, cfg, String::new(), messages, tools),
        }
    }

    pub(super) fn spawn_chat_task(
        &mut self,
        seq: u64,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
        tools: Option<Value>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            self.finish_chat_error("chat HTTP client unavailable".to_owned());
            return;
        };
        let reasoning_effort = self.reasoning_effort_for_request();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let handle = tokio::spawn(async move {
            let delta_tx = tx.clone();
            let result = client
                .chat_stream(
                    &cfg,
                    &key,
                    &messages,
                    tools.as_ref(),
                    reasoning_effort.as_deref(),
                    move |d| {
                        let _ = delta_tx.send(WorkerEvent::ChatDelta {
                            tab_id,
                            seq,
                            text: d.to_owned(),
                        });
                    },
                )
                .await;
            let _ = tx.send(WorkerEvent::ChatDone {
                tab_id,
                seq,
                result,
            });
        });
        self.chat.task = Some(handle);
    }

    pub(in crate::host) fn finish_chat_error(&mut self, err: String) {
        self.chat.session.finish_stream(Err(err));
        self.chat.clear_turn_state();
        self.acp_pause_queue();
        self.render_chat_full();
    }

    pub(super) fn stop_chat_stream(&mut self) {
        self.cancel_active_turn();
    }

    /// Answers a pending built-in tool approval (`tool_allow*`/`tool_deny` action).
    pub(in crate::host) fn answer_builtin_approval(&mut self, action: ApprovalAction) -> bool {
        let Some(pending) = self.chat.pending_approval.take() else {
            return false;
        };
        match action {
            ApprovalAction::AllowOnce => {
                self.render_chat_full();
                self.execute_tool_call(pending.call, pending.args);
            }
            ApprovalAction::AllowAlways => {
                let tool_name = pending.call.name.clone();
                self.chat.agent_always_allow.insert(tool_name.clone());
                let saved = self.persist_always_allow_tool(&tool_name);
                self.chat.session.notice = Some(match (saved, self.locale) {
                    (Ok(()), UiLocale::En) => {
                        format!("Always allowing {tool_name} in all conversations.")
                    }
                    (Ok(()), UiLocale::Zh) => {
                        format!("所有对话中都将自动允许 {tool_name}。")
                    }
                    (Err(err), UiLocale::En) => {
                        format!("Always allowing {tool_name} in this conversation (not saved: {err}).")
                    }
                    (Err(err), UiLocale::Zh) => {
                        format!("本对话内将自动允许 {tool_name}（未保存设置：{err}）。")
                    }
                });
                self.render_chat_full();
                self.execute_tool_call(pending.call, pending.args);
            }
            ApprovalAction::Deny => {
                self.append_agent_tool_result(
                    &pending.call.id,
                    "Denied by user. Do not retry this action.",
                );
                self.process_next_tool_call();
            }
        }
        true
    }

    // ---------------------------------------------------------------------
    // Agent tool loop
    // ---------------------------------------------------------------------

    pub(in crate::host) fn process_next_tool_call(&mut self) {
        if !self.chat.agent_turn_active {
            return;
        }
        loop {
            let Some(call) = self.chat.pending_tool_calls.front().cloned() else {
                if !self.chat.agent_in_flight.is_empty() {
                    return;
                }
                if self.chat.rig_turn.is_some() {
                    // The rig worker resumes with the next model step once it has every result.
                    return;
                }
                if self.chat.agent_steps >= tools::MAX_AGENT_STEPS {
                    let msg = format!(
                        "Stopped: reached the maximum of {} agent steps.",
                        tools::MAX_AGENT_STEPS
                    );
                    self.chat.session.finish_stream(Ok(msg));
                    self.chat.agent_turn_active = false;
                    self.chat.agent_steps = 0;
                    self.chat.pending_apply_target = None;
                    self.chat.agent_in_flight.clear();
                    self.render_chat_full();
                    return;
                }
                self.chat.agent_steps += 1;
                let cfg = ChatModelConfig::resolve(&self.config);
                self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
                let seq = self.chat.next_seq;
                self.chat.stream_seq = seq;
                self.chat.session.set_stream_buf("");
                self.render_chat_full();
                self.dispatch_chat_model(seq, cfg);
                return;
            };
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            let mcp_tool = self
                .chat
                .mcp_tools
                .iter()
                .find(|tool| tool.exposed_name == call.name)
                .cloned();
            if !tools::is_known_tool(&call.name) && mcp_tool.is_none() {
                self.chat.pending_tool_calls.pop_front();
                self.append_agent_tool_result(&call.id, &format!("Unknown tool: {}", call.name));
                continue;
            }
            if !args.is_object() {
                self.chat.pending_tool_calls.pop_front();
                self.append_agent_tool_result(
                    &call.id,
                    "Invalid tool arguments: expected a JSON object.",
                );
                continue;
            }
            log_debug!("agent tool call: {} id={}", call.name, call.id);
            if (tools::needs_approval(&call.name) || mcp_tool.is_some())
                && !self.chat.agent_always_allow.contains(&call.name)
                && !self
                    .config
                    .always_allow_tools
                    .iter()
                    .any(|name| name == &call.name)
                && (tools::always_requires_approval(&call.name)
                    || !self.config.approval_policy.allows(&call.name))
            {
                if !self.chat.agent_in_flight.is_empty() {
                    return;
                }
                self.chat.pending_tool_calls.pop_front();
                let summary = match &mcp_tool {
                    Some(tool) => crate::mcp::approval_summary(tool),
                    None => tools::summarize_args(&call.name, &args),
                };
                self.chat.pending_approval = Some(PendingApproval {
                    call,
                    args,
                    summary,
                });
                self.render_chat_full();
                self.reveal_chat_node("approval_card");
                return;
            }
            if Self::is_parallel_read_tool(&call.name) {
                self.chat.pending_tool_calls.pop_front();
                self.execute_parallel_read_tool(call, args);
                continue;
            }
            if !self.chat.agent_in_flight.is_empty() {
                return;
            }
            self.chat.pending_tool_calls.pop_front();
            self.execute_tool_call(call, args);
            return;
        }
    }

    pub(super) fn is_parallel_read_tool(name: &str) -> bool {
        matches!(name, "read_file" | "list_dir" | "grep_search" | "file_glob")
    }

    pub(super) fn execute_parallel_read_tool(&mut self, call: ToolCall, args: Value) {
        self.chat.agent_in_flight.insert(call.id.clone());
        let docs = self.docs.clone();
        let workspace_root = self.workspace_root.clone();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let call_id = call.id.clone();
        let name = call.name.clone();
        tokio::task::spawn_blocking(move || {
            let result = match workspace_root {
                Some(root) => {
                    let mut sensitive = crate::privacy::SensitiveMatcher::new();
                    sensitive.set_workspace_root(Some(root.clone()));
                    tools::execute_read_tool(&name, &args, &root, &docs, &sensitive)
                }
                None => Err("no workspace folder is open.".to_owned()),
            };
            let _ = tx.send(WorkerEvent::AgentRead {
                tab_id,
                call_id,
                result,
            });
        });
    }

    pub(super) fn complete_agent_tool_call(&mut self, call_id: &str, content: &str) {
        self.chat.agent_in_flight.remove(call_id);
        self.append_agent_tool_result(call_id, content);
        self.process_next_tool_call();
    }

    pub(in crate::host) fn chat_agent_read_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active || !self.chat.agent_in_flight.contains(&call_id) {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.complete_agent_tool_call(&call_id, &text);
    }

    pub(in crate::host) fn chat_agent_subagent_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.complete_agent_tool_call(&call_id, &text);
    }

    pub(in crate::host) fn append_agent_tool_result(&mut self, call_id: &str, content: &str) {
        let clipped = tools::truncate_output(content, tools::MAX_TOOL_RESULT_CHARS);
        self.chat.session.push_tool_result(call_id, &clipped);
        self.rig_bridge_tool_result(call_id, &clipped);
        self.render_chat_full();
    }

    pub(super) fn execute_tool_call(&mut self, call: ToolCall, args: Value) {
        match call.name.as_str() {
            "read_file" | "list_dir" | "grep_search" | "file_glob" => {
                self.sensitive.refresh();
                let Some(root) = self.workspace_root.clone() else {
                    self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
                    self.process_next_tool_call();
                    return;
                };
                let result =
                    tools::execute_read_tool(&call.name, &args, &root, &self.docs, &self.sensitive);
                let text = match result {
                    Ok(text) => text,
                    Err(err) => format!("Error: {err}"),
                };
                self.append_agent_tool_result(&call.id, &text);
                self.process_next_tool_call();
            }
            "edit_file" | "create_file" => self.execute_write_tool(call, args),
            "apply_patch" => self.execute_patch_tool(call, args),
            "delete_file" | "move_file" => self.execute_delete_move_tool(call, args),
            "search_codebase" => self.execute_codebase_search_tool(call, args),
            "run_editor_command" => self.execute_editor_command_tool(call, args),
            "send_editor_keys" => self.execute_editor_keys_tool(call, args),
            "get_diagnostics" | "get_symbols" | "find_references" => {
                self.execute_lsp_tool(call, args)
            }
            "run_command" => self.execute_run_tool(call, args),
            "run_background_command" => self.execute_background_command_tool(call, args),
            "read_terminal_output" => self.execute_read_terminal_output_tool(call, args),
            "fetch_url" => self.execute_fetch_tool(call, args),
            "spawn_subagent" => self.execute_subagent_tool(call, args),
            "delegate_to_acp" => self.execute_delegated_acp_tool(call, args),
            "update_todo" => self.execute_todo_tool(call, args),
            other => {
                let name = other.to_owned();
                if self
                    .chat
                    .mcp_tools
                    .iter()
                    .any(|tool| tool.exposed_name == name)
                {
                    self.execute_mcp_tool(call, args);
                } else {
                    self.append_agent_tool_result(&call.id, &format!("Unknown tool: {name}"));
                    self.process_next_tool_call();
                }
            }
        }
    }

    pub(in crate::host) fn chat_agent_fetch_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call_id, &text);
        self.process_next_tool_call();
    }

    pub(in crate::host) fn chat_agent_codebase_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call_id, &text);
        self.process_next_tool_call();
    }

    pub(super) fn on_background_terminal_control(
        &mut self,
        id: u64,
        action: BackgroundTerminalAction,
        msg: &Value,
    ) {
        let error = msg
            .get("error")
            .and_then(|err| err.get("message"))
            .and_then(Value::as_str);
        let notice = if let Some(err) = error {
            match self.locale {
                UiLocale::En => format!("Terminal #{id} action failed: {err}"),
                UiLocale::Zh => format!("终端 #{id} 操作失败：{err}"),
            }
        } else {
            match action {
                BackgroundTerminalAction::Show => match self.locale {
                    UiLocale::En => format!("Showing terminal #{id}."),
                    UiLocale::Zh => format!("已显示终端 #{id}。"),
                },
                BackgroundTerminalAction::Kill => match self.locale {
                    UiLocale::En => format!("Kill requested for terminal #{id}."),
                    UiLocale::Zh => format!("已请求终止终端 #{id}。"),
                },
                BackgroundTerminalAction::Close => {
                    self.chat
                        .background_terminals
                        .retain(|(terminal_id, _)| *terminal_id != id);
                    self.chat.background_terminal_exits.remove(&id);
                    match self.locale {
                        UiLocale::En => format!("Closed terminal #{id}."),
                        UiLocale::Zh => format!("已关闭终端 #{id}。"),
                    }
                }
            }
        };
        self.chat.session.notice = Some(notice);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(super) fn on_agent_write_response(
        &mut self,
        call_id: &str,
        abs_path: &str,
        display_path: &str,
        tool: &str,
        staged: (Option<String>, String),
        msg: &Value,
    ) {
        let (before, after) = staged;
        let result = if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            format!("Error: failed to write {display_path}: {detail}")
        } else {
            // Record the staged edit even if the turn was stopped while the write was in
            // flight, so the user can still keep or undo it (and inspect its diff).
            if let Some(existing) = self
                .chat
                .edited_paths
                .iter_mut()
                .find(|e| e.abs == abs_path)
            {
                existing.before = before;
                existing.after = after;
                existing.refresh_hunks();
            } else {
                self.chat.edited_paths.push(EditedFile::new(
                    abs_path.to_owned(),
                    display_path.to_owned(),
                    before,
                    after,
                ));
            }
            match tool {
                "create_file" => format!("Created {display_path}"),
                "apply_patch" => format!("Patched {display_path}"),
                "next_edit" => format!("Applied next edit to {display_path}"),
                _ => format!("Edited {display_path}"),
            }
        };
        if msg.get("error").is_none() {
            self.refresh_edited_line_marks(abs_path);
        }
        if tool == "next_edit" && msg.get("error").is_none() {
            if let Some(idx) = self
                .chat
                .edited_paths
                .iter()
                .position(|file| file.abs == abs_path)
            {
                self.show_edited_diff(idx);
            }
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "Next edit staged — review the diff and keep or undo it.".to_owned()
                }
                UiLocale::Zh => "下一处编辑已暂存——请查看差异并选择保留或撤销。".to_owned(),
            });
        }
        if !self.chat.agent_turn_active {
            self.render_chat_full();
            return;
        }
        self.append_agent_tool_result(call_id, &result);
        self.process_next_tool_call();
    }

    pub(super) fn on_agent_run_response(&mut self, call_id: &str, command: &str, msg: &Value) {
        let text = if let Some(err) = msg.get("error") {
            format!(
                "Error: {}",
                err.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("command failed")
            )
        } else {
            tools::format_run_result(msg.get("result").unwrap_or(&Value::Null))
        };
        self.terminal_history.push(command, text.clone());
        if !self.chat.agent_turn_active {
            return;
        }
        self.append_agent_tool_result(call_id, &text);
        self.process_next_tool_call();
    }

    // ---------------------------------------------------------------------
    // Editor context, apply and formatting
    // ---------------------------------------------------------------------

    pub(super) fn format_chat_error(&self, raw: &str) -> String {
        let hint = match self.locale {
            UiLocale::En => "Check provider/base URL/chatModel (or a `chat` role in configFile), API key, and that the model supports tool calling in Agent mode.",
            UiLocale::Zh => "请检查模型服务地址/模型名（chatModel 或 configFile 中的 chat 角色）、API Key，以及 Agent 模式下模型是否支持工具调用。",
        };
        format!("{raw}\n{hint}")
    }
}
