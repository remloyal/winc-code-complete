//! Delegated ACP session setup: launch preparation, connection/worker thread spawning and the
//! blocking `initialize` → `session/resume`/`session/load` (fallback `session/new`) → prompt
//! protocol runner.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{json, Value};

use crate::acp::{auth_error, Incoming, Update, AUTH_REQUIRED, CLOSED, TIMEOUT};
use crate::autocomplete::WorkerEvent;
use crate::chat::routing::AcpRouteAgent;
use crate::config::{normalize_acp_agent_preset, AgentBackend, PluginConfig};
use crate::host::Engine;
use crate::{log_debug, log_warn};

use super::delegation_overrides::{
    apply_route_launch, apply_route_overrides, send_step_event, RouteOverrides,
};
use super::delegation_stream::MAX_DELEGATED_TEXT;
use super::{
    forget_delegated_run, register_delegated_run, DelegatedLaunch, DelegatedSessionArgs,
};

const MAX_BUFFER_BYTES: usize = 200_000;

fn initialize_params() -> Value {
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
    })
}

fn validate_protocol(init: &Value) -> Result<(), String> {
    match init.get("protocolVersion").and_then(Value::as_u64) {
        Some(1) => Ok(()),
        Some(version) => Err(format!(
            "Unsupported ACP protocolVersion {version} (expected 1)"
        )),
        None => Err("Missing ACP protocolVersion (expected 1)".to_owned()),
    }
}

fn filter_prompt_blocks(
    blocks: Vec<Value>,
    capabilities: &crate::acp::Capabilities,
) -> Vec<Value> {
    let keep_images = capabilities.image;
    let keep_resources = capabilities.embedded_context;
    if keep_images && keep_resources {
        return blocks;
    }
    blocks
        .into_iter()
        .map(|block| match block.get("type").and_then(Value::as_str) {
            Some("image") if !keep_images => json!({
                "type": "text",
                "text": "[image omitted: ACP agent does not advertise image prompt support]"
            }),
            Some("resource") if !keep_resources => {
                let uri = block
                    .pointer("/resource/uri")
                    .and_then(Value::as_str)
                    .unwrap_or("context");
                let text = block
                    .pointer("/resource/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                json!({
                    "type": "text",
                    "text": format!("<code uri=\"{uri}\">\n{text}\n</code>")
                })
            }
            _ => block,
        })
        .collect()
}

fn delegated_mcp_servers(
    root: Option<&Path>,
    disabled: &[String],
    extra_folders: &[PathBuf],
    capabilities: &crate::acp::Capabilities,
) -> Vec<Value> {
    delegated_mcp_servers_with_disabled(root, disabled, extra_folders, capabilities, None)
}

fn delegated_mcp_servers_with_disabled(
    root: Option<&Path>,
    disabled: &[String],
    extra_folders: &[PathBuf],
    capabilities: &crate::acp::Capabilities,
    disabled_tools: Option<&[String]>,
) -> Vec<Value> {
    let Some(root) = root else {
        return Vec::new();
    };
    let mut servers: Vec<Value> = crate::mcp::workspace_mcp_servers_for_acp(
        root,
        capabilities.mcp_http,
        capabilities.mcp_sse,
        disabled_tools,
    )
    .into_iter()
    .filter(|server| {
        let name = server.get("name").and_then(Value::as_str).unwrap_or("");
        !disabled.iter().any(|off| off == name)
    })
    .collect();
    let builtin_name = crate::workspace_mcp::SERVER_NAME;
    if !disabled.iter().any(|off| off == builtin_name)
        && !servers
            .iter()
            .any(|server| server.get("name").and_then(Value::as_str) == Some(builtin_name))
    {
        if capabilities.mcp_acp {
            // The agent proxies MCP traffic over the ACP channel (`mcp/message` requests).
            servers.insert(
                0,
                json!({
                    "type": "acp",
                    "name": builtin_name,
                    "serverId": crate::workspace_mcp::ACP_SERVER_ID,
                }),
            );
        } else {
            let extra: Vec<PathBuf> = extra_folders
                .iter()
                .filter(|folder| folder.is_dir())
                .cloned()
                .collect();
            let builtin_disabled = crate::mcp::disabled_tool_names(builtin_name, disabled_tools);
            if let Some(entry) = crate::mcp::builtin_winc_server_entry_with_disabled(
                root,
                &extra,
                &builtin_disabled,
            ) {
                servers.insert(0, entry);
            }
        }
    }
    servers
}

