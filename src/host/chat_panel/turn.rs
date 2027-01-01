use super::*;

impl Engine {
    pub(super) fn start_chat_turn(&mut self) {
        let acp_backend = self.chat.agent_mode && self.active_acp_backend();
        let input = self.chat.session.draft.trim().to_owned();
        let has_images = !self.chat.session.attached_images.is_empty();
        let has_context = !self.chat.session.attached.is_empty();
        let can_send_empty = has_images || (acp_backend && has_context);
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.subagents_active()
        {
            if self.chat.session.streaming
                && self.acp_can_queue()
                && (!input.is_empty() || can_send_empty)
            {
                self.enqueue_acp_followup();
            }
            return;
        }
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        if input.is_empty() && !can_send_empty {
            return;
        }
        let acp_command = self.acp_advertises_command(&input);
        if !acp_command && input.eq_ignore_ascii_case("/clear") {
            self.chat.session.clear_current();
            self.clear_acp_queue();
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.render_chat_full();
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/help") {
            self.chat.session.show_help = true;
            self.chat.session.draft.clear();
            self.chat.session.last_error = None;
            self.chat.session.notice = None;
            self.set_chat_input("");
            self.chat.history_mode = false;
            self.render_chat_full();
            self.reveal_chat_node("slash_panel");
            return;
        }
        if !acp_command && !acp_backend && crate::chat::has_mcp_prompt_prefix(&input) {
            self.start_mcp_prompt_turn(&input);
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/export html") {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.start_chat_export("export_html");
            return;
        }
        if !acp_command
            && (input.eq_ignore_ascii_case("/export md")
                || input.eq_ignore_ascii_case("/export markdown"))
        {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.start_chat_export("export");
            return;
        }
        if !acp_command && input.to_ascii_lowercase().starts_with("/export") {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Usage: /export md or /export html".to_owned(),
                UiLocale::Zh => "用法：/export md 或 /export html".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/compact") {
            let result = self.chat.session.compact_current(2);
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match result {
                Some((summarized, kept)) => match self.locale {
                    UiLocale::En => {
                        format!("Compacted {summarized} messages into a summary ({kept} kept).")
                    }
                    UiLocale::Zh => {
                        format!("已将 {summarized} 条较早消息压缩为摘要（保留 {kept} 条）。")
                    }
                },
                None => match self.locale {
                    UiLocale::En => {
                        "Not enough history to compact (needs more than 2 user turns).".to_owned()
                    }
                    UiLocale::Zh => "历史较短，无需压缩（需要超过 2 轮对话）。".to_owned(),
                },
            });
            self.render_chat_full();
            return;
        }

        if !acp_command
            && mentions::parse_mentions(&input)
                .iter()
                .any(|mention| matches!(mention, Mention::Codebase))
        {
            if let Some(pending) = &self.chat.codebase_lookup {
                if pending.created.elapsed() < Duration::from_secs(20) {
                    return;
                }
                self.chat.codebase_lookup = None;
            }
            if let (Some(cfg), Some(index)) =
                (self.embedding_config(), self.embeddings_index.clone())
            {
                let query = input
                    .split_whitespace()
                    .filter(|token| !token.eq_ignore_ascii_case("@codebase"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let query = if query.trim().is_empty() {
                    input.clone()
                } else {
                    query
                };
                self.chat.codebase_lookup = Some(crate::chat::PendingCodebaseLookup {
                    input: input.clone(),
                    created: Instant::now(),
                });
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Searching codebase…".to_owned(),
                    UiLocale::Zh => "正在检索代码库…".to_owned(),
                });
                let tx = self.worker_tx.clone();
                let tab_id = self.active_tab_id;
                let event_input = input.clone();
                tokio::spawn(async move {
                    let result = async {
                        let client = reqwest::Client::builder()
                            .connect_timeout(Duration::from_secs(10))
                            .timeout(Duration::from_secs(30))
                            .build()
                            .map_err(|e| e.to_string())?;
                        let mut vectors = crate::autocomplete::embeddings::fetch_embeddings(
                            &client,
                            &cfg,
                            &[query],
                        )
                        .await?;
                        let vector = vectors
                            .pop()
                            .ok_or_else(|| "embedding response was empty".to_owned())?;
                        let results = crate::autocomplete::embeddings::search(&index, &vector, 5);
                        if results.is_empty() {
                            Err("no matching codebase chunks found".to_owned())
                        } else {
                            Ok(crate::autocomplete::embeddings::format_results(
                                &results, 9000,
                            ))
                        }
                    }
                    .await;
                    let _ = tx.send(WorkerEvent::CodebaseReady {
                        tab_id,
                        input: event_input,
                        result,
                    });
                });
                self.render_chat_full();
                return;
            }
        }

