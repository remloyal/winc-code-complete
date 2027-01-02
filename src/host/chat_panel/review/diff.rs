use super::*;
use crate::chat::EditedFileKind;

impl Engine {
    pub(in crate::host::chat_panel) fn show_edited_diff(&mut self, idx: usize) {
        let Some(file) = self.chat.edited_paths.get(idx).cloned() else {
            return;
        };
        let (title, left_title, right_title, left_text, right_text) = match (&self.locale, &file.kind)
        {
            (UiLocale::En, EditedFileKind::Deleted) => (
                format!("{} (deleted)", file.display),
                "Before (will delete)".to_owned(),
                "After (deleted)".to_owned(),
                file.before.clone().unwrap_or_default(),
                String::new(),
            ),
            (UiLocale::Zh, EditedFileKind::Deleted) => (
                format!("{}（已删除）", file.display),
                "修改前（待删除）".to_owned(),
                "删除后".to_owned(),
                file.before.clone().unwrap_or_default(),
                String::new(),
            ),
            (
                UiLocale::En,
                EditedFileKind::Moved {
                    from_display,
                    from_before,
                    ..
                },
            ) => (
                format!("{from_display} -> {}", file.display),
                format!("Before ({from_display})"),
                format!("After ({})", file.display),
                from_before.clone(),
                file.after.clone(),
            ),
            (
                UiLocale::Zh,
                EditedFileKind::Moved {
                    from_display,
                    from_before,
                    ..
                },
            ) => (
                format!("{from_display} -> {}", file.display),
                format!("修改前（{from_display}）"),
                format!("修改后（{}）", file.display),
                from_before.clone(),
                file.after.clone(),
            ),
            (UiLocale::En, _) => (
                file.display.clone(),
                "Before".to_owned(),
                "After".to_owned(),
                file.before.clone().unwrap_or_default(),
                file.after.clone(),
            ),
            (UiLocale::Zh, _) => (
                file.display.clone(),
                "修改前".to_owned(),
                "修改后".to_owned(),
                file.before.clone().unwrap_or_default(),
                file.after.clone(),
            ),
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
                "title": title,
                "id": format!("winc-complete-diff-{idx}"),
                "left": { "title": left_title, "text": left_text },
                "right": { "title": right_title, "text": right_text }
            }),
        );
    }

    pub(in crate::host::chat_panel) fn undo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
        let (abs, display, content, prev_after, remaining) = {
            let Some(file) = self.chat.edited_paths.get_mut(file_idx) else {
                return;
            };
            if !matches!(file.kind, EditedFileKind::Modified | EditedFileKind::Added) {
                return;
            }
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

    pub(in crate::host::chat_panel) fn redo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
        let (abs, content, prev_after) = {
            let Some(file) = self.chat.edited_paths.get_mut(file_idx) else {
                return;
            };
            if !matches!(file.kind, EditedFileKind::Modified | EditedFileKind::Added) {
                return;
            }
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

    pub(in crate::host::chat_panel) fn on_agent_hunk_write_response(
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

    pub(in crate::host::chat_panel) fn on_agent_revert_file_response(&mut self, abs: &str, hunk_index: usize, msg: &Value) {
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
}
