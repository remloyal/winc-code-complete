use super::*;

impl Engine {
    pub(super) fn acp_ext_text(&self, en: &str, zh: &str) -> String {
        match self.locale {
            UiLocale::En => en.to_owned(),
            UiLocale::Zh => zh.to_owned(),
        }
    }

    pub(super) fn acp_ext_render(&mut self) {
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(super) fn acp_ext_notice(&mut self, en: &str, zh: &str) {
        let message = self.acp_ext_text(en, zh);
        self.chat.session.notice = Some(message);
        self.acp_ext_render();
    }

    pub(super) fn acp_ext_notice_value(&mut self, message: String) {
        self.chat.session.notice = Some(acp_clip_notice(message));
        self.acp_ext_render();
    }

    pub(super) fn acp_ext_error(&self, action: &str, err: &crate::acp::AcpError) -> String {
        match self.locale {
            UiLocale::En => format!("ACP {action} failed ({}): {}", err.code, err.message),
            UiLocale::Zh => format!("ACP {action} 失败（{}）：{}", err.code, err.message),
        }
    }

    pub(super) fn acp_ext_notice_error(&mut self, action: &str, err: &crate::acp::AcpError) {
        let text = self.acp_ext_error(action, err);
        self.acp_ext_notice_value(text);
    }

    pub(in crate::host) fn acp_extended_event(&mut self, event: crate::acp::AcpEvent) {
        match event {
            crate::acp::AcpEvent::StatusDone {
                auth,
                quota,
                providers,
            } => self.acp_status_done(auth, quota, providers),
            crate::acp::AcpEvent::ProvidersListed { purpose, result } => {
                self.acp_providers_listed(purpose, result);
            }
            crate::acp::AcpEvent::ProviderChanged {
                action,
                provider_id,
                result,
            } => self.acp_provider_changed(action, provider_id, result),
            crate::acp::AcpEvent::LogoutDone { result } => self.acp_logout_done(result),
            crate::acp::AcpEvent::SessionOptionsDone { result } => {
                self.acp_session_options_done(result);
            }
            crate::acp::AcpEvent::ArchiveDone {
                session_id,
                result,
            } => self.acp_archive_done(session_id, result),
            crate::acp::AcpEvent::UnarchiveDone {
                session_id,
                cwd,
                load,
                result,
            } => self.acp_unarchive_done(session_id, cwd, load, result),
            _ => {}
        }
    }

    pub(super) fn start_acp_status(&mut self) {
        let Some((conn, capabilities)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.capabilities.clone()))
        else {
            self.acp_ext_notice(
                "Start an ACP session first to check ACP status.",
                "请先启动 ACP 会话，再查看 ACP 状态。",
            );
            return;
        };
        if !(capabilities.auth_status || capabilities.quota || capabilities.providers) {
            self.acp_ext_notice(
                "The ACP agent does not provide auth, quota or provider status.",
                "当前 ACP Agent 不支持认证、配额或 Provider 状态。",
            );
            return;
        }
        self.chat.session.notice =
            Some(self.acp_ext_text("Checking ACP status…", "正在获取 ACP 状态…"));
        self.acp_ext_render();
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let query = |supported: bool, method: &str| {
                supported.then(|| conn.request_timeout(method, json!({}), ACP_EXTENDED_TIMEOUT))
            };
            let auth = query(capabilities.auth_status, "auth/status");
            let quota = query(capabilities.quota, "quota/status");
            let providers = query(capabilities.providers, "providers/list");
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: crate::acp::AcpEvent::StatusDone {
                    auth,
                    quota,
                    providers,
                },
            });
        });
    }

    fn acp_provider_summary(&self, providers: &[crate::acp::ProviderInfo]) -> String {
        if providers.is_empty() {
            return self.acp_ext_text("none configured", "未配置");
        }
        let parts: Vec<String> = providers
            .iter()
            .map(|provider| {
                let state = match (provider.is_enabled(), provider.required) {
                    (true, true) => self.acp_ext_text("enabled, required", "已启用，必需"),
                    (true, false) => self.acp_ext_text("enabled, optional", "已启用，可选"),
                    (false, true) => self.acp_ext_text("disabled, required", "已禁用，必需"),
                    (false, false) => self.acp_ext_text("disabled, optional", "已禁用，可选"),
                };
                format!("{} ({state})", provider.provider_id)
            })
            .collect();
        match self.locale {
            UiLocale::En => format!("{} provider(s): {}", providers.len(), parts.join(", ")),
            UiLocale::Zh => format!("{} 个 Provider：{}", providers.len(), parts.join("，")),
        }
    }

    fn acp_status_done(
        &mut self,
        auth: Option<Result<Value, crate::acp::AcpError>>,
        quota: Option<Result<Value, crate::acp::AcpError>>,
        providers: Option<Result<Value, crate::acp::AcpError>>,
    ) {
        let mut lines = vec![self.acp_ext_text("ACP status", "ACP 状态")];
        let sep = match self.locale {
            UiLocale::En => ": ",
            UiLocale::Zh => "：",
        };
        let auth_label = self.acp_ext_text("Auth", "认证");
        if let Some(result) = auth {
            match result {
                Ok(value) => {
                    log_debug!("acp auth/status ok");
                    let text = crate::acp::auth_status_text(&value);
                    self.chat.acp_auth_status_text = Some(text.clone());
                    lines.push(format!("{auth_label}{sep}{text}"));
                }
                Err(err) => {
                    log_debug!("acp auth/status failed ({}): {}", err.code, err.message);
                    let text = self.acp_ext_error("auth/status", &err);
                    lines.push(format!("{auth_label}{sep}{text}"));
                }
            }
        }
        let quota_label = self.acp_ext_text("Quota", "配额");
        if let Some(result) = quota {
            match result {
                Ok(value) => {
                    log_debug!("acp quota/status ok");
                    let mut text = crate::acp::quota_status_text(&value);
                    if text.trim().is_empty() {
                        text = self.acp_ext_text("none", "无");
                    }
                    self.chat.acp_quota_status_text = Some(text.clone());
                    lines.push(format!("{quota_label}{sep}{text}"));
                }
                Err(err) => {
                    log_debug!("acp quota/status failed ({}): {}", err.code, err.message);
                    let text = self.acp_ext_error("quota/status", &err);
                    lines.push(format!("{quota_label}{sep}{text}"));
                }
            }
        }
        let providers_label = self.acp_ext_text("Providers", "Provider");
        if let Some(result) = providers {
            match result {
                Ok(value) => {
                    log_debug!("acp providers/list ok");
                    let list = crate::acp::providers(&value);
                    let summary = self.acp_provider_summary(&list);
                    self.chat.acp_providers_json = Some(value);
                    lines.push(format!("{providers_label}{sep}{summary}"));
                }
                Err(err) => {
                    log_debug!("acp providers/list failed ({}): {}", err.code, err.message);
                    let text = self.acp_ext_error("providers/list", &err);
                    lines.push(format!("{providers_label}{sep}{text}"));
                }
            }
        }
        if lines.len() == 1 {
            lines.push(self.acp_ext_text("No status data.", "没有状态信息。"));
        }
        self.acp_ext_notice_value(lines.join("\n"));
    }

    pub(super) fn start_acp_logout(&mut self) {
        let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) else {
            self.acp_ext_notice(
                "Start an ACP session first before signing out.",
                "请先启动 ACP 会话再退出登录。",
            );
            return;
        };
        if !self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.capabilities.auth_logout)
        {
            self.acp_ext_notice(
                "This ACP agent does not support signing out.",
                "当前 ACP Agent 不支持退出登录。",
            );
            return;
        }
        self.chat.session.notice =
            Some(self.acp_ext_text("Signing out of ACP agent…", "正在退出 ACP 登录…"));
        self.acp_ext_render();
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let result = conn.request_timeout("logout", json!({}), ACP_EXTENDED_TIMEOUT);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: crate::acp::AcpEvent::LogoutDone { result },
            });
        });
    }

    fn acp_logout_done(&mut self, result: Result<Value, crate::acp::AcpError>) {
        match result {
            Ok(_) => {
                log_debug!("acp logout ok");
                self.acp_clear_current_session();
                self.chat.acp_queue.clear();
                self.chat.acp_send_after_stop = None;
                self.chat.acp_auth_status_text = None;
                self.chat.acp_quota_status_text = None;
                self.chat.acp_menu_state = None;
                self.chat.session.notice =
                    Some(self.acp_ext_text("Signed out of ACP agent.", "已退出 ACP 登录。"));
            }
            Err(err) => {
                log_debug!("acp logout failed ({}): {}", err.code, err.message);
                let text = self.acp_ext_error("logout", &err);
                self.chat.session.notice = Some(text);
            }
        }
        self.sync_acp_view();
        self.acp_ext_render();
    }

    pub(super) fn start_acp_session_options(&mut self) {
        let Some((conn, capabilities, session_id)) = self.chat.acp.as_ref().map(|rt| {
            (rt.conn.clone(), rt.capabilities.clone(), rt.session_id.clone())
        }) else {
            self.acp_ext_notice(
                "Start an ACP session first to inspect session options.",
                "请先启动 ACP 会话，再查看会话选项。",
            );
            return;
        };
        if !capabilities.options {
            self.acp_ext_notice(
                "This ACP agent does not support session/options.",
                "当前 ACP Agent 不支持 session/options。",
            );
            return;
        }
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
        let additional = if capabilities.additional_directories {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let session_id = session_id
            .filter(|id| !id.trim().is_empty())
            .filter(|_| capabilities.resume || capabilities.load || capabilities.fork);
        let params =
            crate::acp::session_options_params(&cwd, &additional, session_id.as_deref());
        self.chat.session.notice = Some(self.acp_ext_text(
            "Loading ACP session options…",
            "正在获取 ACP 会话选项…",
        ));
        self.acp_ext_render();
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let result = conn.request_timeout("session/options", params, ACP_EXTENDED_TIMEOUT);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: crate::acp::AcpEvent::SessionOptionsDone { result },
            });
        });
    }

    fn acp_session_options_text(&self, options: &crate::acp::SessionOptions) -> String {
        let mut lines = vec![self.acp_ext_text("ACP session options", "ACP 会话选项")];
        let sep = match self.locale {
            UiLocale::En => ": ",
            UiLocale::Zh => "：",
        };
        if let Some(modes) = &options.modes {
            let parts: Vec<String> = modes
                .available_modes
                .iter()
                .map(|mode| {
                    let name = mode.name.trim();
                    let name = if name.is_empty() {
                        mode.id.as_str()
                    } else {
                        name
                    };
                    if mode.id == modes.current_mode_id {
                        match self.locale {
                            UiLocale::En => format!("{} ({name}, current)", mode.id),
                            UiLocale::Zh => format!("{}（{name}，当前）", mode.id),
                        }
                    } else {
                        format!("{} ({name})", mode.id)
                    }
                })
                .collect();
            lines.push(format!(
                "{}{sep}{}",
                self.acp_ext_text("Modes", "模式"),
                parts.join(", ")
            ));
        }
        if !options.config_options.is_empty() {
            lines.push(self.acp_ext_text("Config options", "配置选项"));
            for option in &options.config_options {
                let name = option.name.trim();
                let name = if name.is_empty() {
                    option.id.as_str()
                } else {
                    name
                };
                let line = match option.kind {
                    crate::acp::ConfigOptionKind::Boolean => {
                        format!("{name}{sep}{}", option.boolean_value)
                    }
                    crate::acp::ConfigOptionKind::Select => {
                        let current = option
                            .options
                            .iter()
                            .find(|value| value.value == option.current_value)
                            .map(|value| {
                                let label = value.name.trim();
                                if label.is_empty() {
                                    value.value.as_str()
                                } else {
                                    label
                                }
                            })
                            .unwrap_or(option.current_value.trim());
                        let mut choices: Vec<&str> = option
                            .options
                            .iter()
                            .map(|value| {
                                let label = value.name.trim();
                                if label.is_empty() {
                                    value.value.as_str()
                                } else {
                                    label
                                }
                            })
                            .collect();
                        let truncated = choices.len() > 8;
                        if truncated {
                            choices.truncate(8);
                        }
                        let mut choices_text = choices.join(", ");
                        if truncated {
                            choices_text.push('…');
                        }
                        format!("{name}{sep}{current} ({choices_text})")
                    }
                };
                lines.push(format!("- {line}"));
            }
        }
        if lines.len() == 1 {
            lines.push(self.acp_ext_text(
                "No session options reported.",
                "未返回会话选项。",
            ));
        }
        lines.join("\n")
    }

    fn acp_session_options_done(&mut self, result: Result<Value, crate::acp::AcpError>) {
        match result {
            Ok(value) => {
                log_debug!("acp session/options ok");
                let options = crate::acp::session_options(&value);
                let text = self.acp_session_options_text(&options);
                self.chat.session.notice = Some(acp_clip_notice(text));
            }
            Err(err) => {
                log_debug!("acp session/options failed ({}): {}", err.code, err.message);
                let text = self.acp_ext_error("session/options", &err);
                self.chat.session.notice = Some(text);
            }
        }
        self.acp_ext_render();
    }

    pub(super) fn start_acp_archive_session(&mut self) {
        let Some((conn, session_id)) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| Some((rt.conn.clone(), rt.session_id.clone()?)))
        else {
            self.acp_ext_notice(
                "No active ACP session to archive.",
                "当前没有可归档的 ACP 会话。",
            );
            return;
        };
        if !self
            .chat
            .acp
            .as_ref()
            .is_some_and(|rt| rt.capabilities.archive)
        {
            self.acp_ext_notice(
                "This ACP agent does not support session/archive.",
                "当前 ACP Agent 不支持 session/archive。",
            );
            return;
        }
        self.chat.session.notice =
            Some(self.acp_ext_text("Archiving ACP session…", "正在归档 ACP 会话…"));
        self.acp_ext_render();
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let sid = session_id.clone();
        std::thread::spawn(move || {
            let result = conn.request_timeout(
                "session/archive",
                crate::acp::session_id_params(&sid),
                ACP_EXTENDED_TIMEOUT,
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: crate::acp::AcpEvent::ArchiveDone {
                    session_id: sid,
                    result,
                },
            });
        });
    }

    fn acp_archive_done(
        &mut self,
        session_id: String,
        result: Result<Value, crate::acp::AcpError>,
    ) {
        match result {
            Ok(_) => {
                log_debug!("acp session/archive ok session={}", session_id);
                self.acp_clear_current_session();
                self.chat.acp_queue.clear();
                self.chat.acp_send_after_stop = None;
                self.chat.session.notice =
                    Some(self.acp_ext_text("Archived ACP session.", "已归档 ACP 会话。"));
                self.acp_refresh_sessions_quiet();
            }
            Err(err) => {
                log_debug!("acp session/archive failed ({}): {}", err.code, err.message);
                let text = self.acp_ext_error("session/archive", &err);
                self.chat.session.notice = Some(text);
            }
        }
        self.sync_acp_view();
        self.acp_ext_render();
    }

    fn acp_unarchive_done(
        &mut self,
        session_id: String,
        cwd: String,
        load: bool,
        result: Result<Value, crate::acp::AcpError>,
    ) {
        match result {
            Ok(_) => {
                log_debug!("acp session/unarchive ok session={}", session_id);
                if let Some(rt) = self.chat.acp.as_mut() {
                    if let Some(entry) = rt
                        .sessions
                        .iter_mut()
                        .find(|entry| entry.id == session_id)
                    {
                        entry.archived = false;
                    }
                }
                self.apply_acp_session_load_ready(session_id, cwd, load);
            }
            Err(err) => {
                log_debug!(
                    "acp session/unarchive failed for {} ({}): {}",
                    session_id,
                    err.code,
                    err.message
                );
                let detail = match self.locale {
                    UiLocale::En => format!(
                        "Could not unarchive ACP session {session_id}: {} (code {})",
                        err.message, err.code
                    ),
                    UiLocale::Zh => format!(
                        "无法取消归档 ACP 会话 {session_id}：{}（错误码 {}）",
                        err.message, err.code
                    ),
                };
                self.chat.session.notice = Some(detail);
                self.acp_ext_render();
            }
        }
    }
}
