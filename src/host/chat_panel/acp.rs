use super::*;

impl Engine {
    pub(super) fn acp_menu_view(&self) -> page::AcpMenuView {
        let enabled = self.active_acp_backend();
        let mut view = page::AcpMenuView {
            enabled,
            current_agent: self.active_acp_agent(),
            agent_mode: self.chat.agent_mode,
            ..Default::default()
        };
        if let Some(rt) = &self.chat.acp {
            view.session_id = rt.session_id.clone();
            view.sessions = rt
                .sessions
                .iter()
                .map(|session| page::AcpSessionView {
                    id: session.id.clone(),
                    title: session.title.clone(),
                    updated: session.updated.clone(),
                    cwd: session.cwd.clone(),
                })
                .collect();
            view.auth_methods = rt
                .auth_methods
                .iter()
                .map(|method| page::AcpAuthMethodView {
                    id: method.id.clone(),
                    name: method.name.clone(),
                    description: method.description.clone(),
                })
                .collect();
            view.can_load = rt.capabilities.load;
            view.can_resume = rt.capabilities.resume;
            view.can_list = rt.capabilities.list;
            view.can_close = rt.capabilities.close;
            view.can_delete = rt.capabilities.delete;
            view.can_fork = rt.capabilities.fork;
            view.sessions_next = rt.sessions_next.clone();
            view.usage = rt.usage.as_ref().map(|usage| {
                let cost = usage.cost.map(|amount| {
                    let abs = amount.abs();
                    let amount = if abs == 0.0 {
                        "0".to_owned()
                    } else if abs < 0.0001 {
                        format!("{amount:.6}")
                            .trim_end_matches('0')
                            .trim_end_matches('.')
                            .to_owned()
                    } else if abs < 1.0 {
                        format!("{amount:.4}")
                            .trim_end_matches('0')
                            .trim_end_matches('.')
                            .to_owned()
                    } else {
                        format!("{amount:.2}")
                            .trim_end_matches('0')
                            .trim_end_matches('.')
                            .to_owned()
                    };
                    match usage.currency.as_deref().filter(|c| !c.trim().is_empty()) {
                        Some(currency) => format!("{amount} {currency}"),
                        None => amount,
                    }
                });
                page::AcpUsageView {
                    used: usage.used,
                    size: usage.size,
                    cost,
                }
            });
        }
        view
    }

