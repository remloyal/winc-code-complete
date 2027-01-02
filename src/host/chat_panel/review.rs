use super::*;
use crate::chat::EditedFileKind;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

fn strip_verbatim_prefix(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix("//?/")) {
        if let Some(unc) = rest.strip_prefix(r"UNC\").or_else(|| rest.strip_prefix("UNC/")) {
            return format!(r"\\{unc}");
        }
        return rest.to_owned();
    }
    text.to_owned()
}

/// Pure path guard for local review Undo writes/removals: absolute path inside canonical
/// workspace root, no `.git` component, and no symlinks/reparse points below the root.
pub(super) fn checked_review_target(root: &Path, abs: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(strip_verbatim_prefix(abs));
    if !path.is_absolute() {
        return Err(format!("path is not absolute: {abs}"));
    }
    let root_canon = root
        .canonicalize()
        .map_err(|err| format!("workspace root unavailable: {err}"))?;
    let root_clean = PathBuf::from(strip_verbatim_prefix(&root_canon.to_string_lossy()));
    if !path.starts_with(&root_clean) || path == root_clean {
        return Err("path is outside the workspace".to_owned());
    }
    let rel = path
        .strip_prefix(&root_clean)
        .map_err(|_| "path is outside the workspace".to_owned())?;
    let components: Vec<Component<'_>> = rel.components().collect();
    let mut current = root_clean;
    for (idx, comp) in components.iter().enumerate() {
        let Component::Normal(name) = comp else {
            return Err("path contains invalid components".to_owned());
        };
        if name.to_string_lossy().eq_ignore_ascii_case(".git") {
            return Err("refusing to modify .git paths".to_owned());
        }
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing to use symlink path: {}",
                        current.display()
                    ));
                }
                if idx + 1 < components.len() || meta.is_dir() {
                    let canon = current
                        .canonicalize()
                        .map_err(|err| format!("cannot resolve path: {err}"))?;
                    if !canon.starts_with(&root_canon) {
                        return Err("path resolves outside the workspace".to_owned());
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot inspect path: {err}")),
        }
    }
    Ok(path)
}

fn restore_review_file(root: &Path, abs: &str, content: &str) -> Result<(), String> {
    let path = checked_review_target(root, abs)?;
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.is_dir() {
            return Err(format!("{} is a directory", path.display()));
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| "path has no parent directory".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|err| format!("cannot create parent dir: {err}"))?;
    std::fs::write(&path, content).map_err(|err| format!("cannot restore file: {err}"))
}

