//! External ACP agent backend for the chat panel: spawns an ACP agent process, runs
//! `initialize` / `session/new` / `session/prompt`, streams `session/update` notifications into
//! the existing chat session, maps permission requests to the approval card, and routes
//! `fs/read_text_file` / `fs/write_text_file` through the editor and staged writes.

mod controls;
mod permissions;
mod session_lifecycle;
mod session_setup;
mod subagents;
mod terminals;
mod updates;

use serde_json::{json, Value};
use tokio::time::Instant;

use crate::chat::page;
use crate::i18n::UiLocale;
use crate::log_debug;

use super::{Engine, PendingRpcEntry, PendingRpcRequest};

pub(in crate::host) use session_setup::acp_setup_timeout;

pub(super) fn cleanup_terminals(owner: u64) {
    terminals::cleanup_terminals(owner);
}

/// Builds the built-in `winc` workspace MCP server entry for ACP session requests. Agents that
/// advertise `mcpCapabilities.acp` receive an in-process ACP server entry (served through
/// `mcp/message`); others keep the stdio subprocess entry.
pub(in crate::host) fn builtin_winc_mcp_server_entry(
    root: &std::path::Path,
    extra: &[std::path::PathBuf],
    use_acp_transport: bool,
) -> Option<Value> {
    let disabled = crate::mcp::disabled_tool_names(crate::workspace_mcp::SERVER_NAME, None);
    builtin_winc_mcp_server_entry_with_disabled(root, extra, use_acp_transport, &disabled)
}

/// Like [`builtin_winc_mcp_server_entry`], with an explicit disabled tool name list for the
/// stdio entry (the ACP in-process transport filters from stored panel settings itself).
pub(in crate::host) fn builtin_winc_mcp_server_entry_with_disabled(
    root: &std::path::Path,
    extra: &[std::path::PathBuf],
    use_acp_transport: bool,
    disabled_tools: &[String],
) -> Option<Value> {
    if use_acp_transport {
        return Some(json!({
            "type": "acp",
            "name": crate::workspace_mcp::SERVER_NAME,
            "serverId": crate::workspace_mcp::ACP_SERVER_ID,
        }));
    }
    crate::mcp::builtin_winc_server_entry_with_disabled(root, extra, disabled_tools)
}

impl Engine {
    fn acp_text(&self, en: &str, zh: &str) -> String {
        match self.locale {
            UiLocale::En => en.to_owned(),
            UiLocale::Zh => zh.to_owned(),
        }
    }

    /// Stops the ACP agent process (if any) and clears ACP state. Called when a conversation is
    /// reset/switched, the mode changes, settings change, the workspace changes, or on exit.
    pub fn chat_reset_acp(&mut self) {
        self.cancel_delegated_acp_tasks();
        self.chat.clear_turn_state();
        self.chat.clear_acp_prompt_state();
        self.chat.clear_acp_session_state();
        self.chat.symbol_lookup = None;
        self.chat.mcp_prompt_lookup = None;
        self.chat.model_picker = None;
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.pending_models_profile = None;
        self.close_acp_auth_terminal();
        page::set_chat_search(false, String::new());
        if let Some(owner) = self.chat.acp.as_ref().map(|rt| rt.conn_id) {
            cleanup_terminals(owner);
        }
        page::set_acp_view(None);
        if let Some(rt) = self.chat.acp.take() {
            rt.conn.stop(rt.session_id);
        }
    }

