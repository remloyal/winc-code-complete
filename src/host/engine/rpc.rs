use super::completion::completion_reply;
use super::*;

impl Engine {
    pub fn handle_message(&mut self, msg: Value) {
        if let Some(method) = msg.get("method").and_then(Value::as_str) {
            let method = method.to_owned();
            let params = msg.get("params").cloned().unwrap_or(Value::Null);
            if matches!(
                method.as_str(),
                "winc/initialize"
                    | "winc/pageOpened"
                    | "winc/pageClosed"
                    | "winc/submit"
                    | "winc/activate"
                    | "winc/change"
                    | "winc/settingsChanged"
                    | "winc/exit"
            ) {
                log_debug!("winc <- {}", method);
            }
            if method == "winc/completion" {
                if let Some(id) = msg.get("id").cloned().filter(|id| !id.is_null()) {
                    let reply = completion_reply(
                        &params,
                        self.active_ghost.as_ref(),
                        &self.ghost_candidates,
                    );
                    self.rpc.respond(id, reply);
                    return;
                }
            }
            if method == "winc/format" {
                if let Some(id) = msg.get("id").cloned().filter(|id| !id.is_null()) {
                    let document_id = params.get("document").and_then(Value::as_u64);
                    let text = document_id
                        .and_then(|id| self.docs.get(id))
                        .map(|doc| doc.rope.to_string())
                        .unwrap_or_default();
                    let workspace = self
                        .workspace_root
                        .clone()
                        .unwrap_or_else(std::env::temp_dir);
                    match crate::host::format::format_reply(&params, &text, &workspace) {
                        Ok(reply) => self.rpc.respond(id, reply),
                        Err(err) => self.rpc.respond_error(id, -32603, &err),
                    }
                    return;
                }
            }
            self.handle_notification(&method, &params);
        } else if let Some(id) = msg.get("id").and_then(Value::as_u64) {
            self.handle_response(id, &msg);
        }
    }