fn remove_review_file(root: &Path, abs: &str, expected: Option<&str>) -> Result<(), String> {
    let path = checked_review_target(root, abs)?;
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("cannot inspect file: {err}")),
    };
    if meta.is_dir() || !meta.is_file() || meta.file_type().is_symlink() {
        return Err("refusing to remove a directory, symlink or non-regular file".to_owned());
    }
    if let Some(expected) = expected {
        let current = std::fs::read_to_string(&path)
            .map_err(|err| format!("cannot verify file before removing: {err}"))?;
        if current != expected {
            return Err("file content changed since review; refusing to remove".to_owned());
        }
    }
    std::fs::remove_file(&path).map_err(|err| format!("cannot remove file: {err}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReviewFsOp {
    Restore { abs: String, text: String },
    Remove { abs: String, expected: Option<String> },
}

impl ReviewFsOp {
    fn target(&self) -> &str {
        match self {
            ReviewFsOp::Restore { abs, .. } | ReviewFsOp::Remove { abs, .. } => abs,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct ReviewPlan {
    /// Paths for `winc/keepChanges` (kept targets when `keep == true`; restored files whose
    /// stale Winc baselines should be dropped when `keep == false`).
    pub keep_paths: Vec<String>,
    /// Paths for `winc/rejectChanges` (`Modified`/`Added` entries only).
    pub reject_paths: Vec<String>,
    /// Local filesystem restores/removals (Undo only).
    pub fs_ops: Vec<ReviewFsOp>,
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|item| item == value) {
        list.push(value.to_owned());
    }
}

pub(super) fn review_keep_reject_plan(files: &[EditedFile], keep: bool) -> ReviewPlan {
    let mut plan = ReviewPlan::default();
    for file in files {
        match &file.kind {
            EditedFileKind::Modified | EditedFileKind::Added => {
                if keep {
                    push_unique(&mut plan.keep_paths, &file.abs);
                } else {
                    push_unique(&mut plan.reject_paths, &file.abs);
                }
            }
            EditedFileKind::Deleted => {
                if keep {
                    continue;
                }
                plan.fs_ops.push(ReviewFsOp::Restore {
                    abs: file.abs.clone(),
                    text: file.before.clone().unwrap_or_default(),
                });
                push_unique(&mut plan.keep_paths, &file.abs);
            }
            EditedFileKind::Moved {
                from_abs,
                from_before,
                ..
            } => {
                if keep {
                    push_unique(&mut plan.keep_paths, &file.abs);
                    continue;
                }
                plan.fs_ops.push(ReviewFsOp::Restore {
                    abs: from_abs.clone(),
                    text: from_before.clone(),
                });
                push_unique(&mut plan.keep_paths, from_abs);
                match &file.before {
                    Some(dest_before) => {
                        plan.fs_ops.push(ReviewFsOp::Restore {
                            abs: file.abs.clone(),
                            text: dest_before.clone(),
                        });
                        push_unique(&mut plan.keep_paths, &file.abs);
                    }
                    None => {
                        plan.fs_ops.push(ReviewFsOp::Remove {
                            abs: file.abs.clone(),
                            expected: Some(file.after.clone()),
                        });
                    }
                }
            }
        }
    }
    plan
}

impl Engine {
    pub(super) fn show_edited_diff(&mut self, idx: usize) {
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

    pub(super) fn undo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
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

    pub(super) fn redo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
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

    pub(super) fn review_agent_changes(&mut self, keep: bool) {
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

    /// Handles review-card per-file Undo (`edit_undo_file:<i>`) and tool-detail toggles
    /// (`tool_detail:<conv>:<msg>:<call>`). Returns `true` when `id` was consumed.
    pub(in crate::host) fn handle_review_action(&mut self, id: &str) -> bool {
        if let Some(key) = id.strip_prefix("tool_detail:") {
            if !key.is_empty() {
                if !self.chat.tool_details_open.remove(key) {
                    self.chat.tool_details_open.insert(key.to_owned());
                }
                self.render_chat_full();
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

    /// Handles local slash palette group navigation (`slash_group:<prefix>`), enumerated
    /// argument choices (`slash_arg:<cmd>:<idx>`) and hint dismissal (`slash_arg_dismiss`).
    pub(in crate::host) fn handle_local_slash_action(&mut self, id: &str) -> bool {
        if id == "slash_arg_dismiss" {
            self.chat.session.slash_closed = true;
            self.chat.session.slash_selected = 0;
            self.render_chat_full();
            self.focus_chat_input();
            return true;
        }
        if let Some(prefix) = id.strip_prefix("slash_group:") {
            if self.chat.session.streaming || self.chat.agent_turn_active {
                return true;
            }
            let lower = prefix.to_ascii_lowercase();
            let mut names: Vec<String> = crate::chat::commands::LOCAL_BUILTIN_COMMAND_NAMES
                .iter()
                .map(|name| (*name).to_owned())
                .collect();
            for (name, _) in &self.chat.session.custom_command_entries {
                names.push(name.clone());
            }
            if self.workspace_root.is_some() {
                for command in commands::load_commands(self.workspace_root.as_deref()) {
                    names.push(command.name);
                }
            }
            let colon_needle = format!("{lower}:");
            let hyphen_needle = format!("{lower}-");
            let mut has_command = false;
            let mut colon_children = false;
            let mut hyphen_children = false;
            for name in &names {
                let name_lower = name.to_ascii_lowercase();
                has_command |= name_lower == lower;
                colon_children |= name_lower.starts_with(&colon_needle);
                hyphen_children |= name_lower.starts_with(&hyphen_needle);
            }
            if !colon_children && !hyphen_children {
                return true;
            }
            let text = if has_command {
                format!("/{prefix}")
            } else if colon_children {
                format!("/{prefix}:")
            } else {
                format!("/{prefix}-")
            };
            self.chat.session.show_help = false;
            self.chat.session.draft = text.clone();
            self.chat.session.slash_selected = 0;
            self.chat.session.slash_closed = false;
            self.set_chat_input(&text);
            self.render_chat_full();
            self.focus_chat_input();
            return true;
        }
        if let Some(rest) = id.strip_prefix("slash_arg:") {
            let Some((name, idx_str)) = rest.rsplit_once(':') else {
                return true;
            };
            let Ok(opt_idx) = idx_str.parse::<usize>() else {
                return true;
            };
            if self.chat.session.streaming || self.chat.agent_turn_active {
                return true;
            }
            let hint = commands::local_builtin_argument_hint(name)
                .map(str::to_owned)
                .or_else(|| {
                    if self.workspace_root.is_some() {
                        commands::load_commands(self.workspace_root.as_deref())
                            .into_iter()
                            .find(|command| command.name.eq_ignore_ascii_case(name))
                            .and_then(|command| command.argument_hint)
                    } else {
                        None
                    }
                })
                .or_else(|| commands::custom_command_argument_hint(name));
            let Some(hint) = hint else {
                return true;
            };
            let Some(choice) = commands::argument_hint_choices(hint.trim())
                .into_iter()
                .nth(opt_idx)
            else {
                return true;
            };
            let text = format!("/{name} {choice} ");
            self.chat.session.show_help = false;
            self.chat.session.draft = text.clone();
            self.chat.session.slash_selected = 0;
            self.chat.session.slash_closed = false;
            self.set_chat_input(&text);
            self.render_chat_full();
            self.focus_chat_input();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_files() -> Vec<EditedFile> {
        vec![
            EditedFile::new(
                "/ws/mod.rs".into(),
                "mod.rs".into(),
                Some("old\n".into()),
                "new\n".into(),
            ),
            EditedFile::new("/ws/new.rs".into(), "new.rs".into(), None, "fresh\n".into()),
            EditedFile::deleted("/ws/gone.rs".into(), "gone.rs".into(), "gone body\n".into()),
            EditedFile::moved(
                "/ws/from.rs".into(),
                "from.rs".into(),
                "from body\n".into(),
                "/ws/to.rs".into(),
                "to.rs".into(),
                None,
                "from body\n".into(),
            ),
            EditedFile::moved(
                "/ws/from2.rs".into(),
                "from2.rs".into(),
                "from2 body\n".into(),
                "/ws/to2.rs".into(),
                "to2.rs".into(),
                Some("dest old\n".into()),
                "from2 body\n".into(),
            ),
        ]
    }

    #[test]
    fn keep_plan_includes_text_and_moved_targets_but_skips_deleted() {
        let files = sample_files();
        let plan = review_keep_reject_plan(&files, true);
        assert_eq!(
            plan.keep_paths,
            vec![
                "/ws/mod.rs".to_owned(),
                "/ws/new.rs".to_owned(),
                "/ws/to.rs".to_owned(),
                "/ws/to2.rs".to_owned()
            ]
        );
        assert!(plan.reject_paths.is_empty());
        assert!(plan.fs_ops.is_empty());
    }

    #[test]
    fn undo_plan_restores_deleted_and_moved_and_rejects_text_files() {
        let files = sample_files();
        let plan = review_keep_reject_plan(&files, false);
        assert_eq!(plan.reject_paths, vec!["/ws/mod.rs", "/ws/new.rs"]);
        assert_eq!(
            plan.fs_ops,
            vec![
                ReviewFsOp::Restore {
                    abs: "/ws/gone.rs".into(),
                    text: "gone body\n".into()
                },
                ReviewFsOp::Restore {
                    abs: "/ws/from.rs".into(),
                    text: "from body\n".into()
                },
                ReviewFsOp::Remove {
                    abs: "/ws/to.rs".into(),
                    expected: Some("from body\n".into())
                },
                ReviewFsOp::Restore {
                    abs: "/ws/from2.rs".into(),
                    text: "from2 body\n".into()
                },
                ReviewFsOp::Restore {
                    abs: "/ws/to2.rs".into(),
                    text: "dest old\n".into()
                },
            ]
        );
        assert_eq!(
            plan.keep_paths,
            vec!["/ws/gone.rs", "/ws/from.rs", "/ws/from2.rs", "/ws/to2.rs"]
        );
    }

    #[test]
    fn safe_path_guard_and_fs_restore() {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_review_guard_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let root_canon = root.canonicalize().unwrap();
        let abs = |rel: &str| {
            format!(
                "{}/{}",
                root_canon.to_string_lossy().replace('\\', "/"),
                rel
            )
        };

        // Restore creates missing parent dirs and writes content.
        let nested = abs("sub/deep/a.txt");
        restore_review_file(&root, &nested, "hello world\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("sub/deep/a.txt")).unwrap(),
            "hello world\n"
        );

        // Guard rejects relative paths, outside-workspace paths, and .git paths.
        assert!(restore_review_file(&root, "relative/a.txt", "x").is_err());
        let outside = std::env::temp_dir().join(format!(
            "winc_complete_review_outside_{}.txt",
            std::process::id()
        ));
        let outside_abs = outside.to_string_lossy().replace('\\', "/");
        assert!(checked_review_target(&root, &strip_verbatim_prefix(&outside_abs)).is_err());
        let git_path = abs(".git/config");
        let err = checked_review_target(&root, &git_path).unwrap_err();
        assert!(err.contains(".git"), "{err}");

        // Never delete directories; never remove a file whose content changed.
        std::fs::create_dir_all(root.join("sub/dir1")).unwrap();
        let dir_abs = abs("sub/dir1");
        let err = remove_review_file(&root, &dir_abs, None).unwrap_err();
        assert!(err.contains("refusing to remove"), "{err}");
        let target = abs("sub/b.txt");
        std::fs::write(root.join("sub/b.txt"), "changed\n").unwrap();
        let err = remove_review_file(&root, &target, Some("expected\n")).unwrap_err();
        assert!(err.contains("content changed"), "{err}");
        remove_review_file(&root, &target, Some("changed\n")).unwrap();
        assert!(!root.join("sub/b.txt").exists());
        // Removing a missing file is idempotent.
        remove_review_file(&root, &target, Some("changed\n")).unwrap();

        // Overwriting a directory is rejected.
        let err = restore_review_file(&root, &dir_abs, "x").unwrap_err();
        assert!(err.contains("directory"), "{err}");

        #[cfg(unix)]
        {
            let link = root.join("sub/link.txt");
            std::os::unix::fs::symlink(root.join("sub/deep/a.txt"), &link).unwrap();
            let link_abs = abs("sub/link.txt");
            let err = checked_review_target(&root, &link_abs).unwrap_err();
            assert!(err.contains("symlink"), "{err}");
        }
        #[cfg(windows)]
        {
            let link = root.join("sub/link.txt");
            if std::os::windows::fs::symlink_file(root.join("sub/deep/a.txt"), &link).is_ok() {
                let link_abs = abs("sub/link.txt");
                assert!(checked_review_target(&root, &link_abs).is_err());
            }
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_file(&outside);
    }
}
