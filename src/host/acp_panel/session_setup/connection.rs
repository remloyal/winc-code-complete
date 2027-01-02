use super::*;

/// Creates a session on an initialized connection and optionally sends a prompt.
#[allow(clippy::too_many_arguments)]
fn acp_session_and_prompt(
    conn: Arc<Connection>,
    worker_tx: tokio::sync::mpsc::UnboundedSender<WorkerEvent>,
    tab_id: u64,
    seq: u64,
    cwd: String,
    mcp_servers: Vec<Value>,
    additional_directories: Vec<String>,
    blocks: Option<Vec<Value>>,
    capabilities: crate::acp::Capabilities,
    auth_methods: Vec<crate::acp::AuthMethod>,
    resume: Option<crate::chat::AcpResumeCandidate>,
    prefs: Vec<(String, String)>,
    system_prompt: (String, String),
) {
    let auth_methods = if auth_methods.is_empty() {
        resume
            .as_ref()
            .map(|candidate| candidate.auth_methods.clone())
            .unwrap_or_default()
    } else {
        auth_methods
    };
    let additional_directories = if capabilities.additional_directories {
        additional_directories
    } else {
        Vec::new()
    };
    let mcp_servers = filter_acp_mcp_servers(mcp_servers, &capabilities);
    let started = (|| -> Result<String, AcpError> {
        let mut resumed = None;
        if capabilities.resume {
            if let Some(candidate) = resume
                .as_ref()
                .filter(|candidate| !candidate.session_id.trim().is_empty())
            {
                if acp_session_status_unavailable(&conn, &candidate.session_id, &capabilities) {
                    log_debug!(
                        "acp session/status reports stored session {} unavailable; starting a new session",
                        candidate.session_id
                    );
                } else {
                    crate::log_debug!(
                        "acp session/resume start session={} cwd={}",
                        candidate.session_id,
                        cwd
                    );
                    match request_session_with_mcp_fallback(
                        &conn,
                        "session/resume",
                        |servers| {
                            crate::acp::with_system_prompt(
                                crate::acp::session_resume_params_with_dirs(
                                    &candidate.session_id,
                                    &cwd,
                                    servers,
                                    &additional_directories,
                                ),
                                &capabilities,
                                &system_prompt.0,
                                &system_prompt.1,
                            )
                        },
                        &mcp_servers,
                        acp_setup_timeout(),
                    ) {
                        Ok(value) => {
                            let session_id = value
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|id| !id.is_empty())
                                .map(str::to_owned)
                                .unwrap_or_else(|| candidate.session_id.clone());
                            let modes = crate::acp::session_modes(&value["modes"])
                                .or_else(|| candidate.modes.clone());
                            let mut config_options =
                                crate::acp::config_options(&value["configOptions"]);
                            if config_options.is_empty() {
                                config_options = candidate.config_options.clone();
                            }
                            crate::log_debug!(
                                "acp session/resume ok session={} modes={} configs={}",
                                session_id,
                                modes.as_ref().map_or(0, |m| m.available_modes.len()),
                                config_options.len()
                            );
                            resumed = Some((session_id, modes, config_options));
                        }
                        Err(err) if err.code == crate::acp::TIMEOUT => return Err(err),
                        Err(err) => {
                            log_warn!(
                                "acp session/resume failed ({}): {}",
                                err.code,
                                err.message
                            );
                        }
                    }
                }
            }
        }
        let (session_id, modes, mut config_options) = if let Some(resumed) = resumed {
            resumed
        } else {
            crate::log_debug!(
                "acp session/new start cwd={} mcp_servers={}",
                cwd,
                mcp_servers.len()
            );
            let session = request_session_with_mcp_fallback(
                &conn,
                "session/new",
                |servers| {
                    crate::acp::with_system_prompt(
                        crate::acp::session_new_params_with_dirs(
                            &cwd,
                            servers,
                            &additional_directories,
                        ),
                        &capabilities,
                        &system_prompt.0,
                        &system_prompt.1,
                    )
                },
                &mcp_servers,
                acp_setup_timeout(),
            )?;
            let session_id = session
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| AcpError::new(INTERNAL, "session/new did not return a sessionId"))?;
            let modes = crate::acp::session_modes(&session["modes"]);
            let config_options = crate::acp::config_options(&session["configOptions"]);
            crate::log_debug!(
                "acp session/new ok session={} modes={} configs={}",
                session_id,
                modes.as_ref().map_or(0, |m| m.available_modes.len()),
                config_options.len()
            );
            (session_id, modes, config_options)
        };
        apply_remembered_acp_options(&conn, &session_id, &mut config_options, &prefs);
        let _ = worker_tx.send(WorkerEvent::Acp {
            tab_id,
            event: AcpEvent::SessionReady {
                seq,
                session_id: session_id.clone(),
                capabilities: capabilities.clone(),
                auth_methods,
                modes,
                config_options,
            },
        });
        Ok(session_id)
    })();
    match started {
        Ok(session_id) => {
            if let Some(blocks) = blocks {
                let blocks = filter_acp_prompt_blocks(blocks, &capabilities);
                let result = conn.request(
                    "session/prompt",
                    json!({ "sessionId": session_id, "prompt": blocks }),
                );
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id,
                    event: AcpEvent::PromptDone { seq, result },
                });
            }
        }
        Err(err) => {
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::PromptDone {
                    seq,
                    result: Err(err),
                },
            });
        }
    }
}

