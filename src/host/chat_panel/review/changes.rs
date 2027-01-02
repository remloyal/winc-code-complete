use super::*;
use super::fs_guard::{remove_review_file, restore_review_file, review_keep_reject_plan, ReviewFsOp};
use crate::chat::EditedFileKind;
use std::collections::HashSet;

impl Engine {
    fn send_keep_changes_ignore(&mut self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc
            .request(id, "winc/keepChanges", json!({ "paths": paths }));
    }

    pub(in crate::host::chat_panel) fn review_agent_changes(&mut self, keep: bool) {
        if self.chat.edited_paths.is_empty() {
            return;
        }
        let plan = review_keep_reject_plan(&self.chat.edited_paths, keep);
        if keep {
            if plan.keep_paths.is_empty() {
                self.clear_all_edited_marks();
                self.chat.edited_paths.clear();
                self.chat.session.last_error = None;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Kept the agent's changes.".to_owned(),
                    UiLocale::Zh => "已保留智能体的修改。".to_owned(),
                });
                self.render_chat_full();
                return;
            }
            let id = self.alloc_id();
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::AgentReview { keep: true },
                },
            );
            self.rpc.request(
                id,
                "winc/keepChanges",
                json!({ "paths": plan.keep_paths }),
            );
            return;
        }

        // Undo all: restore Deleted/Moved locally, reject Modified/Added via Winc baselines.
        let mut failed_targets: HashSet<String> = HashSet::new();
        let mut local_errors: Vec<String> = Vec::new();
        match self.workspace_root.clone() {
            Some(root) => {
                for op in &plan.fs_ops {
                    let outcome = match op {
                        ReviewFsOp::Restore { abs, text } => {
                            restore_review_file(&root, abs, text)
                        }
                        ReviewFsOp::Remove { abs, expected } => {
                            remove_review_file(&root, abs, expected.as_deref())
                        }
                    };
                    if let Err(err) = outcome {
                        failed_targets.insert(op.target().to_owned());
                        local_errors.push(format!("{}: {err}", op.target()));
                    }
                }
            }
            None => {
                for op in &plan.fs_ops {
                    failed_targets.insert(op.target().to_owned());
                }
                local_errors.push("no workspace folder is open".to_owned());
            }
        }

        let mut removed_paths: Vec<String> = Vec::new();
        self.chat.edited_paths.retain(|file| {
            let is_local_restore = matches!(
                file.kind,
                EditedFileKind::Deleted | EditedFileKind::Moved { .. }
            );
            if !is_local_restore {
                return true;
            }
            let source_failed = match &file.kind {
                EditedFileKind::Moved { from_abs, .. } => failed_targets.contains(from_abs),
                _ => false,
            };
            let failed = failed_targets.contains(&file.abs) || source_failed;
            if !failed {
                removed_paths.push(file.abs.clone());
                if let EditedFileKind::Moved { from_abs, .. } = &file.kind {
                    removed_paths.push(from_abs.clone());
                }
            }
            failed
        });
        for path in removed_paths {
            self.send_line_marks_for_path(&path, Vec::new());
        }
        let settle_paths: Vec<String> = plan
            .keep_paths
            .iter()
            .filter(|p| !failed_targets.contains(*p))
            .cloned()
            .collect();
        self.send_keep_changes_ignore(settle_paths);

        let local_failed = !local_errors.is_empty();
        if local_failed {
            let detail = local_errors.join("; ");
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => format!("Some files could not be restored: {detail}"),
                UiLocale::Zh => format!("部分文件无法恢复：{detail}"),
            });
            self.chat.session.notice = None;
        }

        if !plan.reject_paths.is_empty() {
            // Modified/Added entries stay in `edited_paths` until `on_agent_review_response`.
            let id = self.alloc_id();
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::AgentReview { keep: false },
                },
            );
            self.rpc.request(
                id,
                "winc/rejectChanges",
                json!({ "paths": plan.reject_paths }),
            );
            self.render_chat_full();
            return;
        }

        if self.chat.edited_paths.is_empty() {
            self.clear_all_edited_marks();
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Reverted the agent's changes.".to_owned(),
                UiLocale::Zh => "已撤销智能体的修改。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    pub(in crate::host::chat_panel) fn on_agent_review_response(&mut self, keep: bool, msg: &Value) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("review failed");
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => format!("Change review failed: {detail}"),
                UiLocale::Zh => format!("保留/撤销修改失败：{detail}"),
            });
            self.chat.session.notice = None;
        } else if keep {
            self.clear_all_edited_marks();
            self.chat.edited_paths.clear();
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Kept the agent's changes.".to_owned(),
                UiLocale::Zh => "已保留智能体的修改。".to_owned(),
            });
        } else {
            // `winc/rejectChanges` only handled the Modified/Added entries still listed here;
            // any Deleted/Moved entries left over are local restores that failed earlier.
            self.chat
                .edited_paths
                .retain(|file| !matches!(file.kind, EditedFileKind::Modified | EditedFileKind::Added));
            if self.chat.edited_paths.is_empty() {
                self.clear_all_edited_marks();
                self.chat.session.last_error = None;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Reverted the agent's changes.".to_owned(),
                    UiLocale::Zh => "已撤销智能体的修改。".to_owned(),
                });
            } else {
                self.chat.session.notice = None;
            }
        }
        self.render_chat_full();
    }

    /// Handles review-card per-file Undo (`edit_undo_file:<i>`) and tool/thought detail toggles
    /// (`tool_detail:...`, `tool_group:...`, `tool_result:...`, `thought_toggle:...`). Returns
    /// `true` when consumed.
    pub(in crate::host) fn handle_review_action(&mut self, id: &str) -> bool {
        let tool_toggle = id
            .strip_prefix("tool_detail:")
            .map(|key| (key, "tool_head"))
            .or_else(|| {
                id.strip_prefix("tool_group:")
                    .map(|key| (key, "tool_group_head"))
            })
            .or_else(|| {
                id.strip_prefix("tool_result:")
                    .map(|key| (key, "tool_result_head"))
            });
        if let Some((key, head_prefix)) = tool_toggle {
            if !key.is_empty() {
                let opened = if self.chat.tool_details_open.remove(key) {
                    false
                } else {
                    self.chat.tool_details_open.insert(key.to_owned());
                    true
                };
                self.render_chat_full();
                if opened {
                    self.reveal_chat_node(&format!("{head_prefix}:{key}"));
                }
            }
            return true;
        }
        if let Some(key) = id.strip_prefix("thought_toggle:") {
            if !key.is_empty() {
                let store_key = format!("thought:{key}");
                let opened = if self.chat.tool_details_open.remove(&store_key) {
                    false
                } else {
                    self.chat.tool_details_open.insert(store_key);
                    true
                };
                self.render_chat_full();
                if opened {
                    self.reveal_chat_node(&format!("thought_head:{key}"));
                }
            }
            return true;
        }
        if let Some(idx_str) = id.strip_prefix("edit_undo_file:") {
            if let Ok(idx) = idx_str.parse::<usize>() {
                self.undo_review_file_at(idx);
            }
            return true;
        }
        false
    }

    fn undo_review_file_at(&mut self, idx: usize) {
        let Some(file) = self.chat.edited_paths.get(idx).cloned() else {
            return;
        };
        let reverted_notice = match self.locale {
            UiLocale::En => format!("Reverted {}", file.display),
            UiLocale::Zh => format!("已撤销 {} 的修改", file.display),
        };
        match &file.kind {
            EditedFileKind::Modified | EditedFileKind::Added => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::Ignore,
                    },
                );
                self.rpc.request(
                    id,
                    "winc/rejectChanges",
                    json!({ "paths": [file.abs.clone()] }),
                );
                self.chat.edited_paths.remove(idx);
                self.send_line_marks_for_path(&file.abs, Vec::new());
                self.chat.session.last_error = None;
                self.chat.session.notice = Some(reverted_notice);
            }
            EditedFileKind::Deleted => {
                let outcome = match self.workspace_root.as_deref() {
                    Some(root) => restore_review_file(
                        root,
                        &file.abs,
                        file.before.as_deref().unwrap_or(""),
                    ),
                    None => Err("no workspace folder is open".to_owned()),
                };
                match outcome {
                    Ok(()) => {
                        self.send_keep_changes_ignore(vec![file.abs.clone()]);
                        self.chat.edited_paths.remove(idx);
                        self.send_line_marks_for_path(&file.abs, Vec::new());
                        self.chat.session.last_error = None;
                        self.chat.session.notice = Some(reverted_notice);
                    }
                    Err(err) => {
                        self.chat.session.last_error = Some(match self.locale {
                            UiLocale::En => format!("Undo failed for {}: {err}", file.display),
                            UiLocale::Zh => format!("撤销 {} 失败：{err}", file.display),
                        });
                        self.chat.session.notice = None;
                    }
                }
            }
            EditedFileKind::Moved {
                from_abs,
                from_before,
                ..
            } => {
                let outcome = match self.workspace_root.as_deref() {
                    Some(root) => restore_review_file(root, from_abs, from_before).and_then(|_| {
                        match &file.before {
                            Some(dest_before) => {
                                restore_review_file(root, &file.abs, dest_before)
                            }
                            None => remove_review_file(root, &file.abs, Some(&file.after)),
                        }
                    }),
                    None => Err("no workspace folder is open".to_owned()),
                };
                match outcome {
                    Ok(()) => {
                        let mut keep_paths = vec![from_abs.clone()];
                        if file.before.is_some() {
                            keep_paths.push(file.abs.clone());
                        }
                        self.send_keep_changes_ignore(keep_paths);
                        self.chat.edited_paths.remove(idx);
                        self.send_line_marks_for_path(&file.abs, Vec::new());
                        self.send_line_marks_for_path(from_abs, Vec::new());
                        self.chat.session.last_error = None;
                        self.chat.session.notice = Some(reverted_notice);
                    }
                    Err(err) => {
                        self.chat.session.last_error = Some(match self.locale {
                            UiLocale::En => format!("Undo failed for {}: {err}", file.display),
                            UiLocale::Zh => format!("撤销 {} 失败：{err}", file.display),
                        });
                        self.chat.session.notice = None;
                    }
                }
            }
        }
        self.render_chat_full();
    }
}
