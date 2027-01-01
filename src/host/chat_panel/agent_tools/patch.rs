use super::*;

impl Engine {
    pub(in crate::host::chat_panel) fn prepare_patch_actions(
        &self,
        root: &std::path::Path,
        root_canon: &std::path::Path,
        patch: &str,
    ) -> Result<(Vec<StagedPatchWrite>, Vec<DirectPatchAction>), String> {
        let parsed = tools::parse_apply_patch_files(patch)?;
        let mut staged = Vec::new();
        let mut direct = Vec::new();
        let check_privacy = |resolved: &std::path::Path| -> Result<(), String> {
            let rel = resolved.strip_prefix(root_canon).unwrap_or(resolved);
            let check_path = root.join(rel);
            let name = check_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if self.sensitive.is_sensitive(Some(&check_path), name) {
                return Err("blocked by privacy policy.".to_owned());
            }
            Ok(())
        };
        for (input_path, action) in parsed {
            match action {
                tools::PatchAction::Update { hunks, .. } => {
                    let resolved = tools::resolve_path(root, &input_path)?;
                    check_privacy(&resolved)?;
                    if !resolved.exists() {
                        return Err(
                            "file does not exist (use *** Add File: to create it).".to_owned()
                        );
                    }
                    let current = tools::read_file_text(root, &resolved, &self.docs)?;
                    let after = tools::apply_patch_hunks(&current, &hunks)?;
                    staged.push(StagedPatchWrite {
                        abs_path: resolved.to_string_lossy().replace('\\', "/"),
                        display_path: tools::display_rel(root, &resolved),
                        before: Some(current),
                        after,
                    });
                }
                tools::PatchAction::Add { content, .. } => {
                    let resolved = tools::resolve_path(root, &input_path)?;
                    check_privacy(&resolved)?;
                    if resolved.exists() {
                        return Err(
                            "file already exists (use *** Update File: to modify it).".to_owned()
                        );
                    }
                    staged.push(StagedPatchWrite {
                        abs_path: resolved.to_string_lossy().replace('\\', "/"),
                        display_path: tools::display_rel(root, &resolved),
                        before: None,
                        after: content,
                    });
                }
                tools::PatchAction::Delete { .. } => {
                    let resolved = tools::resolve_path(root, &input_path)?;
                    check_privacy(&resolved)?;
                    if !resolved.exists() {
                        return Err(format!(
                            "{} does not exist",
                            tools::display_rel(root, &resolved)
                        ));
                    }
                    if resolved.is_dir() {
                        return Err(
                            "*** Delete File: only removes files, not directories".to_owned()
                        );
                    }
                    direct.push(DirectPatchAction::Delete {
                        path: resolved.clone(),
                        display: tools::display_rel(root, &resolved),
                    });
                }
                tools::PatchAction::Move { path, to, hunks } => {
                    let from = tools::resolve_path(root, &path)?;
                    check_privacy(&from)?;
                    if !from.exists() {
                        return Err(format!(
                            "{} does not exist",
                            tools::display_rel(root, &from)
                        ));
                    }
                    if from.is_dir() {
                        return Err("*** Move to: only moves files, not directories".to_owned());
                    }
                    let dest = tools::resolve_path(root, &to)?;
                    check_privacy(&dest)?;
                    let from_display = tools::display_rel(root, &from);
                    let to_display = tools::display_rel(root, &dest);
                    if dest == from {
                        return Err("source and destination are identical".to_owned());
                    }
                    if dest.exists() {
                        return Err(format!("{to_display} already exists"));
                    }
                    if dest.is_dir() {
                        return Err(format!("{to_display} is a directory"));
                    }
                    let content = if hunks.is_empty() {
                        None
                    } else {
                        let current = tools::read_file_text(root, &from, &self.docs)?;
                        Some(tools::apply_patch_hunks(&current, &hunks)?)
                    };
                    direct.push(DirectPatchAction::Move {
                        from,
                        from_display,
                        to: dest,
                        to_display,
                        content,
                    });
                }
            }
        }
        Ok((staged, direct))
    }

