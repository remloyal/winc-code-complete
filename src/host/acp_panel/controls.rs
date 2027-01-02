use std::thread;

use serde_json::Value;

use crate::acp::{AcpError, AcpEvent};
use crate::autocomplete::WorkerEvent;
use crate::log_debug;

use super::session_setup::{acp_session_status_unavailable, ACP_SESSION_NOT_FOUND_CODE};
use super::Engine;

fn select_index(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .map(|n| n as usize)
        .or_else(|| value.as_f64().filter(|n| *n >= 0.0).map(|n| n as usize))
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
}

impl Engine {
    /// Applies `winc/change` on the ACP mode / config option selects.
    pub fn acp_handle_change(&mut self, id: &str, value: &Value) -> bool {
        if self.chat.session.streaming {
            return true;
        }
        if id == "acp_mode" {
            let Some(index) = select_index(value) else {
                return true;
            };
            let mode = self
                .chat
                .acp
                .as_ref()
                .and_then(|rt| rt.modes.as_ref())
                .and_then(|modes| modes.available_modes.get(index))
                .map(|mode| mode.id.clone());
            if let Some(mode) = mode {
                self.acp_set_mode(mode);
            }
            return true;
        }
        if let Some(config_id) = id.strip_prefix("acp_config:") {
            let Some(option) = self
                .chat
                .acp
                .as_ref()
                .and_then(|rt| rt.config_options.iter().find(|item| item.id == config_id))
                .cloned()
            else {
                return true;
            };
            match option.kind {
                crate::acp::ConfigOptionKind::Boolean => {
                    if let Some(flag) = value.as_bool() {
                        self.acp_set_config_option(config_id.to_owned(), Value::Bool(flag));
                    }
                }
                crate::acp::ConfigOptionKind::Select => {
                    let Some(index) = select_index(value) else {
                        return true;
                    };
                    if let Some(option) = option.options.get(index) {
                        self.acp_set_config_option(
                            config_id.to_owned(),
                            Value::String(option.value.clone()),
                        );
                    }
                }
            }
            return true;
        }
        false
    }

