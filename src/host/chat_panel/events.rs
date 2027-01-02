use super::*;

impl Engine {
    /// Handles chat-related Winc notifications; returns `true` if the message was consumed.
    pub fn chat_handle_notification(&mut self, method: &str, params: &Value) -> bool {
        match method {
            "winc/pageOpened"
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) =>
            {
                self.chat.open = true;
                self.chat.history_mode = false;
                self.chat.session.history_query.clear();
                page::set_chat_search(false, String::new());
                self.refresh_chat_commands();
                self.render_chat_full();
                if self.chat.agent_mode
                    && self.active_acp_backend()
                {
                    self.prewarm_acp();
                }
                true
            }
            "winc/pageClosed"
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) =>
            {
                self.chat.open = false;
                self.chat.dirty_full = false;
                self.chat.dirty_stream = false;
                self.chat.flush_at = None;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.save_tabs_state();
                page::set_chat_search(false, String::new());
                true
            }
            "winc/input" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) {
                    let id = params.get("id").and_then(Value::as_str);
                    let value = params
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if id == Some(page::INPUT_ID) {
                        self.chat.session.draft = value;
                        self.chat.session.slash_selected = 0;
                        self.chat.session.slash_closed = false;
                        if self.chat.open {
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": "slash_panel",
                                    "node": page::slash_panel_node(&self.chat.session, self.locale)
                                }),
                            );
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": "mention_panel",
                                    "node": page::mention_panel_node(
                                        &self.chat.session,
                                        self.workspace_root.as_deref(),
                                        self.locale
                                    )
                                }),
                            );
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": "acp_command_bar",
                                    "node": page::acp_command_bar(&self.chat.session, self.locale)
                                }),
                            );
                        }
                        self.sync_slash_input_keys();
                    } else if id == Some("chat_search") {
                        page::set_chat_search(true, value);
                        if self.chat.open {
                            self.render_chat_root_update();
                        }
                    } else if id == Some(page::HISTORY_SEARCH_ID) {
                        self.chat.session.history_query = value;
                        self.chat.session.history_limit = 8;
                        if self.chat.history_mode {
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": page::HISTORY_LIST_ID,
                                    "node": page::history_list_node(&self.chat.session, self.locale)
                                }),
                            );
                        }
                    } else if id == Some(page::MODEL_PICKER_SEARCH_ID) {
                        if let Some(picker) = self.chat.model_picker.as_mut() {
                            picker.query = value;
                            self.refresh_model_picker_list();
                        }
                    } else if id == Some(page::ACP_OPTION_SEARCH_ID) {
                        if let Some(picker) = self.chat.acp_option_picker.as_mut() {
                            picker.query = value;
                        }
                        self.refresh_acp_option_list();
                    } else if id == Some(page::ACP_SESSION_SEARCH_ID) {
                        if let Some(picker) = self.chat.acp_session_picker.as_mut() {
                            picker.query = value;
                        }
                        self.refresh_acp_session_list();
                    } else if let Some(id) = id {
                        self.apply_settings_input(id, &value);
                    }
                }
                // Do not re-render input on each keystroke (would fight IME/caret).
                true
            }
            "winc/paste" => {
                if params.get("page").and_then(Value::as_str) != Some(page::PAGE_ID)
                    || params.get("id").and_then(Value::as_str) != Some(page::INPUT_ID)
                {
                    return false;
                }
                let data = params.get("data").and_then(Value::as_str).unwrap_or("");
                let mime = params
                    .get("mime")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                match crate::chat::image::ImageAttachment::from_base64(mime, data, None) {
                    Ok(image) => {
                        let name = image.name.clone();
                        if let Err(err) = self.chat.session.attach_image(image) {
                            self.chat.session.notice = Some(err);
                        } else {
                            self.chat.session.notice = Some(match self.locale {
                                UiLocale::En => format!("Pasted image {name}."),
                                UiLocale::Zh => format!("已粘贴图片 {name}。"),
                            });
                        }
                    }
                    Err(err) => {
                        self.chat.session.notice = Some(format!("image: {err}"));
                    }
                }
                if self.chat.open {
                    self.render_chat_full();
                    self.focus_chat_input();
                }
                true
            }
            "winc/drop" => {
                if params.get("page").and_then(Value::as_str) != Some(page::PAGE_ID) {
                    return false;
                }
                let id = params.get("id").and_then(Value::as_str).unwrap_or("");
                if !matches!(id, page::INPUT_ID | page::CHAT_ROOT_ID | "composer_box") {
                    return false;
                }
                let paths: Vec<String> = params
                    .get("paths")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                self.attach_dropped_paths(&paths);
                true
            }
            "winc/key" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID)
                    && params.get("id").and_then(Value::as_str) == Some(page::INPUT_ID)
                {
                    let key = params.get("key").and_then(Value::as_str).unwrap_or("");
                    self.handle_chat_input_key(key);
                }
                true
            }
            "winc/submit" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID)
                    && params.get("id").and_then(Value::as_str) == Some(page::INPUT_ID)
                {
                    if let Some(value) = params.get("value").and_then(Value::as_str) {
                        self.chat.session.draft = value.to_owned();
                    }
                    self.chat.session.slash_selected = 0;
                    self.chat.session.slash_closed = false;
                    self.start_chat_turn();
                }
                true
            }
            "winc/change" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) {
                    if let Some(id) = params.get("id").and_then(Value::as_str) {
                        let id = id.to_owned();
                        let value = params.get("value").cloned().unwrap_or(Value::Null);
                        self.handle_chat_change(&id, &value);
                    }
                    true
                } else {
                    false
                }
            }
            "winc/click" | "winc/activate" => {
                if params.get("page").and_then(Value::as_str) != Some(page::PAGE_ID) {
                    return false;
                }
                if params.get("url").and_then(Value::as_str).is_some() {
                    return false;
                }
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    let id = id.to_owned();
                    self.handle_chat_action(&id);
                }
                true
            }
            "winc/action" => {
                let Some(action) = params.get("action").and_then(Value::as_str) else {
                    return false;
                };
                match action {
                    "add-selection" => {
                        self.request_chat_editor(ChatEditorPurpose::Attach);
                        self.show_chat_page(true);
                        true
                    }
                    "attach-image" => {
                        let context = &params["context"];
                        let mut paths: Vec<String> = Vec::new();
                        if let Some(path) = context
                            .get("path")
                            .or_else(|| context.pointer("/remote/path"))
                            .and_then(Value::as_str)
                        {
                            paths.push(path.to_owned());
                        }
                        if let Some(list) = context.get("paths").and_then(Value::as_array) {
                            for (index, value) in list.iter().enumerate() {
                                if let Some(path) = value.as_str() {
                                    paths.push(path.to_owned());
                                } else if let Some(path) = context
                                    .get("remote")
                                    .and_then(|remote| remote.get(index))
                                    .and_then(|entry| entry.get("path"))
                                    .and_then(Value::as_str)
                                {
                                    paths.push(path.to_owned());
                                }
                            }
                        }
                        self.attach_dropped_paths(&paths);
                        self.show_chat_page(true);
                        true
                    }
                    "explain" | "fix" => {
                        let prompt = if action == "explain" {
                            "/explain"
                        } else {
                            "/fix"
                        };
                        self.show_chat_page(true);
                        self.request_chat_editor(ChatEditorPurpose::QuickAction {
                            prompt: prompt.to_owned(),
                        });
                        true
                    }
                    "chat" => {
                        self.show_chat_page(true);
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub(in crate::host) fn chat_handle_response(&mut self, request: PendingRpcRequest, msg: &Value) {
        match request {
            PendingRpcRequest::ChatGetSecret {
                seq,
                cfg,
                messages,
                tools,
            } => {
                if seq == self.chat.stream_seq && self.chat.session.streaming {
                    let key = msg
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if cfg.provider.requires_api_key() && key.trim().is_empty() {
                        let err = match self.locale {
                            UiLocale::En => {
                                "No API key configured for the chat model (set it in plugin settings)"
                                    .to_owned()
                            }
                            UiLocale::Zh => {
                                "聊天模型未配置 API Key（请在插件设置中填写）".to_owned()
                            }
                        };
                        self.finish_chat_error(err);
                    } else {
                        self.spawn_chat_task(seq, cfg, key, messages, tools);
                    }
                }
            }
            PendingRpcRequest::RigGetSecret {
                seq,
                cfg,
                messages,
                tools,
            } => {
                if seq == self.chat.stream_seq && self.chat.session.streaming {
                    let key = msg
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if cfg.provider.requires_api_key() && key.trim().is_empty() {
                        let err = match self.locale {
                            UiLocale::En => {
                                "No API key configured for the chat model (set it in plugin settings)"
                                    .to_owned()
                            }
                            UiLocale::Zh => {
                                "聊天模型未配置 API Key（请在插件设置中填写）".to_owned()
                            }
                        };
                        self.finish_chat_error(err);
                    } else {
                        self.spawn_rig_task(seq, cfg, key, messages, tools);
                    }
                }
            }
            PendingRpcRequest::AgentSubagentGetSecret {
                call_id,
                cfg,
                task,
                max_steps,
            } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let key = msg
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    self.append_agent_tool_result(
                        &call_id,
                        "Error: No API key configured for the subagent model.",
                    );
                    self.process_next_tool_call();
                } else {
                    self.spawn_subagent_task(call_id, cfg, key, task, max_steps);
                }
            }
            PendingRpcRequest::ChatTestGetSecret { seq, cfg } => {
                if seq != self.chat.connection_test_seq || !self.chat.settings_mode {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    let err = match self.locale {
                        UiLocale::En => {
                            "missing API key — set it in Settings → Plugins → Winc Complete"
                                .to_owned()
                        }
                        UiLocale::Zh => {
                            "缺少 API Key，请在 设置 → 插件 → Winc Complete 中填写".to_owned()
                        }
                    };
                    self.chat.connection_test = Some(ConnectionTest::Error(err));
                    self.render_chat_full();
                } else {
                    self.spawn_connection_test(seq, cfg, key);
                }
            }
            PendingRpcRequest::ChatTitleGetSecret {
                conversation_id,
                generation,
                old_title,
                cfg,
                messages,
            } => {
                if generation != self.chat.title_generation {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    return;
                }
                self.spawn_title_task(conversation_id, generation, old_title, cfg, key, messages);
            }
            PendingRpcRequest::RouteDecisionGetSecret { seq, cfg, messages } => {
                if seq != self.chat.route_seq || self.chat.pending_route.is_none() {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    self.route_decision_event(
                        seq,
                        Err("No API key configured for the routing decision model.".to_owned()),
                    );
                } else {
                    self.spawn_route_decision_task(seq, cfg, key, messages);
                }
            }
            PendingRpcRequest::ChatProfileModelsGetSecret { profile_id, cfg } => {
                if !self.chat.settings_mode {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let secret = ChatModelConfig::resolve(&cfg).api_key_secret;
                let key = secret.map(|_| key);
                self.spawn_profile_models(profile_id, cfg, key);
            }
            PendingRpcRequest::ChatGetEditor { purpose } => {
                self.handle_chat_editor_result(purpose, msg);
            }
            PendingRpcRequest::ChatPickAuthMethod { methods } => {
                if let Some(method) = msg
                    .pointer("/result/index")
                    .and_then(Value::as_u64)
                    .and_then(|index| methods.get(index as usize))
                {
                    self.sign_in_acp_method(method.clone());
                }
            }
            PendingRpcRequest::ChatPickAcpAgent { presets } => {
                if self.chat.session.streaming
                    || self.chat.agent_turn_active
                    || self.chat.pending_approval.is_some()
                {
                    return;
                }
                if let Some(preset) = msg
                    .pointer("/result/index")
                    .and_then(Value::as_u64)
                    .and_then(|index| presets.get(index as usize))
                {
                    self.apply_agent_choice("acp", Some(preset));
                }
            }
            PendingRpcRequest::AcpAuthTerminalOpen { method_id, name } => {
                self.handle_acp_auth_terminal_open(&method_id, &name, msg);
            }
            PendingRpcRequest::EditorCommand { call_id, command } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = if let Some(err) = msg.get("error") {
                    format!(
                        "Error: {}",
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("command failed")
                    )
                } else {
                    let ran = msg
                        .pointer("/result/ran")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    format!("Editor command `{command}` ran: {ran}")
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::EditorKeys { call_id, keys } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = if let Some(err) = msg.get("error") {
                    format!(
                        "Error: {}",
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("sendKeys failed")
                    )
                } else {
                    format!("Sent editor keys: {keys}")
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::NextEditGetSecret {
                cfg,
                document,
                revision,
                before,
            } => {
                let key = msg
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    self.chat.next_edit_pending = false;
                    self.next_edit_notice(match self.locale {
                        UiLocale::En => "Next edit: missing API key for the chat model.",
                        UiLocale::Zh => "下一处编辑：缺少对话模型的 API Key。",
                    });
                } else {
                    self.spawn_next_edit(cfg, key, document, revision, before);
                }
            }
            PendingRpcRequest::ChatChooseFile { purpose } => {
                self.handle_chat_choose_file(purpose, msg);
            }
            PendingRpcRequest::ChatApplyEdit => {
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_owned();
                    log_warn!("chat applyEdit failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => {
                            format!("Apply failed: {detail}. Tip: click in the code editor first, or select code, then Apply again.")
                        }
                        UiLocale::Zh => {
                            format!("应用失败：{detail}。提示：先在代码编辑器中点击或选中代码，再点「应用代码」。")
                        }
                    });
                } else {
                    self.chat.session.last_error = None;
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Applied code to editor (Ctrl+Z to undo).".to_owned(),
                        UiLocale::Zh => "已应用到编辑器（可用 Ctrl+Z 撤销）。".to_owned(),
                    });
                }
                self.render_chat_full();
            }
            PendingRpcRequest::AgentWrite {
                call_id,
                abs_path,
                display_path,
                tool,
                before,
                after,
            } => self.on_agent_write_response(
                &call_id,
                &abs_path,
                &display_path,
                &tool,
                (before, after),
                msg,
            ),
            PendingRpcRequest::AgentPatchWrite {
                call_id,
                files,
                index,
                results,
            } => self.on_agent_patch_write_response(&call_id, files, index, results, msg),
            PendingRpcRequest::AgentRun { call_id, command } => {
                self.on_agent_run_response(&call_id, &command, msg)
            }
            PendingRpcRequest::AgentReview { keep } => self.on_agent_review_response(keep, msg),
            PendingRpcRequest::AgentHunkWrite {
                abs,
                prev_after,
                hunk_index,
                prev_active,
            } => self.on_agent_hunk_write_response(&abs, &prev_after, hunk_index, prev_active, msg),
            PendingRpcRequest::AgentRevertFile { abs, hunk_index } => {
                self.on_agent_revert_file_response(&abs, hunk_index, msg)
            }
            PendingRpcRequest::AgentSymbols { call_id } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = match msg.get("result") {
                    Some(result) => tools::format_lsp_symbols(result),
                    None => "Error: getSymbols request failed".to_owned(),
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::AgentLsp { call_id, kind } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let lsp_result = msg.get("result").and_then(|r| r.get("result"));
                let text = match lsp_result {
                    Some(result) if !result.is_null() => match kind {
                        AgentLspKind::Diagnostics => {
                            tools::format_lsp_diagnostics(&self.active_display_path(), result)
                        }
                        AgentLspKind::References => {
                            let locations = parse_lsp_locations(result);
                            if locations.is_empty() {
                                "No references found.".to_owned()
                            } else {
                                let mut out = Vec::new();
                                for loc in locations.iter().take(100) {
                                    let display =
                                        crate::autocomplete::lsp_context::format_display_path(
                                            &loc.path,
                                            self.workspace_root.as_deref(),
                                        );
                                    out.push(format!("{}:{}", display, loc.start_line));
                                }
                                tools::truncate_output(
                                    &out.join("\n"),
                                    tools::MAX_TOOL_RESULT_CHARS,
                                )
                            }
                        }
                    },
                    _ => match kind {
                        AgentLspKind::Diagnostics => "No diagnostics available.".to_owned(),
                        AgentLspKind::References => "No references found.".to_owned(),
                    },
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::AgentBackgroundOpen { call_id, command } => {
                let (text, started_id) = if let Some(err) = msg.get("error") {
                    (
                        format!(
                            "Error: {}",
                            err.get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("openTerminal failed")
                        ),
                        None,
                    )
                } else if let Some(id) = msg.pointer("/result/id").and_then(Value::as_u64) {
                    (
                        format!(
                            "Started background command in terminal {id}: {command}. Use read_terminal_output with id={id} to inspect output."
                        ),
                        Some(id),
                    )
                } else {
                    (
                        "Error: openTerminal did not return a terminal id.".to_owned(),
                        None,
                    )
                };
                if let Some(id) = started_id {
                    self.chat.track_background_terminal(id, &command);
                }
                if !self.chat.agent_turn_active {
                    return;
                }
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::AgentTerminalOutput { call_id, id } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = if let Some(err) = msg.get("error") {
                    format!(
                        "Error: {}",
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("terminalOutput failed")
                    )
                } else {
                    tools::format_terminal_output(id, msg.get("result").unwrap_or(&Value::Null))
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::BackgroundTerminalControl { id, action } => {
                self.on_background_terminal_control(id, action, msg);
            }
            PendingRpcRequest::AgentDiff => {
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request refused");
                    log_warn!("chat showDiff failed: {}", detail);
                    self.rpc.show_notice(match self.locale {
                        UiLocale::En => "Could not open the diff view.",
                        UiLocale::Zh => "无法打开差异视图。",
                    });
                }
            }
            PendingRpcRequest::ChatShowPage => {
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request refused");
                    log_warn!("chat showPage failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => format!(
                            "Could not open the panel automatically ({detail}). Use the tab bar button or Ctrl+Alt+C."
                        ),
                        UiLocale::Zh => format!(
                            "无法自动打开面板（{detail}），请点击标签栏对话按钮或按 Ctrl+Alt+C。"
                        ),
                    });
                    self.rpc.show_notice(match self.locale {
                        UiLocale::En => {
                            "Could not open the panel automatically — use the tab bar chat button."
                        }
                        UiLocale::Zh => "无法自动打开面板，请点击标签栏的对话按钮。",
                    });
                    if self.chat.open {
                        self.render_chat_full();
                    }
                }
            }
            PendingRpcRequest::ChatRename { id } => {
                if let Some(title) = msg.get("result").and_then(Value::as_str) {
                    self.chat.session.rename_conversation(id, title);
                }
                self.render_chat_full();
            }
            PendingRpcRequest::ChatExportWrite {
                abs_path,
                display_path,
            } => {
                self.chat.export_pending = false;
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("export failed");
                    log_warn!("chat export writeFile failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => format!("Export failed: {detail}"),
                        UiLocale::Zh => format!("导出失败：{detail}"),
                    });
                    self.chat.session.notice = None;
                    self.render_chat_full();
                } else {
                    self.chat.export_pending = true;
                    let id = self.alloc_id();
                    self.pending.insert(
                        id,
                        PendingRpcEntry {
                            sent_at: Instant::now(),
                            tab_id: self.active_tab_id,
                            request: PendingRpcRequest::ChatExportKeep { display_path },
                        },
                    );
                    self.rpc
                        .request(id, "winc/keepChanges", json!({ "paths": [abs_path] }));
                }
            }
            PendingRpcRequest::ChatExportKeep { display_path } => {
                self.chat.export_pending = false;
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("export failed");
                    log_warn!("chat export keepChanges failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => format!("Export failed: {detail}"),
                        UiLocale::Zh => format!("导出失败：{detail}"),
                    });
                    self.chat.session.notice = None;
                } else {
                    self.chat.session.last_error = None;
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => format!("Exported to {display_path}"),
                        UiLocale::Zh => format!("已导出到 {display_path}"),
                    });
                }
                self.render_chat_full();
            }
            PendingRpcRequest::ChatResolveSymbols => self.on_symbol_lookup_response(msg),
            PendingRpcRequest::AcpWrite {
                request_id,
                conn,
                abs_path,
                display_path,
                before,
                after,
            } => self.acp_write_response(
                &request_id,
                &conn,
                (&abs_path, &display_path),
                (before, after),
                msg,
            ),
            _ => {}
        }
    }
}