    pub(in crate::host::chat_panel) fn execute_patch_tool(&mut self, call: ToolCall, args: Value) {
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
        let patch = args.get("patch").and_then(Value::as_str).unwrap_or("");
        let (staged, direct) = match self.prepare_patch_actions(&root, &root_canon, patch) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
                return;
            }
        };
        let mut messages = Vec::new();
        for action in direct {
            match action {
                DirectPatchAction::Delete { path, display } => match std::fs::remove_file(&path) {
                    Ok(()) => {
                        let abs = path.to_string_lossy().replace('\\', "/");
                        self.chat.edited_paths.retain(|entry| entry.abs != abs);
                        messages.push(format!("Deleted {display}"));
                    }
                    Err(err) => {
                        messages.push(format!("Error: failed to delete {display}: {err}"));
                    }
                },
                DirectPatchAction::Move {
                    from,
                    from_display,
                    to,
                    to_display,
                    content,
                } => {
                    if let Some(parent) = to.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let moved = std::fs::rename(&from, &to).or_else(|_| {
                        std::fs::copy(&from, &to)
                            .and_then(|_| std::fs::remove_file(&from))
                            .map(|_| ())
                    });
                    match moved {
                        Ok(()) => {
                            let mut line = format!("Moved {from_display} -> {to_display}");
                            if let Some(text) = content {
                                match std::fs::write(&to, &text) {
                                    Ok(()) => {
                                        let abs = to.to_string_lossy().replace('\\', "/");
                                        self.chat.edited_paths.retain(|entry| entry.abs != abs);
                                        line.push_str(" (with edits)");
                                    }
                                    Err(err) => {
                                        line = format!(
                                            "Error: moved {from_display} -> {to_display} but failed to write edits: {err}"
                                        );
                                    }
                                }
                            }
                            messages.push(line);
                        }
                        Err(err) => messages.push(format!(
                            "Error: failed to move {from_display} -> {to_display}: {err}"
                        )),
                    }
                }
            }
        }
        if staged.is_empty() {
            let text = if messages.is_empty() {
                "Patched 0 files".to_owned()
            } else {
                messages.join("\n")
            };
            self.append_agent_tool_result(&call.id, &text);
            self.process_next_tool_call();
        } else {
            self.send_patch_write(call.id.clone(), staged, 0, messages);
        }
    }

    pub(in crate::host::chat_panel) fn send_patch_write(
        &mut self,
        call_id: String,
        files: Vec<StagedPatchWrite>,
        index: usize,
        results: Vec<String>,
    ) {
        let Some(file) = files.get(index) else {
            if self.chat.agent_turn_active {
                self.append_agent_tool_result(&call_id, &results.join("\n"));
                self.process_next_tool_call();
            } else {
                self.render_chat_full();
            }
            return;
        };
        let abs_path = file.abs_path.clone();
        let after = file.after.clone();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentPatchWrite {
                    call_id,
                    files,
                    index,
                    results,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs_path, "text": after }),
        );
    }

    pub(in crate::host::chat_panel) fn on_agent_patch_write_response(
        &mut self,
        call_id: &str,
        files: Vec<StagedPatchWrite>,
        index: usize,
        mut results: Vec<String>,
        msg: &Value,
    ) {
        let Some(file) = files.get(index).cloned() else {
            return;
        };
        let result = if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            format!("Error: failed to write {}: {detail}", file.display_path)
        } else {
            if let Some(existing) = self
                .chat
                .edited_paths
                .iter_mut()
                .find(|e| e.abs == file.abs_path)
            {
                existing.before = file.before.clone();
                existing.after = file.after.clone();
                existing.refresh_hunks();
            } else {
                self.chat.edited_paths.push(EditedFile::new(
                    file.abs_path.clone(),
                    file.display_path.clone(),
                    file.before.clone(),
                    file.after.clone(),
                ));
            }
            self.refresh_edited_line_marks(&file.abs_path);
            format!("Patched {}", file.display_path)
        };
        results.push(result);
        if index + 1 < files.len() && self.chat.agent_turn_active {
            self.send_patch_write(call_id.to_owned(), files, index + 1, results);
            return;
        }
        if !self.chat.agent_turn_active {
            self.render_chat_full();
            return;
        }
        self.append_agent_tool_result(call_id, &results.join("\n"));
        self.process_next_tool_call();
    }

    pub(in crate::host::chat_panel) fn stage_write(
        &mut self,
        call: ToolCall,
        resolved: &std::path::Path,
        display: &str,
        before: Option<String>,
        after: String,
    ) {
        let abs_path = resolved.to_string_lossy().replace('\\', "/");
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentWrite {
                    call_id: call.id.clone(),
                    abs_path: abs_path.clone(),
                    display_path: display.to_owned(),
                    tool: call.name.clone(),
                    before,
                    after: after.clone(),
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs_path, "text": after }),
        );
    }
}
