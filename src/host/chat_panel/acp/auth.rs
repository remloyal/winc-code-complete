use super::*;

impl Engine {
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
    pub(in crate::host) fn sign_in_acp_method(&mut self, method: crate::acp::AuthMethod) {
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

    pub(in crate::host) fn handle_acp_auth_terminal_open(&mut self, method_id: &str, name: &str, msg: &Value) {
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
}
