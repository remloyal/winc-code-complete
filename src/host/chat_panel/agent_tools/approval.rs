use super::*;

impl Engine {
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
            } else {
                std::fs::remove_file(&resolved)
                    .map(|_| format!("Deleted {display}"))
                    .map_err(|err| format!("delete failed: {err}"))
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
                    } else {
                        if let Some(parent) = dest.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let moved = std::fs::rename(&resolved, &dest).or_else(|_| {
                            std::fs::copy(&resolved, &dest)
                                .and_then(|_| std::fs::remove_file(&resolved))
                                .map(|_| ())
                        });
                        moved
                            .map(|_| format!("Moved {display} -> {dest_display}"))
                            .map_err(|err| format!("move failed: {err}"))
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