    pub fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::ChatDelta { tab_id, seq, text } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_worker_event(seq, Some(text), None);
                });
            }
            WorkerEvent::ChatReasoning { tab_id, seq, text } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_reasoning_event(seq, text);
                });
            }
            WorkerEvent::ChatDone {
                tab_id,
                seq,
                result,
            } => {
                let mapped = result.map_err(|e| format!("{}: {}", e.short_label(), e.detail()));
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_worker_event(seq, None, Some(mapped));
                });
            }
            WorkerEvent::RigToolCalls {
                tab_id,
                seq,
                calls,
                content,
                usage,
                tool_tx,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_rig_tool_calls_event(seq, calls, content, usage, tool_tx);
                });
            }
            WorkerEvent::ChatTest {
                tab_id,
                seq,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_connection_test_event(seq, result);
                });
            }
            WorkerEvent::ChatTitle {
                tab_id,
                conversation_id,
                generation,
                old_title,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_title_event(conversation_id, generation, old_title, result);
                });
            }
            WorkerEvent::ProfileModels { profile_id, result } => {
                self.chat_profile_models_event(profile_id, result);
            }
            WorkerEvent::AgentFetch {
                tab_id,
                seq,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_fetch_event(seq, call_id, result);
                });
            }
            WorkerEvent::AgentRead {
                tab_id,
                seq,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_read_event(seq, call_id, result);
                });
            }
            WorkerEvent::AgentSubagent {
                tab_id,
                seq,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_subagent_event(seq, call_id, result);
                });
            }
            WorkerEvent::AgentSubagentProgress {
                tab_id,
                seq,
                call_id,
                step,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_subagent_progress_event(seq, call_id, step);
                });
            }
            WorkerEvent::AgentSubagentToolRequest {
                tab_id,
                seq,
                parent_call_id,
                sub_call_id,
                name,
                arguments,
                reply,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_subagent_tool_request_event(
                        seq,
                        parent_call_id,
                        sub_call_id,
                        name,
                        arguments,
                        reply,
                    );
                });
            }
            WorkerEvent::McpReady {
                generation,
                configs,
                connections,
                tools,
                prompts,
                failed,
            } => self.chat_mcp_ready(generation, configs, connections, tools, prompts, failed),
            WorkerEvent::McpCall {
                tab_id,
                seq,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_mcp_call_event(seq, call_id, result);
                });
            }
            WorkerEvent::McpBrowserLoaded {
                tab_id,
                request_id,
                server,
                kind,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.mcp_browser_loaded(request_id, server, kind, result);
                });
            }
            WorkerEvent::McpPromptReady {
                tab_id,
                original_rest,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_mcp_prompt_event(original_rest, result);
                });
            }
            WorkerEvent::EmbeddingsReady { generation, result } => {
                if generation == self.embeddings_generation {
                    match result {
                        Ok(index) => {
                            log_debug!(
                                "embeddings ready: {} chunks for model {}",
                                index.chunks.len(),
                                index.model
                            );
                            self.embeddings_index = Some(std::sync::Arc::new(index));
                        }
                        Err(err) => {
                            log_warn!("embeddings index failed: {}", err);
                            self.embeddings_index = None;
                        }
                    }
                }
            }
            WorkerEvent::CodebaseReady {
                tab_id,
                input,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_codebase_event(input, result);
                });
            }
            WorkerEvent::NextEdit {
                tab_id,
                document,
                revision,
                before,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.chat_next_edit_event(document, revision, before, result);
                });
            }
            WorkerEvent::AgentCodebase {
                tab_id,
                seq,
                call_id,
                result,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.chat_agent_codebase_event(seq, call_id, result);
                });
            }
            WorkerEvent::Acp { tab_id, event } => {
                let render_after = matches!(
                    &event,
                    crate::acp::AcpEvent::PromptDone { .. }
                        | crate::acp::AcpEvent::ControlDone { .. }
                        | crate::acp::AcpEvent::SessionReady { .. }
                        | crate::acp::AcpEvent::ListDone { .. }
                        | crate::acp::AcpEvent::Incoming {
                            incoming: crate::acp::Incoming::Closed,
                            ..
                        }
                );
                self.with_tab_event(tab_id, render_after, |engine| {
                    engine.chat_acp_event(event);
                });
            }
            WorkerEvent::RouteDecision { tab_id, seq, result } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.route_decision_event(seq, result);
                });
            }
            WorkerEvent::DelegatedAcp {
                tab_id,
                task_id,
                incoming,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.delegated_acp_incoming(task_id, incoming);
                });
            }
            WorkerEvent::DelegatedAcpSession {
                tab_id,
                task_id,
                session_id,
            } => {
                self.with_tab_event(tab_id, false, |engine| {
                    engine.delegated_acp_session(task_id, session_id);
                });
            }
            WorkerEvent::DelegatedAcpDone {
                tab_id,
                task_id,
                result,
            } => {
                self.with_tab_event(tab_id, true, |engine| {
                    engine.delegated_acp_done(task_id, result);
                });
            }
            WorkerEvent::Partial {
                seq,
                document,
                revision,
                position,
                suffix,
                single_line,
                raw,
            } => {
                if self.in_flight.map(|f| f.seq) != Some(seq) {
                    return;
                }
                if !self.is_cursor_still_at(document, revision, position) {
                    return;
                }
                if let Some(cleaned) = clean_completion(
                    &raw,
                    &suffix,
                    single_line,
                    self.capabilities.max_ghost_bytes,
                    self.capabilities.max_ghost_lines,
                ) {
                    self.publish_ghost(document, revision, position, cleaned);
                }
            }
            WorkerEvent::Done {
                seq,
                document,
                revision,
                position,
                suffix,
                single_line,
                cache_key,
                candidates,
                result,
            } => {
                if self.in_flight.map(|f| f.seq) != Some(seq) {
                    return;
                }
                self.in_flight = None;
                self.in_flight_task = None;

                match result {
                    Ok(resp) => {
                        if let Some(ref u) = resp.usage {
                            self.stats.record(u);
                            log_debug!(
                                "usage #{}: prompt={} (hit={} miss={}) out={} ttft={}ms total={}ms",
                                seq,
                                u.prompt_tokens,
                                u.cache_hit_tokens,
                                u.cache_miss_tokens,
                                u.completion_tokens,
                                resp.ttft_ms.unwrap_or(resp.total_ms),
                                resp.total_ms,
                            );
                        } else {
                            self.stats.requests += 1;
                        }
                        self.last_error = None;
                        self.update_status();
                        let cleaned = clean_final_completion(
                            &resp.text,
                            &suffix,
                            single_line,
                            self.capabilities.max_ghost_bytes,
                            self.capabilities.max_ghost_lines,
                        );
                        let mut cleaned_candidates: Vec<String> = Vec::new();
                        if let Some(primary) = &cleaned {
                            cleaned_candidates.push(primary.clone());
                            for candidate in &candidates {
                                if let Some(cleaned_candidate) = clean_final_completion(
                                    candidate,
                                    &suffix,
                                    single_line,
                                    self.capabilities.max_ghost_bytes,
                                    self.capabilities.max_ghost_lines,
                                ) {
                                    if !cleaned_candidates.contains(&cleaned_candidate) {
                                        cleaned_candidates.push(cleaned_candidate);
                                    }
                                }
                            }
                        }
                        if let Some(cleaned) = cleaned {
                            log_debug!(
                                "done #{}: ghost {} bytes ({} lines, {} candidates) in {}ms",
                                seq,
                                cleaned.len(),
                                cleaned.split('\n').count(),
                                cleaned_candidates.len(),
                                resp.total_ms,
                            );
                            self.cache.insert(cache_key, cleaned.clone());
                            if self.is_cursor_still_at(document, revision, position) {
                                self.ghost_candidates = cleaned_candidates;
                                self.ghost_candidate_index = 0;
                                self.publish_ghost(document, revision, position, cleaned);
                            }
                        } else {
                            log_debug!("done #{}: empty completion", seq);
                            if self.active_ghost.as_ref().is_some_and(|g| {
                                g.document == document
                                    && g.revision == revision
                                    && g.position == position
                            }) {
                                self.clear_ghost(true);
                            }
                        }
                    }
                    Err(err) => {
                        let detail = err.detail();
                        log_warn!("error #{} ({}): {}", seq, err.short_label(), detail);
                        let (kind, retry_at, arm_key_watch) = match &err {
                            FimError::Unauthorized(_) => (ErrorKind::Auth, None, true),
                            FimError::RateLimited(_) => (
                                ErrorKind::RateLimit,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                            FimError::HttpStatus(402, _) => (ErrorKind::NoBalance, None, true),
                            FimError::HttpStatus(401 | 403, _) => (ErrorKind::Auth, None, true),
                            FimError::HttpStatus(429, _) => (
                                ErrorKind::RateLimit,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                            FimError::HttpStatus(_, _) => (
                                ErrorKind::Api,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                            FimError::Network(_) => (
                                ErrorKind::Network,
                                Some(Instant::now() + TRANSIENT_ERROR_COOLDOWN),
                                false,
                            ),
                        };
                        if arm_key_watch {
                            self.arm_missing_key_poll();
                        }
                        self.last_error = Some(ErrorState {
                            kind,
                            detail,
                            retry_at,
                        });
                        self.update_status();
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------------
    // Notifications
    // ---------------------------------------------------------------------

    pub(in crate::host) fn handle_notification(&mut self, method: &str, params: &Value) {
        if self.chat_handle_notification(method, params) {
            return;
        }
        match method {
            "winc/initialize" => self.on_initialize(params),
            "winc/settingsChanged" => self.on_settings_changed(params),
            "winc/workspaceChanged" => self.on_workspace_changed(params, true),
            "winc/foldersChanged" => self.on_workspace_changed(params, false),
            "winc/secretChanged" | "winc/secretsChanged" => {
                if self.api_key_setting.is_some() {
                    self.request_api_key(false, None);
                }
            }
            "winc/filesChanged" => self.on_files_changed(params),
            "winc/documentOpened" => self.on_document_opened(params),
            "winc/documentChanged" => self.on_document_changed(params),
            "winc/documentClosed" => self.on_document_closed(params),
            "winc/documentSaved" => {}
            "winc/selectionChanged" => self.on_selection_changed(params),
            "winc/ghostTextAccepted" => self.on_ghost_accepted(),
            "winc/ghostTextDismissed" => self.on_ghost_dismissed(params),
            "winc/action" => self.on_action(params),
            "winc/statusClicked" => self.on_status_clicked(params),
            "winc/terminalExited" => {
                if let Some(id) = params.get("id").and_then(Value::as_u64) {
                    let code = params.get("code").and_then(Value::as_i64);
                    let signal = params.get("signal").and_then(|value| {
                        value
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|| value.as_i64().map(|number| number.to_string()))
                    });
                    if let Some(tab_id) = self.tab_id_owning_terminal(id) {
                        self.with_tab_event(tab_id, true, |engine| {
                            engine.handle_winc_terminal_exited(id, code, signal.as_deref());
                        });
                    }
                }
            }
            "winc/exit" => {
                self.exit = true;
                self.save_tabs_state();
                self.cancel_in_flight();
                self.shutdown_all_tabs();
                self.stop_mcp();
            }
            _ => {}
        }
    }

    pub(in crate::host) fn handle_response(&mut self, id: u64, msg: &Value) {
        let Some(entry) = self.pending.remove(&id) else {
            return;
        };
        let tab_id = entry.tab_id;
        if tab_id == self.active_tab_id {
            self.handle_response_entry(entry, msg);
        } else {
            self.with_tab_event(tab_id, true, |engine| {
                engine.handle_response_entry(entry, msg);
            });
        }
    }

    pub(in crate::host) fn handle_response_entry(&mut self, entry: PendingRpcEntry, msg: &Value) {
        if matches!(
            &entry.request,
            PendingRpcRequest::RigGetSecret { .. }
                | PendingRpcRequest::ChatTestGetSecret { .. }
                | PendingRpcRequest::ChatTitleGetSecret { .. }
                | PendingRpcRequest::RouteDecisionGetSecret { .. }
                | PendingRpcRequest::ChatProfileModelsGetSecret { .. }
                | PendingRpcRequest::ChatGetEditor { .. }
                | PendingRpcRequest::ChatApplyEdit
                | PendingRpcRequest::ChatShowPage
                | PendingRpcRequest::ChatRename { .. }
                | PendingRpcRequest::ChatPickAuthMethod { .. }
                | PendingRpcRequest::ChatPickAcpAgent { .. }
                | PendingRpcRequest::AcpMenuPick { .. }
                | PendingRpcRequest::AcpMenuInput { .. }
                | PendingRpcRequest::AcpAuthTerminalOpen { .. }
                | PendingRpcRequest::EditorCommand { .. }
                | PendingRpcRequest::EditorKeys { .. }
                | PendingRpcRequest::NextEditGetSecret { .. }
                | PendingRpcRequest::ChatChooseFile { .. }
                | PendingRpcRequest::ChatExportWrite { .. }
                | PendingRpcRequest::ChatExportKeep { .. }
                | PendingRpcRequest::ChatResolveSymbols
                | PendingRpcRequest::AgentWrite { .. }
                | PendingRpcRequest::AgentPatchWrite { .. }
                | PendingRpcRequest::AgentRun { .. }
                | PendingRpcRequest::AgentReview { .. }
                | PendingRpcRequest::AgentHunkWrite { .. }
                | PendingRpcRequest::AgentRevertFile { .. }
                | PendingRpcRequest::AgentSymbols { .. }
                | PendingRpcRequest::AgentLsp { .. }
                | PendingRpcRequest::AgentDiff
                | PendingRpcRequest::AgentBackgroundOpen { .. }
                | PendingRpcRequest::AgentTerminalOutput { .. }
                | PendingRpcRequest::BackgroundTerminalControl { .. }
                | PendingRpcRequest::AgentSubagentGetSecret { .. }
                | PendingRpcRequest::AcpWrite { .. }
        ) {
            self.chat_handle_response(entry.request, msg);
            return;
        }
        match entry.request {
            PendingRpcRequest::GetSecret {
                provider,
                notify_if_missing,
                retry_trigger,
            } => self.on_api_key_response(provider, msg, notify_if_missing, retry_trigger),
            PendingRpcRequest::ResyncEditor => {
                if let Some(result) = msg.get("result").filter(|r| r.is_object()) {
                    if let Some(doc_id) = self.docs.open_from_params(result) {
                        log_debug!("resynced document {}", doc_id);
                        self.update_status();
                    }
                }
            }
            PendingRpcRequest::LspServers { document } => {
                let encoding = msg
                    .get("result")
                    .and_then(|r| r.get("servers"))
                    .and_then(Value::as_array)
                    .and_then(|list| list.first())
                    .map(|server| {
                        LspEncoding::from_name(
                            server
                                .get("encoding")
                                .and_then(Value::as_str)
                                .unwrap_or("utf-16"),
                        )
                    });
                if self.docs.get(document).is_some() {
                    log_debug!(
                        "lsp attached for document {}: {}",
                        document,
                        encoding.is_some()
                    );
                    self.lsp.insert(document, encoding);
                }
            }
            PendingRpcRequest::LspLookup {
                document,
                revision,
                method,
                symbol,
            } => self.on_lsp_lookup_response(document, revision, &method, symbol, msg),
            PendingRpcRequest::LspDiagnostics { document } => {
                let lsp_result = msg.get("result").and_then(|r| r.get("result"));
                if let Some(result) = lsp_result {
                    if !result.is_null() {
                        let items = parse_lsp_diagnostics(result);
                        if !items.is_empty() {
                            self.context.record_diagnostics(document, items);
                        }
                        self.publish_lsp_diagnostics(document, result);
                    }
                }
            }
            PendingRpcRequest::TerminalOpen => {
                if let Some(id) = msg.pointer("/result/id").and_then(Value::as_u64) {
                    self.chat.winc_terminal_id = Some(id);
                    self.terminal_history
                        .push("winc terminal", format!("Opened terminal #{id}"));
                    self.terminal_poll_at = Some(Instant::now() + Duration::from_millis(300));
                }
            }
            PendingRpcRequest::TerminalList => {
                if let Some(id) = self.chat.winc_terminal_id {
                    let request_id = self.alloc_id();
                    self.pending.insert(
                        request_id,
                        PendingRpcEntry {
                            sent_at: Instant::now(),
                            tab_id: self.active_tab_id,
                            request: PendingRpcRequest::TerminalOutput,
                        },
                    );
                    self.rpc.request(
                        request_id,
                        "winc/terminalOutput",
                        json!({ "id": id, "limit": 8192 }),
                    );
                }
            }
            PendingRpcRequest::TerminalOutput => {
                if let Some(output) = msg
                    .pointer("/result/output")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|output| !output.is_empty())
                {
                    self.terminal_history.set_latest("winc terminal", output);
                }
                if self.chat.winc_terminal_id.is_some() {
                    self.terminal_poll_at = Some(Instant::now() + Duration::from_millis(1500));
                }
            }
            PendingRpcRequest::Ignore => {}
            PendingRpcRequest::RigGetSecret { .. }
            | PendingRpcRequest::ChatTestGetSecret { .. }
            | PendingRpcRequest::ChatTitleGetSecret { .. }
            | PendingRpcRequest::RouteDecisionGetSecret { .. }
            | PendingRpcRequest::ChatProfileModelsGetSecret { .. }
            | PendingRpcRequest::ChatGetEditor { .. }
            | PendingRpcRequest::ChatApplyEdit
            | PendingRpcRequest::ChatShowPage
            | PendingRpcRequest::ChatRename { .. }
            | PendingRpcRequest::ChatPickAuthMethod { .. }
            | PendingRpcRequest::ChatPickAcpAgent { .. }
            | PendingRpcRequest::AcpMenuPick { .. }
            | PendingRpcRequest::AcpMenuInput { .. }
            | PendingRpcRequest::AcpAuthTerminalOpen { .. }
            | PendingRpcRequest::EditorCommand { .. }
            | PendingRpcRequest::EditorKeys { .. }
            | PendingRpcRequest::NextEditGetSecret { .. }
            | PendingRpcRequest::ChatChooseFile { .. }
            | PendingRpcRequest::ChatExportWrite { .. }
            | PendingRpcRequest::ChatExportKeep { .. }
            | PendingRpcRequest::ChatResolveSymbols
            | PendingRpcRequest::AgentWrite { .. }
            | PendingRpcRequest::AgentPatchWrite { .. }
            | PendingRpcRequest::AgentRun { .. }
            | PendingRpcRequest::AgentReview { .. }
            | PendingRpcRequest::AgentHunkWrite { .. }
            | PendingRpcRequest::AgentRevertFile { .. }
            | PendingRpcRequest::AgentSymbols { .. }
            | PendingRpcRequest::AgentLsp { .. }
            | PendingRpcRequest::AgentDiff
            | PendingRpcRequest::AgentBackgroundOpen { .. }
            | PendingRpcRequest::AgentTerminalOutput { .. }
            | PendingRpcRequest::BackgroundTerminalControl { .. }
            | PendingRpcRequest::AgentSubagentGetSecret { .. }
            | PendingRpcRequest::AcpWrite { .. } => unreachable!("handled above"),
        }
    }

    pub(in crate::host) fn on_api_key_response(
        &mut self,
        provider: Provider,
        msg: &Value,
        notify_if_missing: bool,
        retry_trigger: Option<PendingTrigger>,
    ) {
        if provider != self.config.provider {
            return;
        }
        let old_key = self.api_key.clone();
        let value = msg
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|v| !v.trim().is_empty());
        self.api_key = value;
        self.api_key_loaded = true;
        self.api_key_provider = Some(provider);
        self.api_key_recheck_at = Some(Instant::now() + API_KEY_RECHECK_COOLDOWN);

        if self.api_key.is_some() && self.api_key != old_key {
            self.last_error = None;
            self.missing_key_poll = None;
            if let Some(t) = retry_trigger {
                self.resume_trigger(t);
            }
        } else if self.api_key.is_none() && notify_if_missing {
            self.rpc
                .show_notice(&self.locale.notice_missing_key(provider.display_name()));
        }
        self.update_status();
    }

    pub(in crate::host) fn alloc_id(&mut self) -> u64 {
        self.next_rpc_id = self.next_rpc_id.wrapping_add(1);
        self.next_rpc_id
    }

    pub(in crate::host) fn request_api_key(&mut self, notify_if_missing: bool, retry_trigger: Option<PendingTrigger>) {
        let Some(key_name) = self.api_key_setting.clone() else {
            self.api_key = None;
            self.api_key_loaded = true;
            self.api_key_provider = Some(self.config.provider);
            self.missing_key_poll = None;
            if let Some(t) = retry_trigger {
                self.resume_trigger(t);
            }
            self.update_status();
            return;
        };
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::GetSecret {
                    provider: self.config.provider,
                    notify_if_missing,
                    retry_trigger,
                },
            },
        );
        self.rpc.get_secret(id, &key_name);
    }

    pub(in crate::host) fn has_pending_secret_query(&self) -> bool {
        self.pending
            .values()
            .any(|e| matches!(e.request, PendingRpcRequest::GetSecret { .. }))
    }

    pub(in crate::host) fn arm_missing_key_poll(&mut self) {
        if self.api_key_setting.is_some() {
            self.missing_key_poll = Some((
                Instant::now() + API_KEY_POLL_INTERVAL,
                API_KEY_POLL_MAX_TICKS,
            ));
        }
    }

    pub(in crate::host) fn maybe_recheck_missing_key(&mut self) {
        if !self.config.provider.requires_api_key() || self.has_key() {
            return;
        }
        if self.has_pending_secret_query() {
            return;
        }
        if self.api_key_recheck_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.request_api_key(false, None);
    }

    pub(in crate::host) fn request_resync_editor(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ResyncEditor,
            },
        );
        self.rpc.get_editor(id, true);
    }

    pub(in crate::host) fn request_lsp_servers(&mut self, document: u64) {
        if self.is_doc_sensitive(document) {
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::LspServers { document },
            },
        );
        self.rpc.lsp_servers(id, document);
    }

    pub(in crate::host) fn evict_stale_pending_rpc(&mut self) {
        let now = Instant::now();
        self.pending
            .retain(|_, e| now.duration_since(e.sent_at) < PENDING_RPC_TTL);
    }

    pub(in crate::host) fn is_doc_sensitive(&self, id: u64) -> bool {
        self.docs
            .get(id)
            .is_some_and(|doc| self.sensitive.is_sensitive(doc.path.as_deref(), &doc.name))
    }
}
