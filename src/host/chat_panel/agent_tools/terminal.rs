use super::*;

impl Engine {
    pub(in crate::host::chat_panel) fn execute_run_tool(&mut self, call: ToolCall, args: Value) {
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
        let timeout = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(1, 120);
        let mut params = json!({
            "argv": tools::shell_argv(&command),
            "timeout": timeout
        });
        if let Some(root) = &self.workspace_root {
            params["cwd"] = json!({ "path": root.to_string_lossy().replace('\\', "/") });
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentRun {
                    seq: self.chat.stream_seq,
                    call_id: call.id.clone(),
                    command: command.clone(),
                },
            },
        );
        self.rpc.request(id, "winc/run", params);
    }

    /// Closes all tracked background terminals and clears their card/status state.
    pub(in crate::host) fn clear_background_terminals(&mut self) {
        let ids: Vec<u64> = self
            .chat
            .background_terminals
            .drain(..)
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
        self.chat.background_terminal_exits.clear();
    }

    pub(in crate::host::chat_panel) fn background_terminal_control(&mut self, id: u64, action: BackgroundTerminalAction) {
        if !self
            .chat
            .background_terminals
            .iter()
            .any(|(terminal_id, _)| *terminal_id == id)
        {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!("Background terminal #{id} is no longer tracked."),
                UiLocale::Zh => format!("后台终端 #{id} 已不在跟踪列表中。"),
            });
            self.render_chat_full();
            return;
        }
        let method = match action {
            BackgroundTerminalAction::Show => "winc/showTerminal",
            BackgroundTerminalAction::Kill => "winc/killTerminal",
            BackgroundTerminalAction::Close => "winc/closeTerminal",
        };
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::BackgroundTerminalControl { id, action },
            },
        );
        self.rpc.request(request_id, method, json!({ "id": id }));
    }

    pub(in crate::host::chat_panel) fn execute_background_command_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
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
        let cwd_input = args.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
        let cwd = if cwd_input.is_empty() {
            root_canon.clone()
        } else {
            match tools::resolve_path(&root, cwd_input) {
                Ok(path) => path,
                Err(err) => {
                    self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                    self.process_next_tool_call();
                    return;
                }
            }
        };
        if !cwd.is_dir() {
            self.append_agent_tool_result(&call.id, "Error: cwd must be an existing directory.");
            self.process_next_tool_call();
            return;
        }
        let rel = cwd.strip_prefix(&root_canon).unwrap_or(&cwd);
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
        let params = json!({
            "argv": tools::background_argv(&command),
            "cwd": { "path": cwd.to_string_lossy().replace('\\', "/") },
            "title": tools::background_terminal_title(&command),
            "show": true,
            "save": "none"
        });
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentBackgroundOpen {
                    seq: self.chat.stream_seq,
                    call_id: call.id.clone(),
                    command: command.clone(),
                },
            },
        );
        self.rpc.request(id, "winc/openTerminal", params);
    }

    pub(in crate::host::chat_panel) fn execute_read_terminal_output_tool(&mut self, call: ToolCall, args: Value) {
        let terminal_id = match args.get("id") {
            None | Some(Value::Null) => match self.chat.latest_background_terminal() {
                Some(id) => id,
                None => {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: no background terminal is tracked. Start one with run_background_command first.",
                    );
                    self.process_next_tool_call();
                    return;
                }
            },
            Some(value) => match value.as_u64() {
                Some(id) => id,
                None => {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: id must be a non-negative integer.",
                    );
                    self.process_next_tool_call();
                    return;
                }
            },
        };
        let limit = tools::clamp_terminal_limit(args.get("limit").and_then(Value::as_u64));
        if !self
            .chat
            .background_terminals
            .iter()
            .any(|(id, _)| *id == terminal_id)
        {
            self.append_agent_tool_result(
                &call.id,
                &format!("Error: terminal {terminal_id} is not tracked by run_background_command."),
            );
            self.process_next_tool_call();
            return;
        }
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentTerminalOutput {
                    seq: self.chat.stream_seq,
                    call_id: call.id.clone(),
                    id: terminal_id,
                },
            },
        );
        self.rpc.request(
            request_id,
            "winc/terminalOutput",
            json!({ "id": terminal_id, "limit": limit }),
        );
    }
}
