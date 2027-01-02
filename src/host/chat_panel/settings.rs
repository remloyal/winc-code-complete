use super::*;

use crate::chat::routing::{parse_roles, RoutingMode};

impl Engine {
    pub(super) fn base_winc_config(&self) -> PluginConfig {
        let mut cfg = PluginConfig::from_settings(&self.raw_settings);
        let _ = apply_autocomplete_role(&mut cfg);
        cfg
    }

    /// Updates text fields of the in-page settings draft without re-rendering the input.
    pub(super) fn apply_settings_input(&mut self, id: &str, value: &str) {
        if !self.chat.settings_mode {
            return;
        }
        if let Some((field, rest)) = id
            .strip_prefix("routing_agent_")
            .and_then(|rest| rest.split_once(':'))
        {
            let Ok(index) = rest.parse::<usize>() else {
                return;
            };
            let Some(agent) = self.chat.settings_draft.routing.agents.get_mut(index) else {
                return;
            };
            let trimmed = value.trim();
            match field {
                "label" => agent.label = (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                "roles" => agent.roles = parse_roles(value),
                "command" => agent.command = (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                "init" => agent.init_command = (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                "model" => agent.model = (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                "mode" => agent.mode = (!trimmed.is_empty()).then(|| trimmed.to_owned()),
                "options" => {
                    if trimmed.is_empty() {
                        agent.config_options.clear();
                    } else if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(value) {
                        agent.config_options = map.into_iter().collect();
                    }
                }
                _ => {}
            }
            return;
        }
        if id.starts_with("mcp_prompt_arg:") {
            if self.handle_mcp_prompt_input(id, value) {
                self.chat.connection_test = None;
            }
            return;
        }
        if self.apply_profile_input(id, value) {
            self.chat.connection_test = None;
            return;
        }
        match id {
            "set_rules_file" => self.chat.settings_draft.rules_file = value.to_owned(),
            "set_acp_command" => self.chat.settings_draft.acp_command = value.to_owned(),
            "set_acp_init_command" => self.chat.settings_draft.acp_init_command = value.to_owned(),
            "set_acp_system_prompt" => {
                self.chat.settings_draft.acp_system_prompt = value.to_owned()
            }
            "set_prompt_cache_key" => {
                self.chat.settings_draft.prompt_cache_key = value.trim().to_owned()
            }
            "set_embedding_model" => self.chat.settings_draft.embedding_model = value.to_owned(),
            "set_embedding_base_url" => {
                self.chat.settings_draft.embedding_base_url = value.to_owned()
            }
            "set_config_file" => self.chat.settings_draft.config_file = value.to_owned(),
            "set_debounce_ms" => self.chat.settings_draft.debounce_ms = value.to_owned(),
            "set_candidates" => self.chat.settings_draft.candidates = value.to_owned(),
            "set_context_window" => self.chat.settings_draft.context_window = value.to_owned(),
            "set_disabled_languages" => {
                self.chat.settings_draft.disabled_languages = value.to_owned()
            }
            "set_always_allow_tools" => {
                self.chat.settings_draft.always_allow_tools = value.to_owned()
            }
            _ => return,
        }
        self.chat.connection_test = None;
    }

    /// Handles `winc/change` values from select/checkbox controls.
    pub(super) fn handle_chat_change(&mut self, id: &str, value: &Value) {
        if self.acp_handle_change(id, value) {
            return;
        }
        let index = value
            .as_u64()
            .map(|n| n as usize)
            .or_else(|| value.as_f64().filter(|n| *n >= 0.0).map(|n| n as usize));
        if id == "bar_policy" {
            if let Some(policy) = index.and_then(|i| APPROVAL_VALUES.get(i).copied()) {
                self.apply_approval_policy_override(policy);
            }
            return;
        }
        if id == "reasoning_effort" {
            if self.chat.session.streaming {
                return;
            }
            let levels = self.active_reasoning_levels();
            let selection = match index {
                Some(0) | None => None,
                Some(index) => levels.get(index - 1).map(|level| level.api_value.clone()),
            };
            self.chat.reasoning_effort = selection.clone();
            self.persist_reasoning_selection(selection.as_deref());
            self.render_chat_full();
            return;
        }
        if id == "quick_model" {
            if let Some(index) = index {
                self.apply_quick_model_choice(index);
            }
            return;
        }
        if id == "new_menu" {
            if let Some(index) = index {
                self.handle_new_menu(index);
            }
            return;
        }
        if let Some(rest) = id.strip_prefix("mcp_toggle:") {
            if let Ok(index) = rest.parse::<usize>() {
                self.mcp_toggle_server(index, value.as_bool().unwrap_or(false));
            }
            return;
        }
        if !self.chat.settings_mode {
            return;
        }
        if let Some(rest) = id.strip_prefix("model_pick:") {
            let Ok(index) = rest.parse::<usize>() else {
                return;
            };
            let Some(picker) = self.chat.model_picker.as_mut() else {
                return;
            };
            let Some(model_id) = picker.available.get(index).map(|model| model.id.clone()) else {
                return;
            };
            if value.as_bool().unwrap_or(false) {
                picker.selected.insert(model_id);
            } else {
                picker.selected.remove(&model_id);
            }
            self.refresh_model_picker_list();
            return;
        }
        if self.handle_profile_change(id, value, index) {
            self.chat.connection_test = None;
            self.render_chat_full();
            return;
        }
        if let Some(rest) = id.strip_prefix("routing_agent_preset:") {
            let Ok(row) = rest.parse::<usize>() else {
                return;
            };
            if let Some(preset) = index.and_then(|i| ACP_AGENT_VALUES.get(i).copied()) {
                if let Some(agent) = self.chat.settings_draft.routing.agents.get_mut(row) {
                    agent.preset = crate::config::normalize_acp_agent_preset(preset);
                    agent.command = None;
                    agent.init_command = None;
                }
            }
            self.chat.connection_test = None;
            self.render_chat_full();
            return;
        }
        if let Some(rest) = id.strip_prefix("routing_agent_default:") {
            let Ok(row) = rest.parse::<usize>() else {
                return;
            };
            let is_default = value.as_bool().unwrap_or(false);
            let agents = &mut self.chat.settings_draft.routing.agents;
            if row < agents.len() {
                if is_default {
                    for agent in agents.iter_mut() {
                        agent.is_default = false;
                    }
                }
                if let Some(agent) = agents.get_mut(row) {
                    agent.is_default = is_default;
                }
            }
            self.chat.connection_test = None;
            self.render_chat_full();
            return;
        }
        if let Some(rest) = id.strip_prefix("routing_agent_enabled:") {
            let Ok(row) = rest.parse::<usize>() else {
                return;
            };
            let enabled = value.as_bool().unwrap_or(false);
            if let Some(agent) = self.chat.settings_draft.routing.agents.get_mut(row) {
                agent.enabled = enabled;
            }
            self.chat.connection_test = None;
            self.render_chat_full();
            return;
        }
        match id {
            "set_routing_mode" => {
                if let Some(v) = index.and_then(|i| ["manual", "suggest", "auto"].get(i).copied()) {
                    self.chat.settings_draft.routing.mode = RoutingMode::parse(v);
                }
            }
            "set_routing_model" => {
                if let Some(i) = index {
                    let decision = match i {
                        0 => None,
                        1 => Some("active".to_owned()),
                        n => self
                            .chat
                            .settings_draft
                            .profiles
                            .get(n - 2)
                            .map(|profile| profile.id.clone()),
                    };
                    self.chat.settings_draft.routing.decision_model = decision;
                }
            }
            "set_approval" => {
                if let Some(v) = index.and_then(|i| APPROVAL_VALUES.get(i).copied()) {
                    self.chat.settings_draft.approval_policy = v.to_owned();
                }
            }
            "set_backend" => {
                if let Some(v) = index.and_then(|i| BACKEND_VALUES.get(i).copied()) {
                    self.chat.settings_draft.agent_backend = v.to_owned();
                }
            }
            "set_acp_agent" => {
                if let Some(v) = index.and_then(|i| ACP_AGENT_VALUES.get(i).copied()) {
                    self.chat.settings_draft.acp_agent = v.to_owned();
                }
            }
            "set_auto_context" => {
                self.chat.settings_draft.auto_context = value.as_bool().unwrap_or(false);
            }
            "set_auto_title" => {
                self.chat.settings_draft.auto_title = value.as_bool().unwrap_or(false);
            }
            "set_concise_chat" => {
                self.chat.settings_draft.concise_chat = value.as_bool().unwrap_or(false);
            }
            "set_terminal_context" => {
                self.chat.settings_draft.terminal_context = value.as_bool().unwrap_or(false);
            }
            "set_clipboard_context" => {
                self.chat.settings_draft.clipboard_context = value.as_bool().unwrap_or(false);
            }
            "set_context_size" => {
                if let Some(v) = index.and_then(|i| page::CONTEXT_SIZE_VALUES.get(i).copied()) {
                    self.chat.settings_draft.context_size = v.to_owned();
                }
            }
            "set_template" => {
                if let Some(v) = index.and_then(|i| page::TEMPLATE_VALUES.get(i).copied()) {
                    self.chat.settings_draft.template = v.to_owned();
                }
            }
            "set_multiline" => {
                if let Some(v) = index.and_then(|i| page::MULTILINE_VALUES.get(i).copied()) {
                    self.chat.settings_draft.multiline = v.to_owned();
                }
            }
            "set_acp_system_prompt_mode" => {
                if let Some(v) = index.and_then(|i| ["append", "override"].get(i).copied()) {
                    self.chat.settings_draft.acp_system_prompt_mode = v.to_owned();
                }
            }
            "set_prompt_cache_retention" => {
                if let Some(v) = index.and_then(|i| ["", "in_memory", "24h"].get(i).copied()) {
                    self.chat.settings_draft.prompt_cache_retention = v.to_owned();
                }
            }
            _ => return,
        }
        self.chat.connection_test = None;
        self.render_chat_full();
    }

    /// Persists a tool name to the global always-allow override list.
    pub(super) fn persist_always_allow_tool(&mut self, tool: &str) -> Result<(), String> {
        let mut list = self.config.always_allow_tools.clone();
        list.push(tool.to_owned());
        let list = crate::config::normalize_always_allow_list(&list);
        let base = self.base_winc_config().always_allow_tools;
        let mut overrides = self.panel_settings.clone().unwrap_or_default();
        overrides.always_allow_tools = (list != base).then_some(list);
        let saved = if overrides.is_empty() {
            panel_settings::remove_stored().map(|_| None)
        } else {
            overrides.clone().save().map(|_| Some(overrides))
        }
        .map_err(|err| err.to_string())?;
        self.panel_settings = saved;
        self.rebuild_config_with_overrides();
        Ok(())
    }

    pub(super) fn apply_approval_policy_override(&mut self, policy: &str) {
        let base = self.base_winc_config();
        let mut overrides = self.panel_settings.clone().unwrap_or_default();
        overrides.approval_policy =
            (policy != approval_policy_name(base.approval_policy)).then(|| policy.to_owned());
        let result = if overrides.is_empty() {
            panel_settings::remove_stored().map(|_| None)
        } else {
            overrides.clone().save().map(|_| Some(overrides))
        };
        match result {
            Ok(saved) => {
                self.panel_settings = saved;
                self.rebuild_config_with_overrides();
                self.chat.session.last_error = None;
                let label = approval_policy_label(self.locale, policy);
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Approval policy: {label}"),
                    UiLocale::Zh => format!("审批策略：{label}"),
                });
                self.render_chat_full();
            }
            Err(err) => {
                self.chat.session.last_error = Some(format!("settings save failed: {err}"));
                self.render_chat_full();
            }
        }
    }

    pub(super) fn save_panel_settings(&mut self) {
        let base = self.base_winc_config();
        let overrides = self.with_preserved_prefs(self.chat.settings_draft.to_overrides(&base));
        let result = if overrides.is_empty() {
            panel_settings::remove_stored().map(|_| None)
        } else {
            overrides.clone().save().map(|_| Some(overrides))
        };
        let old_backend = self.config.agent_backend;
        let old_acp_agent = crate::config::normalize_acp_agent_preset(&self.config.acp_agent);
        let old_acp_command = self.config.acp_command.clone();
        let old_acp_init = self.config.acp_init_command.clone();
        let active_conversation = self.chat.session.active_conversation_id();
        match result {
            Ok(saved) => {
                self.freeze_conversation_agents(Some(active_conversation));
                self.panel_settings = saved;
                self.rebuild_config_with_overrides();
                let agent_changed = self.config.agent_backend != old_backend
                    || crate::config::normalize_acp_agent_preset(&self.config.acp_agent)
                        != old_acp_agent;
                let launch_changed = self.config.acp_command != old_acp_command
                    || self.config.acp_init_command != old_acp_init;
                if agent_changed {
                    // The active conversation follows the updated settings defaults; other
                    // conversations keep their own per-conversation agent choice.
                    self.chat.session.set_current_agent_choice(None, None);
                }
                if agent_changed || (launch_changed && self.active_acp_backend()) {
                    self.chat_reset_acp();
                    self.clear_acp_queue();
                }
                self.chat.settings_mode = false;
                self.chat.history_mode = false;
                self.chat.session.last_error = None;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Saved page settings.".to_owned(),
                    UiLocale::Zh => "已保存页面设置。".to_owned(),
                });
                self.sync_acp_view();
                self.render_chat_full();
                self.prewarm_acp();
            }
            Err(err) => {
                self.chat.settings_mode = false;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.session.last_error = Some(format!("settings save failed: {err}"));
                self.render_chat_full();
            }
        }
    }