    /// Sends `session/set_mode`; the state updates when the agent responds.
    pub fn acp_set_mode(&mut self, mode_id: String) -> bool {
        if self.chat.session.streaming {
            return false;
        }
        let Some((conn, session_id)) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| Some((rt.conn.clone(), rt.session_id.clone()?)))
        else {
            return false;
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::SetMode(mode_id.clone());
        thread::spawn(move || {
            let result = crate::acp::session_set_mode(&conn, &session_id, &mode_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Sends `session/set_config_option`; the state updates when the agent responds.
    pub fn acp_set_config_option(&mut self, config_id: String, value: Value) -> bool {
        if self.chat.session.streaming {
            return false;
        }
        self.chat.acp_option_picker = None;
        let Some((conn, session_id)) = self
            .chat
            .acp
            .as_ref()
            .and_then(|rt| Some((rt.conn.clone(), rt.session_id.clone()?)))
        else {
            return false;
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::SetConfig {
            id: config_id.clone(),
            value: value.clone(),
        };
        thread::spawn(move || {
            let result =
                crate::acp::session_set_config_option(&conn, &session_id, &config_id, &value);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls `session/list` when the agent advertises the capability.
    pub fn acp_list_sessions(&mut self, cwd: String, cursor: Option<String>) -> bool {
        self.acp_list_sessions_impl(cwd, cursor, false)
    }

    /// Refreshes the session list without replacing the current notice (used after archiving).
    pub(in crate::host) fn acp_refresh_sessions_quiet(&mut self) -> bool {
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
        self.acp_list_sessions_impl(cwd, None, true)
    }

    fn acp_list_sessions_impl(
        &mut self,
        cwd: String,
        cursor: Option<String>,
        quiet: bool,
    ) -> bool {
        let Some((supported, conn, include_archived)) =
            self.chat.acp.as_ref().map(|rt| {
                (
                    rt.capabilities.list,
                    rt.conn.clone(),
                    rt.capabilities.archive && self.chat.acp_include_archived_sessions,
                )
            })
        else {
            if quiet {
                return false;
            }
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            if quiet {
                return false;
            }
            return self.acp_unavailable(
                "The ACP agent does not support listing sessions.",
                "ACP agent 不支持列出会话。",
            );
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let append = cursor.as_deref().is_some_and(|cursor| !cursor.is_empty());
        thread::spawn(move || {
            let result = crate::acp::session_list_with_archived(
                &conn,
                &cwd,
                cursor.as_deref(),
                include_archived,
            );
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ListDone {
                    result,
                    append,
                    quiet,
                },
            });
        });
        true
    }

    /// Calls `session/load` when the agent advertises the capability.
    pub fn acp_load_session(&mut self, session_id: String, cwd: String) -> bool {
        self.acp_reopen_session(session_id, cwd, true)
    }

    /// Calls `session/resume` when the agent advertises the capability.
    pub fn acp_resume_session(&mut self, session_id: String, cwd: String) -> bool {
        self.acp_reopen_session(session_id, cwd, false)
    }

    fn acp_reopen_session(&mut self, session_id: String, cwd: String, load: bool) -> bool {
        let Some((supported, conn, capabilities, old_session)) = self.chat.acp.as_ref().map(|rt| {
            (
                if load {
                    rt.capabilities.load
                } else {
                    rt.capabilities.resume
                },
                rt.conn.clone(),
                rt.capabilities.clone(),
                rt.session_id
                    .clone()
                    .filter(|old| !old.is_empty() && old != &session_id),
            )
        }) else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return if load {
                self.acp_unavailable(
                    "The ACP agent does not support loading sessions.",
                    "ACP agent 不支持加载会话。",
                )
            } else {
                self.acp_unavailable(
                    "The ACP agent does not support resuming sessions.",
                    "ACP agent 不支持恢复会话。",
                )
            };
        }
        let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
        let supports_additional = capabilities.additional_directories;
        let additional_directories = if supports_additional {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let system_prompt = self.acp_system_prompt_settings();
        let params = if load {
            crate::acp::with_system_prompt(
                crate::acp::session_load_params_with_dirs(
                    &session_id,
                    &cwd,
                    &mcp_servers,
                    &additional_directories,
                ),
                &capabilities,
                &system_prompt.0,
                &system_prompt.1,
            )
        } else {
            crate::acp::with_system_prompt(
                crate::acp::session_resume_params_with_dirs(
                    &session_id,
                    &cwd,
                    &mcp_servers,
                    &additional_directories,
                ),
                &capabilities,
                &system_prompt.0,
                &system_prompt.1,
            )
        };
        let backup = self.chat.acp.as_ref().map(|rt| crate::chat::AcpSessionBackup {
            session_id: rt.session_id.clone(),
            conv_acp_session_id: self.chat.session.current().acp_session_id.clone(),
            modes: rt.modes.clone(),
            config_options: rt.config_options.clone(),
            commands: rt.commands.clone(),
            usage: rt.usage.clone(),
            thought: rt.thought.clone(),
            messages: self.chat.session.current().messages.clone(),
            summary: self.chat.session.current().summary.clone(),
            acp_subagents: self.chat.acp_subagents.clone(),
            acp_subagent_open: self.chat.acp_subagent_open,
            todo_items: self.chat.todo_items.clone(),
            acp_plans: self.chat.acp_plans.clone(),
            acp_compaction: self.chat.acp_compaction.clone(),
        });
        self.acp_clear_turn_state();
        self.chat.acp_subagents.clear();
        self.chat.acp_subagent_open = None;
        self.chat.todo_items.clear();
        self.chat.acp_plans.clear();
        self.chat.acp_compaction = None;
        self.chat.session.clear_current();
        if let (Some(rt), Some(backup)) = (self.chat.acp.as_mut(), backup) {
            rt.reopen_backup = Some(backup);
            rt.session_id = Some(session_id.clone());
            rt.modes = None;
            rt.config_options.clear();
            rt.usage = None;
            rt.thought.clear();
        }
        self.sync_acp_view();
        let worker_tx = self.worker_tx.clone();
        let kind = if load {
            crate::acp::ControlKind::Load {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
            }
        } else {
            crate::acp::ControlKind::Resume {
                session_id: session_id.clone(),
                cwd: cwd.clone(),
            }
        };
        let tab_id = self.active_tab_id;
        let can_close = capabilities.close;
        let switching_session = old_session;
        thread::spawn(move || {
            let method = if load { "session/load" } else { "session/resume" };
            let result = if acp_session_status_unavailable(&conn, &session_id, &capabilities) {
                log_debug!(
                    "acp session/status reports session {} unavailable; skipping {}",
                    session_id,
                    method
                );
                Err(AcpError::new(
                    ACP_SESSION_NOT_FOUND_CODE,
                    "The ACP session is no longer available.",
                ))
            } else {
                if can_close {
                    if let Some(old) = switching_session {
                        let _ = crate::acp::session_close(&conn, &old);
                    }
                }
                conn.request(method, params)
            };
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        self.render_chat_full();
        true
    }

    /// Calls `session/close` when the agent advertises the capability.
    pub fn acp_close_session(&mut self, session_id: String) -> bool {
        let Some((supported, conn)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.close, rt.conn.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support closing sessions.",
                "ACP agent 不支持关闭会话。",
            );
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Close(session_id.clone());
        thread::spawn(move || {
            let result = crate::acp::session_close(&conn, &session_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls `session/delete` when the agent advertises the capability.
    pub fn acp_delete_session(&mut self, session_id: String) -> bool {
        let Some((supported, conn)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.delete, rt.conn.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support deleting sessions.",
                "ACP agent 不支持删除会话。",
            );
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Delete(session_id.clone());
        thread::spawn(move || {
            let result = crate::acp::session_delete(&conn, &session_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls experimental `session/fork` when the agent advertises the capability.
    pub fn acp_fork_session(&mut self, session_id: String, cwd: String) -> bool {
        let Some((supported, conn, capabilities)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.capabilities.fork, rt.conn.clone(), rt.capabilities.clone()))
        else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        if !supported {
            return self.acp_unavailable(
                "The ACP agent does not support forking sessions.",
                "ACP agent 不支持派生会话。",
            );
        }
        let mcp_servers = self.acp_workspace_mcp_servers_for(&capabilities);
        let supports_additional = capabilities.additional_directories;
        let additional_directories = if supports_additional {
            self.acp_additional_directories()
        } else {
            Vec::new()
        };
        let system_prompt = self.acp_system_prompt_settings();
        let params = crate::acp::with_system_prompt(
            crate::acp::session_fork_params_with_dirs(
                &session_id,
                &cwd,
                &mcp_servers,
                &additional_directories,
            ),
            &capabilities,
            &system_prompt.0,
            &system_prompt.1,
        );
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Fork {
            session_id: session_id.clone(),
            cwd: cwd.clone(),
        };
        thread::spawn(move || {
            let result = conn.request("session/fork", params);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }

    /// Calls `authenticate` for one of the sign-in methods of `initialize`.
    pub fn acp_authenticate(&mut self, method_id: String) -> bool {
        let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) else {
            return self.acp_unavailable("No ACP agent is connected.", "尚未连接 ACP agent。");
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let kind = crate::acp::ControlKind::Authenticate(method_id.clone());
        thread::spawn(move || {
            let result = crate::acp::authenticate(&conn, &method_id);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: AcpEvent::ControlDone { kind, result },
            });
        });
        true
    }
}
