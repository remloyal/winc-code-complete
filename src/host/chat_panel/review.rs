use super::*;

impl Engine {
    pub(super) fn show_edited_diff(&mut self, idx: usize) {
        let Some(file) = self.chat.edited_paths.get(idx).cloned() else {
            return;
        };
        let (left_title, right_title) = match self.locale {
            UiLocale::En => ("Before", "After"),
            UiLocale::Zh => ("修改前", "修改后"),
        };
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentDiff,
            },
        );
        self.rpc.request(
            id,
            "winc/showDiff",
            json!({
                "title": file.display,
                "id": format!("winc-complete-diff-{idx}"),
                "left": { "title": left_title, "text": file.before.unwrap_or_default() },
                "right": { "title": right_title, "text": file.after }
            }),
        );
    }

    pub(super) fn undo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
        let (abs, display, content, prev_after, remaining) = {
            let Some(file) = self.chat.edited_paths.get_mut(file_idx) else {
                return;
            };
            let Some(hunk) = file.hunks.get_mut(hunk_idx) else {
                return;
            };
            if !hunk.active {
                return;
            }
            hunk.active = false;
            let remaining = file.hunks.iter().filter(|hunk| hunk.active).count();
            let content = crate::chat::hunks::rebuild_content(
                file.before.as_deref().unwrap_or(""),
                &file.hunks,
            );
            let prev_after = file.after.clone();
            if remaining > 0 {
                file.after = content.clone();
            }
            (
                file.abs.clone(),
                file.display.clone(),
                content,
                prev_after,
                remaining,
            )
        };
        let id = self.alloc_id();
        if remaining == 0 {
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::AgentRevertFile {
                        abs: abs.clone(),
                        hunk_index: hunk_idx,
                    },
                },
            );
            self.rpc
                .request(id, "winc/rejectChanges", json!({ "paths": [abs] }));
        } else {
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::AgentHunkWrite {
                        abs: abs.clone(),
                        prev_after,
                        hunk_index: hunk_idx,
                        prev_active: true,
                    },
                },
            );
            self.rpc.request(
                id,
                "winc/writeFile",
                json!({ "path": abs, "text": content }),
            );
            let _ = display;
        }
        self.render_chat_full();
    }

    pub(super) fn redo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
        let (abs, content, prev_after) = {
            let Some(file) = self.chat.edited_paths.get_mut(file_idx) else {
                return;
            };
            let Some(hunk) = file.hunks.get_mut(hunk_idx) else {
                return;
            };
            if hunk.active {
                return;
            }
            hunk.active = true;
            let content = crate::chat::hunks::rebuild_content(
                file.before.as_deref().unwrap_or(""),
                &file.hunks,
            );
            let prev_after = file.after.clone();
            file.after = content.clone();
            (file.abs.clone(), content, prev_after)
        };
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentHunkWrite {
                    abs: abs.clone(),
                    prev_after,
                    hunk_index: hunk_idx,
                    prev_active: false,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs, "text": content }),
        );
        self.render_chat_full();
    }

    pub(super) fn on_agent_hunk_write_response(
        &mut self,
        abs: &str,
        prev_after: &str,
        hunk_index: usize,
        prev_active: bool,
        msg: &Value,
    ) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            if let Some(file) = self.chat.edited_paths.iter_mut().find(|f| f.abs == abs) {
                file.after = prev_after.to_owned();
                if let Some(hunk) = file.hunks.get_mut(hunk_index) {
                    hunk.active = prev_active;
                }
            }
            self.chat.session.last_error = Some(match (prev_active, self.locale) {
                (true, UiLocale::En) => format!("Undo hunk failed: {detail}"),
                (true, UiLocale::Zh) => format!("撤销该块失败：{detail}"),
                (false, UiLocale::En) => format!("Redo hunk failed: {detail}"),
                (false, UiLocale::Zh) => format!("恢复该块失败：{detail}"),
            });
        } else {
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match (prev_active, self.locale) {
                (true, UiLocale::En) => "Undid one hunk in the staged file.".to_owned(),
                (true, UiLocale::Zh) => "已撤销暂存文件中的一块修改。".to_owned(),
                (false, UiLocale::En) => "Reapplied one hunk in the staged file.".to_owned(),
                (false, UiLocale::Zh) => "已恢复暂存文件中的一块修改。".to_owned(),
            });
            self.refresh_edited_line_marks(abs);
        }
        self.render_chat_full();
    }

    pub(super) fn on_agent_revert_file_response(&mut self, abs: &str, hunk_index: usize, msg: &Value) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("revert failed");
            if let Some(file) = self.chat.edited_paths.iter_mut().find(|f| f.abs == abs) {
                if let Some(hunk) = file.hunks.get_mut(hunk_index) {
                    hunk.active = true;
                }
            }
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => format!("Undo hunk failed: {detail}"),
                UiLocale::Zh => format!("撤销该块失败：{detail}"),
            });
        } else {
            self.chat.edited_paths.retain(|file| file.abs != abs);
            self.send_line_marks_for_path(abs, Vec::new());
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Reverted all changes to the file.".to_owned(),
                UiLocale::Zh => "已撤销该文件的全部修改。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    pub(super) fn review_agent_changes(&mut self, keep: bool) {
        if self.chat.edited_paths.is_empty() {
            return;
        }
        let paths: Vec<String> = self
            .chat
            .edited_paths
            .iter()
            .map(|e| e.abs.clone())
            .collect();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentReview { keep },
            },
        );
        let method = if keep {
            "winc/keepChanges"
        } else {
            "winc/rejectChanges"
        };
        self.rpc.request(id, method, json!({ "paths": paths }));
    }

    pub(super) fn on_agent_review_response(&mut self, keep: bool, msg: &Value) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("review failed");
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => format!("Change review failed: {detail}"),
                UiLocale::Zh => format!("保留/撤销修改失败：{detail}"),
            });
        } else {
            self.clear_all_edited_marks();
            self.chat.edited_paths.clear();
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match (keep, self.locale) {
                (true, UiLocale::En) => "Kept the agent's changes.".to_owned(),
                (true, UiLocale::Zh) => "已保留智能体的修改。".to_owned(),
                (false, UiLocale::En) => "Reverted the agent's changes.".to_owned(),
                (false, UiLocale::Zh) => "已撤销智能体的修改。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    pub(super) fn request_chat_editor(&mut self, purpose: ChatEditorPurpose) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatGetEditor { purpose },
            },
        );
        self.rpc.get_editor(id, true);
    }

    pub(super) fn handle_chat_editor_result(&mut self, purpose: ChatEditorPurpose, msg: &Value) {
        let Some(result) = msg.get("result").filter(|r| r.is_object()) else {
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => "No active code editor document found.".to_owned(),
                UiLocale::Zh => "没有找到当前打开的代码文档。".to_owned(),
            });
            self.render_chat_full();
            return;
        };

        match purpose {
            ChatEditorPurpose::Attach => match extract_editor_context(result) {
                Some(item) => {
                    self.chat.session.attach_context(item);
                    self.chat.session.last_error = None;
                    self.render_chat_full();
                }
                None => {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => "Could not read the current document text.".to_owned(),
                        UiLocale::Zh => "无法读取当前文档内容。".to_owned(),
                    });
                    self.render_chat_full();
                }
            },
            ChatEditorPurpose::Apply { code } => {
                let Some(document) = result.get("document").and_then(Value::as_u64) else {
                    return;
                };
                let revision = self
                    .docs
                    .get(document)
                    .map(|d| d.revision)
                    .or_else(|| result.get("revision").and_then(Value::as_u64))
                    .unwrap_or(0);
                let (start, end) = primary_selection_positions(result);
                self.send_apply_edit(document, revision, start, end, code);
            }
            ChatEditorPurpose::QuickAction { prompt } => match extract_editor_context(result) {
                Some(item) => {
                    self.chat.session.attach_context(item);
                    self.chat.session.last_error = None;
                    self.chat.history_mode = false;
                    self.chat.session.draft = prompt;
                    self.start_chat_turn();
                }
                None => {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => "Could not read the current document text.".to_owned(),
                        UiLocale::Zh => "无法读取当前文档内容。".to_owned(),
                    });
                    self.render_chat_full();
                }
            },
        }
    }

    pub(super) fn start_apply_code(&mut self, msg_index: usize) {
        if self.chat.session.streaming {
            return;
        }
        let conv_id = self.chat.session.current().id;
        let code = self
            .chat
            .session
            .current()
            .messages
            .get(msg_index)
            .filter(|m| m.role == "assistant")
            .and_then(|m| extract_first_code_block(&m.content));
        let Some(code) = code else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "No code block found in this reply.".to_owned(),
                UiLocale::Zh => "这条回复里没有代码块。".to_owned(),
            });
            self.render_chat_full();
            return;
        };

        // Prefer the selection/file range that was attached for this turn.
        if let Some(target) = self.chat.apply_targets.get(&(conv_id, msg_index)).copied() {
            if let Some(doc) = self.docs.get(target.document) {
                let revision = doc.revision;
                self.send_apply_edit(target.document, revision, target.start, target.end, code);
                return;
            }
        }
        self.request_chat_editor(ChatEditorPurpose::Apply { code });
    }

    pub(super) fn send_apply_edit(
        &mut self,
        document: u64,
        revision: u64,
        start: Position,
        end: Position,
        code: String,
    ) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatApplyEdit,
            },
        );
        self.rpc.request(
            id,
            "winc/applyEdit",
            json!({
                "document": document,
                "revision": revision,
                "edits": [{
                    "start": start.to_json(),
                    "end": end.to_json(),
                    "text": code,
                    "snippet": false
                }]
            }),
        );
    }
}