fn acp_error_text(conn: &crate::acp::Connection, err: &crate::acp::AcpError) -> String {
    let stderr = conn.error_output();
    let base = format!("{} ({})", err.message, err.code);
    if stderr.trim().is_empty() {
        base
    } else {
        format!(
            "{base}\n{}",
            crate::chat::tools::truncate_output(stderr.trim(), 4000)
        )
    }
}

/// Picks the ACP lifecycle request used to reopen a stored session id.
fn resume_session_method(capabilities: &crate::acp::Capabilities) -> Option<&'static str> {
    if capabilities.resume {
        Some("session/resume")
    } else if capabilities.load {
        Some("session/load")
    } else {
        None
    }
}

fn run_delegated_session(args: DelegatedSessionArgs) -> Result<String, String> {
    let init = args
        .conn
        .request_timeout("initialize", initialize_params(), args.timeout)
        .map_err(|err| acp_error_text(&args.conn, &err))?;
    validate_protocol(&init)?;
    let capabilities = crate::acp::capabilities(&init);
    let mcp_servers = delegated_mcp_servers(
        args.workspace_root.as_deref(),
        &args.mcp_disabled,
        &args.workspace_folders,
        &capabilities,
    );
    let additional = if capabilities.additional_directories {
        args.additional_dirs
    } else {
        Vec::new()
    };
    let worker_tx = args.worker_tx.clone();
    let cancelled_flag = args.cancelled.clone();
    let tab_id = args.tab_id;
    let task_id = args.task_id;
    let emit_step = |line: &str| {
        if !cancelled_flag.load(Ordering::Acquire) {
            send_step_event(&worker_tx, tab_id, task_id, line);
        }
    };
    let mut resumed_session: Option<(String, Value)> = None;
    if let Some(stored) = args
        .resume_session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        let attempt = match resume_session_method(&capabilities) {
            Some("session/resume") => Some((
                "session/resume",
                crate::acp::with_system_prompt(
                    crate::acp::session_resume_params_with_dirs(
                        stored,
                        &args.cwd,
                        &mcp_servers,
                        &additional,
                    ),
                    &capabilities,
                    &args.system_prompt,
                    &args.system_prompt_mode,
                ),
            )),
            Some(method) => Some((
                method,
                crate::acp::with_system_prompt(
                    crate::acp::session_load_params_with_dirs(
                        stored,
                        &args.cwd,
                        &mcp_servers,
                        &additional,
                    ),
                    &capabilities,
                    &args.system_prompt,
                    &args.system_prompt_mode,
                ),
            )),
            None => {
                log_warn!("delegated task {stored}: ACP agent does not support resume or load");
                emit_step(
                    "resume warning: agent does not support session/resume or session/load; starting a new session",
                );
                None
            }
        };
        if let Some((method, params)) = attempt {
            match args.conn.request_timeout(method, params, args.timeout) {
                Ok(value) => {
                    let session_id = value
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| stored.to_owned());
                    log_debug!("delegated {method} ok session={session_id}");
                    emit_step(&format!("session resumed ({method})"));
                    resumed_session = Some((session_id, value));
                }
                Err(err) => {
                    let warning = format!(
                        "resume warning: {method} failed ({}): {}; starting a new session",
                        err.code, err.message
                    );
                    log_warn!("delegated task {stored}: {warning}");
                    emit_step(&warning);
                }
            }
        }
    }
    let (session_id, created) = if let Some((session_id, value)) = resumed_session {
        (session_id, value)
    } else {
        let params = |servers: &[Value]| {
            crate::acp::with_system_prompt(
                crate::acp::session_new_params_with_dirs(&args.cwd, servers, &additional),
                &capabilities,
                &args.system_prompt,
                &args.system_prompt_mode,
            )
        };
        let created = match args
            .conn
            .request_timeout("session/new", params(&mcp_servers), args.timeout)
        {
            Ok(value) => value,
            Err(err)
                if !mcp_servers.is_empty()
                    && err.code != AUTH_REQUIRED
                    && err.code != CLOSED
                    && err.code != TIMEOUT
                    && !auth_error(&err) =>
            {
                log_warn!(
                    "delegated acp session/new failed with {} MCP server(s) ({}): {}; retrying without MCP servers",
                    mcp_servers.len(),
                    err.code,
                    err.message
                );
                args.conn
                    .request_timeout("session/new", params(&[]), args.timeout)
                    .map_err(|err| acp_error_text(&args.conn, &err))?
            }
            Err(err) => return Err(acp_error_text(&args.conn, &err)),
        };
        let session_id = created
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "ACP agent did not return a sessionId.".to_owned())?;
        (session_id, created)
    };
    if !args.cancelled.load(Ordering::Acquire) {
        let _ = args.worker_tx.send(WorkerEvent::DelegatedAcpSession {
            tab_id,
            task_id,
            session_id: session_id.clone(),
        });
    }
    if !args.overrides.is_empty() {
        apply_route_overrides(
            &args.conn,
            &session_id,
            &created,
            &args.overrides,
            args.timeout,
            &|line| send_step_event(&args.worker_tx, args.tab_id, args.task_id, &line),
        );
    }
    let blocks = filter_prompt_blocks(args.blocks, &capabilities);
    let result = args
        .conn
        .request(
            "session/prompt",
            json!({ "sessionId": session_id, "prompt": blocks }),
        )
        .map_err(|err| acp_error_text(&args.conn, &err))?;
    let stop = result
        .get("stopReason")
        .and_then(Value::as_str)
        .unwrap_or("end_turn");
    match stop {
        "end_turn" => {
            let text = args
                .text_buf
                .lock()
                .map(|mut buffer| std::mem::take(&mut *buffer))
                .unwrap_or_default();
            if text.trim().is_empty() {
                Err("ACP agent returned an empty reply.".to_owned())
            } else {
                Ok(crate::chat::tools::truncate_output(
                    &text,
                    MAX_DELEGATED_TEXT,
                ))
            }
        }
        "cancelled" => Err("cancelled".to_owned()),
        other => Err(format!("ACP agent stopped: {other}")),
    }
}

