use super::*;

mod changes;
mod diff;
mod fs_guard;
#[cfg(test)]
mod tests;

impl Engine {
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
            let root = self.workspace_root.clone();
            let args = commands::local_command_arguments(name, root.as_deref());
            if args.is_empty() {
                return true;
            }
            let draft = self.chat.session.draft.clone();
            let Some(state) = commands::clamped_local_argument_state(&draft, name, args.len())
            else {
                return true;
            };
            let candidates = commands::local_argument_candidates(
                name,
                state.index,
                &state.token,
                root.as_deref(),
            );
            let Some(choice) = candidates.get(opt_idx).cloned() else {
                return true;
            };
            let text = commands::replace_local_argument_choice(&draft, &state, &choice);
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