    pub(super) fn handle_new_menu(&mut self, index: usize) {
        let view = self.acp_menu_view();
        let items = page::new_menu_items(Some(&view), self.locale);
        let Some(item) = items.get(index) else {
            return;
        };
        let busy = self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some();
        match item.action.clone() {
            page::NewMenuAction::NewChat => {
                if busy {
                    return;
                }
                self.open_new_chat_tab(self.chat.agent_mode, false);
            }
            page::NewMenuAction::NewAcpChat => {
                if busy {
                    return;
                }
                self.open_new_chat_tab(true, false);
            }
            page::NewMenuAction::UseBuiltinAgent => {
                if busy {
                    return;
                }
                self.apply_agent_choice("builtin", None);
            }
            page::NewMenuAction::UseAcpAgent { preset } => {
                if busy {
                    return;
                }
                self.apply_agent_choice("acp", Some(&preset));
            }
            page::NewMenuAction::ChooseAcpAgent => {
                if busy {
                    return;
                }
                self.open_acp_agent_picker();
            }
            page::NewMenuAction::RefreshAcpSessions => {
                self.refresh_acp_sessions();
            }
            page::NewMenuAction::SearchAcpSessions => {
                if busy {
                    return;
                }
                self.open_acp_session_picker();
            }
            page::NewMenuAction::LoadAcpSession { id, cwd, load } => {
                if busy {
                    return;
                }
                self.apply_acp_session_load(id, cwd, load);
            }
            page::NewMenuAction::CloseAcpSession => {
                let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
                else {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "No active ACP session to close.".to_owned(),
                        UiLocale::Zh => "当前没有可关闭的 ACP 会话。".to_owned(),
                    });
                    self.render_chat_full();
                    return;
                };
                if !self.acp_close_session(session_id) {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "This ACP agent does not support session/close.".to_owned(),
                        UiLocale::Zh => "当前 ACP agent 不支持 session/close。".to_owned(),
                    });
                }
                self.render_chat_full();
            }
            page::NewMenuAction::DeleteAcpSession => {
                let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
                else {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "No active ACP session to delete.".to_owned(),
                        UiLocale::Zh => "当前没有可删除的 ACP 会话。".to_owned(),
                    });
                    self.render_chat_full();
                    return;
                };
                if !self.acp_delete_session(session_id) {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => {
                            "This ACP agent does not support session/delete.".to_owned()
                        }
                        UiLocale::Zh => "当前 ACP agent 不支持 session/delete。".to_owned(),
                    });
                }
                self.render_chat_full();
            }
            page::NewMenuAction::ForkAcpSession => {
                if busy {
                    return;
                }
                let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
                else {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "No active ACP session to fork.".to_owned(),
                        UiLocale::Zh => "当前没有可派生的 ACP 会话。".to_owned(),
                    });
                    self.render_chat_full();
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
                if !self.acp_fork_session(session_id, cwd) {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "This ACP agent does not support session/fork.".to_owned(),
                        UiLocale::Zh => "当前 ACP agent 不支持 session/fork。".to_owned(),
                    });
                    self.render_chat_full();
                }
            }
            page::NewMenuAction::Authenticate(_) => {
                self.start_acp_auth();
            }
            page::NewMenuAction::LoadMoreAcpSessions => {
                self.load_more_acp_sessions();
            }
        }
    }

    /// Loads or resumes a session chosen from the stored-session list/picker.
    pub(super) fn apply_acp_session_load(&mut self, id: String, cwd: String, load: bool) {
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.agent_always_allow.clear();
        self.clear_background_terminals();
        self.chat.history_mode = false;
        self.chat.settings_mode = false;
        self.chat.agent_mode = true;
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

    pub(super) fn load_more_acp_sessions(&mut self) {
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

    pub(super) fn refresh_acp_sessions(&mut self) {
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

    pub(super) fn start_acp_auth(&mut self) {
        let Some(rt) = self.chat.acp.as_ref() else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "Start an ACP session by sending a message before signing in.".to_owned()
                }
                UiLocale::Zh => "请先发送一条消息启动 ACP 会话，再登录认证。".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        let methods: Vec<crate::acp::AuthMethod> = rt.auth_methods.clone();
        if methods.is_empty() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "This ACP agent does not advertise sign-in methods.".to_owned(),
                UiLocale::Zh => "当前 ACP agent 没有提供登录认证方式。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        if methods.len() == 1 {
            self.sign_in_acp_method(methods[0].clone());
            return;
        }
        let items: Vec<Value> = methods
            .iter()
            .map(|method| {
                let detail = if !method.description.trim().is_empty() {
                    method.description.clone()
                } else if method.kind.eq_ignore_ascii_case("terminal") {
                    match self.locale {
                        UiLocale::En => "Interactive terminal sign-in".to_owned(),
                        UiLocale::Zh => "在终端中交互登录".to_owned(),
                    }
                } else {
                    format!("ACP auth: {}", method.id)
                };
                json!({ "label": method.name, "detail": detail })
            })
            .collect();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatPickAuthMethod {
                    methods: methods.clone(),
                },
            },
        );
        self.rpc.request(
            id,
            "winc/showPick",
            json!({
                "title": match self.locale {
                    UiLocale::En => "Sign in to ACP agent",
                    UiLocale::Zh => "ACP 登录认证",
                },
                "items": items,
                "placeholder": match self.locale {
                    UiLocale::En => "Choose a sign-in method…",
                    UiLocale::Zh => "选择登录认证方式…",
                },
                "selected": 0
            }),
        );
    }

    /// Runs one ACP sign-in method: `authenticate` for agent methods, or an interactive Winc
    /// terminal for terminal methods.
    pub(super) fn sign_in_acp_method(&mut self, method: crate::acp::AuthMethod) {
        if method.kind.eq_ignore_ascii_case("terminal") {
            self.launch_acp_terminal_auth(&method);
            return;
        }
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Signing in with {}…", method.name),
            UiLocale::Zh => format!("正在通过 {} 登录认证…", method.name),
        });
        self.acp_authenticate(method.id);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(super) fn launch_acp_terminal_auth(&mut self, method: &crate::acp::AuthMethod) {
        let launch = match self
            .active_acp_config()
            .acp_terminal_auth_launch(&method.args, &method.env)
        {
            Ok(launch) => launch,
            Err(err) => {
                log_warn!("acp terminal auth launch failed ({}): {}", method.id, err);
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!(
                        "Could not prepare the terminal sign-in for {}: {err}",
                        method.name
                    ),
                    UiLocale::Zh => format!("无法准备 {} 的终端登录命令：{err}", method.name),
                });
                if self.chat.open {
                    self.render_chat_full();
                }
                return;
            }
        };
        log_debug!(
            "acp terminal auth launch: method={} command={}",
            method.id,
            launch.display
        );
        let env: serde_json::Map<String, Value> = launch
            .env
            .iter()
            .map(|(key, value)| (key.clone(), json!(value)))
            .collect();
        let title = match self.locale {
            UiLocale::En => format!("ACP sign-in: {}", method.name),
            UiLocale::Zh => format!("ACP 登录：{}", method.name),
        };
        let mut params = json!({
            "argv": launch.argv,
            "env": env,
            "title": title,
            "show": true,
            "save": "none"
        });
        if let Some(root) = &self.workspace_root {
            params["cwd"] = json!({ "path": root.to_string_lossy().replace('\\', "/") });
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AcpAuthTerminalOpen {
                    method_id: method.id.clone(),
                    name: method.name.clone(),
                },
            },
        );
        self.rpc.request(id, "winc/openTerminal", params);
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Opening a terminal to sign in with {}…", method.name),
            UiLocale::Zh => format!("正在打开终端通过 {} 登录…", method.name),
        });
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(super) fn handle_acp_auth_terminal_open(&mut self, method_id: &str, name: &str, msg: &Value) {
        if let Some(terminal_id) = msg.pointer("/result/id").and_then(Value::as_u64) {
            log_debug!(
                "acp terminal auth opened: method={} terminal={}",
                method_id,
                terminal_id
            );
            self.chat.acp_auth_terminal = Some(terminal_id);
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "Opened terminal #{terminal_id} to sign in with {name}. Complete sign-in there; the waiting prompt will retry automatically."
                ),
                UiLocale::Zh => format!(
                    "已打开终端 #{terminal_id} 通过 {name} 登录。请在终端完成登录，等待中的消息会自动重试。"
                ),
            });
        } else {
            let detail = msg
                .get("error")
                .and_then(|err| err.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("openTerminal failed");
            log_warn!("acp terminal auth open failed ({}): {}", method_id, detail);
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    format!("Could not open a terminal to sign in with {name}: {detail}")
                }
                UiLocale::Zh => format!("无法打开终端通过 {name} 登录：{detail}"),
            });
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(super) fn refresh_acp_option_list(&mut self) {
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
    pub(super) fn open_acp_option_picker(&mut self, config_id: &str) {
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
    pub(super) fn pick_acp_option(&mut self, index: &str) {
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

    pub(super) fn refresh_acp_session_list(&mut self) {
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
    pub(super) fn pick_acp_session(&mut self, index: &str) {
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
                    rt.capabilities.load,
                )
            })
        }) else {
            return;
        };
        self.apply_acp_session_load(id, cwd, load);
    }

    pub(super) fn with_preserved_prefs(
        &self,
        mut overrides: crate::chat::panel_settings::SavedPanelSettings,
    ) -> crate::chat::panel_settings::SavedPanelSettings {
        overrides.mcp_disabled =
            (!self.chat.mcp_disabled.is_empty()).then(|| self.chat.mcp_disabled.clone());
        overrides.acp_prefs = self
            .panel_settings
            .as_ref()
            .and_then(|saved| saved.acp_prefs.clone());
        overrides
    }

    pub(in crate::host) fn acp_prefs_for_active_agent(&self) -> Vec<(String, String)> {
        let agent = self.active_acp_agent();
        self.panel_settings
            .as_ref()
            .and_then(|saved| saved.acp_prefs.as_ref())
            .and_then(|prefs| prefs.get(&agent))
            .map(|options| {
                options
                    .iter()
                    .map(|(id, value)| (id.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(in crate::host) fn remember_acp_option(&mut self, id: &str, value: &str) {
        let agent = self.active_acp_agent();
        let mut saved = self.panel_settings.clone().unwrap_or_default();
        let prefs = saved.acp_prefs.get_or_insert_with(std::collections::BTreeMap::new);
        prefs
            .entry(agent)
            .or_default()
            .insert(id.to_owned(), value.to_owned());
        match saved.save() {
            Ok(()) => self.panel_settings = Some(saved),
            Err(err) => crate::log_warn!("could not save ACP option preference: {}", err),
        }
    }
}
