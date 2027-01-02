use super::*;

impl Engine {
    pub(super) fn acp_control_failed(&mut self, action: &str, err: &AcpError) {
        log_warn!("acp {} failed ({}): {}", action, err.code, err.message);
        let detail = match self.locale {
            UiLocale::En => format!("ACP {action} failed ({}): {}", err.code, err.message),
            UiLocale::Zh => format!("ACP {action} 失败（{}）：{}", err.code, err.message),
        };
        let message = if auth_error(err) {
            match self.locale {
                UiLocale::En => format!("{} ({detail})", self.acp_auth_hint()),
                UiLocale::Zh => format!("{}（{detail}）", self.acp_auth_hint()),
            }
        } else {
            detail
        };
        self.chat.session.notice = Some(message);
    }

    pub(super) fn acp_control_done(&mut self, kind: crate::acp::ControlKind, result: Result<Value, AcpError>) {
        use crate::acp::ControlKind;
        let mut start_prewarm = false;
        match kind {
            ControlKind::SetMode(mode_id) => match result {
                Ok(value) => {
                    if let Some(rt) = self.chat.acp.as_mut() {
                        if let Some(modes) = crate::acp::session_modes(&value["modes"]) {
                            rt.modes = Some(modes);
                        }
                    }
                    self.acp_apply_mode_state(&mode_id);
                }
                Err(err) => self.acp_control_failed("set_mode", &err),
            },
            ControlKind::SetConfig { id, value } => {
                match result {
                Ok(result) => {
                    let updated = crate::acp::config_options(&result["configOptions"]);
                    if !updated.is_empty() {
                        self.acp_apply_config_options(updated);
                    } else if let Some(rt) = self.chat.acp.as_mut() {
                        let mut mirrored_mode = None;
                        if let Some(option) =
                            rt.config_options.iter_mut().find(|item| item.id == id)
                        {
                            match option.kind {
                                crate::acp::ConfigOptionKind::Boolean => {
                                    option.boolean_value = value.as_bool().unwrap_or(false);
                                    option.current_value = option.boolean_value.to_string();
                                }
                                crate::acp::ConfigOptionKind::Select => {
                                    if let Some(text) = value.as_str() {
                                        option.current_value = text.to_owned();
                                        let category = option.category.as_deref().unwrap_or("");
                                        let is_mode_option = category == "thought_level"
                                            || category == "mode"
                                            || option.id == "thought_level"
                                            || option.id == "mode";
                                        if is_mode_option {
                                            mirrored_mode = Some(text.to_owned());
                                        }
                                    }
                                }
                            }
                        }
                        if let (Some(modes), Some(mode_id)) = (rt.modes.as_mut(), mirrored_mode) {
                            if modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                                modes.current_mode_id = mode_id;
                            }
                        }
                    }
                    let remembered = self
                        .chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.config_options.iter().find(|option| option.id == id))
                        .filter(|option| option.category.as_deref() != Some("mode"))
                        .map(|_| match &value {
                            Value::Bool(flag) => flag.to_string(),
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        });
                    if let Some(text) = remembered {
                        self.remember_acp_option(&id, &text);
                    }
                }
                Err(err) => self.acp_control_failed("set_config_option", &err),
                }
                // Continue applying remembered options queued after a session reopen.
                self.acp_apply_next_pref();
            }
            ControlKind::Authenticate(method_id) => match result {
                Ok(_) => {
                    let retried = self
                        .chat
                        .acp_auth_retry
                        .take()
                        .is_some_and(|blocks| self.retry_acp_after_auth(blocks));
                    let message = match (self.locale, retried) {
                        (UiLocale::En, true) => format!(
                            "ACP authentication completed: {method_id} — retrying the last prompt…"
                        ),
                        (UiLocale::Zh, true) => {
                            format!("ACP 认证完成：{method_id} — 正在重试上一条消息…")
                        }
                        (UiLocale::En, false) => {
                            format!("ACP authentication completed: {method_id}")
                        }
                        (UiLocale::Zh, false) => format!("ACP 认证完成：{method_id}"),
                    };
                    self.chat.session.notice = Some(message);
                    if !retried {
                        start_prewarm = true;
                    }
                }
                Err(err) => self.acp_control_failed("authenticate", &err),
            },
            ControlKind::Load { session_id, .. } => {
                let deferred_seq = self.chat.acp_deferred_load_seq.take();
                let pending = if deferred_seq.is_some() {
                    self.chat.acp_pending_prompt.take()
                } else {
                    None
                };
                let fallback_messages = if deferred_seq.is_some() {
                    self.chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.reopen_backup.as_ref())
                        .and_then(|backup| {
                            (!backup.messages.is_empty())
                                .then(|| (backup.messages.clone(), backup.summary.clone()))
                        })
                } else {
                    None
                };
                let pending_user_message = if deferred_seq.is_some() && pending.is_some() {
                    let prompt_text = pending.as_ref().and_then(|(_, blocks)| {
                        blocks.iter().rev().find_map(|block| {
                            matches!(
                                block.get("type").and_then(Value::as_str),
                                Some("text")
                            )
                            .then(|| block.get("text").and_then(Value::as_str))
                            .flatten()
                            .map(str::to_owned)
                        })
                    });
                    let matches_prompt = |message: &crate::chat::session::ChatMessage| {
                        prompt_text
                            .as_deref()
                            .is_none_or(|text| message.content == text)
                    };
                    let current_user = self
                        .chat
                        .session
                        .current()
                        .messages
                        .iter()
                        .rev()
                        .find(|message| message.role == "user" && matches_prompt(message))
                        .cloned();
                    let backup_last_user = self
                        .chat
                        .acp
                        .as_ref()
                        .and_then(|rt| rt.reopen_backup.as_ref())
                        .and_then(|backup| backup.messages.last())
                        .filter(|message| message.role == "user")
                        .cloned();
                    current_user
                        .or_else(|| backup_last_user.clone().filter(matches_prompt))
                        .or(backup_last_user)
                } else {
                    None
                };
                let ok = result.is_ok();
                let quiet_unavailable = deferred_seq.is_some()
                    && result
                        .as_ref()
                        .err()
                        .is_some_and(acp_session_error_unavailable);
                self.acp_reopen_done(session_id, result, true, quiet_unavailable);
                if let Some(seq) = deferred_seq {
                    if ok {
                        if self.chat.session.current().messages.is_empty() {
                            if let Some((messages, summary)) = fallback_messages {
                                let conversation = self.chat.session.current_mut();
                                conversation.messages = messages;
                                conversation.summary = summary;
                                self.chat.session.save();
                            }
                        }
                        if let Some((pseq, pblocks)) = pending {
                            if let Some(user_message) = pending_user_message {
                                let already_present = self
                                    .chat
                                    .session
                                    .current()
                                    .messages
                                    .iter()
                                    .any(|message| {
                                        message.role == "user"
                                            && message.content == user_message.content
                                    });
                                if !already_present {
                                    self.chat
                                        .session
                                        .current_mut()
                                        .messages
                                        .push(user_message);
                                    self.chat.session.save();
                                }
                            }
                            self.chat.stream_seq = pseq;
                            self.chat.session.begin_stream();
                            self.chat.acp_prompt_blocks = Some(pblocks.clone());
                            self.chat.session.notice = None;
                            if self.send_acp_prompt_on_session(pseq, pblocks) {
                                if self.chat.open {
                                    self.render_chat_full();
                                }
                            } else {
                                let message = self.acp_text(
                                    "No ACP session is available.",
                                    "当前没有可用的 ACP 会话。",
                                );
                                self.finish_chat_error(message);
                            }
                        }
                    } else {
                        // A stored session can no longer be loaded (for example the agent
                        // deleted it). Start a fresh session instead of retrying load forever.
                        self.chat.session.set_current_acp_session_id(None);
                        self.chat.acp_prewarm_seq = Some(seq);
                        self.chat.acp_resume_candidate = None;
                        if let Some((pseq, pblocks)) = pending {
                            if let Some(user_message) = pending_user_message {
                                let already_present = self
                                    .chat
                                    .session
                                    .current()
                                    .messages
                                    .iter()
                                    .any(|message| {
                                        message.role == "user"
                                            && message.content == user_message.content
                                    });
                                if !already_present {
                                    self.chat
                                        .session
                                        .current_mut()
                                        .messages
                                        .push(user_message);
                                    self.chat.session.save();
                                }
                            }
                            self.chat.stream_seq = pseq;
                            self.chat.session.begin_stream();
                            self.chat.acp_prompt_blocks = Some(pblocks.clone());
                            self.chat.acp_pending_prompt = Some((pseq, pblocks));
                        }
                        if !self.spawn_acp_session_setup(seq, None) {
                            self.chat.acp_prewarm_seq = None;
                            if self
                                .chat
                                .acp_pending_prompt
                                .take()
                                .is_some_and(|(pseq, _)| {
                                    pseq == self.chat.stream_seq && self.chat.session.streaming
                                })
                            {
                                let message = self.acp_text(
                                    "No ACP session is available.",
                                    "当前没有可用的 ACP 会话。",
                                );
                                self.finish_chat_error(message);
                            }
                        }
                    }
                }
            }
            ControlKind::Resume { session_id, .. } => {
                self.acp_reopen_done(session_id, result, false, false);
            }
            ControlKind::Close(session_id) => match result {
                Ok(_) => {
                    let current =
                        self.chat.acp.as_ref().is_some_and(|rt| {
                            rt.session_id.as_deref() == Some(session_id.as_str())
                        });
                    if current {
                        self.acp_clear_current_session();
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => "Closed the active ACP session.".to_owned(),
                            UiLocale::Zh => "已关闭当前 ACP 会话。".to_owned(),
                        });
                    } else {
                        self.acp_set_notice("ACP session closed.", "已关闭 ACP 会话。");
                    }
                }
                Err(err) => self.acp_control_failed("close", &err),
            },
            ControlKind::Delete(session_id) => match result {
                Ok(_) => {
                    let current = self.chat.acp.as_mut().is_some_and(|rt| {
                        rt.sessions.retain(|item| item.id != session_id);
                        rt.session_id.as_deref() == Some(session_id.as_str())
                    });
                    if current {
                        self.acp_clear_current_session();
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => "Deleted the active ACP session.".to_owned(),
                            UiLocale::Zh => "已删除当前 ACP 会话。".to_owned(),
                        });
                    } else {
                        self.acp_set_notice("ACP session deleted.", "已删除 ACP 会话。");
                    }
                }
                Err(err) => self.acp_control_failed("delete", &err),
            },
            ControlKind::Fork { .. } => match result {
                Ok(value) => {
                    let resolved = value["sessionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned);
                    if let Some(resolved) = resolved {
                        if let Some(rt) = self.chat.acp.as_mut() {
                            rt.session_id = Some(resolved.clone());
                            if let Some(modes) = crate::acp::session_modes(&value["modes"]) {
                                rt.modes = Some(modes);
                            }
                            let configs = crate::acp::config_options(&value["configOptions"]);
                            if !configs.is_empty() {
                                rt.config_options = configs;
                            }
                            rt.usage = None;
                            rt.thought.clear();
                            rt.reopen_backup = None;
                        }
                        self.chat.acp_subagents.clear();
                        self.chat.acp_subagent_open = None;
                        self.chat.acp_plans.clear();
                        self.chat.acp_compaction = None;
                        self.chat.todo_items.clear();
                        self.chat.acp_pending_prompt = None;
                        self.chat.acp_deferred_load_seq = None;
                        self.chat.acp_pref_queue.clear();
                        self.chat
                            .session
                            .set_current_acp_session_id(Some(resolved.clone()));
                        self.chat.session.save();
                        self.acp_sync_listed_title(&resolved);
                        let options = self
                            .chat
                            .acp
                            .as_ref()
                            .map(|rt| rt.config_options.clone())
                            .unwrap_or_default();
                        self.acp_queue_remembered_prefs(&options);
                        self.acp_set_notice(
                            &format!("Forked ACP session: {resolved}"),
                            &format!("已派生 ACP 会话：{resolved}"),
                        );
                    } else {
                        self.chat.session.notice = Some(self.acp_text(
                            "ACP session/fork did not return a sessionId.",
                            "ACP session/fork 未返回 sessionId。",
                        ));
                    }
                }
                Err(err) => self.acp_control_failed("fork", &err),
            },
        }
        self.sync_acp_view();
        if self.chat.open {
            self.render_chat_full();
        }
        if start_prewarm {
            self.prewarm_acp();
        }
    }
}