impl Engine {
    pub(super) fn prepare_delegated_launch(
        &self,
        route: &AcpRouteAgent,
    ) -> Result<DelegatedLaunch, String> {
        let mut config: PluginConfig = self.config.clone();
        config.agent_backend = AgentBackend::Acp;
        apply_route_launch(&mut config, route);
        let command = config.acp_command_line().ok_or_else(|| {
            format!(
                "ACP agent `{}` command is not configured (set a command in the routing entry or acpCommand).",
                route.display_name()
            )
        })?;
        let launch_line = config.acp_launch_line(&command);
        let mut launch = if let Some(line) = &launch_line {
            crate::acp::launch_for_shell_line(line)
        } else {
            crate::acp::launch_for_command(&command)
                .map_err(|err| format!("Invalid ACP agent command: {err}"))?
        };
        launch.env.extend(config.acp_environment());
        let display_line = launch_line.unwrap_or(command);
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
        Ok(DelegatedLaunch {
            route_name: route.display_name(),
            route_preset: normalize_acp_agent_preset(&route.preset),
            launch,
            display_line,
            cwd,
            additional_dirs: self.acp_additional_directories(),
            mcp_disabled: self.chat.mcp_disabled.clone(),
            workspace_folders: self.workspace_folders.clone(),
            workspace_root: self.workspace_root.clone(),
            timeout: crate::host::acp_panel::acp_setup_timeout(),
            overrides: RouteOverrides::from_route(route),
            system_prompt: self.acp_system_prompt_settings().0,
            system_prompt_mode: self.acp_system_prompt_settings().1,
        })
    }

