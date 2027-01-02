use super::*;

/// Replaces an existing review entry with the same `abs` in place, or appends it.
pub(super) fn upsert_edited_file(files: &mut Vec<EditedFile>, entry: EditedFile) {
    if let Some(existing) = files.iter_mut().find(|e| e.abs == entry.abs) {
        *existing = entry;
    } else {
        files.push(entry);
    }
}

/// Error text used when a destructive file tool targets a path open in the Winc editor.
pub(super) fn editor_open_error(display: &str) -> String {
    format!(
        "{display} is open in the Winc editor. Close its tab first before deleting/moving so a later save cannot recreate it."
    )
}

fn strip_verbatim_prefix(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix("//?/")) {
        if let Some(unc) = rest.strip_prefix(r"UNC\").or_else(|| rest.strip_prefix("UNC/")) {
            return format!(r"\\{unc}");
        }
        return rest.to_owned();
    }
    text.to_owned()
}

fn normalized_path_key(path: &std::path::Path) -> String {
    let text = strip_verbatim_prefix(&path.to_string_lossy()).replace('\\', "/");
    let trimmed = text.trim_end_matches('/');
    let key = if trimmed.is_empty() {
        text
    } else {
        trimmed.to_owned()
    };
    if cfg!(windows) {
        key.to_ascii_lowercase()
    } else {
        key
    }
}

impl Engine {
    /// True when `path` is currently open in the Winc editor (normalized/canonicalized match).
    pub(in crate::host::chat_panel) fn path_open_in_editor(&self, path: &std::path::Path) -> bool {
        let target_key = normalized_path_key(path);
        let target_canon_key = path.canonicalize().ok().map(|p| normalized_path_key(&p));
        self.docs.iter().any(|(_, doc)| {
            let Some(doc_path) = doc.path.as_deref() else {
                return false;
            };
            if normalized_path_key(doc_path) == target_key {
                return true;
            }
            let doc_canon_key = doc_path.canonicalize().ok().map(|p| normalized_path_key(&p));
            matches!((&doc_canon_key, &target_canon_key), (Some(a), Some(b)) if a == b)
        })
    }

