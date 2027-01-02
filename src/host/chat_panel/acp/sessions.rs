use super::*;

impl Engine {
    /// Loads or resumes a session chosen from the stored-session list/picker.
    pub(super) fn apply_acp_session_load(&mut self, id: String, cwd: String, load: bool) {
        let archived = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| {
                rt.sessions
                    .iter()
                    .find(|session| session.id == id)
                    .map(|session| session.archived)
            })
            .unwrap_or(false);
        let can_unarchive = self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.capabilities.archive);
        if archived && can_unarchive {
            let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) else {
                return;
            };
            self.chat.acp_option_picker = None;
            self.chat.acp_session_picker = None;
            self.chat.session.notice = Some(self.acp_ext_text(
                "Unarchiving ACP session…",
                "正在取消归档 ACP 会话…",
            ));
            self.acp_ext_render();
            let worker_tx = self.worker_tx.clone();
            let tab_id = self.active_tab_id;
            let session_id = id.clone();
            std::thread::spawn(move || {
                let result = conn.request_timeout(
                    "session/unarchive",
                    crate::acp::session_id_params(&session_id),
                    ACP_EXTENDED_TIMEOUT,
                );
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id,
                    event: crate::acp::AcpEvent::UnarchiveDone {
                        session_id,
                        cwd,
                        load,
                        result,
                    },
                });
            });
            return;
        }
        self.apply_acp_session_load_ready(id, cwd, load);
    }

    pub(super) fn apply_acp_session_load_ready(&mut self, id: String, cwd: String, load: bool) {
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.agent_always_allow.clear();
        self.clear_background_terminals();
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        self.chat.work_mode = crate::chat::WorkMode::Agent;
        self.save_tabs_state();
        let cwd = if cwd.trim().is_empty() {
            self.workspace_root
                .as_ref()
                .map(|root| root.to_string_lossy().into_owned())
                .unwrap_or_else(|| ".".to_owned())
        } else {
            cwd
        };
        let called = if load {
            self.acp_load_session(id.clone(), cwd)
        } else {
            self.acp_resume_session(id.clone(), cwd)
        };
        if !called {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "This ACP agent does not support session/load or session/resume.".to_owned()
                }
                UiLocale::Zh => "当前 ACP agent 不支持 session/load 或 session/resume。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    pub(in crate::host) fn load_more_acp_sessions(&mut self) {
        let Some(cursor) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| rt.sessions_next.clone())
        else {
            return;
        };
        let cwd = self
            .workspace_root
            .as_ref()
            .map(|root| root.to_string_lossy().into_owned())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|dir| dir.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| ".".to_owned());
        if self.acp_list_sessions(cwd, Some(cursor)) {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Loading more ACP sessions…".to_owned(),
                UiLocale::Zh => "正在加载更多 ACP 会话…".to_owned(),
            });
        }
        self.render_chat_full();
    }

    pub(in crate::host) fn refresh_acp_sessions(&mut self) {
        let cwd = self
            .workspace_root
            .as_ref()
            .map(|root| root.to_string_lossy().into_owned())
            .or_else(|| {
                std::env::current_dir()
                    .ok()
                    .map(|dir| dir.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| ".".to_owned());
        let Some(rt) = self.chat.acp.as_ref() else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "Start an ACP session by sending a message, then refresh sessions.".to_owned()
                }
                UiLocale::Zh => "请先发送一条消息启动 ACP 会话，再刷新会话列表。".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        if !rt.capabilities.list {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "This ACP agent does not support session/list.".to_owned(),
                UiLocale::Zh => "当前 ACP agent 不支持 session/list。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => "Refreshing ACP sessions…".to_owned(),
            UiLocale::Zh => "正在刷新 ACP 会话列表…".to_owned(),
        });
        self.acp_list_sessions(cwd, None);
        self.render_chat_full();
    }

    /// Opens Winc's picker for choosing the ACP preset of the current conversation.
    pub(super) fn open_acp_agent_picker(&mut self) {
        let presets: Vec<String> = crate::chat::panel_settings::ACP_AGENT_VALUES
            .iter()
            .map(|preset| (*preset).to_owned())
            .collect();
        let current = self.active_acp_agent();
        let selected = crate::chat::panel_settings::value_index(
            crate::chat::panel_settings::ACP_AGENT_VALUES,
            &current,
        );
        let items: Vec<Value> = presets
            .iter()
            .map(|preset| {
                json!({
                    "label": page::acp_agent_label(preset, self.locale),
                    "detail": format!("ACP: {preset}"),
                })
            })
            .collect();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatPickAcpAgent {
                    presets,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/showPick",
            json!({
                "title": match self.locale {
                    UiLocale::En => "Choose ACP agent",
                    UiLocale::Zh => "选择 ACP Agent",
                },
                "items": items,
                "placeholder": match self.locale {
                    UiLocale::En => "Choose an ACP agent…",
                    UiLocale::Zh => "选择 ACP Agent…",
                },
                "selected": selected
            }),
        );
    }

    pub(in crate::host) fn refresh_acp_option_list(&mut self) {
        if !self.chat.open {
            return;
        }
        let Some(picker) = self.chat.acp_option_picker.as_ref() else {
            return;
        };
        let list = page::acp_option_list_node(picker, self.locale);
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::ACP_OPTION_LIST_ID,
                "node": list
            }),
        );
    }

    /// Opens the searchable picker for a long ACP select config option.
    pub(in crate::host) fn open_acp_option_picker(&mut self, config_id: &str) {
        if self.chat.session.streaming {
            return;
        }
        let Some(option) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| {
                rt.config_options
                    .iter()
                    .find(|option| option.id == config_id)
            })
            .cloned()
        else {
            return;
        };
        if option.options.len() <= 12 {
            return;
        }
        self.chat.acp_option_picker = Some(crate::chat::AcpOptionPickerState {
            option,
            query: String::new(),
        });
        self.chat.acp_session_picker = None;
        self.chat.session.show_help = false;
        self.render_chat_full();
    }

    /// Applies a choice from the ACP option picker and closes the popup.
    pub(in crate::host) fn pick_acp_option(&mut self, index: &str) {
        if self.chat.session.streaming {
            return;
        }
        let Ok(index) = index.parse::<usize>() else {
            return;
        };
        let Some(picker) = self.chat.acp_option_picker.clone() else {
            return;
        };
        let Some(choice) = picker.option.options.get(index) else {
            return;
        };
        let config_id = picker.option.id.clone();
        let value = choice.value.clone();
        self.chat.acp_option_picker = None;
        self.acp_set_config_option(config_id, Value::String(value));
        self.render_chat_full();
    }

    pub(in crate::host) fn refresh_acp_session_list(&mut self) {
        if !self.chat.open {
            return;
        }
        let Some(picker) = self.chat.acp_session_picker.as_ref() else {
            return;
        };
        let menu = self.acp_menu_view();
        let list = page::acp_session_list_node(&menu, picker, self.locale);
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::ACP_SESSION_LIST_ID,
                "node": list
            }),
        );
    }

    /// Opens the searchable picker over stored ACP sessions.
    pub(super) fn open_acp_session_picker(&mut self) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return;
        }
        let view = self.acp_menu_view();
        if !view.enabled || (!view.can_load && !view.can_resume) {
            return;
        }
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = Some(crate::chat::AcpSessionPickerState::default());
        self.chat.session.show_help = false;
        self.render_chat_full();
    }

    /// Loads/resumes the session selected from the searchable ACP session picker.
    pub(in crate::host) fn pick_acp_session(&mut self, index: &str) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return;
        }
        let Ok(index) = index.parse::<usize>() else {
            return;
        };
        let Some((id, cwd, load)) = self.chat.acp.as_ref().and_then(|rt| {
            rt.sessions.get(index).map(|session| {
                (
                    session.id.clone(),
                    session.cwd.clone(),
                    rt.capabilities.load && !rt.capabilities.resume,
                )
            })
        }) else {
            return;
        };
        self.apply_acp_session_load(id, cwd, load);
    }
}