    pub(super) fn spawn_delegated_connection(
        &mut self,
        prepared: &DelegatedLaunch,
        task_id: u64,
        tab_id: u64,
        text_buf: Arc<Mutex<String>>,
    ) -> Result<(Arc<crate::acp::Connection>, Arc<AtomicBool>), String> {
        let sink_buf = text_buf;
        let worker_tx = self.worker_tx.clone();
        let token = Arc::new(AtomicBool::new(false));
        let callback_token = token.clone();
        log_debug!(
            "delegated acp launch: task={} agent={} command={} cwd={}",
            task_id,
            prepared.route_name,
            prepared.display_line,
            prepared.cwd
        );
        let conn = crate::acp::Connection::spawn(&prepared.launch, &prepared.cwd, move |incoming| {
            if callback_token.load(Ordering::Acquire) {
                return;
            }
            if let Incoming::Notification { method, params } = &incoming {
                if method == "session/update" {
                    if let Some(update_value) = params.get("update") {
                        if let Update::Message(text) = crate::acp::update(update_value) {
                            if let Ok(mut buffer) = sink_buf.lock() {
                                if buffer.len() < MAX_BUFFER_BYTES {
                                    buffer.push_str(&text);
                                }
                            }
                        }
                    }
                }
            }
            let _ = worker_tx.send(WorkerEvent::DelegatedAcp {
                tab_id,
                task_id,
                incoming,
            });
        })
        .map_err(|err| {
            format!(
                "Could not start ACP agent `{}`: {err}",
                prepared.display_line
            )
        })?;
        register_delegated_run(&conn, token.clone());
        Ok((conn, token))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn_delegated_session_thread(
        &mut self,
        prepared: DelegatedLaunch,
        conn: Arc<crate::acp::Connection>,
        token: Arc<AtomicBool>,
        task_id: u64,
        tab_id: u64,
        blocks: Vec<Value>,
        text_buf: Arc<Mutex<String>>,
        resume_session_id: Option<String>,
    ) {
        let thread_tx = self.worker_tx.clone();
        thread::spawn(move || {
            let run_conn = conn.clone();
            let result = run_delegated_session(DelegatedSessionArgs {
                conn,
                cwd: prepared.cwd,
                blocks,
                additional_dirs: prepared.additional_dirs,
                mcp_disabled: prepared.mcp_disabled,
                workspace_root: prepared.workspace_root,
                workspace_folders: prepared.workspace_folders,
                timeout: prepared.timeout,
                text_buf,
                worker_tx: thread_tx.clone(),
                tab_id,
                task_id,
                overrides: prepared.overrides,
                system_prompt: prepared.system_prompt,
                system_prompt_mode: prepared.system_prompt_mode,
                resume_session_id,
                cancelled: token.clone(),
            });
            let cancelled = token.load(Ordering::Acquire);
            forget_delegated_run(&run_conn);
            if cancelled {
                return;
            }
            let _ = thread_tx.send(WorkerEvent::DelegatedAcpDone {
                tab_id,
                task_id,
                result,
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_method_prefers_resume_then_load_then_none() {
        let resume = crate::acp::Capabilities {
            resume: true,
            load: true,
            ..Default::default()
        };
        assert_eq!(resume_session_method(&resume), Some("session/resume"));
        let load_only = crate::acp::Capabilities {
            load: true,
            ..Default::default()
        };
        assert_eq!(resume_session_method(&load_only), Some("session/load"));
        assert_eq!(
            resume_session_method(&crate::acp::Capabilities::default()),
            None
        );
    }

    #[test]
    fn delegated_mcp_servers_uses_acp_transport_when_supported() {
        let root = std::env::temp_dir().join(format!("winc_deleg_mcp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
        std::fs::write(
            root.join(".winc-complete/mcp.json"),
            r#"{
              "mcpServers": {
                "local": { "command": "node", "args": ["srv.js"] },
                "remote": { "type": "http", "url": "https://example.com/mcp" },
                "events": { "type": "sse", "url": "https://example.com/sse" }
              }
            }"#,
        )
        .unwrap();
        let acp_caps = crate::acp::Capabilities {
            mcp_acp: true,
            mcp_http: true,
            mcp_sse: false,
            ..Default::default()
        };
        let servers = delegated_mcp_servers_with_disabled(
            Some(&root),
            &[],
            &[],
            &acp_caps,
            Some(&[]),
        );
        let builtin = servers
            .iter()
            .find(|server| server["name"] == crate::workspace_mcp::SERVER_NAME)
            .expect("builtin workspace server");
        assert_eq!(builtin["type"], "acp");
        assert_eq!(builtin["serverId"], crate::workspace_mcp::ACP_SERVER_ID);
        assert!(builtin.get("command").is_none());
        assert!(servers.iter().any(|server| server["name"] == "local"));
        assert!(servers.iter().any(|server| server["name"] == "remote"));
        assert!(!servers.iter().any(|server| server["name"] == "events"));
        assert_eq!(
            servers
                .iter()
                .filter(|server| server["name"] == crate::workspace_mcp::SERVER_NAME)
                .count(),
            1
        );

        // Without mcpCapabilities.acp the builtin server keeps the stdio command entry.
        let stdio_caps = crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            ..Default::default()
        };
        let stdio = delegated_mcp_servers_with_disabled(
            Some(&root),
            &[],
            &[],
            &stdio_caps,
            Some(&[]),
        );
        let builtin = stdio
            .iter()
            .find(|server| server["name"] == crate::workspace_mcp::SERVER_NAME)
            .unwrap();
        assert!(builtin.get("type").is_none());
        assert!(builtin["command"]
            .as_str()
            .is_some_and(|command| !command.is_empty()));
        assert!(stdio.iter().any(|server| server["name"] == "events"));

        // Disabled builtin name is omitted.
        let disabled = delegated_mcp_servers_with_disabled(
            Some(&root),
            &[crate::workspace_mcp::SERVER_NAME.to_owned()],
            &[],
            &acp_caps,
            Some(&[]),
        );
        assert!(!disabled
            .iter()
            .any(|server| server["name"] == crate::workspace_mcp::SERVER_NAME));

        // A workspace server named `winc` wins over the builtin entry.
        std::fs::write(
            root.join(".winc-complete/mcp.json"),
            r#"{"mcpServers":{"winc":{"command":"custom"}}}"#,
        )
        .unwrap();
        let custom = delegated_mcp_servers_with_disabled(
            Some(&root),
            &[],
            &[],
            &acp_caps,
            Some(&[]),
        );
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0]["command"], "custom");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn env_value(server: &Value, key: &str) -> Option<String> {
        server["env"]
            .as_array()?
            .iter()
            .find(|item| item["name"] == key)
            .and_then(|item| item["value"].as_str())
            .map(str::to_owned)
    }

    #[test]
    fn delegated_mcp_servers_wraps_disabled_tool_servers_in_proxy() {
        let root = std::env::temp_dir().join(format!(
            "winc_deleg_mcp_proxy_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
        std::fs::write(
            root.join(".winc-complete/mcp.json"),
            r#"{
              "mcpServers": {
                "local": { "command": "node", "args": ["srv.js"] },
                "remote": { "type": "http", "url": "https://example.com/mcp" },
                "events": { "type": "sse", "url": "https://example.com/sse" }
              }
            }"#,
        )
        .unwrap();
        let caps = crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            ..Default::default()
        };
        let keys = vec![
            "local::echo".to_owned(),
            "remote::fetch".to_owned(),
            "winc::read_file".to_owned(),
        ];
        let servers =
            delegated_mcp_servers_with_disabled(Some(&root), &[], &[], &caps, Some(&keys));
        let by_name = |name: &str| {
            servers
                .iter()
                .find(|server| server["name"] == name)
                .unwrap()
        };
        let local = by_name("local");
        assert!(local.get("type").is_none(), "{local}");
        assert_eq!(local["args"], json!([]));
        let local_config = env_value(local, "WINC_MCP_PROXY_CONFIG").expect("proxy config");
        let local_config: crate::mcp::McpServerConfig =
            serde_json::from_str(&local_config).unwrap();
        assert_eq!(local_config.name, "local");
        assert_eq!(local_config.command, "node");
        assert_eq!(local_config.args, vec!["srv.js".to_owned()]);
        assert_eq!(
            env_value(local, "WINC_MCP_PROXY_DISABLED").as_deref(),
            Some("[\"echo\"]")
        );

        let remote = by_name("remote");
        assert!(remote.get("type").is_none(), "{remote}");
        assert!(remote.get("url").is_none());
        let remote_config = env_value(remote, "WINC_MCP_PROXY_CONFIG").expect("proxy config");
        let remote_config: crate::mcp::McpServerConfig =
            serde_json::from_str(&remote_config).unwrap();
        assert_eq!(remote_config.url.as_deref(), Some("https://example.com/mcp"));
        assert_eq!(
            env_value(remote, "WINC_MCP_PROXY_DISABLED").as_deref(),
            Some("[\"fetch\"]")
        );

        let builtin = by_name(crate::workspace_mcp::SERVER_NAME);
        let args: Vec<&str> = builtin["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--disabled-tool", "read_file"]),
            "{builtin}"
        );

        // Without disabled tools the original direct forwarding is preserved.
        let direct =
            delegated_mcp_servers_with_disabled(Some(&root), &[], &[], &caps, Some(&[]));
        let local = direct.iter().find(|s| s["name"] == "local").unwrap();
        assert_eq!(local["command"], "node");
        let remote = direct.iter().find(|s| s["name"] == "remote").unwrap();
        assert_eq!(remote["type"], "http");
        let builtin = direct
            .iter()
            .find(|s| s["name"] == crate::workspace_mcp::SERVER_NAME)
            .unwrap();
        assert!(!builtin.to_string().contains("--disabled-tool"));

        // Capability filtering is preserved when no proxy is used.
        let stdio_only = crate::acp::Capabilities::default();
        let filtered =
            delegated_mcp_servers_with_disabled(Some(&root), &[], &[], &stdio_only, Some(&[]));
        assert!(filtered.iter().any(|s| s["name"] == "local"));
        assert!(!filtered.iter().any(|s| s["name"] == "remote"));
        assert!(!filtered.iter().any(|s| s["name"] == "events"));
        // A proxy-wrapped HTTP server works even when the agent lacks HTTP support.
        let proxied = delegated_mcp_servers_with_disabled(
            Some(&root),
            &[],
            &[],
            &stdio_only,
            Some(&keys),
        );
        assert!(proxied.iter().any(|s| s["name"] == "remote"));
        assert!(proxied
            .iter()
            .find(|s| s["name"] == "remote")
            .is_some_and(|s| env_value(s, "WINC_MCP_PROXY_CONFIG").is_some()));
        let _ = std::fs::remove_dir_all(&root);
    }
}
