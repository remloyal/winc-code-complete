use super::*;

impl Engine {
    pub(in crate::host) fn acp_menu_view(&self) -> page::AcpMenuView {
        let enabled = self.active_acp_backend();
        let mut view = page::AcpMenuView {
            enabled,
            current_agent: self.active_acp_agent(),
            agent_mode: self.chat.work_mode.is_agent(),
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
                    archived: session.archived,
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
            view.can_options = rt.capabilities.options;
            view.can_archive = rt.capabilities.archive;
            view.can_providers = rt.capabilities.providers;
            view.can_auth_status = rt.capabilities.auth_status;
            view.can_logout = rt.capabilities.auth_logout;
            view.can_quota = rt.capabilities.quota;
            view.showing_archived = self.chat.acp_include_archived_sessions;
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

    pub(in crate::host) fn handle_new_menu(&mut self, index: usize) {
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
                self.open_new_chat_tab(self.chat.work_mode, false);
            }
            page::NewMenuAction::NewAcpChat => {
                if busy {
                    return;
                }
                self.open_new_chat_tab(crate::chat::WorkMode::Agent, false);
            }
            page::NewMenuAction::UseRigAgent => {
                if busy {
                    return;
                }
                self.apply_agent_choice("rig", None);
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
                if busy {
                    return;
                }
                let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
                else {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "No active ACP session to close.".to_owned(),
                        UiLocale::Zh => "当前没有可关闭的 ACP 会话。".to_owned(),
                    });
                    self.render_chat_full();
                    return;
                };
                self.acp_close_session(session_id);
                self.render_chat_full();
            }
            page::NewMenuAction::DeleteAcpSession => {
                if busy {
                    return;
                }
                let Some(session_id) = self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
                else {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "No active ACP session to delete.".to_owned(),
                        UiLocale::Zh => "当前没有可删除的 ACP 会话。".to_owned(),
                    });
                    self.render_chat_full();
                    return;
                };
                self.acp_delete_session(session_id);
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
            page::NewMenuAction::Authenticate => {
                self.start_acp_auth();
            }
            page::NewMenuAction::LoadMoreAcpSessions => {
                self.load_more_acp_sessions();
            }
            page::NewMenuAction::AcpStatus => {
                self.start_acp_status();
            }
            page::NewMenuAction::AcpLogout => {
                self.start_acp_logout();
            }
            page::NewMenuAction::AcpConfigureProvider => {
                if busy {
                    return;
                }
                self.start_acp_configure_provider();
            }
            page::NewMenuAction::AcpDisableProvider => {
                if busy {
                    return;
                }
                self.start_acp_disable_provider();
            }
            page::NewMenuAction::AcpSessionOptions => {
                self.start_acp_session_options();
            }
            page::NewMenuAction::AcpToggleArchivedSessions => {
                if busy {
                    return;
                }
                self.chat.acp_include_archived_sessions =
                    !self.chat.acp_include_archived_sessions;
                self.chat.acp_menu_state = None;
                self.refresh_acp_sessions();
            }
            page::NewMenuAction::AcpArchiveSession => {
                if busy {
                    return;
                }
                self.start_acp_archive_session();
            }
        }
    }

    pub(in crate::host) fn with_preserved_prefs(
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