    /// Closes the Winc terminal opened for a terminal-based ACP sign-in, if still tracked.
    pub(super) fn close_acp_auth_terminal(&mut self) {
        let Some(terminal_id) = self.chat.acp_auth_terminal.take() else {
            return;
        };
        log_debug!("closing acp auth terminal {}", terminal_id);
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            request_id,
            "winc/closeTerminal",
            json!({ "id": terminal_id }),
        );
    }

    fn acp_set_notice(&mut self, en: &str, zh: &str) {
        let message = self.acp_text(en, zh);
        self.chat.session.notice = Some(message);
    }

    fn acp_auth_hint(&self) -> String {
        self.acp_text(
            "ACP agent requires sign-in — open + → Sign in to ACP agent.",
            "ACP agent 需要登录认证——请点击右上角 + → ACP 登录认证。",
        )
    }

    /// Reports why an ACP control request cannot run and repaints the panel when open.
    fn acp_unavailable(&mut self, en: &str, zh: &str) -> bool {
        self.acp_set_notice(en, zh);
        if self.chat.open {
            self.render_chat_full();
        }
        false
    }

    /// Discards streaming turn, thought, error and usage state of the ACP session.
    fn acp_clear_turn_state(&mut self) {
        self.chat.clear_turn_state();
        self.chat.session.streaming = false;
        self.chat.session.stream_buf.clear();
        self.chat.session.last_error = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_prewarm_seq = None;
        self.chat.acp_pending_prompt = None;
        self.chat.acp_prompt_in_flight = false;
        self.chat.acp_stop_sent_at = None;
        self.chat.acp_stop_deadline = None;
        self.chat.stream_seq = self.chat.stream_seq.wrapping_add(1);
        if let Some(rt) = self.chat.acp.as_mut() {
            rt.thought.clear();
            rt.usage = None;
        }
    }

    /// Builds the ACP `mcpServers` entries from the workspace MCP config plus the built-in
    /// read-only workspace server, honoring the MCP enabled switches. Used before the agent's
    /// capabilities are known (HTTP/SSE servers are filtered later).
    fn acp_workspace_mcp_servers(&self) -> Vec<Value> {
        self.acp_workspace_mcp_servers_for(&crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            ..Default::default()
        })
    }

    /// Like `acp_workspace_mcp_servers`, with the built-in server using the ACP transport.
    fn acp_workspace_mcp_servers_with_acp(&self) -> Vec<Value> {
        self.acp_workspace_mcp_servers_for(&crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            mcp_acp: true,
            ..Default::default()
        })
    }

    /// Workspace MCP servers filtered by the transports the agent advertises.
    pub(in crate::host) fn acp_workspace_mcp_servers_for(
        &self,
        capabilities: &crate::acp::Capabilities,
    ) -> Vec<Value> {
        let Some(root) = self.workspace_root.as_deref() else {
            return Vec::new();
        };
        let disabled = &self.chat.mcp_disabled;
        let stored_disabled: Option<&[String]> = self
            .panel_settings
            .as_ref()
            .map(|saved| saved.mcp_disabled_tools.as_deref().unwrap_or(&[]));
        let mut servers: Vec<Value> = crate::mcp::workspace_mcp_servers_for_acp(
            root,
            capabilities.mcp_http,
            capabilities.mcp_sse,
            stored_disabled,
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
            let extra: Vec<std::path::PathBuf> = self
                .workspace_folders
                .iter()
                .filter(|folder| folder.is_dir())
                .cloned()
                .collect();
            let builtin_disabled =
                crate::mcp::disabled_tool_names(builtin_name, stored_disabled);
            let entry = if builtin_disabled.is_empty() {
                builtin_winc_mcp_server_entry(root, &extra, capabilities.mcp_acp)
            } else {
                builtin_winc_mcp_server_entry_with_disabled(
                    root,
                    &extra,
                    capabilities.mcp_acp,
                    &builtin_disabled,
                )
            };
            if let Some(entry) = entry {
                servers.insert(0, entry);
            }
        }
        servers
    }

    /// Extra local workspace folders converted for ACP `additionalDirectories`.
    pub(in crate::host) fn acp_additional_directories(&self) -> Vec<String> {
        self.workspace_folders
            .iter()
            .filter(|folder| folder.is_dir())
            .map(|folder| folder.to_string_lossy().into_owned())
            .collect()
    }

    /// Mirrors the active ACP session state into the page snapshot used by the renderer.
    pub(super) fn sync_acp_view(&self) {
        let view = if self.active_acp_backend() && self.chat.work_mode.is_agent() {
            self.chat
                .acp
                .as_ref()
                .filter(|rt| rt.session_id.is_some())
                .map(|rt| page::AcpView {
                    modes: rt.modes.clone(),
                    config_options: rt.config_options.clone(),
                    commands: rt.commands.clone(),
                    thought: rt.thought.clone(),
                })
        } else {
            None
        };
        page::set_acp_view(view);
    }

    /// True when the input starts with a slash command advertised by the active ACP agent.
    pub(super) fn acp_advertises_command(&self, input: &str) -> bool {
        if !(self.chat.work_mode.is_agent() && self.active_acp_backend()) {
            return false;
        }
        let Some(name) = input
            .split_whitespace()
            .next()
            .and_then(|token| token.strip_prefix('/'))
        else {
            return false;
        };
        !name.is_empty()
            && self.chat.acp.as_ref().is_some_and(|rt| {
                rt.commands
                    .iter()
                    .any(|command| command.name.eq_ignore_ascii_case(name))
            })
    }

    /// Updates the active mode (and any mirrored mode/thought config option) after an agent
    /// mode change or `session/set_mode`.
    fn acp_apply_mode_state(&mut self, mode_id: &str) {
        let Some(rt) = self.chat.acp.as_mut() else {
            return;
        };
        match &mut rt.modes {
            Some(modes) => {
                if !modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                    modes.available_modes.push(crate::acp::ModeOption {
                        id: mode_id.to_owned(),
                        name: mode_id.to_owned(),
                        description: String::new(),
                    });
                }
                modes.current_mode_id = mode_id.to_owned();
            }
            None => {
                rt.modes = Some(crate::acp::SessionModes {
                    current_mode_id: mode_id.to_owned(),
                    available_modes: vec![crate::acp::ModeOption {
                        id: mode_id.to_owned(),
                        name: mode_id.to_owned(),
                        description: String::new(),
                    }],
                });
            }
        }
        for option in &mut rt.config_options {
            let category = option.category.as_deref().unwrap_or("");
            let is_mode_option = category == "thought_level"
                || category == "mode"
                || option.id == "thought_level"
                || option.id == "mode";
            if matches!(option.kind, crate::acp::ConfigOptionKind::Select)
                && is_mode_option
                && option.options.iter().any(|value| value.value == mode_id)
            {
                option.current_value = mode_id.to_owned();
            }
        }
    }

    /// Replaces the ACP config options and mirrors a mode-like option back to `rt.modes`.
    fn acp_apply_config_options(&mut self, options: Vec<crate::acp::ConfigOption>) {
        let Some(rt) = self.chat.acp.as_mut() else {
            return;
        };
        rt.config_options = options;
        let new_mode = rt.config_options.iter().find_map(|option| {
            let category = option.category.as_deref().unwrap_or("");
            let is_mode_option = category == "thought_level"
                || category == "mode"
                || option.id == "thought_level"
                || option.id == "mode";
            (matches!(option.kind, crate::acp::ConfigOptionKind::Select) && is_mode_option)
                .then(|| option.current_value.clone())
        });
        if let (Some(modes), Some(mode_id)) = (rt.modes.as_mut(), new_mode) {
            if modes.available_modes.iter().any(|mode| mode.id == mode_id) {
                modes.current_mode_id = mode_id;
            }
        }
        let picker_id = self
            .chat
            .acp_option_picker
            .as_ref()
            .map(|picker| picker.option.id.clone());
        if let Some(config_id) = picker_id {
            let updated = self.chat.acp.as_ref().and_then(|rt| {
                rt.config_options
                    .iter()
                    .find(|option| option.id == config_id)
                    .cloned()
            });
            match updated {
                Some(option) => {
                    if let Some(picker) = self.chat.acp_option_picker.as_mut() {
                        picker.option = option;
                    }
                }
                None => self.chat.acp_option_picker = None,
            }
        }
    }
}