impl Engine {
    /// Configured ACP system prompt `(text, mode)` for new/resumed/loaded/forked sessions.
    pub(in crate::host) fn acp_system_prompt_settings(&self) -> (String, String) {
        let config = self.active_acp_config();
        (config.acp_system_prompt, config.acp_system_prompt_mode)
    }

    /// Starts the ACP connection / session setup and optionally sends the first prompt.
    pub(in crate::host) fn spawn_acp_session_setup(&mut self, seq: u64, blocks: Option<Vec<Value>>) -> bool {
        let is_prompt = blocks.is_some();
        let prefs = self.acp_prefs_for_active_agent();
        let acp_config = self.active_acp_config();
        let system_prompt = (
            acp_config.acp_system_prompt.clone(),
            acp_config.acp_system_prompt_mode.clone(),
        );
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
        let additional_directories = self.acp_additional_directories();
        if self.chat.acp.is_none() {
            let Some(command) = acp_config.acp_command_line() else {
                let message = self.acp_text(
                    "ACP agent command is not configured (set acpAgent or acpCommand in plugin settings).",
                    "未配置 ACP agent 命令（请在插件设置中选择 acpAgent 或填写 acpCommand）。",
                );
                self.acp_setup_failed(is_prompt, message);
                return false;
            };
            let launch_line = acp_config.acp_launch_line(&command);
            let launch = if let Some(line) = &launch_line {
                launch_for_shell_line(line)
            } else {
                match launch_for_command(&command) {
                    Ok(launch) => launch,
                    Err(err) => {
                        let message = match self.locale {
                            UiLocale::En => format!("Invalid ACP agent command: {err}"),
                            UiLocale::Zh => format!("ACP agent 命令无效：{err}"),
                        };
                        self.acp_setup_failed(is_prompt, message);
                        return false;
                    }
                }
            };
            let mut launch = launch;
            launch.env.extend(acp_config.acp_environment());
            if launch_line.is_none() {
                if let Some(missing) = missing_command_program(
                    &command,
                    std::env::var_os("PATH").as_deref(),
                ) {
                    log_warn!(
                        "acp executable not found on PATH: {missing} ({})",
                        acp_config.acp_agent
                    );
                    let message = acp_missing_executable_message(
                        self.locale,
                        &missing,
                        &command,
                        &acp_config.acp_agent,
                    );
                    self.acp_setup_failed(is_prompt, message);
                    return false;
                }
            }
            let display_line = launch_line.unwrap_or_else(|| command.clone());
            let (command, launch, display_line) = (command, launch, display_line);
            let mcp_servers = self.acp_workspace_mcp_servers();
            let mcp_servers_acp = self.acp_workspace_mcp_servers_with_acp();
            let resume_candidate = self
                .chat
                .acp_resume_candidate
                .take()
                .or_else(|| self.stored_resume_candidate());
            log_debug!(
                "acp launch: preset={} command={} launch={} cwd={} env={:?}",
                acp_config.acp_agent,
                command,
                display_line,
                cwd,
                launch.env
            );
            let tab_id = self.active_tab_id;
            let worker_tx = self.worker_tx.clone();
            self.chat.next_acp_conn_id = self.chat.next_acp_conn_id.wrapping_add(1);
            let conn_id = self.chat.next_acp_conn_id;
            let conn = match Connection::spawn(&launch, &cwd, move |incoming| {
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id,
                    event: AcpEvent::Incoming { conn_id, incoming },
                });
            }) {
                Ok(conn) => conn,
                Err(err) => {
                    log_warn!("acp spawn failed: {}", err);
                    let message = if err.kind() == std::io::ErrorKind::NotFound {
                        format!(
                            "{}\n({err})",
                            acp_missing_executable_message(
                                self.locale,
                                &launch.program,
                                &display_line,
                                &acp_config.acp_agent,
                            )
                        )
                    } else {
                        match self.locale {
                            UiLocale::En => {
                                format!("Could not start ACP agent `{display_line}`: {err}")
                            }
                            UiLocale::Zh => format!("无法启动 ACP agent `{display_line}`：{err}"),
                        }
                    };
                    self.acp_setup_failed(is_prompt, message);
                    return false;
                }
            };
            log_debug!("acp connection ready: conn_id={}", conn_id);
            self.chat.acp = Some(AcpRuntime {
                conn: conn.clone(),
                conn_id,
                session_id: None,
                capabilities: crate::acp::Capabilities::default(),
                auth_methods: Vec::new(),
                modes: None,
                config_options: Vec::new(),
                commands: Vec::new(),
                thought: String::new(),
                usage: None,
                sessions: Vec::new(),
                sessions_next: None,
                reopen_backup: None,
            });
            page::set_acp_view(None);
            let worker_tx = self.worker_tx.clone();
            let thread_conn = conn.clone();
            let thread_tab_id = tab_id;
            let thread_cwd = cwd.clone();
            let thread_mcp = mcp_servers;
            let thread_mcp_acp = mcp_servers_acp;
            let thread_additional = additional_directories.clone();
            let thread_system_prompt = system_prompt.clone();
            std::thread::spawn(move || {
                log_debug!("acp initialize start seq={}", seq);
                let init = match thread_conn.request_timeout(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {
                            "fs": { "readTextFile": true, "writeTextFile": true },
                            "terminal": true,
                            "auth": { "terminal": true },
                            "plan": {},
                            "subagents": {},
                            "session": {
                                "notices": {},
                                "compaction": {},
                                "configOptions": { "boolean": {} }
                            }
                        },
                        "clientInfo": {
                            "name": "winc-complete",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }),
                    acp_setup_timeout(),
                ) {
                    Ok(init) => init,
                    Err(err) => {
                        log_warn!("acp initialize failed ({}): {}", err.code, err.message);
                        let _ = worker_tx.send(WorkerEvent::Acp {
                            tab_id: thread_tab_id,
                            event: AcpEvent::PromptDone {
                                seq,
                                result: Err(err),
                            },
                        });
                        return;
                    }
                };
                if let Err(message) = validate_initialize_protocol(&init) {
                    log_warn!("acp initialize rejected: {}", message);
                    let _ = worker_tx.send(WorkerEvent::Acp {
                        tab_id: thread_tab_id,
                        event: AcpEvent::PromptDone {
                            seq,
                            result: Err(AcpError::new(INTERNAL, message)),
                        },
                    });
                    return;
                }
                log_debug!("acp initialize ok: {}", init);
                let capabilities = crate::acp::capabilities(&init);
                let auth_methods = crate::acp::auth_methods(&init["authMethods"]);
                let _ = worker_tx.send(WorkerEvent::Acp {
                    tab_id: thread_tab_id,
                    event: AcpEvent::Initialized {
                        seq,
                        capabilities: capabilities.clone(),
                        auth_methods: auth_methods.clone(),
                    },
                });
                let thread_mcp = if capabilities.mcp_acp {
                    thread_mcp_acp
                } else {
                    thread_mcp
                };
                let mut resume_candidate = resume_candidate;
                if !capabilities.resume && capabilities.load {
                    if let Some(candidate) = resume_candidate
                        .as_ref()
                        .filter(|candidate| !candidate.session_id.trim().is_empty())
                    {
                        if acp_session_status_unavailable(
                            &thread_conn,
                            &candidate.session_id,
                            &capabilities,
                        ) {
                            log_debug!(
                                "acp session/status reports stored session {} unavailable; starting a new session",
                                candidate.session_id
                            );
                            resume_candidate = None;
                        } else {
                            log_debug!(
                                "acp deferred session/load start session={}",
                                candidate.session_id
                            );
                            let _ = worker_tx.send(WorkerEvent::Acp {
                                tab_id: thread_tab_id,
                                event: AcpEvent::DeferredLoad {
                                    seq,
                                    session_id: candidate.session_id.clone(),
                                    cwd: thread_cwd.clone(),
                                },
                            });
                            return;
                        }
                    }
                }
                acp_session_and_prompt(
                    thread_conn,
                    worker_tx,
                    thread_tab_id,
                    seq,
                    thread_cwd,
                    thread_mcp,
                    thread_additional,
                    blocks,
                    capabilities,
                    auth_methods,
                    resume_candidate,
                    prefs.clone(),
                    thread_system_prompt,
                );
            });
        } else {
            let Some((conn, capabilities, auth_methods)) = self.chat.acp.as_ref().map(|rt| {
                (
                    rt.conn.clone(),
                    rt.capabilities.clone(),
                    rt.auth_methods.clone(),
                )
            }) else {
                return false;
            };
            let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
            if let Some(rt) = self.chat.acp.as_mut() {
                rt.thought.clear();
            }
            self.sync_acp_view();
            log_debug!(
                "acp reuse connection: conn_id={} seq={} session={:?}",
                self.chat
                    .acp
                    .as_ref()
                    .map(|rt| rt.conn_id)
                    .unwrap_or_default(),
                seq,
                self.chat.acp.as_ref().and_then(|rt| rt.session_id.clone())
            );
            let worker_tx = self.worker_tx.clone();
            let tab_id = self.active_tab_id;
            let resume = self
                .chat
                .acp_resume_candidate
                .take()
                .or_else(|| self.stored_resume_candidate());
            if !capabilities.resume && capabilities.load {
                if let Some(candidate) = resume
                    .as_ref()
                    .filter(|candidate| !candidate.session_id.trim().is_empty())
                {
                    log_debug!(
                        "acp deferred session/load start session={} (reused connection)",
                        candidate.session_id
                    );
                    self.chat.acp_prewarm_seq = Some(seq);
                    let _ = self.worker_tx.send(WorkerEvent::Acp {
                        tab_id,
                        event: AcpEvent::DeferredLoad {
                            seq,
                            session_id: candidate.session_id.clone(),
                            cwd,
                        },
                    });
                    return true;
                }
            }
            std::thread::spawn(move || {
                acp_session_and_prompt(
                    conn,
                    worker_tx,
                    tab_id,
                    seq,
                    cwd,
                    mcp_servers,
                    additional_directories,
                    blocks,
                    capabilities,
                    auth_methods,
                    resume,
                    prefs,
                    system_prompt,
                );
            });
        }
        self.chat.session.notice =
            Some(self.acp_text("Connecting to the ACP agent…", "正在连接 ACP agent…"));
        self.render_chat_full();
        true
    }
}
