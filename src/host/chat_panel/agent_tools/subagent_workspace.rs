use super::*;
use crate::chat::subagent::SYNTHETIC_WRITE_CALL_PREFIX;

impl Engine {
    /// Handles a workspace tool request from a background default-agent subagent.
    pub(in crate::host) fn chat_agent_subagent_tool_request_event(
        &mut self,
        seq: u64,
        parent_call_id: String,
        sub_call_id: String,
        name: String,
        arguments: String,
        reply: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    ) {
        if seq != self.chat.stream_seq || !self.chat.agent_turn_active {
            return;
        }
        let active = self
            .chat
            .subagent_handles
            .iter()
            .any(|handle| handle.call_id == parent_call_id && handle.parent_seq == seq)
            && self
                .chat
                .subagent_tasks
                .iter()
                .any(|task| task.call_id == parent_call_id && task.status == "running");
        if !active {
            return;
        }
        let args: Value = match serde_json::from_str::<Value>(&arguments) {
            Ok(value) if value.is_object() => value,
            _ => {
                let _ = reply.send((
                    sub_call_id,
                    "Error: invalid tool arguments: expected a JSON object.".to_owned(),
                ));
                return;
            }
        };
        match name.as_str() {
            "edit_file" | "create_file" => {
                self.stage_subagent_write(seq, &parent_call_id, &sub_call_id, &name, &args, reply);
            }
            "delete_file" | "move_file" => {
                let text = match self.run_delete_move_tool_sync(&name, &args) {
                    Ok(text) => text,
                    Err(err) => format!("Error: {err}"),
                };
                if self.chat.open {
                    self.render_chat_full();
                }
                let _ = reply.send((sub_call_id, text));
            }
            other => {
                let _ = reply.send((
                    sub_call_id,
                    format!("Error: unsupported subagent workspace tool: {other}"),
                ));
            }
        }
    }

    /// Validates and computes a workspace subagent write before staging it via `winc/writeFile`.
    fn prepare_subagent_write(
        &mut self,
        name: &str,
        args: &Value,
    ) -> Result<(String, String, String, Option<String>, String), String> {
        self.sensitive.refresh();
        let root = self
            .workspace_root
            .clone()
            .ok_or_else(|| "no workspace folder is open.".to_owned())?;
        let root_canon = root
            .canonicalize()
            .map_err(|_| "workspace root unavailable.".to_owned())?;
        let input_path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = tools::resolve_path(&root, input_path)?;
        let display = tools::display_rel(&root, &resolved);
        let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
        let check_path = root.join(rel);
        let file_name = check_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check_path), file_name) {
            return Err("blocked by privacy policy.".to_owned());
        }
        let (before, new_text) = match name {
            "edit_file" => {
                if !resolved.exists() {
                    return Err("file does not exist (use create_file to create it).".to_owned());
                }
                let current = tools::read_file_text(&root, &resolved, &self.docs)?;
                let old = args.get("old_string").and_then(Value::as_str).unwrap_or("");
                let new = args.get("new_string").and_then(Value::as_str).unwrap_or("");
                let replace_all = args
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let text = tools::apply_edit_text(&current, old, new, replace_all)?;
                (Some(current), text)
            }
            _ => {
                if resolved.exists() {
                    return Err("file already exists (use edit_file to modify it).".to_owned());
                }
                (
                    None,
                    args.get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                )
            }
        };
        Ok((
            resolved.to_string_lossy().replace('\\', "/"),
            display,
            name.to_owned(),
            before,
            new_text,
        ))
    }

    fn stage_subagent_write(
        &mut self,
        seq: u64,
        parent_call_id: &str,
        sub_call_id: &str,
        name: &str,
        args: &Value,
        reply: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    ) {
        let (abs_path, display, tool, before, after) = match self.prepare_subagent_write(name, args)
        {
            Ok(prepared) => prepared,
            Err(err) => {
                let _ = reply.send((sub_call_id.to_owned(), format!("Error: {err}")));
                return;
            }
        };
        let synthetic = format!("{SYNTHETIC_WRITE_CALL_PREFIX}{parent_call_id}__{sub_call_id}");
        let Some(handle) = self
            .chat
            .subagent_handles
            .iter_mut()
            .find(|handle| handle.call_id == parent_call_id && handle.parent_seq == seq)
        else {
            let _ = reply.send((
                sub_call_id.to_owned(),
                "Error: subagent is no longer running.".to_owned(),
            ));
            return;
        };
        handle
            .pending_tool_replies
            .insert(synthetic.clone(), (sub_call_id.to_owned(), reply));
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentWrite {
                    seq,
                    call_id: synthetic,
                    abs_path: abs_path.clone(),
                    display_path: display,
                    tool,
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