#[cfg(test)]
mod mcp_server_tests {
    use super::*;
    use crate::autocomplete::generate::FimClient;
    use crate::chat::panel_settings::SavedPanelSettings;
    use crate::rpc::RpcSender;

    fn test_engine(root: &std::path::Path) -> Engine {
        let (rpc_tx, _rpc_rx) = tokio::sync::mpsc::unbounded_channel();
        let (worker_tx, _worker_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut engine = Engine::new(
            RpcSender::new(rpc_tx),
            FimClient::new().expect("fim client"),
            worker_tx,
        );
        engine.workspace_root = Some(root.to_path_buf());
        engine.workspace_folders = Vec::new();
        engine.chat.mcp_disabled = Vec::new();
        engine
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
    fn acp_mcp_servers_wrap_disabled_tools_and_filter_capabilities() {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_acp_mcp_servers_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".winc-complete")).unwrap();
        std::fs::write(
            root.join(".winc-complete/mcp.json"),
            r#"{
              "mcpServers": {
                "local": { "command": "node", "args": ["server.js"] },
                "remote": { "type": "http", "url": "https://example.com/mcp" },
                "events": { "type": "sse", "url": "https://example.com/sse" }
              }
            }"#,
        )
        .unwrap();
        let mut engine = test_engine(&root);
        engine.panel_settings = Some(SavedPanelSettings {
            mcp_disabled_tools: Some(vec![
                "local::echo".to_owned(),
                "remote::fetch".to_owned(),
                "winc::read_file".to_owned(),
            ]),
            ..Default::default()
        });
        let caps = crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            ..Default::default()
        };
        let servers = engine.acp_workspace_mcp_servers_for(&caps);
        let find = |name: &str| {
            servers
                .iter()
                .find(|server| server["name"] == name)
                .unwrap()
        };
        let local = find("local");
        assert!(local.get("type").is_none(), "{local}");
        assert!(env_value(local, "WINC_MCP_PROXY_CONFIG").is_some());
        assert_eq!(
            env_value(local, "WINC_MCP_PROXY_DISABLED").as_deref(),
            Some("[\"echo\"]")
        );
        let remote = find("remote");
        assert!(remote.get("type").is_none(), "{remote}");
        assert!(remote.get("url").is_none());
        assert!(env_value(remote, "WINC_MCP_PROXY_CONFIG").is_some());
        let builtin = find(crate::workspace_mcp::SERVER_NAME);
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

        // ACP in-process builtin entry stays unchanged; its handler reads stored settings.
        let acp_caps = crate::acp::Capabilities {
            mcp_http: true,
            mcp_sse: true,
            mcp_acp: true,
            ..Default::default()
        };
        let with_acp = engine.acp_workspace_mcp_servers_for(&acp_caps);
        let builtin = with_acp
            .iter()
            .find(|server| server["name"] == crate::workspace_mcp::SERVER_NAME)
            .unwrap();
        assert_eq!(builtin["type"], "acp");
        assert_eq!(builtin["serverId"], crate::workspace_mcp::ACP_SERVER_ID);
        assert!(builtin.get("command").is_none());

        // Without per-tool disables the direct forwarding and capability filtering apply.
        engine.panel_settings = Some(SavedPanelSettings::default());
        let direct = engine.acp_workspace_mcp_servers_for(&caps);
        let local = direct.iter().find(|s| s["name"] == "local").unwrap();
        assert_eq!(local["command"], "node");
        let remote = direct.iter().find(|s| s["name"] == "remote").unwrap();
        assert_eq!(remote["type"], "http");
        let builtin = direct
            .iter()
            .find(|s| s["name"] == crate::workspace_mcp::SERVER_NAME)
            .unwrap();
        assert!(!builtin.to_string().contains("--disabled-tool"));

        let stdio_only = crate::acp::Capabilities::default();
        let filtered = engine.acp_workspace_mcp_servers_for(&stdio_only);
        assert!(filtered.iter().any(|s| s["name"] == "local"));
        assert!(!filtered.iter().any(|s| s["name"] == "remote"));
        assert!(!filtered.iter().any(|s| s["name"] == "events"));

        // Server-level disable still removes the server entirely.
        engine.chat.mcp_disabled = vec!["local".to_owned()];
        let without_local = engine.acp_workspace_mcp_servers_for(&caps);
        assert!(!without_local.iter().any(|s| s["name"] == "local"));
        assert!(without_local.iter().any(|s| s["name"] == "remote"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