    /// Approval card detail with extra size/existing-destination context for destructive tools.
    pub(in crate::host::chat_panel) fn agent_approval_details(&self, name: &str, args: &Value) -> String {
        let mut detail = tools::approval_details(name, args);
        if !matches!(name, "delete_file" | "move_file") {
            return detail;
        }
        let Some(root) = self.workspace_root.as_deref() else {
            return detail;
        };
        let path_arg = args.get("path").and_then(Value::as_str).unwrap_or("");
        if let Ok(path) = tools::resolve_path(root, path_arg) {
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.is_file() {
                    detail.push_str(&format!("\nsource size: {} bytes", meta.len()));
                }
            }
            if self.path_open_in_editor(&path) {
                let display = tools::display_rel(root, &path);
                detail.push_str(&format!(
                    "\nWarning: {display} is open in the Winc editor; deleting/moving it will be refused until its tab is closed."
                ));
            }
        }
        if name == "move_file" {
            let to_arg = args.get("to").and_then(Value::as_str).unwrap_or("");
            if let Ok(dest) = tools::resolve_path(root, to_arg) {
                if let Ok(meta) = std::fs::metadata(&dest) {
                    if meta.is_file() {
                        detail.push_str(&format!(
                            "\ndestination exists ({} bytes) — overwrite = {}",
                            meta.len(),
                            args.get("overwrite")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ));
                    }
                }
                if self.path_open_in_editor(&dest) {
                    let display = tools::display_rel(root, &dest);
                    detail.push_str(&format!(
                        "\nWarning: destination {display} is open in the Winc editor; moving to it will be refused until its tab is closed."
                    ));
                }
            }
        }
        detail
    }

    pub(in crate::host::chat_panel) fn execute_delete_move_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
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
        let input_path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = match tools::resolve_path(&root, input_path) {
            Ok(path) => path,
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
                return;
            }
        };
        let display = tools::display_rel(&root, &resolved);
        let allowed = |resolved: &std::path::Path| -> bool {
            let rel = resolved.strip_prefix(&root_canon).unwrap_or(resolved);
            let check_path = root.join(rel);
            let name = check_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            !self.sensitive.is_sensitive(Some(&check_path), name)
        };
        if !allowed(&resolved) {
            self.append_agent_tool_result(&call.id, "Error: blocked by privacy policy.");
            self.process_next_tool_call();
            return;
        }
        let result = if call.name == "delete_file" {
            if !resolved.exists() {
                Err(format!("{display} does not exist"))
            } else if resolved.is_dir() {
                Err("delete_file only removes files, not directories".to_owned())
            } else if self.path_open_in_editor(&resolved) {
                Err(editor_open_error(&display))
            } else {
                // Snapshot before deleting: never remove content we cannot restore.
                match tools::read_file_text(&root, &resolved, &self.docs) {
                    Err(err) => Err(format!("cannot read {display} before deleting: {err}")),
                    Ok(before) => tools::delete_to_trash(&resolved)
                        .map(|_| {
                            let abs = resolved.to_string_lossy().replace('\\', "/");
                            let entry = EditedFile::deleted(abs.clone(), display.clone(), before);
                            upsert_edited_file(&mut self.chat.edited_paths, entry);
                            self.send_line_marks_for_path(&abs, Vec::new());
                            format!(
                                "Deleted {display} (moved to trash; recorded in review; Undo restores it)"
                            )
                        })
                        .map_err(|err| format!("could not move to trash: {err}")),
                }
            }
        } else {
            let to_input = args.get("to").and_then(Value::as_str).unwrap_or("").trim();
            let overwrite = args
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match tools::resolve_path(&root, to_input) {
                Err(err) => Err(err),
                Ok(dest) => {
                    let dest_display = tools::display_rel(&root, &dest);
                    if dest == resolved {
                        Err("source and destination are identical".to_owned())
                    } else if !resolved.exists() {
                        Err(format!("{display} does not exist"))
                    } else if resolved.is_dir() {
                        Err("move_file only moves files, not directories".to_owned())
                    } else if dest.exists() && !overwrite {
                        Err(format!(
                            "{dest_display} already exists (set overwrite=true to replace it)"
                        ))
                    } else if !allowed(&dest) {
                        Err(format!("{dest_display} is blocked by privacy policy"))
                    } else if dest.is_dir() {
                        Err(format!("{dest_display} is a directory"))
                    } else if self.path_open_in_editor(&resolved) {
                        Err(editor_open_error(&display))
                    } else if self.path_open_in_editor(&dest) {
                        Err(editor_open_error(&dest_display))
                    } else {
                        // Read both snapshots before touching disk so Undo can restore both sides.
                        let snapshots = tools::read_file_text(&root, &resolved, &self.docs)
                            .map_err(|err| format!("cannot read {display} before moving: {err}"))
                            .and_then(|from_before| {
                                let to_before = if dest.exists() {
                                    Some(tools::read_file_text(&root, &dest, &self.docs).map_err(
                                        |err| {
                                            format!(
                                                "cannot read destination {dest_display} before overwriting: {err}"
                                            )
                                        },
                                    )?)
                                } else {
                                    None
                                };
                                Ok((from_before, to_before))
                            });
                        match snapshots {
                            Err(err) => Err(err),
                            Ok((from_before, to_before)) => {
                                let prep = match dest.parent() {
                                    Some(parent) => std::fs::create_dir_all(parent)
                                        .map_err(|err| format!("cannot create destination dir: {err}")),
                                    None => Ok(()),
                                };
                                prep.and_then(|_| {
                                    std::fs::rename(&resolved, &dest).or_else(|_| {
                                        std::fs::copy(&resolved, &dest)
                                            .and_then(|_| std::fs::remove_file(&resolved))
                                            .map(|_| ())
                                    })
                                    .map_err(|err| format!("move failed: {err}"))
                                })
                                .map(|_| {
                                    let from_abs =
                                        resolved.to_string_lossy().replace('\\', "/");
                                    let to_abs = dest.to_string_lossy().replace('\\', "/");
                                    let entry = EditedFile::moved(
                                        from_abs.clone(),
                                        display.clone(),
                                        from_before.clone(),
                                        to_abs.clone(),
                                        dest_display.clone(),
                                        to_before,
                                        from_before,
                                    );
                                    self.chat
                                        .edited_paths
                                        .retain(|e| e.abs != from_abs && e.abs != to_abs);
                                    self.chat.edited_paths.push(entry);
                                    self.send_line_marks_for_path(&from_abs, Vec::new());
                                    self.refresh_edited_line_marks(&to_abs);
                                    format!(
                                        "Moved {display} -> {dest_display} (recorded in review)"
                                    )
                                })
                            }
                        }
                    }
                }
            }
        };
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call.id, &text);
        self.process_next_tool_call();
    }
}
