use super::*;

impl Engine {
    /// Exports the current conversation (or all conversations in history view) to a workspace
    /// file via `winc/writeFile` + `winc/keepChanges`.
    pub(super) fn open_winc_terminal(&mut self) {
        if self.chat.winc_terminal_id.is_some() {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "A Winc terminal from this panel is already being tracked.",
                UiLocale::Zh => "已在跟踪本面板打开的 Winc 终端。",
            });
            return;
        }
        let argv = if cfg!(windows) {
            vec!["powershell.exe".to_owned()]
        } else {
            vec![std::env::var("SHELL").unwrap_or_else(|_| "bash".to_owned())]
        };
        let mut params = json!({
            "argv": argv,
            "title": "Winc Complete",
            "show": true,
            "save": "none"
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
                request: PendingRpcRequest::TerminalOpen,
            },
        );
        self.rpc.request(id, "winc/openTerminal", params);
    }

    pub(super) fn choose_image_file(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatChooseFile {
                    purpose: ChatChooseFilePurpose::Image,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/chooseFile",
            json!({
                "title": match self.locale {
                    UiLocale::En => "Choose image(s)",
                    UiLocale::Zh => "选择图片（可多选）",
                },
                "extensions": ["png", "jpg", "jpeg", "gif", "webp", "svg"],
                "multiple": true
            }),
        );
    }

    pub(super) fn attach_image_path(&mut self, path: &str) -> Result<String, String> {
        let image = crate::chat::image::ImageAttachment::from_path(std::path::Path::new(path))?;
        let name = image.name.clone();
        self.chat.session.attach_image(image)?;
        Ok(name)
    }

    pub(super) fn attach_dropped_paths(&mut self, paths: &[String]) {
        const IMAGE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];
        let mut images_added = 0usize;
        let mut files_added = 0usize;
        let mut errors: Vec<String> = Vec::new();
        for raw in paths {
            let path = std::path::Path::new(raw);
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if IMAGE_EXTS.contains(&ext.as_str()) {
                match self.attach_image_path(raw) {
                    Ok(_) => images_added += 1,
                    Err(err) => {
                        if !errors.contains(&err) {
                            errors.push(err);
                        }
                    }
                }
                continue;
            }
            let Some(root) = self.workspace_root.clone() else {
                continue;
            };
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            let root_canon = root.canonicalize().unwrap_or_else(|_| root.clone());
            if !canonical.is_file() || canonical.strip_prefix(&root_canon).is_err() {
                continue;
            }
            let name = canonical
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if self.sensitive.is_sensitive(Some(&canonical), name) {
                errors.push(match self.locale {
                    UiLocale::En => format!("Skipped sensitive file {name}"),
                    UiLocale::Zh => format!("已跳过敏感文件 {name}"),
                });
                continue;
            }
            if let Ok(text) = tools::read_file_text(&root, &canonical, &self.docs) {
                if text.trim().is_empty() {
                    continue;
                }
                let label = tools::display_rel(&root, &canonical);
                self.chat.session.attach_context(ContextItem {
                    label,
                    code: tools::truncate_output(&text, 60_000),
                    target: None,
                });
                files_added += 1;
            }
        }
        let mut notes = Vec::new();
        if images_added > 0 {
            notes.push(match self.locale {
                UiLocale::En => format!("Attached {images_added} image(s)."),
                UiLocale::Zh => format!("已附加 {images_added} 张图片。"),
            });
        }
        if files_added > 0 {
            notes.push(match self.locale {
                UiLocale::En => format!("Attached {files_added} file(s) as context."),
                UiLocale::Zh => format!("已附加 {files_added} 个文件为上下文。"),
            });
        }
        if !errors.is_empty() {
            notes.extend(errors.into_iter().take(3));
        }
        if !notes.is_empty() {
            self.chat.session.notice = Some(notes.join("\n"));
        }
        if self.chat.open {
            self.render_chat_full();
            self.focus_chat_input();
        }
    }

    pub(super) fn visible_picture_images(&self) -> Vec<crate::chat::image::ImageAttachment> {
        let mut images = Vec::new();
        if self.chat.settings_mode {
            return images;
        }
        images.extend(self.chat.session.attached_images.iter().cloned());
        if !self.chat.history_mode {
            for message in &self.chat.session.current().messages {
                images.extend(message.images.iter().cloned());
            }
            for item in &self.chat.acp_queue {
                images.extend(item.images.iter().cloned());
            }
            for task in &self.chat.delegated_acp {
                if task.expanded {
                    images.extend(task.images.iter().cloned());
                }
            }
        }
        images
    }

    pub(super) fn sync_pictures_before_render(&mut self) {
        if self.background_dispatch {
            return;
        }
        let images = self.visible_picture_images();
        self.pictures.upload_images(&self.rpc, images.iter());
    }

    pub(super) fn sync_pictures_after_render(&mut self) {
        if self.background_dispatch {
            return;
        }
        let used: std::collections::HashSet<String> = self
            .visible_picture_images()
            .iter()
            .filter_map(|image| image.winc_key().ok())
            .collect();
        self.pictures.release_unused(&self.rpc, &used);
    }

    pub(super) fn handle_chat_choose_file(&mut self, purpose: ChatChooseFilePurpose, msg: &Value) {
        match purpose {
            ChatChooseFilePurpose::Image => {
                let mut paths: Vec<String> = msg
                    .pointer("/result/paths")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                if paths.is_empty() {
                    if let Some(path) = msg.pointer("/result/path").and_then(Value::as_str) {
                        paths.push(path.to_owned());
                    }
                }
                if paths.is_empty() {
                    if let Some(err) = msg.get("error") {
                        let detail = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("file picker unavailable");
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => format!("Could not choose an image: {detail}"),
                            UiLocale::Zh => format!("无法选择图片：{detail}"),
                        });
                    }
                } else {
                    let mut names = Vec::new();
                    let mut errors = Vec::new();
                    for path in &paths {
                        match self.attach_image_path(path) {
                            Ok(name) => names.push(name),
                            Err(err) => {
                                if !errors.contains(&err) {
                                    errors.push(err);
                                }
                            }
                        }
                    }
                    self.chat.session.notice = if errors.is_empty() && !names.is_empty() {
                        Some(match self.locale {
                            UiLocale::En => {
                                format!("Attached {} image(s): {}.", names.len(), names.join(", "))
                            }
                            UiLocale::Zh => {
                                format!("已附加 {} 张图片：{}。", names.len(), names.join(", "))
                            }
                        })
                    } else if !errors.is_empty() {
                        Some(format!("image: {}", errors.join("; ")))
                    } else {
                        None
                    };
                }
                if self.chat.open {
                    self.render_chat_full();
                    self.focus_chat_input();
                }
            }
            ChatChooseFilePurpose::ImportHistory => {
                let path = msg
                    .pointer("/result/paths/0")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match path {
                    Some(path) => {
                        let result = std::fs::metadata(&path)
                            .map_err(|e| e.to_string())
                            .and_then(|meta| {
                                if meta.len() > 10 * 1024 * 1024 {
                                    Err("file is too large (max 10 MB)".to_owned())
                                } else {
                                    std::fs::read_to_string(&path).map_err(|e| e.to_string())
                                }
                            })
                            .and_then(|text| self.chat.session.import_history_json(&text));
                        match result {
                            Ok(count) => {
                                self.chat.session.last_error = None;
                                self.chat.session.notice = Some(match self.locale {
                                    UiLocale::En => {
                                        format!("Imported {count} conversation(s).")
                                    }
                                    UiLocale::Zh => format!("已导入 {count} 个会话。"),
                                });
                            }
                            Err(err) => {
                                self.chat.session.last_error = Some(match self.locale {
                                    UiLocale::En => format!("Import failed: {err}"),
                                    UiLocale::Zh => format!("导入失败：{err}"),
                                });
                            }
                        }
                    }
                    None => {
                        if let Some(err) = msg.get("error") {
                            let detail = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("file picker unavailable");
                            self.chat.session.notice = Some(match self.locale {
                                UiLocale::En => format!("Could not choose a file: {detail}"),
                                UiLocale::Zh => format!("无法选择文件：{detail}"),
                            });
                        }
                    }
                }
                if self.chat.open {
                    self.render_chat_full();
                }
            }
        }
    }

    pub(super) fn reveal_chat_node(&mut self, id: &str) {
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            request_id,
            "winc/reveal",
            json!({ "page": page::PAGE_ID, "id": id, "place": "top" }),
        );
    }

    pub(super) fn document_for_abs_path(&self, abs_path: &str) -> Option<(u64, u64)> {
        let target = abs_path.replace('\\', "/");
        self.docs.iter().find_map(|(id, doc)| {
            let path = doc.path.as_ref()?.to_string_lossy().replace('\\', "/");
            if path.eq_ignore_ascii_case(&target) {
                Some((*id, doc.revision))
            } else {
                None
            }
        })
    }

    pub(super) fn send_line_marks_for_path(&mut self, abs_path: &str, marks: Vec<Value>) {
        let Some((document, revision)) = self.document_for_abs_path(abs_path) else {
            return;
        };
        self.rpc.notify(
            "winc/setLineMarks",
            json!({
                "document": document,
                "revision": revision,
                "marks": marks
            }),
        );
    }

    pub(super) fn refresh_edited_line_marks(&mut self, abs_path: &str) {
        let marks = self
            .chat
            .edited_paths
            .iter()
            .find(|file| file.abs == abs_path)
            .map(|file| {
                let mut marks = Vec::new();
                for hunk in file.hunks.iter().filter(|hunk| hunk.active) {
                    if hunk.orig_len == 0 && !hunk.new_lines.is_empty() {
                        let start = hunk.orig_start + 1;
                        let end = (start + hunk.new_lines.len()).max(start + 1);
                        marks.push(json!({ "kind": "added", "start": start, "end": end }));
                    } else if hunk.new_lines.is_empty() && hunk.orig_len > 0 {
                        marks.push(json!({ "kind": "deleted", "start": hunk.orig_start + 1 }));
                    } else {
                        let start = hunk.orig_start + 1;
                        let end = (start + hunk.new_lines.len().max(1)).max(start + 1);
                        marks.push(json!({ "kind": "modified", "start": start, "end": end }));
                    }
                }
                marks
            })
            .unwrap_or_default();
        self.send_line_marks_for_path(abs_path, marks);
    }

    pub(super) fn clear_all_edited_marks(&mut self) {
        let paths: Vec<String> = self
            .chat
            .edited_paths
            .iter()
            .map(|file| file.abs.clone())
            .collect();
        for path in paths {
            self.send_line_marks_for_path(&path, Vec::new());
        }
    }

    pub(super) fn next_edit_notice(&mut self, message: &str) {
        self.rpc.show_notice(message);
        if self.chat.open {
            self.chat.session.notice = Some(message.to_owned());
            self.render_chat_full();
        }
    }

    pub(in crate::host) fn start_next_edit(&mut self) {
        if self.chat.next_edit_pending {
            return;
        }
        let Some(cursor) = self.cursor.clone() else {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: place the cursor in a text editor first.",
                UiLocale::Zh => "下一处编辑：请先把光标放到文本编辑器中。",
            });
            return;
        };
        if cursor.has_selection || cursor.multi_cursor {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: place a single cursor (clear the selection) first.",
                UiLocale::Zh => "下一处编辑：请先取消选区，只保留单个光标。",
            });
            return;
        }
        let Some(doc) = self.docs.get(cursor.document) else {
            return;
        };
        if doc.read_only || doc.desynced {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: the file is read-only or out of sync.",
                UiLocale::Zh => "下一处编辑：文件只读或文档未同步。",
            });
            return;
        }
        if doc.path.is_none() || self.workspace_root.is_none() {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: save the file inside a workspace folder first.",
                UiLocale::Zh => "下一处编辑：请先把文件保存到工作区目录内。",
            });
            return;
        }
        let before = doc.rope.to_string();
        if before.chars().count() > 60_000 {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: file is too large (max 60000 chars).",
                UiLocale::Zh => "下一处编辑：文件过大（最多 6 万字符）。",
            });
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        if cfg.model.trim().is_empty() {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: configure a chat model first.",
                UiLocale::Zh => "下一处编辑：请先配置对话模型。",
            });
            return;
        }
        let document = doc.id;
        let revision = doc.revision;
        self.chat.next_edit_pending = true;
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::NextEditGetSecret {
                            cfg,
                            document,
                            revision,
                            before,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_next_edit(cfg, String::new(), document, revision, before),
        }
    }

    pub(super) fn spawn_next_edit(
        &mut self,
        cfg: ChatModelConfig,
        api_key: String,
        document: u64,
        revision: u64,
        before: String,
    ) {
        let Some(doc) = self.docs.get(document) else {
            self.chat.next_edit_pending = false;
            return;
        };
        if doc.revision != revision {
            self.chat.next_edit_pending = false;
            return;
        }
        let Some(path) = doc.path.clone() else {
            self.chat.next_edit_pending = false;
            return;
        };
        let Some(root) = self.workspace_root.clone() else {
            self.chat.next_edit_pending = false;
            return;
        };
        let display = path
            .strip_prefix(&root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| {
                crate::autocomplete::lsp_context::format_display_path(&path, Some(&root))
            });
        let (line, column) = self
            .cursor
            .as_ref()
            .filter(|c| c.document == document)
            .map(|c| (c.position.line, c.position.column))
            .unwrap_or((1, 1));
        let mut user = format!(
            "File: {display}\nCursor: line {line}, column {column}\n\nCurrent file:\n```\n{before}\n```\n"
        );
        if let Some(terminal) = self.terminal_history.latest_text(800) {
            user.push_str("\nRecent terminal output:\n");
            user.push_str(&terminal);
            user.push('\n');
        }
        let system = "You are a next-edit prediction engine inside the Winc editor. Given the current file and cursor position, propose the single most likely next edit. Return ONLY a patch in this exact format:\n*** Begin Patch\n*** Update File: <path>\n@@\n-old line\n+new line\n*** End Patch\nIf no edit is needed, reply exactly NO_EDIT.";
        let messages = vec![
            ChatMessage::new("system", system),
            ChatMessage::new("user", user),
        ];
        let Some(client) = self.chat_client.clone() else {
            self.chat.next_edit_pending = false;
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: HTTP client unavailable.",
                UiLocale::Zh => "下一处编辑：HTTP 客户端不可用。",
            });
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = client
                .chat_stream(&cfg, &api_key, &messages, None, None, |_| {}, |_| {})
                .await
                .map(|turn| turn.content)
                .map_err(|err| format!("{}: {}", err.short_label(), err.detail()));
            let _ = tx.send(WorkerEvent::NextEdit {
                tab_id,
                document,
                revision,
                before,
                result,
            });
        });
        self.next_edit_notice(match self.locale {
            UiLocale::En => "Predicting next edit…",
            UiLocale::Zh => "正在预测下一处编辑…",
        });
    }

    pub(in crate::host) fn chat_next_edit_event(
        &mut self,
        document: u64,
        revision: u64,
        before: String,
        result: Result<String, String>,
    ) {
        self.chat.next_edit_pending = false;
        let Some(doc) = self.docs.get(document).cloned() else {
            return;
        };
        if doc.revision != revision || doc.rope.chars().ne(before.chars()) {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit discarded: the document changed.",
                UiLocale::Zh => "文档已变化，已丢弃下一处编辑建议。",
            });
            return;
        }
        let Some(path) = doc.path.clone() else {
            return;
        };
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            return;
        };
        let resolved = path.canonicalize().unwrap_or(path);
        if !resolved.starts_with(&root_canon) {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: file is outside the workspace.",
                UiLocale::Zh => "下一处编辑：文件不在工作区内。",
            });
            return;
        }
        let display = tools::display_rel(&root, &resolved);
        let text = match result {
            Ok(text) => text,
            Err(err) => {
                self.next_edit_notice(&match self.locale {
                    UiLocale::En => format!("Next edit failed: {err}"),
                    UiLocale::Zh => format!("下一处编辑失败：{err}"),
                });
                return;
            }
        };
        if text.trim().eq_ignore_ascii_case("NO_EDIT") {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "No next edit suggested.",
                UiLocale::Zh => "模型认为暂不需要下一处编辑。",
            });
            return;
        }
        let Some(patch) = extract_patch_block(&text) else {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: the model did not return a patch block.",
                UiLocale::Zh => "下一处编辑：模型没有返回补丁块。",
            });
            return;
        };
        let hunks = match tools::parse_apply_patch(patch) {
            Ok((_, tools::PatchAction::Update { hunks, .. })) => hunks,
            Ok(_) => {
                self.next_edit_notice(match self.locale {
                    UiLocale::En => "Next edit: only Update File patches are supported.",
                    UiLocale::Zh => "下一处编辑：仅支持 Update File 补丁。",
                });
                return;
            }
            Err(err) => {
                self.next_edit_notice(&match self.locale {
                    UiLocale::En => format!("Next edit patch is invalid: {err}"),
                    UiLocale::Zh => format!("下一处编辑补丁无效：{err}"),
                });
                return;
            }
        };
        match tools::apply_patch_hunks(&before, &hunks) {
            Ok(after) if after != before => {
                let call = ToolCall {
                    id: "next_edit".to_owned(),
                    name: "next_edit".to_owned(),
                    arguments: String::new(),
                };
                self.stage_write(call, &resolved, &display, Some(before), after);
            }
            Ok(_) => {
                self.next_edit_notice(match self.locale {
                    UiLocale::En => "Next edit proposed no changes.",
                    UiLocale::Zh => "下一处编辑没有产生变更。",
                });
            }
            Err(err) => {
                self.next_edit_notice(&match self.locale {
                    UiLocale::En => format!("Next edit patch did not apply: {err}"),
                    UiLocale::Zh => format!("下一处编辑补丁无法应用：{err}"),
                });
            }
        }
    }

    /// Resolves `@file:path`, `@symbol:name`, and `@path/to/file` mentions into chat context.
    pub(super) fn resolve_mentions(&mut self, input: &str, resolved_symbols: &[(String, ContextItem)]) {
        let mentions = mentions::parse_mentions(input);
        if mentions.is_empty() {
            return;
        }
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            return;
        };
        self.sensitive.refresh();
        for mention in mentions {
            let item = match mention {
                Mention::File { path, start, end } => {
                    let resolved = match tools::resolve_path(&root, &path) {
                        Ok(p) => p,
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@file:{path}: {err}"));
                            continue;
                        }
                    };
                    let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
                    let check = root.join(rel);
                    let name = check.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if self.sensitive.is_sensitive(Some(&check), name) {
                        self.chat.session.notice =
                            Some(format!("@file:{path}: blocked by privacy policy"));
                        continue;
                    }
                    match tools::read_file_text(&root, &resolved, &self.docs) {
                        Ok(text) => {
                            let label = tools::display_rel(&root, &resolved);
                            let (label, code) = match (start, end) {
                                (None, _) => (label, text),
                                (Some(start), end) => {
                                    let end = end.unwrap_or(start);
                                    match mentions::slice_line_range(&text, start, end) {
                                        Ok(slice) => {
                                            let total = text.lines().count();
                                            let shown_end = end.min(total);
                                            let label = if start == shown_end {
                                                format!("{label}:{start}")
                                            } else {
                                                format!("{label}:{start}-{shown_end}")
                                            };
                                            (label, slice)
                                        }
                                        Err(err) => {
                                            self.chat.session.notice =
                                                Some(format!("@file:{path}: {err}"));
                                            continue;
                                        }
                                    }
                                }
                            };
                            ContextItem {
                                label,
                                code: tools::truncate_output(&code, 12_000),
                                target: None,
                            }
                        }
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@file:{path}: {err}"));
                            continue;
                        }
                    }
                }
                Mention::Symbol(name) => {
                    if let Some((_, item)) = resolved_symbols
                        .iter()
                        .find(|(symbol, _)| symbol.eq_ignore_ascii_case(&name))
                    {
                        item.clone()
                    } else {
                        match tools::execute_read_tool(
                            "grep_search",
                            &json!({ "pattern": name, "case_sensitive": true }),
                            &root,
                            &self.docs,
                            &self.sensitive,
                        ) {
                            Ok(matches) => ContextItem {
                                label: format!("symbol:{name}"),
                                code: matches,
                                target: None,
                            },
                            Err(err) => {
                                self.chat.session.notice = Some(format!("@symbol:{name}: {err}"));
                                continue;
                            }
                        }
                    }
                }
                Mention::Codebase => {
                    if self
                        .chat
                        .session
                        .attached
                        .iter()
                        .any(|item| item.label == "codebase")
                    {
                        continue;
                    }
                    if self.config.embedding_model.trim().is_empty() {
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => {
                                "Configure embeddingModel to enable semantic @codebase search."
                                    .to_owned()
                            }
                            UiLocale::Zh => {
                                "请先在设置中配置 embeddingModel 以启用 @codebase 语义检索。"
                                    .to_owned()
                            }
                        });
                    }
                    continue;
                }
                Mention::Prompt(name) => match commands::load_prompt_file(Some(&root), &name) {
                    Ok(text) => ContextItem {
                        label: format!("prompt:{name}"),
                        code: text,
                        target: None,
                    },
                    Err(err) => {
                        self.chat.session.notice = Some(format!("@prompt:{name}: {err}"));
                        continue;
                    }
                },
                Mention::Terminal => {
                    let Some(text) = self.terminal_history.latest_text(12_000) else {
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => {
                                "@terminal: no recent command output available.".to_owned()
                            }
                            UiLocale::Zh => "@terminal：暂无可用的命令输出。".to_owned(),
                        });
                        continue;
                    };
                    ContextItem {
                        label: "terminal".to_owned(),
                        code: text,
                        target: None,
                    }
                }
                Mention::Clipboard => match crate::chat::context_extras::read_clipboard_text() {
                    Ok(text) => ContextItem {
                        label: "clipboard".to_owned(),
                        code: text,
                        target: None,
                    },
                    Err(err) => {
                        self.chat.session.notice = Some(format!("@clipboard: {err}"));
                        continue;
                    }
                },
                Mention::Image(path) => {
                    let resolved = match tools::resolve_path(&root, &path) {
                        Ok(path) => path,
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@image:{path}: {err}"));
                            continue;
                        }
                    };
                    let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
                    let check_path = root.join(rel);
                    let name = check_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("");
                    if self.sensitive.is_sensitive(Some(&check_path), name) {
                        self.chat.session.notice =
                            Some(format!("@image:{path}: blocked by privacy policy"));
                        continue;
                    }
                    match crate::chat::image::ImageAttachment::from_path(&resolved) {
                        Ok(image) => {
                            if let Err(err) = self.chat.session.attach_image(image) {
                                self.chat.session.notice = Some(format!("@image:{path}: {err}"));
                            }
                        }
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@image:{path}: {err}"));
                        }
                    }
                    continue;
                }
            };
            self.chat.session.attach_context(item);
        }
    }

    /// Attaches the active editor selection (or whole file) when the user sent no explicit
    /// context. Controlled by the `autoContext` setting; never attaches sensitive/ignored files.
    pub(super) fn auto_attach_context(&mut self) {
        if !self.config.auto_context || !self.chat.session.attached.is_empty() {
            return;
        }
        let Some(cursor) = self.cursor.clone() else {
            return;
        };
        let Some(doc) = self.docs.get(cursor.document) else {
            return;
        };
        let name = doc.name.clone();
        let path = doc.path.clone();
        if self.sensitive.is_sensitive(path.as_deref(), &name) {
            return;
        }
        let (code, label, target) = if cursor.has_selection && !cursor.multi_cursor {
            let start = cursor.selection_start;
            let end = cursor.selection_end;
            let (Some(start_char), Some(end_char)) =
                (doc.position_to_char(start), doc.position_to_char(end))
            else {
                return;
            };
            if end_char <= start_char {
                return;
            }
            let code = doc.rope.slice(start_char..end_char).to_string();
            if code.trim().is_empty() {
                return;
            }
            let label = if start.line == end.line {
                format!("{name}:{}", start.line)
            } else {
                format!("{name}:{}-{}", start.line, end.line)
            };
            (
                code,
                label,
                Some(ApplyTarget {
                    document: cursor.document,
                    start,
                    end,
                }),
            )
        } else {
            let code = doc.rope.to_string();
            if code.trim().is_empty() {
                return;
            }
            (code, format!("{name} (current file)"), None)
        };
        self.chat.session.attach_context(ContextItem {
            label,
            code: tools::truncate_output(&code, 12_000),
            target,
        });
    }

    pub(super) fn active_workspace_rel(&self) -> Option<String> {
        let document = self.cursor.as_ref()?.document;
        let doc = self.docs.get(document)?;
        let path = doc.path.as_deref()?;
        let root = self.workspace_root.as_deref()?;
        if let Ok(rel) = path.strip_prefix(root) {
            return Some(rel.to_string_lossy().replace('\\', "/"));
        }
        Some(tools::display_rel(root, path))
    }

    pub(super) fn attach_open_files(&mut self) {
        let docs: Vec<(String, String)> = self
            .docs
            .iter()
            .map(|(_, doc)| {
                let label = doc
                    .path
                    .as_deref()
                    .map(|p| {
                        crate::autocomplete::lsp_context::format_display_path(
                            p,
                            self.workspace_root.as_deref(),
                        )
                    })
                    .unwrap_or_else(|| doc.name.clone());
                (label, doc.rope.to_string())
            })
            .collect();
        if docs.is_empty() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "No open editor files to attach.".to_owned(),
                UiLocale::Zh => "没有可附加的已打开文件。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        for (label, text) in docs.into_iter().take(6) {
            self.chat.session.attach_context(ContextItem {
                label,
                code: tools::truncate_output(&text, 12_000),
                target: None,
            });
        }
        self.render_chat_full();
    }
}