    pub(super) fn reset_panel_settings(&mut self) {
        let active_conversation = self.chat.session.active_conversation_id();
        match panel_settings::remove_stored() {
            Ok(()) => {
                self.freeze_conversation_agents(Some(active_conversation));
                self.panel_settings = None;
                self.rebuild_config_with_overrides();
                // The active conversation follows the reset defaults; other conversations keep
                // their per-conversation agent choices.
                self.chat.session.set_current_agent_choice(None, None);
                self.chat_reset_acp();
                self.clear_acp_queue();
                self.clear_background_terminals();
                self.chat.settings_draft = SettingsDraft::from_config(&self.config);
                self.chat.mcp_disabled.clear();
                self.chat.connection_test = None;
                self.chat.connection_test_seq = self.chat.connection_test_seq.wrapping_add(1);
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.session.last_error = None;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Reset to default settings.".to_owned(),
                    UiLocale::Zh => "已恢复默认设置。".to_owned(),
                });
                self.sync_acp_view();
                self.render_chat_full();
                self.sync_settings_inputs();
                self.refresh_mcp();
                self.prewarm_acp();
            }
            Err(err) => {
                self.chat.session.last_error = Some(format!("settings reset failed: {err}"));
                self.render_chat_full();
            }
        }
    }

    /// Tests the chat connection using the current settings draft (including unsaved edits).
    pub(super) fn start_connection_test(&mut self) {
        if !self.chat.settings_mode {
            return;
        }
        self.chat.connection_test_seq = self.chat.connection_test_seq.wrapping_add(1);
        let seq = self.chat.connection_test_seq;
        let mut effective = self.config.clone();
        self.chat.settings_draft.apply_to(&mut effective);
        let cfg = ChatModelConfig::resolve(&effective);
        if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
            let err = match self.locale {
                UiLocale::En => "base URL or model is empty".to_owned(),
                UiLocale::Zh => "Base URL 或模型为空".to_owned(),
            };
            self.chat.connection_test = Some(ConnectionTest::Error(err));
            self.render_chat_full();
            return;
        }
        self.chat.connection_test = Some(ConnectionTest::Pending);
        self.render_chat_full();
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatTestGetSecret { seq, cfg },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_connection_test(seq, cfg, String::new()),
        }
    }

    pub(super) fn spawn_connection_test(&mut self, seq: u64, cfg: ChatModelConfig, key: String) {
        let Some(client) = self.chat_client.clone() else {
            self.chat.connection_test = Some(ConnectionTest::Error(
                "chat HTTP client unavailable".to_owned(),
            ));
            self.render_chat_full();
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = client.test_connection(&cfg, &key).await;
            let _ = tx.send(WorkerEvent::ChatTest {
                tab_id,
                seq,
                result,
            });
        });
    }

    pub(in crate::host) fn chat_connection_test_event(&mut self, seq: u64, result: Result<String, String>) {
        if seq != self.chat.connection_test_seq || !self.chat.settings_mode {
            return;
        }
        self.chat.connection_test = Some(match result {
            Ok(detail) => ConnectionTest::Success(detail),
            Err(err) => ConnectionTest::Error(err),
        });
        self.render_chat_full();
    }

    pub(super) fn active_reasoning_levels(&self) -> Vec<crate::chat::panel_settings::ReasoningLevel> {
        let Some(model) =
            panel_settings::active_model_profile(&self.config, self.panel_settings.as_ref())
        else {
            return Vec::new();
        };
        if !model.reasoning {
            return Vec::new();
        }
        model.reasoning_levels
    }

    pub(super) fn active_saved_model_profile(&self) -> Option<crate::chat::panel_settings::ModelProfile> {
        let saved = self.panel_settings.as_ref()?;
        let profiles = saved.provider_profiles.as_ref()?;
        if profiles.is_empty() {
            return None;
        }
        let profile = saved
            .active_profile
            .as_deref()
            .and_then(|id| profiles.iter().find(|profile| profile.id == id))
            .or_else(|| profiles.first())?;
        let cfg = ChatModelConfig::resolve(&self.config);
        let model_id = cfg.model.trim();
        profile
            .models
            .iter()
            .find(|model| !model_id.is_empty() && model.id.trim() == model_id)
            .cloned()
            .or_else(|| profile.models.first().cloned())
    }

    pub(super) fn persist_reasoning_selection(&mut self, selection: Option<&str>) {
        let Some(mut saved) = self.panel_settings.clone() else {
            return;
        };
        let Some(profiles) = saved.provider_profiles.as_mut() else {
            return;
        };
        if profiles.is_empty() {
            return;
        }
        let active_id = saved.active_profile.clone();
        let profile_index = active_id
            .as_deref()
            .and_then(|id| profiles.iter().position(|profile| profile.id == id))
            .unwrap_or(0);
        let Some(profile) = profiles.get_mut(profile_index) else {
            return;
        };
        let cfg = ChatModelConfig::resolve(&self.config);
        let model_id = cfg.model.trim().to_owned();
        let model_index = profile
            .models
            .iter()
            .position(|model| !model_id.is_empty() && model.id.trim() == model_id)
            .unwrap_or(0);
        let Some(model) = profile.models.get_mut(model_index) else {
            return;
        };
        model.reasoning_selected = selection.map(str::to_owned);
        match saved.save() {
            Ok(()) => {
                self.panel_settings = Some(saved);
                self.rebuild_config_with_overrides();
            }
            Err(err) => {
                self.chat.session.last_error =
                    Some(format!("Could not save reasoning selection: {err}"));
            }
        }
    }

    pub(super) fn quick_model_state(&self) -> (Vec<crate::chat::panel_settings::QuickModelChoice>, usize) {
        let draft =
            SettingsDraft::from_config_with_saved(&self.config, self.panel_settings.as_ref());
        let choices = panel_settings::quick_model_choices(&draft.profiles);
        let cfg = ChatModelConfig::resolve(&self.config);
        let selected = choices
            .iter()
            .position(|choice| {
                choice.profile_id == draft.active_profile && choice.model_id == cfg.model.trim()
            })
            .unwrap_or(0);
        (choices, selected)
    }

    /// Switches the agent backend/preset directly from the header `+` menu, persists the
    /// override and starts a fresh Agent conversation.
    pub(super) fn apply_agent_choice(&mut self, backend: &str, agent: Option<&str>) {
        let mut draft =
            SettingsDraft::from_config_with_saved(&self.config, self.panel_settings.as_ref());
        draft.agent_backend = backend.to_owned();
        if let Some(agent) = agent {
            draft.acp_agent = agent.to_owned();
        }
        let backend_eff = crate::config::AgentBackend::parse(backend);
        let agent_eff = crate::config::normalize_acp_agent_preset(&draft.acp_agent);
        let base = self.base_winc_config();
        let overrides = self.with_preserved_prefs(draft.to_overrides(&base));
        let result = if overrides.is_empty() {
            panel_settings::remove_stored().map(|_| None)
        } else {
            overrides.clone().save().map(|_| Some(overrides))
        };
        match result {
            Ok(saved) => {
                // Existing conversations keep their own ACP agent; only the new/reset active tab
                // gets the chosen backend/preset.
                self.freeze_conversation_agents(None);
                self.panel_settings = saved;
                self.rebuild_config_with_overrides();
                self.open_new_chat_tab_with_agent(
                    crate::chat::WorkMode::Agent,
                    true,
                    Some((backend_eff, agent_eff.clone())),
                );
                if backend_eff == crate::config::AgentBackend::Rig {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Switched to Default Agent (rig-agent).".to_owned(),
                        UiLocale::Zh => "已切换到默认 Agent（rig-agent）。".to_owned(),
                    });
                    self.render_chat_full();
                    self.focus_chat_input();
                    return;
                }
                let agent_label = page::acp_agent_label(&agent_eff, self.locale);
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Switched to ACP agent: {agent_label}"),
                    UiLocale::Zh => format!("已切换 ACP agent：{agent_label}"),
                });
                let acp_config = self.active_acp_config();
                if agent_eff == "custom" && acp_config.acp_command_line().is_none() {
                    self.chat.settings_mode = true;
                    self.chat.settings_tab = crate::chat::SettingsTab::Agent;
                    self.chat.settings_draft = SettingsDraft::from_config_with_saved(
                        &self.config,
                        self.panel_settings.as_ref(),
                    );
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => {
                            "Enter the Custom ACP command in Agent & context settings.".to_owned()
                        }
                        UiLocale::Zh => {
                            "请在“Agent 与上下文”设置中填写自定义 ACP 命令。".to_owned()
                        }
                    });
                    self.render_chat_full();
                    return;
                }
                self.render_chat_full();
                self.focus_chat_input();
                self.prewarm_acp();
            }
            Err(err) => {
                self.chat.session.last_error = Some(format!("Could not switch agent: {err}"));
                self.render_chat_full();
            }
        }
    }

    pub(super) fn open_model_settings(&mut self) {
        self.chat.settings_mode = true;
        self.chat.history_mode = false;
        self.chat.settings_tab = crate::chat::SettingsTab::Model;
        self.chat.settings_draft =
            SettingsDraft::from_config_with_saved(&self.config, self.panel_settings.as_ref());
        self.chat.connection_test = None;
        self.chat.connection_test_seq = self.chat.connection_test_seq.wrapping_add(1);
        self.chat.model_picker = None;
        self.chat.pending_models_profile = None;
        self.chat.session.last_error = None;
        self.chat.session.notice = None;
        self.render_chat_full();
    }

    pub(super) fn apply_quick_model_choice(&mut self, index: usize) {
        if self.chat.session.streaming {
            return;
        }
        let mut draft =
            SettingsDraft::from_config_with_saved(&self.config, self.panel_settings.as_ref());
        let choices = panel_settings::quick_model_choices(&draft.profiles);
        if index >= choices.len() {
            if index == choices.len() {
                self.open_model_settings();
            }
            return;
        }
        let Some(choice) = choices.get(index).cloned() else {
            return;
        };
        let Some(profile) = draft
            .profiles
            .iter_mut()
            .find(|profile| profile.id == choice.profile_id)
        else {
            return;
        };
        let old_chat = profile.chat_model.trim().to_owned();
        profile.chat_model = choice.model_id.clone();
        if profile.completion_model.trim().is_empty() || profile.completion_model.trim() == old_chat
        {
            profile.completion_model = choice.model_id.clone();
        }
        draft.active_profile = choice.profile_id.clone();
        let base = self.base_winc_config();
        let overrides = self.with_preserved_prefs(draft.to_overrides(&base));
        let result = if overrides.is_empty() {
            panel_settings::remove_stored().map(|_| None)
        } else {
            overrides.clone().save().map(|_| Some(overrides))
        };
        match result {
            Ok(saved) => {
                self.panel_settings = saved;
                self.rebuild_config_with_overrides();
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.session.last_error = None;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!(
                        "Switched model: {} · {}",
                        choice.profile_name, choice.model_id
                    ),
                    UiLocale::Zh => {
                        format!("已切换模型：{} · {}", choice.profile_name, choice.model_id)
                    }
                });
                self.render_chat_full();
            }
            Err(err) => {
                self.chat.session.last_error = Some(format!("Could not switch model: {err}"));
                self.render_chat_full();
            }
        }
    }

    pub(super) fn reasoning_effort_for_request(&self) -> Option<String> {
        let levels = self.active_reasoning_levels();
        self.chat
            .reasoning_effort
            .as_ref()
            .filter(|effort| levels.iter().any(|level| level.api_value == **effort))
            .cloned()
    }
}