        if let Some(lookup) = &self.chat.symbol_lookup {
            if lookup.created.elapsed() < Duration::from_secs(8) {
                return;
            }
            self.chat.symbol_lookup = None;
        }
        let symbols: Vec<String> = mentions::parse_mentions(&input)
            .into_iter()
            .filter_map(|mention| match mention {
                Mention::Symbol(name) => Some(name),
                _ => None,
            })
            .collect();
        if !symbols.is_empty() {
            if let Some((document, revision, uri)) = self.active_lsp_document() {
                let id = self.alloc_id();
                self.chat.symbol_lookup = Some(crate::chat::PendingSymbolLookup {
                    input: input.clone(),
                    symbols: symbols.clone(),
                    document,
                    created: Instant::now(),
                });
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatResolveSymbols,
                    },
                );
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Resolving symbols: {}…", symbols.join(", ")),
                    UiLocale::Zh => format!("正在解析符号：{}…", symbols.join(", ")),
                });
                self.render_chat_full();
                self.rpc.lsp_request(
                    id,
                    document,
                    revision,
                    "textDocument/documentSymbol",
                    json!({ "textDocument": { "uri": uri } }),
                );
                return;
            }
        }
        self.begin_chat_turn(input, Vec::new());
    }

    pub(super) fn active_lsp_document(&self) -> Option<(u64, u64, String)> {
        let document = self.cursor.as_ref()?.document;
        if !self.has_attached_lsp(document) {
            return None;
        }
        let doc = self.docs.get(document)?;
        let path = doc.path.as_deref()?;
        Some((document, doc.revision, file_uri_from_path(path)))
    }

    pub(super) fn on_symbol_lookup_response(&mut self, msg: &Value) {
        let Some(lookup) = self.chat.symbol_lookup.take() else {
            return;
        };
        let lsp_result = msg.get("result").and_then(|result| result.get("result"));
        let mut resolved: Vec<(String, ContextItem)> = Vec::new();
        if let (Some(result), Some(doc)) = (lsp_result, self.docs.get(lookup.document)) {
            let encoding = self
                .lsp
                .get(&lookup.document)
                .and_then(|value| *value)
                .unwrap_or(LspEncoding::Utf16);
            let symbols = parse_lsp_document_symbols(result);
            let display = doc
                .path
                .as_deref()
                .map(|path| {
                    crate::autocomplete::lsp_context::format_display_path(
                        path,
                        self.workspace_root.as_deref(),
                    )
                })
                .unwrap_or_else(|| doc.name.clone());
            for wanted in &lookup.symbols {
                let found = symbols
                    .iter()
                    .find(|symbol| symbol.name.eq_ignore_ascii_case(wanted))
                    .or_else(|| {
                        let lower = wanted.to_lowercase();
                        symbols
                            .iter()
                            .find(|symbol| symbol.name.to_lowercase().contains(&lower))
                    });
                let Some(symbol) = found else {
                    continue;
                };
                let Some((start, end)) = lsp_range_to_chars(
                    doc,
                    (symbol.start_line, symbol.start_character),
                    (symbol.end_line, symbol.end_character),
                    encoding,
                ) else {
                    continue;
                };
                if end <= start {
                    continue;
                }
                let code = doc.rope.slice(start..end).to_string();
                let label = if symbol.start_line == symbol.end_line {
                    format!("{display}:{}", symbol.start_line + 1)
                } else {
                    format!(
                        "{display}:{}-{}",
                        symbol.start_line + 1,
                        symbol.end_line + 1
                    )
                };
                resolved.push((
                    wanted.clone(),
                    ContextItem {
                        label,
                        code: tools::truncate_output(&code, 12_000),
                        target: None,
                    },
                ));
            }
        }
        self.chat.session.notice = None;
        self.begin_chat_turn(lookup.input, resolved);
    }

    pub(in crate::host) fn chat_codebase_event(&mut self, input: String, result: Result<String, String>) {
        if !self
            .chat
            .codebase_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.input == input)
        {
            return;
        }
        self.chat.codebase_lookup = None;
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        let mut error = None;
        match result {
            Ok(code) => self.chat.session.attach_context(ContextItem {
                label: "codebase".to_owned(),
                code,
                target: None,
            }),
            Err(err) => error = Some(err),
        }
        self.begin_chat_turn(input, Vec::new());
        if let Some(err) = error {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!("@codebase: {err}"),
                UiLocale::Zh => format!("@codebase：{err}"),
            });
            self.render_chat_full();
        }
    }

    pub(super) fn begin_chat_turn(&mut self, input: String, resolved_symbols: Vec<(String, ContextItem)>) {
        self.chat.session.notice = None;
        let acp_command = self.acp_advertises_command(&input);
        let mention_notice = if acp_command {
            None
        } else {
            self.resolve_mentions(&input, &resolved_symbols);
            let notice = self.chat.session.notice.take();
            self.auto_attach_context();
            notice
        };
        let acp_backend =
            self.chat.agent_mode && self.active_acp_backend();
        if !acp_backend {
            if let Some(model) = self.active_saved_model_profile() {
                let has_images = !self.chat.session.attached_images.is_empty();
                if has_images && !model.input_image {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => {
                            "The active model does not support image input. Enable \"Image\" for this model in panel settings or remove the attached image.".to_owned()
                        }
                        UiLocale::Zh => {
                            "当前模型不支持图片输入。请在面板设置中为该模型勾选“图片”，或移除附加的图片。".to_owned()
                        }
                    });
                    self.render_chat_full();
                    return;
                }
                if !model.input_text && !has_images {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => {
                            "The active model does not support text input; attach an image instead."
                                .to_owned()
                        }
                        UiLocale::Zh => "当前模型不支持文本输入，请附加图片后再发送。".to_owned(),
                    });
                    self.render_chat_full();
                    return;
                }
            }
            if self.chat.agent_mode && !self.config.supports_tools() {
                self.chat.session.last_error = Some(match self.locale {
                    UiLocale::En => {
                        "The active model does not advertise tool support (supported_parameters lacks \"tools\"). Switch to Chat mode or choose another model.".to_owned()
                    }
                    UiLocale::Zh => {
                        "当前模型的 supported_parameters 未声明 \"tools\"，不支持 Agent 工具调用。请切换到 Chat 模式或更换模型。".to_owned()
                    }
                });
                self.render_chat_full();
                return;
            }
        }
        let custom_commands = commands::load_commands(self.workspace_root.as_deref());
        self.chat.session.custom_commands =
            custom_commands.iter().map(|c| c.name.clone()).collect();
        let auto_compacted = if acp_command {
            None
        } else {
            self.chat.session.auto_compact_if_needed()
        };
        let turn_target = self.chat.session.attached.iter().find_map(|i| i.target);
        let prepared = if acp_command || (acp_backend && input.trim().is_empty()) {
            self.chat.session.prepare_user_turn_raw(&input)
        } else {
            self.chat
                .session
                .prepare_user_turn_with_commands(&input, &custom_commands)
        };
        let Some((expanded, context)) = prepared else {
            return;
        };
        if mention_notice.is_some() {
            self.chat.session.notice = mention_notice;
        }
        if let Some((summarized, kept)) = auto_compacted {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "Auto-compacted {summarized} older messages into a summary ({kept} kept)."
                ),
                UiLocale::Zh => {
                    format!("已自动将 {summarized} 条较早消息压缩为摘要（保留 {kept} 条）。")
                }
            });
        }
        let acp_blocks = if self.chat.agent_mode
            && self.active_acp_backend()
        {
            let mut blocks: Vec<Value> = context
                .iter()
                .map(|item| {
                    crate::acp::context_resource_block(
                        &item.label,
                        &item.code,
                        self.workspace_root.as_deref(),
                    )
                })
                .collect();
            if !expanded.trim().is_empty() {
                blocks.push(json!({ "type": "text", "text": expanded.clone() }));
            }
            if let Some(last_user) = self
                .chat
                .session
                .current()
                .messages
                .iter()
                .rev()
                .find(|message| message.role == "user")
            {
                for image in &last_user.images {
                    if image.is_svg() {
                        blocks.push(json!({
                            "type": "text",
                            "text": format!("[SVG image: {}]", image.name)
                        }));
                        continue;
                    }
                    match image.acp_block() {
                        Ok(block) => blocks.push(block),
                        Err(err) => blocks.push(json!({
                            "type": "text",
                            "text": format!("[image unavailable: {} ({err})]", image.name)
                        })),
                    }
                }
            }
            Some(blocks)
        } else {
            None
        };
        self.chat.pending_apply_target = turn_target;
        self.chat.turn_expanded = expanded;
        self.chat.turn_context = context;
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        if let Some(blocks) = acp_blocks {
            self.chat.agent_turn_active = false;
            self.chat.agent_steps = 0;
            self.chat.pending_tool_calls.clear();
            self.chat.agent_in_flight.clear();
            self.chat.pending_approval = None;
            self.chat.acp_permissions.clear();
            self.chat.acp_pref_queue.clear();
            self.set_chat_input("");
            self.render_chat_full();
            log_debug!("acp turn seq={}", seq);
            self.start_acp_prompt(seq, blocks);
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        if self.chat.agent_mode {
            self.chat.agent_turn_active = true;
            self.chat.agent_steps = 0;
            self.chat.pending_tool_calls.clear();
            self.chat.agent_in_flight.clear();
            self.chat.pending_approval = None;
        }
        self.set_chat_input("");
        self.render_chat_full();
        log_debug!(
            "chat turn seq={} agent={} model={}",
            seq,
            self.chat.agent_mode,
            cfg.model
        );
        self.dispatch_chat_model(seq, cfg);
    }
}
