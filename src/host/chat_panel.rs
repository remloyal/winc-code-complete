//! Chat panel and built-in Agent host controller: page lifecycle, streaming updates,
//! context attach, code apply, tool-calling agent loop with approvals and change review,
//! session history and secrets (implemented on `Engine`).

use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

use crate::autocomplete::lsp_context::{
    file_uri_from_path, lsp_range_to_chars, parse_lsp_document_symbols, parse_lsp_locations,
    to_lsp_position, LspEncoding,
};
use crate::autocomplete::WorkerEvent;
use crate::chat::llm::{ChatModelConfig, ChatTurnResult};
use crate::chat::mentions::{self, Mention};
use crate::chat::page;
use crate::chat::panel_settings::{
    self, approval_policy_name, SettingsDraft, ACP_AGENT_VALUES, APPROVAL_VALUES, BACKEND_VALUES,
    PROVIDER_VALUES,
};
use crate::chat::rules;
use crate::chat::session::{
    extract_first_code_block, ApplyTarget, ChatMessage, ContextItem, ToolCall, CHAT_SYSTEM_PROMPT,
};
use crate::chat::tools;
use crate::chat::{
    commands, ChatEditorPurpose, ConnectionTest, EditedFile, PendingApproval, CHAT_FLUSH_INTERVAL,
};
use crate::config::{apply_autocomplete_role, PluginConfig};
use crate::i18n::UiLocale;
use crate::rpc::Position;
use crate::{log_debug, log_warn};

use super::{
    AgentLspKind, BackgroundTerminalAction, Engine, PendingRpcEntry, PendingRpcRequest,
    StagedPatchWrite,
};

const LOG_VIEW_MAX_CHARS: usize = 80_000;

enum DirectPatchAction {
    Delete {
        path: std::path::PathBuf,
        display: String,
    },
    Move {
        from: std::path::PathBuf,
        from_display: String,
        to: std::path::PathBuf,
        to_display: String,
        content: Option<String>,
    },
}

impl Engine {
    pub fn chat_worker_event(
        &mut self,
        seq: u64,
        delta: Option<String>,
        done: Option<Result<ChatTurnResult, String>>,
    ) {
        if seq != self.chat.stream_seq || !self.chat.session.streaming {
            return;
        }
        if let Some(text) = delta {
            self.chat.session.append_delta(&text);
            if self.chat.open {
                self.chat.dirty_stream = true;
                if self.chat.flush_at.is_none() {
                    self.chat.flush_at = Some(Instant::now() + CHAT_FLUSH_INTERVAL);
                }
            }
            return;
        }
        let Some(result) = done else {
            return;
        };
        self.chat.task = None;
        let turn_usage = match &result {
            Ok(turn) => turn.usage.clone(),
            Err(_) => None,
        };
        if let Some(usage) = &turn_usage {
            self.chat.session.record_usage(usage);
        }
        if self.chat.agent_turn_active {
            match result {
                Ok(turn) if !turn.tool_calls.is_empty() => {
                    self.chat
                        .session
                        .push_assistant_tool_calls(turn.content, turn.tool_calls.clone());
                    if let Some(usage) = turn_usage {
                        self.chat
                            .session
                            .set_last_usage_with_model(usage, self.chat.stream_model.clone());
                    }
                    self.chat.agent_in_flight.clear();
                    self.chat.pending_tool_calls = turn.tool_calls.into_iter().collect();
                    self.render_chat_full();
                    self.process_next_tool_call();
                }
                Ok(turn) => {
                    let conv_id = self.chat.session.current().id;
                    let formatted = if turn.content.trim().is_empty() {
                        Err("Empty response from model".to_owned())
                    } else {
                        Ok(turn.content)
                    };
                    let ok = formatted.is_ok();
                    let before = self.chat.session.current().messages.len();
                    self.chat.session.finish_stream(formatted);
                    if ok {
                        if self.chat.session.current().messages.len() > before {
                            if let Some(usage) = turn_usage {
                                self.chat.session.set_last_usage_with_model(
                                    usage,
                                    self.chat.stream_model.clone(),
                                );
                            }
                        }
                        if let Some(target) = self.chat.pending_apply_target.take() {
                            let msg_idx =
                                self.chat.session.current().messages.len().saturating_sub(1);
                            self.chat.apply_targets.insert((conv_id, msg_idx), target);
                        }
                    } else {
                        self.chat.pending_apply_target = None;
                    }
                    self.chat.agent_turn_active = false;
                    self.chat.agent_steps = 0;
                    self.chat.pending_tool_calls.clear();
                    self.chat.agent_in_flight.clear();
                    self.chat.pending_approval = None;
                    self.render_chat_full();
                    if ok {
                        self.maybe_start_title_generation(conv_id);
                    }
                }
                Err(err) => {
                    let formatted = self.format_chat_error(&err);
                    self.finish_chat_error(formatted);
                }
            }
            return;
        }

        let conv_id = self.chat.session.current().id;
        let formatted = result
            .map(|turn| turn.content)
            .map_err(|e| self.format_chat_error(&e));
        let ok = formatted.is_ok();
        let before = self.chat.session.current().messages.len();
        self.chat.session.finish_stream(formatted);
        if ok {
            if self.chat.session.current().messages.len() > before {
                if let Some(usage) = turn_usage {
                    self.chat
                        .session
                        .set_last_usage_with_model(usage, self.chat.stream_model.clone());
                }
            }
            if let Some(target) = self.chat.pending_apply_target.take() {
                let msg_idx = self.chat.session.current().messages.len().saturating_sub(1);
                self.chat.apply_targets.insert((conv_id, msg_idx), target);
            }
        } else {
            self.chat.pending_apply_target = None;
        }
        self.render_chat_full();
        if ok {
            self.maybe_start_title_generation(conv_id);
        }
    }

    fn maybe_start_title_generation(&mut self, conv_id: u64) {
        if !self.config.auto_title {
            return;
        }
        if self.chat.agent_mode && self.active_acp_backend() {
            return;
        }
        let Some((old_title, first_user)) = self
            .chat
            .session
            .conversations
            .iter()
            .find(|conv| conv.id == conv_id)
            .and_then(|conv| {
                let mut users = conv
                    .messages
                    .iter()
                    .filter(|message| message.role == "user");
                let first = users.next()?;
                if users.next().is_some() {
                    return None;
                }
                Some((conv.title.clone(), first.content.clone()))
            })
        else {
            return;
        };
        if old_title != crate::chat::session::title_from_user_text(&first_user) {
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        if cfg.base_url.trim().is_empty() || cfg.model.trim().is_empty() {
            return;
        }
        let messages = crate::chat::title::build_title_messages(&first_user);
        self.chat.title_generation = self.chat.title_generation.wrapping_add(1);
        let generation = self.chat.title_generation;
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatTitleGetSecret {
                            conversation_id: conv_id,
                            generation,
                            old_title,
                            cfg,
                            messages,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => {
                self.spawn_title_task(conv_id, generation, old_title, cfg, String::new(), messages)
            }
        }
    }

    fn spawn_title_task(
        &mut self,
        conversation_id: u64,
        generation: u64,
        old_title: String,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = client
                .generate_title(&cfg, &key, &messages)
                .await
                .map_err(|e| format!("{}: {}", e.short_label(), e.detail()));
            let _ = tx.send(WorkerEvent::ChatTitle {
                tab_id,
                conversation_id,
                generation,
                old_title,
                result,
            });
        });
    }

    pub(super) fn chat_title_event(
        &mut self,
        conversation_id: u64,
        generation: u64,
        old_title: String,
        result: Result<String, String>,
    ) {
        if generation != self.chat.title_generation {
            return;
        }
        if let Ok(raw) = result {
            if let Some(title) = crate::chat::title::clean_title(&raw) {
                if self
                    .chat
                    .session
                    .set_generated_title(conversation_id, &old_title, &title)
                    && self.chat.open
                {
                    self.render_chat_full();
                }
            }
        }
    }

    pub fn chat_next_wake_deadline(&self) -> Option<Instant> {
        self.chat.flush_at
    }

    pub fn chat_on_timer_tick(&mut self) {
        let Some(due) = self.chat.flush_at else {
            return;
        };
        if Instant::now() < due {
            return;
        }
        self.chat.flush_at = None;
        self.flush_chat();
    }

    pub fn chat_on_settings_changed(&mut self) {
        self.chat.mcp_prompt_lookup = None;
        self.refresh_chat_commands();
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn refresh_chat_commands(&mut self) {
        let loaded = commands::load_commands(self.workspace_root.as_deref());
        self.chat.session.custom_command_entries = loaded
            .iter()
            .map(|command| (command.name.clone(), command.description.clone()))
            .collect();
        self.chat.session.custom_commands =
            loaded.into_iter().map(|command| command.name).collect();
    }

    /// Handles chat-related Winc notifications; returns `true` if the message was consumed.
    pub fn chat_handle_notification(&mut self, method: &str, params: &Value) -> bool {
        match method {
            "winc/pageOpened"
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) =>
            {
                self.chat.open = true;
                self.chat.history_mode = false;
                self.chat.session.history_query.clear();
                page::set_chat_search(false, String::new());
                self.refresh_chat_commands();
                self.render_chat_full();
                if self.chat.agent_mode
                    && self.active_acp_backend()
                {
                    self.prewarm_acp();
                }
                true
            }
            "winc/pageClosed"
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) =>
            {
                self.chat.open = false;
                self.chat.dirty_full = false;
                self.chat.dirty_stream = false;
                self.chat.flush_at = None;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.save_tabs_state();
                page::set_chat_search(false, String::new());
                true
            }
            "winc/input" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) {
                    let id = params.get("id").and_then(Value::as_str);
                    let value = params
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if id == Some(page::INPUT_ID) {
                        self.chat.session.draft = value;
                        if self.chat.open {
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": "slash_panel",
                                    "node": page::slash_panel_node(&self.chat.session, self.locale)
                                }),
                            );
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": "mention_panel",
                                    "node": page::mention_panel_node(
                                        &self.chat.session,
                                        self.workspace_root.as_deref(),
                                        self.locale
                                    )
                                }),
                            );
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": "acp_command_bar",
                                    "node": page::acp_command_bar(&self.chat.session, self.locale)
                                }),
                            );
                        }
                    } else if id == Some("chat_search") {
                        page::set_chat_search(true, value);
                        if self.chat.open {
                            self.render_chat_root_update();
                        }
                    } else if id == Some(page::HISTORY_SEARCH_ID) {
                        self.chat.session.history_query = value;
                        self.chat.session.history_limit = 8;
                        if self.chat.history_mode {
                            self.rpc.notify(
                                "winc/update",
                                json!({
                                    "page": page::PAGE_ID,
                                    "id": page::HISTORY_LIST_ID,
                                    "node": page::history_list_node(&self.chat.session, self.locale)
                                }),
                            );
                        }
                    } else if id == Some(page::MODEL_PICKER_SEARCH_ID) {
                        if let Some(picker) = self.chat.model_picker.as_mut() {
                            picker.query = value;
                            self.refresh_model_picker_list();
                        }
                    } else if id == Some(page::ACP_OPTION_SEARCH_ID) {
                        if let Some(picker) = self.chat.acp_option_picker.as_mut() {
                            picker.query = value;
                        }
                        self.refresh_acp_option_list();
                    } else if id == Some(page::ACP_SESSION_SEARCH_ID) {
                        if let Some(picker) = self.chat.acp_session_picker.as_mut() {
                            picker.query = value;
                        }
                        self.refresh_acp_session_list();
                    } else if let Some(id) = id {
                        self.apply_settings_input(id, &value);
                    }
                }
                // Do not re-render input on each keystroke (would fight IME/caret).
                true
            }
            "winc/paste" => {
                if params.get("page").and_then(Value::as_str) != Some(page::PAGE_ID)
                    || params.get("id").and_then(Value::as_str) != Some(page::INPUT_ID)
                {
                    return false;
                }
                let data = params.get("data").and_then(Value::as_str).unwrap_or("");
                let mime = params
                    .get("mime")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                match crate::chat::image::ImageAttachment::from_base64(mime, data, None) {
                    Ok(image) => {
                        let name = image.name.clone();
                        if let Err(err) = self.chat.session.attach_image(image) {
                            self.chat.session.notice = Some(err);
                        } else {
                            self.chat.session.notice = Some(match self.locale {
                                UiLocale::En => format!("Pasted image {name}."),
                                UiLocale::Zh => format!("已粘贴图片 {name}。"),
                            });
                        }
                    }
                    Err(err) => {
                        self.chat.session.notice = Some(format!("image: {err}"));
                    }
                }
                if self.chat.open {
                    self.render_chat_full();
                    self.focus_chat_input();
                }
                true
            }
            "winc/drop" => {
                if params.get("page").and_then(Value::as_str) != Some(page::PAGE_ID) {
                    return false;
                }
                let id = params.get("id").and_then(Value::as_str).unwrap_or("");
                if !matches!(id, page::INPUT_ID | page::CHAT_ROOT_ID | "composer_box") {
                    return false;
                }
                let paths: Vec<String> = params
                    .get("paths")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                self.attach_dropped_paths(&paths);
                true
            }
            "winc/submit" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID)
                    && params.get("id").and_then(Value::as_str) == Some(page::INPUT_ID)
                {
                    if let Some(value) = params.get("value").and_then(Value::as_str) {
                        self.chat.session.draft = value.to_owned();
                    }
                    self.start_chat_turn();
                }
                true
            }
            "winc/change" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) {
                    if let Some(id) = params.get("id").and_then(Value::as_str) {
                        let id = id.to_owned();
                        let value = params.get("value").cloned().unwrap_or(Value::Null);
                        self.handle_chat_change(&id, &value);
                    }
                    true
                } else {
                    false
                }
            }
            "winc/click" | "winc/activate" => {
                if params.get("page").and_then(Value::as_str) != Some(page::PAGE_ID) {
                    return false;
                }
                if params.get("url").and_then(Value::as_str).is_some() {
                    return false;
                }
                if let Some(id) = params.get("id").and_then(Value::as_str) {
                    let id = id.to_owned();
                    self.handle_chat_action(&id);
                }
                true
            }
            "winc/action" => {
                let Some(action) = params.get("action").and_then(Value::as_str) else {
                    return false;
                };
                match action {
                    "add-selection" => {
                        self.request_chat_editor(ChatEditorPurpose::Attach);
                        self.show_chat_page(true);
                        true
                    }
                    "attach-image" => {
                        let context = &params["context"];
                        let mut paths: Vec<String> = Vec::new();
                        if let Some(path) = context
                            .get("path")
                            .or_else(|| context.pointer("/remote/path"))
                            .and_then(Value::as_str)
                        {
                            paths.push(path.to_owned());
                        }
                        if let Some(list) = context.get("paths").and_then(Value::as_array) {
                            for (index, value) in list.iter().enumerate() {
                                if let Some(path) = value.as_str() {
                                    paths.push(path.to_owned());
                                } else if let Some(path) = context
                                    .get("remote")
                                    .and_then(|remote| remote.get(index))
                                    .and_then(|entry| entry.get("path"))
                                    .and_then(Value::as_str)
                                {
                                    paths.push(path.to_owned());
                                }
                            }
                        }
                        self.attach_dropped_paths(&paths);
                        self.show_chat_page(true);
                        true
                    }
                    "explain" | "fix" => {
                        let prompt = if action == "explain" {
                            "/explain"
                        } else {
                            "/fix"
                        };
                        self.show_chat_page(true);
                        self.request_chat_editor(ChatEditorPurpose::QuickAction {
                            prompt: prompt.to_owned(),
                        });
                        true
                    }
                    "chat" => {
                        self.show_chat_page(true);
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    pub(super) fn chat_handle_response(&mut self, request: PendingRpcRequest, msg: &Value) {
        match request {
            PendingRpcRequest::ChatGetSecret {
                seq,
                cfg,
                messages,
                tools,
            } => {
                if seq == self.chat.stream_seq && self.chat.session.streaming {
                    let key = msg
                        .get("result")
                        .and_then(|r| r.get("value"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    if cfg.provider.requires_api_key() && key.trim().is_empty() {
                        let err = match self.locale {
                            UiLocale::En => {
                                "No API key configured for the chat model (set it in plugin settings)"
                                    .to_owned()
                            }
                            UiLocale::Zh => {
                                "聊天模型未配置 API Key（请在插件设置中填写）".to_owned()
                            }
                        };
                        self.finish_chat_error(err);
                    } else {
                        self.spawn_chat_task(seq, cfg, key, messages, tools);
                    }
                }
            }
            PendingRpcRequest::AgentSubagentGetSecret {
                call_id,
                cfg,
                task,
                max_steps,
            } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let key = msg
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    self.append_agent_tool_result(
                        &call_id,
                        "Error: No API key configured for the subagent model.",
                    );
                    self.process_next_tool_call();
                } else {
                    self.spawn_subagent_task(call_id, cfg, key, task, max_steps);
                }
            }
            PendingRpcRequest::ChatTestGetSecret { seq, cfg } => {
                if seq != self.chat.connection_test_seq || !self.chat.settings_mode {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    let err = match self.locale {
                        UiLocale::En => {
                            "missing API key — set it in Settings → Plugins → Winc Complete"
                                .to_owned()
                        }
                        UiLocale::Zh => {
                            "缺少 API Key，请在 设置 → 插件 → Winc Complete 中填写".to_owned()
                        }
                    };
                    self.chat.connection_test = Some(ConnectionTest::Error(err));
                    self.render_chat_full();
                } else {
                    self.spawn_connection_test(seq, cfg, key);
                }
            }
            PendingRpcRequest::ChatTitleGetSecret {
                conversation_id,
                generation,
                old_title,
                cfg,
                messages,
            } => {
                if generation != self.chat.title_generation {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    return;
                }
                self.spawn_title_task(conversation_id, generation, old_title, cfg, key, messages);
            }
            PendingRpcRequest::ChatProfileModelsGetSecret { profile_id, cfg } => {
                if !self.chat.settings_mode {
                    return;
                }
                let key = msg
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let secret = ChatModelConfig::resolve(&cfg).api_key_secret;
                let key = secret.map(|_| key);
                self.spawn_profile_models(profile_id, cfg, key);
            }
            PendingRpcRequest::ChatGetEditor { purpose } => {
                self.handle_chat_editor_result(purpose, msg);
            }
            PendingRpcRequest::ChatPickAuthMethod { methods } => {
                if let Some(method) = msg
                    .pointer("/result/index")
                    .and_then(Value::as_u64)
                    .and_then(|index| methods.get(index as usize))
                {
                    self.sign_in_acp_method(method.clone());
                }
            }
            PendingRpcRequest::AcpAuthTerminalOpen { method_id, name } => {
                self.handle_acp_auth_terminal_open(&method_id, &name, msg);
            }
            PendingRpcRequest::EditorCommand { call_id, command } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = if let Some(err) = msg.get("error") {
                    format!(
                        "Error: {}",
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("command failed")
                    )
                } else {
                    let ran = msg
                        .pointer("/result/ran")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    format!("Editor command `{command}` ran: {ran}")
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::EditorKeys { call_id, keys } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = if let Some(err) = msg.get("error") {
                    format!(
                        "Error: {}",
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("sendKeys failed")
                    )
                } else {
                    format!("Sent editor keys: {keys}")
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::NextEditGetSecret {
                cfg,
                document,
                revision,
                before,
            } => {
                let key = msg
                    .pointer("/result/value")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                if cfg.provider.requires_api_key() && key.trim().is_empty() {
                    self.chat.next_edit_pending = false;
                    self.next_edit_notice(match self.locale {
                        UiLocale::En => "Next edit: missing API key for the chat model.",
                        UiLocale::Zh => "下一处编辑：缺少对话模型的 API Key。",
                    });
                } else {
                    self.spawn_next_edit(cfg, key, document, revision, before);
                }
            }
            PendingRpcRequest::ChatChooseFile { purpose } => {
                self.handle_chat_choose_file(purpose, msg);
            }
            PendingRpcRequest::ChatApplyEdit => {
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_owned();
                    log_warn!("chat applyEdit failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => {
                            format!("Apply failed: {detail}. Tip: click in the code editor first, or select code, then Apply again.")
                        }
                        UiLocale::Zh => {
                            format!("应用失败：{detail}。提示：先在代码编辑器中点击或选中代码，再点「应用代码」。")
                        }
                    });
                } else {
                    self.chat.session.last_error = None;
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Applied code to editor (Ctrl+Z to undo).".to_owned(),
                        UiLocale::Zh => "已应用到编辑器（可用 Ctrl+Z 撤销）。".to_owned(),
                    });
                }
                self.render_chat_full();
            }
            PendingRpcRequest::AgentWrite {
                call_id,
                abs_path,
                display_path,
                tool,
                before,
                after,
            } => self.on_agent_write_response(
                &call_id,
                &abs_path,
                &display_path,
                &tool,
                (before, after),
                msg,
            ),
            PendingRpcRequest::AgentPatchWrite {
                call_id,
                files,
                index,
                results,
            } => self.on_agent_patch_write_response(&call_id, files, index, results, msg),
            PendingRpcRequest::AgentRun { call_id, command } => {
                self.on_agent_run_response(&call_id, &command, msg)
            }
            PendingRpcRequest::AgentReview { keep } => self.on_agent_review_response(keep, msg),
            PendingRpcRequest::AgentHunkWrite {
                abs,
                prev_after,
                hunk_index,
                prev_active,
            } => self.on_agent_hunk_write_response(&abs, &prev_after, hunk_index, prev_active, msg),
            PendingRpcRequest::AgentRevertFile { abs, hunk_index } => {
                self.on_agent_revert_file_response(&abs, hunk_index, msg)
            }
            PendingRpcRequest::AgentSymbols { call_id } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = match msg.get("result") {
                    Some(result) => tools::format_lsp_symbols(result),
                    None => "Error: getSymbols request failed".to_owned(),
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::AgentLsp { call_id, kind } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let lsp_result = msg.get("result").and_then(|r| r.get("result"));
                let text = match lsp_result {
                    Some(result) if !result.is_null() => match kind {
                        AgentLspKind::Diagnostics => {
                            tools::format_lsp_diagnostics(&self.active_display_path(), result)
                        }
                        AgentLspKind::References => {
                            let locations = parse_lsp_locations(result);
                            if locations.is_empty() {
                                "No references found.".to_owned()
                            } else {
                                let mut out = Vec::new();
                                for loc in locations.iter().take(100) {
                                    let display =
                                        crate::autocomplete::lsp_context::format_display_path(
                                            &loc.path,
                                            self.workspace_root.as_deref(),
                                        );
                                    out.push(format!("{}:{}", display, loc.start_line));
                                }
                                tools::truncate_output(
                                    &out.join("\n"),
                                    tools::MAX_TOOL_RESULT_CHARS,
                                )
                            }
                        }
                    },
                    _ => match kind {
                        AgentLspKind::Diagnostics => "No diagnostics available.".to_owned(),
                        AgentLspKind::References => "No references found.".to_owned(),
                    },
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::AgentBackgroundOpen { call_id, command } => {
                let (text, started_id) = if let Some(err) = msg.get("error") {
                    (
                        format!(
                            "Error: {}",
                            err.get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("openTerminal failed")
                        ),
                        None,
                    )
                } else if let Some(id) = msg.pointer("/result/id").and_then(Value::as_u64) {
                    (
                        format!(
                            "Started background command in terminal {id}: {command}. Use read_terminal_output with id={id} to inspect output."
                        ),
                        Some(id),
                    )
                } else {
                    (
                        "Error: openTerminal did not return a terminal id.".to_owned(),
                        None,
                    )
                };
                if let Some(id) = started_id {
                    self.chat.track_background_terminal(id, &command);
                }
                if !self.chat.agent_turn_active {
                    return;
                }
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::AgentTerminalOutput { call_id, id } => {
                if !self.chat.agent_turn_active {
                    return;
                }
                let text = if let Some(err) = msg.get("error") {
                    format!(
                        "Error: {}",
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("terminalOutput failed")
                    )
                } else {
                    tools::format_terminal_output(id, msg.get("result").unwrap_or(&Value::Null))
                };
                self.append_agent_tool_result(&call_id, &text);
                self.process_next_tool_call();
            }
            PendingRpcRequest::BackgroundTerminalControl { id, action } => {
                self.on_background_terminal_control(id, action, msg);
            }
            PendingRpcRequest::AgentDiff => {
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request refused");
                    log_warn!("chat showDiff failed: {}", detail);
                    self.rpc.show_notice(match self.locale {
                        UiLocale::En => "Could not open the diff view.",
                        UiLocale::Zh => "无法打开差异视图。",
                    });
                }
            }
            PendingRpcRequest::ChatShowPage => {
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("request refused");
                    log_warn!("chat showPage failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => format!(
                            "Could not open the panel automatically ({detail}). Use the tab bar button or Ctrl+Alt+C."
                        ),
                        UiLocale::Zh => format!(
                            "无法自动打开面板（{detail}），请点击标签栏对话按钮或按 Ctrl+Alt+C。"
                        ),
                    });
                    self.rpc.show_notice(match self.locale {
                        UiLocale::En => {
                            "Could not open the panel automatically — use the tab bar chat button."
                        }
                        UiLocale::Zh => "无法自动打开面板，请点击标签栏的对话按钮。",
                    });
                    if self.chat.open {
                        self.render_chat_full();
                    }
                }
            }
            PendingRpcRequest::ChatRename { id } => {
                if let Some(title) = msg.get("result").and_then(Value::as_str) {
                    self.chat.session.rename_conversation(id, title);
                }
                self.render_chat_full();
            }
            PendingRpcRequest::ChatExportWrite {
                abs_path,
                display_path,
            } => {
                self.chat.export_pending = false;
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("export failed");
                    log_warn!("chat export writeFile failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => format!("Export failed: {detail}"),
                        UiLocale::Zh => format!("导出失败：{detail}"),
                    });
                    self.chat.session.notice = None;
                    self.render_chat_full();
                } else {
                    self.chat.export_pending = true;
                    let id = self.alloc_id();
                    self.pending.insert(
                        id,
                        PendingRpcEntry {
                            sent_at: Instant::now(),
                            tab_id: self.active_tab_id,
                            request: PendingRpcRequest::ChatExportKeep { display_path },
                        },
                    );
                    self.rpc
                        .request(id, "winc/keepChanges", json!({ "paths": [abs_path] }));
                }
            }
            PendingRpcRequest::ChatExportKeep { display_path } => {
                self.chat.export_pending = false;
                if let Some(err) = msg.get("error") {
                    let detail = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("export failed");
                    log_warn!("chat export keepChanges failed: {}", detail);
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => format!("Export failed: {detail}"),
                        UiLocale::Zh => format!("导出失败：{detail}"),
                    });
                    self.chat.session.notice = None;
                } else {
                    self.chat.session.last_error = None;
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => format!("Exported to {display_path}"),
                        UiLocale::Zh => format!("已导出到 {display_path}"),
                    });
                }
                self.render_chat_full();
            }
            PendingRpcRequest::ChatResolveSymbols => self.on_symbol_lookup_response(msg),
            PendingRpcRequest::AcpWrite {
                request_id,
                conn,
                abs_path,
                display_path,
                before,
                after,
            } => self.acp_write_response(
                &request_id,
                &conn,
                (&abs_path, &display_path),
                (before, after),
                msg,
            ),
            _ => {}
        }
    }

    /// Drills into a command group (`/morph:`, `/goal`, `/dcp-` …), keeping the slash palette
    /// open with the next-level commands.
    fn open_acp_command_group(&mut self, prefix: &str) {
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        if !(self.chat.agent_mode && self.active_acp_backend())
        {
            return;
        }
        let lower = prefix.to_ascii_lowercase();
        let Some((has_command, colon_children, hyphen_children)) =
            self.chat.acp.as_ref().map(|rt| {
                let colon_needle = format!("{lower}:");
                let hyphen_needle = format!("{lower}-");
                let mut exact = false;
                let mut colon = false;
                let mut hyphen = false;
                for command in &rt.commands {
                    let name = command.name.to_ascii_lowercase();
                    exact |= name == lower;
                    colon |= name.starts_with(&colon_needle);
                    hyphen |= name.starts_with(&hyphen_needle);
                }
                (exact, colon, hyphen)
            })
        else {
            return;
        };
        if !colon_children && !hyphen_children {
            return;
        }
        let text = if has_command {
            format!("/{prefix}")
        } else if colon_children {
            format!("/{prefix}:")
        } else {
            format!("/{prefix}-")
        };
        self.chat.session.show_help = false;
        self.chat.session.draft = text.clone();
        self.set_chat_input(&text);
        self.render_chat_full();
        self.focus_chat_input();
    }

    /// Applies a clickable argument choice from an enumerated ACP command hint, inserting the
    /// completed command into the composer without sending it.
    fn apply_acp_argument_choice(&mut self, index: usize) {
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        if !(self.chat.agent_mode && self.active_acp_backend())
        {
            return;
        }
        let draft = self.chat.session.draft.trim().to_owned();
        let Some(name) = draft
            .split_whitespace()
            .next()
            .and_then(|token| token.strip_prefix('/'))
        else {
            return;
        };
        let Some(command) = self.chat.acp.as_ref().and_then(|rt| {
            rt.commands
                .iter()
                .find(|command| command.name.eq_ignore_ascii_case(name))
                .cloned()
        }) else {
            return;
        };
        let Some(choice) = crate::acp::command_argument_choices(&command)
            .into_iter()
            .nth(index)
        else {
            return;
        };
        let text = format!("/{} {} ", command.name, choice);
        self.chat.session.show_help = false;
        self.chat.session.draft = text.clone();
        self.set_chat_input(&text);
        self.render_chat_full();
        self.focus_chat_input();
    }

    fn acp_can_queue(&self) -> bool {
        self.chat.agent_mode
            && self.active_acp_backend()
            && (self.chat.acp.is_some() || self.chat.acp_prewarm_seq.is_some())
    }

    /// Queues the current composer content while an ACP turn is running.
    fn enqueue_acp_followup(&mut self) {
        let text = self.chat.session.draft.trim().to_owned();
        if text.is_empty() {
            return;
        }
        let context = std::mem::take(&mut self.chat.session.attached);
        let images = std::mem::take(&mut self.chat.session.attached_images);
        self.chat.session.draft.clear();
        self.chat.acp_queue_next_id = self.chat.acp_queue_next_id.wrapping_add(1).max(1);
        let id = self.chat.acp_queue_next_id;
        self.chat.acp_queue.push(crate::chat::AcpQueuedMessage {
            id,
            text,
            context,
            images,
            paused: false,
        });
        self.set_chat_input("");
        self.render_chat_full();
        self.focus_chat_input();
    }

    /// Removes a queued message and sends it through the normal composer path when idle.
    fn send_acp_queued_message(&mut self, id: u64) -> bool {
        let Some(index) = self
            .chat
            .acp_queue
            .iter()
            .position(|item| item.id == id)
        else {
            return false;
        };
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return false;
        }
        let item = self.chat.acp_queue.remove(index);
        let text = item.text;
        self.chat.session.draft = text.clone();
        self.chat.session.attached = item.context;
        self.chat.session.attached_images = item.images;
        self.chat.session.notice = None;
        self.start_chat_turn();
        if self.chat.session.draft.trim() == text.trim() && !self.chat.session.streaming {
            let context = std::mem::take(&mut self.chat.session.attached);
            let images = std::mem::take(&mut self.chat.session.attached_images);
            self.chat.session.draft.clear();
            self.chat.acp_queue.insert(
                index,
                crate::chat::AcpQueuedMessage {
                    id,
                    text,
                    context,
                    images,
                    paused: true,
                },
            );
            self.set_chat_input("");
            self.render_chat_full();
            return false;
        }
        true
    }

    fn clear_acp_queue(&mut self) {
        self.chat.acp_queue.clear();
        self.chat.acp_send_after_stop = None;
    }

    pub(super) fn acp_pause_queue(&mut self) {
        for item in &mut self.chat.acp_queue {
            item.paused = true;
        }
        self.chat.acp_send_after_stop = None;
    }

    /// Sends the next queued message after a turn ends, or pauses the queue after Stop/error.
    pub(super) fn acp_queue_after_turn(&mut self, cancelled: bool) {
        let explicit = self.chat.acp_send_after_stop.take();
        if explicit.is_some() {
            for item in &mut self.chat.acp_queue {
                item.paused = false;
            }
        } else if cancelled {
            self.acp_pause_queue();
            self.render_chat_full();
            return;
        }
        let target = explicit.or_else(|| {
            self.chat
                .acp_queue
                .iter()
                .find(|item| !item.paused)
                .map(|item| item.id)
        });
        if let Some(id) = target {
            if self.send_acp_queued_message(id) {
                return;
            }
        }
        self.render_chat_full();
    }

    fn acp_queue_remove(&mut self, id: u64) {
        self.chat.acp_queue.retain(|item| item.id != id);
        if self.chat.acp_send_after_stop == Some(id) {
            self.chat.acp_send_after_stop = None;
        }
        self.render_chat_full();
    }

    fn acp_queue_stop_send(&mut self, id: u64) {
        if !self.chat.acp_queue.iter().any(|item| item.id == id) {
            return;
        }
        if self.chat.session.streaming {
            if !self.acp_can_queue() {
                return;
            }
            self.chat.acp_send_after_stop = Some(id);
            for item in &mut self.chat.acp_queue {
                item.paused = false;
            }
            self.stop_acp_turn();
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Stopping the current reply…".to_owned(),
                UiLocale::Zh => "正在停止当前回复…".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        self.acp_queue_send_now(id);
    }

    fn acp_queue_send_now(&mut self, id: u64) {
        if !self.chat.acp_queue.iter().any(|item| item.id == id) {
            return;
        }
        if self.chat.session.streaming {
            self.acp_queue_stop_send(id);
            return;
        }
        for item in &mut self.chat.acp_queue {
            item.paused = false;
        }
        if !self.send_acp_queued_message(id) {
            self.render_chat_full();
        }
    }

    fn apply_mention_suggestion(&mut self, index: usize) {
        if self.chat.session.streaming {
            return;
        }
        let draft = self.chat.session.draft.clone();
        let cursor = draft.chars().count();
        let Some((start, end, suggestions)) =
            mentions::mention_suggestions(self.workspace_root.as_deref(), &draft, cursor)
        else {
            return;
        };
        let Some(suggestion) = suggestions.get(index) else {
            return;
        };
        let chars: Vec<char> = draft.chars().collect();
        let start = start.min(chars.len());
        let end = end.min(chars.len()).max(start);
        let mut text = String::with_capacity(draft.len() + 16);
        text.extend(chars[..start].iter());
        text.push_str(&suggestion.insert);
        if !suggestion.insert.ends_with(':') && !suggestion.insert.ends_with(' ') {
            text.push(' ');
        }
        text.extend(chars[end..].iter());
        self.chat.session.show_help = false;
        self.chat.session.draft = text.clone();
        self.set_chat_input(&text);
        self.render_chat_full();
        self.focus_chat_input();
    }

    fn handle_chat_action(&mut self, id: &str) {
        // `send`/`stop`/`tool_allow`/`tool_allow_all`/`tool_deny` are already guarded against
        // duplicates by their own state (streaming flag / pending approval), so rapid repeated
        // clicks stay valid; other actions are deduped because Winc may emit click+activate pairs.
        let dedupe = !matches!(
            id,
            "send" | "stop" | "tool_allow" | "tool_allow_all" | "tool_deny" | "test_connection"
        );
        if dedupe && self.chat_action_recent(id) {
            return;
        }
        if matches!(
            id,
            "clear" | "history" | "settings" | "new" | "session_tab_new"
        ) || id.starts_with("session_tab:")
            || id.starts_with("conv:")
        {
            self.chat.acp_option_picker = None;
            self.chat.acp_session_picker = None;
        }
        let busy = self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some();
        match id {
            "find" => {
                if self.chat.history_mode || self.chat.settings_mode {
                    return;
                }
                let state = page::chat_search();
                let open = !state.open;
                page::set_chat_search(open, if open { state.query } else { String::new() });
                self.render_chat_full();
                if open {
                    self.focus_page_input("chat_search");
                }
            }
            "find_close" => {
                page::set_chat_search(false, String::new());
                self.render_chat_full();
            }
            "new" => {
                self.open_new_chat_tab(self.chat.agent_mode, false);
            }
            "session_tab_new" => {
                self.open_new_chat_tab(self.chat.agent_mode, false);
            }
            "clear" => {
                if busy {
                    return;
                }
                self.chat_reset_acp();
                self.clear_acp_queue();
                self.chat.session.clear_current();
                self.clear_background_terminals();
                self.chat.agent_always_allow.clear();
                self.chat.history_mode = false;
                self.chat.settings_mode = false;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                page::set_chat_search(false, String::new());
                self.set_chat_input("");
                self.render_chat_full();
                self.prewarm_acp();
            }
            "history" => {
                if busy {
                    return;
                }
                self.chat.settings_mode = false;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.history_mode = !self.chat.history_mode;
                if self.chat.history_mode {
                    self.chat.session.history_limit = 8;
                } else {
                    self.chat.session.history_query.clear();
                }
                self.render_chat_full();
            }
            "settings" => {
                if busy {
                    return;
                }
                if self.chat.settings_mode {
                    self.chat.settings_mode = false;
                    self.chat.log_view = None;
                    self.chat.session.notice = None;
                } else {
                    self.chat.settings_mode = true;
                    self.chat.history_mode = false;
                    self.chat.settings_tab = 0;
                    self.chat.log_view = None;
                    self.chat.settings_draft = SettingsDraft::from_config_with_saved(
                        &self.config,
                        self.panel_settings.as_ref(),
                    );
                    self.chat.connection_test = None;
                    self.chat.connection_test_seq = self.chat.connection_test_seq.wrapping_add(1);
                    self.chat.session.notice = None;
                    self.chat.session.last_error = None;
                }
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.render_chat_full();
            }
            "test_connection" => self.start_connection_test(),
            "settings_back" => {
                self.chat.settings_mode = false;
                self.chat.log_view = None;
                self.chat.model_picker = None;
                self.chat.pending_models_profile = None;
                self.chat.session.notice = None;
                self.render_chat_full();
            }
            "logs_refresh" => {
                self.chat.log_view = Some(crate::logging::read_log_tail(LOG_VIEW_MAX_CHARS));
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Logs refreshed.".to_owned(),
                    UiLocale::Zh => "日志已刷新。".to_owned(),
                });
                self.render_chat_full();
            }
            "logs_clear" => {
                let message = match crate::logging::clear_log_file() {
                    Ok(()) => {
                        self.chat.log_view = Some(String::new());
                        match self.locale {
                            UiLocale::En => "Log file cleared.".to_owned(),
                            UiLocale::Zh => "日志文件已清空。".to_owned(),
                        }
                    }
                    Err(err) => match self.locale {
                        UiLocale::En => format!("Could not clear logs: {err}"),
                        UiLocale::Zh => format!("清空日志失败：{err}"),
                    },
                };
                self.chat.session.notice = Some(message);
                self.render_chat_full();
            }
            "save_settings" => self.save_panel_settings(),
            "reset_settings" => self.reset_panel_settings(),
            "api_key_help" => {
                self.rpc.show_notice(match self.locale {
                    UiLocale::En => {
                        "Set API keys in Settings → Plugins → Winc Complete. Keys are stored in the system credential store, not on the panel."
                    }
                    UiLocale::Zh => {
                        "请在 设置 → 插件 → Winc Complete 中填写 API Key；密钥仅保存在系统凭据库，不会写入页面设置。"
                    }
                });
            }
            "history_more" => {
                if !busy {
                    self.chat.session.history_limit =
                        self.chat.session.history_limit.saturating_add(20);
                    self.render_chat_full();
                }
            }
            "export" | "export_all_md" | "export_json" | "export_all_html" => {
                if !busy {
                    self.start_chat_export(id);
                }
            }
            "import_history" => {
                if !busy {
                    self.choose_history_file();
                }
            }
            "todo_clear" => {
                self.chat.todo_items.clear();
                self.chat.acp_plans.clear();
                self.render_chat_full();
            }
            "mcp_refresh" => {
                self.refresh_mcp();
                self.chat.mcp_refresh_notice = true;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Refreshing MCP servers…".to_owned(),
                    UiLocale::Zh => "正在刷新 MCP 服务器…".to_owned(),
                });
                self.render_chat_full();
            }
            "mcp_check_all" => self.mcp_check_all(),
            "mcp_edit_config" => self.mcp_edit_config(),
            "mode" => {
                if busy {
                    return;
                }
                self.chat_reset_acp();
                self.clear_acp_queue();
                self.chat.agent_mode = !self.chat.agent_mode;
                self.save_tabs_state();
                self.clear_background_terminals();
                self.chat.agent_always_allow.clear();
                self.chat.session.last_error = None;
                self.chat.session.notice = None;
                self.render_chat_full();
                if self.chat.agent_mode {
                    self.prewarm_acp();
                }
            }
            "attach" => {
                if !busy {
                    self.request_chat_editor(ChatEditorPurpose::Attach);
                }
            }
            "attach_open" => {
                if !busy {
                    self.attach_open_files();
                }
            }
            "attach_image" => {
                if !busy {
                    self.choose_image_file();
                }
            }
            "open_terminal" => {
                if !busy {
                    self.open_winc_terminal();
                }
            }
            "send" => self.start_chat_turn(),
            "acp_cmd_cancel" => {
                self.chat.session.draft.clear();
                self.set_chat_input("");
                self.render_chat_full();
                self.focus_chat_input();
            }
            "retry" => self.retry_last_turn(),
            "stop" => self.stop_chat_stream(),
            "tool_allow" => {
                if self.chat.acp_permission.is_some() {
                    self.answer_acp_permission(crate::acp::PermissionDecision::AllowOnce);
                } else if let Some(pending) = self.chat.pending_approval.take() {
                    self.render_chat_full();
                    self.execute_tool_call(pending.call, pending.args);
                }
            }
            "tool_allow_all" => {
                if self.chat.acp_permission.is_some() {
                    self.answer_acp_permission(crate::acp::PermissionDecision::AllowAlways);
                } else if let Some(pending) = self.chat.pending_approval.take() {
                    let tool_name = pending.call.name.clone();
                    self.chat.agent_always_allow.insert(tool_name.clone());
                    let saved = self.persist_always_allow_tool(&tool_name);
                    self.chat.session.notice = Some(match (saved, self.locale) {
                        (Ok(()), UiLocale::En) => {
                            format!("Always allowing {tool_name} in all conversations.")
                        }
                        (Ok(()), UiLocale::Zh) => {
                            format!("所有对话中都将自动允许 {tool_name}。")
                        }
                        (Err(err), UiLocale::En) => {
                            format!("Always allowing {tool_name} in this conversation (not saved: {err}).")
                        }
                        (Err(err), UiLocale::Zh) => {
                            format!("本对话内将自动允许 {tool_name}（未保存设置：{err}）。")
                        }
                    });
                    self.render_chat_full();
                    self.execute_tool_call(pending.call, pending.args);
                }
            }
            "tool_deny" => {
                if self.chat.acp_permission.is_some() {
                    self.answer_acp_permission(crate::acp::PermissionDecision::Deny);
                } else if let Some(pending) = self.chat.pending_approval.take() {
                    self.append_agent_tool_result(
                        &pending.call.id,
                        "Denied by user. Do not retry this action.",
                    );
                    self.process_next_tool_call();
                }
            }
            "agent_keep" => self.review_agent_changes(true),
            "agent_reject" => self.review_agent_changes(false),
            _ => {
                if let Some(rest) = id.strip_prefix("mcp_detail:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        let entries = self.mcp_entries();
                        if let Some((name, _)) = entries.get(index) {
                            self.chat.mcp_open_server = if self.chat.mcp_open_server.as_deref()
                                == Some(name.as_str())
                            {
                                None
                            } else {
                                Some(name.clone())
                            };
                            self.render_chat_full();
                        }
                    }
                } else if let Some(rest) = id.strip_prefix("mcp_check:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.mcp_check_server(index);
                    }
                } else if let Some(tab_str) = id.strip_prefix("session_tab_close:") {
                    if let Ok(tab_id) = tab_str.parse::<u64>() {
                        self.close_tab(tab_id);
                    }
                } else if let Some(tab_str) = id.strip_prefix("session_tab:") {
                    if let Ok(tab_id) = tab_str.parse::<u64>() {
                        self.switch_tab(tab_id);
                    }
                } else if let Some(id_str) = id.strip_prefix("term_show:") {
                    if let Ok(terminal_id) = id_str.parse::<u64>() {
                        self.background_terminal_control(
                            terminal_id,
                            BackgroundTerminalAction::Show,
                        );
                    }
                } else if let Some(id_str) = id.strip_prefix("term_kill:") {
                    if let Ok(terminal_id) = id_str.parse::<u64>() {
                        self.background_terminal_control(
                            terminal_id,
                            BackgroundTerminalAction::Kill,
                        );
                    }
                } else if let Some(id_str) = id.strip_prefix("term_close:") {
                    if let Ok(terminal_id) = id_str.parse::<u64>() {
                        self.background_terminal_control(
                            terminal_id,
                            BackgroundTerminalAction::Close,
                        );
                    }
                } else if let Some(idx_str) = id.strip_prefix("apply:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.start_apply_code(idx);
                    }
                } else if let Some(idx_str) = id.strip_prefix("diff:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.show_edited_diff(idx);
                    }
                } else if let Some(rest) = id.strip_prefix("undohunk:") {
                    if let Some((file_idx, hunk_idx)) = rest.split_once(':') {
                        if let (Ok(file_idx), Ok(hunk_idx)) =
                            (file_idx.parse::<usize>(), hunk_idx.parse::<usize>())
                        {
                            self.undo_agent_hunk(file_idx, hunk_idx);
                        }
                    }
                } else if let Some(rest) = id.strip_prefix("redohunk:") {
                    if let Some((file_idx, hunk_idx)) = rest.split_once(':') {
                        if let (Ok(file_idx), Ok(hunk_idx)) =
                            (file_idx.parse::<usize>(), hunk_idx.parse::<usize>())
                        {
                            self.redo_agent_hunk(file_idx, hunk_idx);
                        }
                    }
                } else if let Some(i_str) = id.strip_prefix("rmctx:") {
                    if let Ok(i) = i_str.parse::<usize>() {
                        self.chat.session.remove_attachment(i);
                        self.render_chat_full();
                    }
                } else if let Some(i_str) = id.strip_prefix("rmimg:") {
                    if let Ok(i) = i_str.parse::<usize>() {
                        self.chat.session.remove_image(i);
                        self.render_chat_full();
                    }
                } else if let Some(rest) = id.strip_prefix("openpath:") {
                    let mut parts = rest.splitn(3, ':');
                    if let (Some(line), Some(column), Some(path)) =
                        (parts.next(), parts.next(), parts.next())
                    {
                        if let (Ok(line), Ok(column)) = (line.parse::<u64>(), column.parse::<u64>())
                        {
                            self.rpc.notify(
                                "winc/openFile",
                                json!({
                                    "path": path,
                                    "line": line.max(1),
                                    "column": column.max(1),
                                    "view": "text"
                                }),
                            );
                        }
                    }
                } else if id == "prof_add" {
                    self.profile_add();
                } else if let Some(rest) = id.strip_prefix("prof_del:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.profile_delete(index);
                    }
                } else if let Some(rest) = id.strip_prefix("prof_activate:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.profile_activate(index);
                    }
                } else if let Some(rest) = id.strip_prefix("model_add:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.profile_model_add(index);
                    }
                } else if let Some(rest) = id.strip_prefix("model_del:") {
                    let mut parts = rest.splitn(2, ':');
                    if let (Some(p), Some(m)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.profile_model_delete(p, m);
                    }
                } else if let Some(rest) = id.strip_prefix("reasoning_add:") {
                    let mut parts = rest.splitn(2, ':');
                    if let (Some(p), Some(m)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.reasoning_level_add(p, m);
                    }
                } else if let Some(rest) = id.strip_prefix("reasoning_del:") {
                    let mut parts = rest.splitn(3, ':');
                    if let (Some(p), Some(m), Some(l)) = (
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                        parts.next().and_then(|s| s.parse::<usize>().ok()),
                    ) {
                        self.reasoning_level_delete(p, m, l);
                    }
                } else if let Some(rest) = id.strip_prefix("fetch_models:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.start_fetch_profile_models(index);
                    }
                } else if id == "model_picker_select_all" {
                    self.model_picker_toggle_all();
                } else if id == "model_picker_cancel" {
                    self.chat.model_picker = None;
                    self.chat.session.notice = None;
                    self.render_chat_full();
                } else if id == "model_picker_apply" {
                    self.apply_profile_model_picker();
                } else if let Some(config_id) = id.strip_prefix("acp_config_pick:") {
                    self.open_acp_option_picker(config_id);
                } else if id == "acp_option_cancel" {
                    self.chat.acp_option_picker = None;
                    self.render_chat_full();
                } else if let Some(index) = id.strip_prefix("acp_option_pick:") {
                    self.pick_acp_option(index);
                } else if id == "acp_session_cancel" {
                    self.chat.acp_session_picker = None;
                    self.render_chat_full();
                } else if let Some(index) = id.strip_prefix("acp_session_pick:") {
                    self.pick_acp_session(index);
                } else if id == "acp_session_refresh" {
                    self.refresh_acp_sessions();
                } else if id == "acp_session_more" {
                    self.load_more_acp_sessions();
                } else if let Some(tab_str) = id.strip_prefix("settings_tab:") {
                    if let Ok(tab) = tab_str.parse::<usize>() {
                        self.chat.settings_tab = tab.min(5);
                        if self.chat.settings_tab == 5 {
                            self.chat.log_view =
                                Some(crate::logging::read_log_tail(LOG_VIEW_MAX_CHARS));
                        }
                        self.render_chat_full();
                    }
                } else if let Some(name) = id.strip_prefix("insertcmd:") {
                    // Selecting any command only inserts it into the composer; sending stays an
                    // explicit action so arguments can be edited and no-arg commands can be reviewed.
                    let text = format!("/{name} ");
                    self.chat.session.show_help = false;
                    self.chat.session.draft = text.clone();
                    self.set_chat_input(&text);
                    self.render_chat_full();
                    self.focus_chat_input();
                } else if let Some(prefix) = id.strip_prefix("acp_cmd_group:") {
                    if !busy {
                        self.open_acp_command_group(prefix);
                    }
                } else if let Some(index) = id.strip_prefix("acp_arg:") {
                    if !busy {
                        if let Ok(index) = index.parse::<usize>() {
                            self.apply_acp_argument_choice(index);
                        }
                    }
                } else if let Some(rest) = id.strip_prefix("acp_queue_remove:") {
                    if let Ok(item_id) = rest.parse::<u64>() {
                        self.acp_queue_remove(item_id);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_queue_stop_send:") {
                    if let Ok(item_id) = rest.parse::<u64>() {
                        self.acp_queue_stop_send(item_id);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_queue_send:") {
                    if let Ok(item_id) = rest.parse::<u64>() {
                        self.acp_queue_send_now(item_id);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_subagent_toggle:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.acp_subagent_toggle(index);
                    }
                } else if let Some(rest) = id.strip_prefix("acp_subagent_stop:") {
                    if let Ok(index) = rest.parse::<usize>() {
                        self.acp_subagent_stop(index);
                    }
                } else if let Some(idx_str) = id.strip_prefix("mention:") {
                    if let Ok(index) = idx_str.parse::<usize>() {
                        self.apply_mention_suggestion(index);
                    }
                } else if id == "help_close" {
                    self.chat.session.show_help = false;
                    self.render_chat_full();
                } else if let Some(conv_str) = id.strip_prefix("pinconv:") {
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.chat.session.toggle_pin_conversation(conv_id);
                        self.render_chat_full();
                    }
                } else if let Some(idx_str) = id.strip_prefix("pinmsg:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.chat.session.toggle_pin_message(idx);
                        self.render_chat_full();
                    }
                } else if let Some(idx_str) = id.strip_prefix("branch:") {
                    if !busy {
                        if let Ok(idx) = idx_str.parse::<usize>() {
                            self.branch_chat_at(idx);
                        }
                    }
                } else if let Some(idx_str) = id.strip_prefix("retry:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.retry_turn(idx);
                    }
                } else if let Some(idx_str) = id.strip_prefix("edit:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        if let Some(text) = self.chat.session.edit_from_user(idx) {
                            self.chat.pending_apply_target = None;
                            self.chat.session.draft = text.clone();
                            self.set_chat_input(&text);
                            self.render_chat_full();
                            self.focus_chat_input();
                        }
                    }
                } else if let Some(conv_str) = id.strip_prefix("conv:") {
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.open_conversation_tab(conv_id);
                    }
                } else if let Some(conv_str) = id.strip_prefix("delconv:") {
                    if busy {
                        return;
                    }
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.chat.session.pending_delete = Some(conv_id);
                        self.render_chat_full();
                    }
                } else if let Some(conv_str) = id.strip_prefix("confirmdelconv:") {
                    if busy {
                        return;
                    }
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        if let Some(tab_id) = self.tab_id_for_conversation(conv_id) {
                            self.close_tab(tab_id);
                        }
                        self.chat.session.delete_conversation(conv_id);
                        self.chat.session.history_query.clear();
                        self.render_chat_full();
                    }
                } else if let Some(conv_str) = id.strip_prefix("rename:") {
                    if busy {
                        return;
                    }
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.show_rename_input(conv_id);
                    }
                }
            }
        }
    }

    fn base_winc_config(&self) -> PluginConfig {
        let mut cfg = PluginConfig::from_settings(&self.raw_settings);
        let _ = apply_autocomplete_role(&mut cfg);
        cfg
    }

    /// Updates text fields of the in-page settings draft without re-rendering the input.
    fn apply_settings_input(&mut self, id: &str, value: &str) {
        if !self.chat.settings_mode {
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

    fn apply_profile_input(&mut self, id: &str, value: &str) -> bool {
        if let Some(rest) = id.strip_prefix("prof:") {
            let mut parts = rest.splitn(2, ':');
            let Some(index) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(profile) = self.chat.settings_draft.profiles.get_mut(index) else {
                return true;
            };
            match field {
                "name" => profile.name = value.to_owned(),
                "base_url" => profile.base_url = value.to_owned(),
                _ => {}
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("model:") {
            let mut parts = rest.splitn(3, ':');
            let (Some(p_index), Some(m_index)) = (
                parts.next().and_then(|s| s.parse::<usize>().ok()),
                parts.next().and_then(|s| s.parse::<usize>().ok()),
            ) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(profile) = self.chat.settings_draft.profiles.get_mut(p_index) else {
                return true;
            };
            if let Some(model) = profile.models.get_mut(m_index) {
                match field {
                    "id" => {
                        let old = model.id.trim().to_owned();
                        let new_id = value.trim().to_owned();
                        model.id = new_id.clone();
                        if profile.chat_model.trim() == old {
                            profile.chat_model = new_id.clone();
                        }
                        if profile.completion_model.trim() == old {
                            profile.completion_model = new_id.clone();
                        }
                        if model.display_name.trim().is_empty() || model.display_name.trim() == old
                        {
                            model.display_name = new_id;
                        }
                    }
                    "name" => model.display_name = value.to_owned(),
                    "ctx" => model.context_window = value.trim().parse().unwrap_or(0),
                    "max" => model.max_output_tokens = value.trim().parse().unwrap_or(0),
                    "params" => {
                        model.supported_parameters =
                            crate::chat::panel_settings::parse_tag_list(value)
                    }
                    field => {
                        if let Some(level_index) = field.strip_prefix("api:") {
                            if let Ok(level_index) = level_index.parse::<usize>() {
                                if let Some(level) = model.reasoning_levels.get_mut(level_index) {
                                    level.api_value = value.trim().to_owned();
                                }
                            }
                        }
                    }
                }
            }
            return true;
        }
        false
    }

    /// Handles `winc/change` values from select/checkbox controls.
    fn handle_chat_change(&mut self, id: &str, value: &Value) {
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
        match id {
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
            _ => return,
        }
        self.chat.connection_test = None;
        self.render_chat_full();
    }

    fn handle_profile_change(&mut self, id: &str, value: &Value, index: Option<usize>) -> bool {
        if let Some(rest) = id.strip_prefix("prof:") {
            let mut parts = rest.splitn(2, ':');
            let Some(p_index) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(profile) = self.chat.settings_draft.profiles.get_mut(p_index) else {
                return true;
            };
            match field {
                "provider" => {
                    if let Some(v) = index.and_then(|i| PROVIDER_VALUES.get(i).copied()) {
                        profile.provider = v.to_owned();
                    }
                }
                "chat" => {
                    if let Some(model) = index.and_then(|i| profile.models.get(i)) {
                        profile.chat_model = model.id.clone();
                    }
                }
                "completion" => {
                    profile.completion_model = if index == Some(0) {
                        String::new()
                    } else {
                        index
                            .and_then(|i| profile.models.get(i - 1))
                            .map(|model| model.id.clone())
                            .unwrap_or_default()
                    };
                }
                _ => {}
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("model:") {
            let mut parts = rest.splitn(3, ':');
            let (Some(p_index), Some(m_index)) = (
                parts.next().and_then(|s| s.parse::<usize>().ok()),
                parts.next().and_then(|s| s.parse::<usize>().ok()),
            ) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(model) = self
                .chat
                .settings_draft
                .profiles
                .get_mut(p_index)
                .and_then(|profile| profile.models.get_mut(m_index))
            else {
                return true;
            };
            if let Some(level_index) = field.strip_prefix("level:") {
                let Ok(level_index) = level_index.parse::<usize>() else {
                    return true;
                };
                let options =
                    crate::chat::panel_settings::reasoning_tier_options(&model.reasoning_levels);
                if let Some(tier) = index.and_then(|index| options.get(index)).cloned() {
                    if let Some(level) = model.reasoning_levels.get_mut(level_index) {
                        let old = level.tier.clone();
                        level.tier = tier.clone();
                        if level.api_value.trim().is_empty()
                            || level.api_value.eq_ignore_ascii_case(&old)
                        {
                            level.api_value = tier;
                        }
                    }
                }
                return true;
            }
            match field {
                "image" => model.input_image = value.as_bool().unwrap_or(false),
                "text" => model.input_text = value.as_bool().unwrap_or(false),
                "reasoning_on" => {
                    let enabled = value.as_bool().unwrap_or(false);
                    model.reasoning = enabled;
                    if enabled && model.reasoning_levels.is_empty() {
                        model.reasoning_levels =
                            crate::chat::panel_settings::default_reasoning_levels();
                    }
                }
                _ => {}
            }
            return true;
        }
        false
    }

    fn acp_menu_view(&self) -> page::AcpMenuView {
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

    fn handle_new_menu(&mut self, index: usize) {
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
    fn apply_acp_session_load(&mut self, id: String, cwd: String, load: bool) {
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

    fn load_more_acp_sessions(&mut self) {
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

    fn refresh_acp_sessions(&mut self) {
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

    fn start_acp_auth(&mut self) {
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
    fn sign_in_acp_method(&mut self, method: crate::acp::AuthMethod) {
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

    fn launch_acp_terminal_auth(&mut self, method: &crate::acp::AuthMethod) {
        let launch = match self
            .config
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

    fn handle_acp_auth_terminal_open(&mut self, method_id: &str, name: &str, msg: &Value) {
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

    /// Persists a tool name to the global always-allow override list.
    fn persist_always_allow_tool(&mut self, tool: &str) -> Result<(), String> {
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

    fn apply_approval_policy_override(&mut self, policy: &str) {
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

    /// Exports the current conversation (or all conversations in history view) to a workspace
    /// file via `winc/writeFile` + `winc/keepChanges`.
    fn open_winc_terminal(&mut self) {
        if self.chat.winc_terminal_id.is_some() {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "A Winc terminal from this panel is already being tracked.",
                UiLocale::Zh => "已在跟踪本面板打开的 Winc 终端。",
            });
            return;
        }
        let argv = if cfg!(windows) {
            vec!["powershell.exe".to_owned()]
        } else {
            vec![std::env::var("SHELL").unwrap_or_else(|_| "bash".to_owned())]
        };
        let mut params = json!({
            "argv": argv,
            "title": "Winc Complete",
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
                request: PendingRpcRequest::TerminalOpen,
            },
        );
        self.rpc.request(id, "winc/openTerminal", params);
    }

    fn choose_image_file(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatChooseFile {
                    purpose: super::ChatChooseFilePurpose::Image,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/chooseFile",
            json!({
                "title": match self.locale {
                    UiLocale::En => "Choose image(s)",
                    UiLocale::Zh => "选择图片（可多选）",
                },
                "extensions": ["png", "jpg", "jpeg", "gif", "webp", "svg"],
                "multiple": true
            }),
        );
    }

    fn choose_history_file(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatChooseFile {
                    purpose: super::ChatChooseFilePurpose::ImportHistory,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/chooseFile",
            json!({
                "title": match self.locale {
                    UiLocale::En => "Import chat history JSON",
                    UiLocale::Zh => "导入聊天历史 JSON",
                },
                "extensions": ["json"],
                "multiple": false
            }),
        );
    }

    fn branch_chat_at(&mut self, idx: usize) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return;
        }
        if self.chat.session.branch_from_message(idx).is_some() {
            self.chat_reset_acp();
            self.clear_acp_queue();
            self.clear_background_terminals();
            self.chat.agent_always_allow.clear();
            self.chat.history_mode = false;
            self.chat.settings_mode = false;
            self.set_chat_input("");
            self.render_chat_full();
            self.focus_chat_input();
        }
    }

    fn attach_image_path(&mut self, path: &str) -> Result<String, String> {
        let image = crate::chat::image::ImageAttachment::from_path(std::path::Path::new(path))?;
        let name = image.name.clone();
        self.chat.session.attach_image(image)?;
        Ok(name)
    }

    fn attach_dropped_paths(&mut self, paths: &[String]) {
        const IMAGE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "svg"];
        let mut images_added = 0usize;
        let mut files_added = 0usize;
        let mut errors: Vec<String> = Vec::new();
        for raw in paths {
            let path = std::path::Path::new(raw);
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if IMAGE_EXTS.contains(&ext.as_str()) {
                match self.attach_image_path(raw) {
                    Ok(_) => images_added += 1,
                    Err(err) => {
                        if !errors.contains(&err) {
                            errors.push(err);
                        }
                    }
                }
                continue;
            }
            let Some(root) = self.workspace_root.clone() else {
                continue;
            };
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            let root_canon = root.canonicalize().unwrap_or_else(|_| root.clone());
            if !canonical.is_file() || canonical.strip_prefix(&root_canon).is_err() {
                continue;
            }
            let name = canonical
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if self.sensitive.is_sensitive(Some(&canonical), name) {
                errors.push(match self.locale {
                    UiLocale::En => format!("Skipped sensitive file {name}"),
                    UiLocale::Zh => format!("已跳过敏感文件 {name}"),
                });
                continue;
            }
            if let Ok(text) = tools::read_file_text(&root, &canonical, &self.docs) {
                if text.trim().is_empty() {
                    continue;
                }
                let label = tools::display_rel(&root, &canonical);
                self.chat.session.attach_context(ContextItem {
                    label,
                    code: tools::truncate_output(&text, 60_000),
                    target: None,
                });
                files_added += 1;
            }
        }
        let mut notes = Vec::new();
        if images_added > 0 {
            notes.push(match self.locale {
                UiLocale::En => format!("Attached {images_added} image(s)."),
                UiLocale::Zh => format!("已附加 {images_added} 张图片。"),
            });
        }
        if files_added > 0 {
            notes.push(match self.locale {
                UiLocale::En => format!("Attached {files_added} file(s) as context."),
                UiLocale::Zh => format!("已附加 {files_added} 个文件为上下文。"),
            });
        }
        if !errors.is_empty() {
            notes.extend(errors.into_iter().take(3));
        }
        if !notes.is_empty() {
            self.chat.session.notice = Some(notes.join("\n"));
        }
        if self.chat.open {
            self.render_chat_full();
            self.focus_chat_input();
        }
    }

    fn visible_picture_images(&self) -> Vec<crate::chat::image::ImageAttachment> {
        let mut images = Vec::new();
        if self.chat.settings_mode {
            return images;
        }
        images.extend(self.chat.session.attached_images.iter().cloned());
        if !self.chat.history_mode {
            for message in &self.chat.session.current().messages {
                images.extend(message.images.iter().cloned());
            }
            for item in &self.chat.acp_queue {
                images.extend(item.images.iter().cloned());
            }
        }
        images
    }

    fn sync_pictures_before_render(&mut self) {
        if self.background_dispatch {
            return;
        }
        let images = self.visible_picture_images();
        self.pictures.upload_images(&self.rpc, images.iter());
    }

    fn sync_pictures_after_render(&mut self) {
        if self.background_dispatch {
            return;
        }
        let used: std::collections::HashSet<String> = self
            .visible_picture_images()
            .iter()
            .filter_map(|image| image.winc_key().ok())
            .collect();
        self.pictures.release_unused(&self.rpc, &used);
    }

    fn handle_chat_choose_file(&mut self, purpose: super::ChatChooseFilePurpose, msg: &Value) {
        match purpose {
            super::ChatChooseFilePurpose::Image => {
                let mut paths: Vec<String> = msg
                    .pointer("/result/paths")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                if paths.is_empty() {
                    if let Some(path) = msg.pointer("/result/path").and_then(Value::as_str) {
                        paths.push(path.to_owned());
                    }
                }
                if paths.is_empty() {
                    if let Some(err) = msg.get("error") {
                        let detail = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("file picker unavailable");
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => format!("Could not choose an image: {detail}"),
                            UiLocale::Zh => format!("无法选择图片：{detail}"),
                        });
                    }
                } else {
                    let mut names = Vec::new();
                    let mut errors = Vec::new();
                    for path in &paths {
                        match self.attach_image_path(path) {
                            Ok(name) => names.push(name),
                            Err(err) => {
                                if !errors.contains(&err) {
                                    errors.push(err);
                                }
                            }
                        }
                    }
                    self.chat.session.notice = if errors.is_empty() && !names.is_empty() {
                        Some(match self.locale {
                            UiLocale::En => {
                                format!("Attached {} image(s): {}.", names.len(), names.join(", "))
                            }
                            UiLocale::Zh => {
                                format!("已附加 {} 张图片：{}。", names.len(), names.join(", "))
                            }
                        })
                    } else if !errors.is_empty() {
                        Some(format!("image: {}", errors.join("; ")))
                    } else {
                        None
                    };
                }
                if self.chat.open {
                    self.render_chat_full();
                    self.focus_chat_input();
                }
            }
            super::ChatChooseFilePurpose::ImportHistory => {
                let path = msg
                    .pointer("/result/paths/0")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match path {
                    Some(path) => {
                        let result = std::fs::metadata(&path)
                            .map_err(|e| e.to_string())
                            .and_then(|meta| {
                                if meta.len() > 10 * 1024 * 1024 {
                                    Err("file is too large (max 10 MB)".to_owned())
                                } else {
                                    std::fs::read_to_string(&path).map_err(|e| e.to_string())
                                }
                            })
                            .and_then(|text| self.chat.session.import_history_json(&text));
                        match result {
                            Ok(count) => {
                                self.chat.session.last_error = None;
                                self.chat.session.notice = Some(match self.locale {
                                    UiLocale::En => {
                                        format!("Imported {count} conversation(s).")
                                    }
                                    UiLocale::Zh => format!("已导入 {count} 个会话。"),
                                });
                            }
                            Err(err) => {
                                self.chat.session.last_error = Some(match self.locale {
                                    UiLocale::En => format!("Import failed: {err}"),
                                    UiLocale::Zh => format!("导入失败：{err}"),
                                });
                            }
                        }
                    }
                    None => {
                        if let Some(err) = msg.get("error") {
                            let detail = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("file picker unavailable");
                            self.chat.session.notice = Some(match self.locale {
                                UiLocale::En => format!("Could not choose a file: {detail}"),
                                UiLocale::Zh => format!("无法选择文件：{detail}"),
                            });
                        }
                    }
                }
                if self.chat.open {
                    self.render_chat_full();
                }
            }
        }
    }

    fn profile_add(&mut self) {
        if !self.chat.settings_mode {
            return;
        }
        let mut max_id = 0u32;
        for profile in &self.chat.settings_draft.profiles {
            if let Some(rest) = profile.id.strip_prefix('p') {
                if let Ok(n) = rest.parse::<u32>() {
                    max_id = max_id.max(n);
                }
            }
        }
        let id = format!("p{}", max_id + 1);
        let number = self.chat.settings_draft.profiles.len() + 1;
        let name = match self.locale {
            UiLocale::En => format!("Provider {number}"),
            UiLocale::Zh => format!("模型服务 {number}"),
        };
        self.chat.model_picker = None;
        self.chat.pending_models_profile = None;
        self.chat
            .settings_draft
            .profiles
            .push(crate::chat::panel_settings::ProviderProfile {
                id,
                name,
                provider: "custom".to_owned(),
                base_url: String::new(),
                chat_model: String::new(),
                completion_model: String::new(),
                models: vec![crate::chat::panel_settings::ModelProfile {
                    id: String::new(),
                    display_name: String::new(),
                    context_window: 0,
                    max_output_tokens: 0,
                    input_text: true,
                    input_image: false,
                    reasoning: false,
                    reasoning_levels: Vec::new(),
                    reasoning_selected: None,
                    supported_parameters: Vec::new(),
                }],
            });
        self.chat.connection_test = None;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn profile_delete(&mut self, index: usize) {
        if !self.chat.settings_mode || self.chat.settings_draft.profiles.len() <= 1 {
            return;
        }
        if index >= self.chat.settings_draft.profiles.len() {
            return;
        }
        let removed = self.chat.settings_draft.profiles.remove(index);
        if self.chat.settings_draft.active_profile == removed.id {
            if let Some(first) = self.chat.settings_draft.profiles.first() {
                self.chat.settings_draft.active_profile = first.id.clone();
            }
        }
        self.chat.model_picker = None;
        self.chat.pending_models_profile = None;
        self.chat.connection_test = None;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn profile_activate(&mut self, index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        if let Some(profile) = self.chat.settings_draft.profiles.get(index) {
            self.chat.settings_draft.active_profile = profile.id.clone();
            self.chat.model_picker = None;
            self.chat.pending_models_profile = None;
            self.chat.connection_test = None;
            self.render_chat_full();
        }
    }

    fn refresh_acp_option_list(&mut self) {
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
    fn open_acp_option_picker(&mut self, config_id: &str) {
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
    fn pick_acp_option(&mut self, index: &str) {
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

    fn refresh_acp_session_list(&mut self) {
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
    fn open_acp_session_picker(&mut self) {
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
    fn pick_acp_session(&mut self, index: &str) {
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

    fn refresh_model_picker_list(&mut self) {
        if !self.chat.open {
            return;
        }
        let Some(picker) = self.chat.model_picker.as_ref() else {
            return;
        };
        let list = page::model_picker_list_node(picker, self.locale);
        let select_all = page::model_picker_select_all_button(picker, self.locale);
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::MODEL_PICKER_LIST_ID,
                "node": list
            }),
        );
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": "model_picker_select_all",
                "node": select_all
            }),
        );
    }

    fn model_picker_toggle_all(&mut self) {
        let Some(picker) = self.chat.model_picker.as_mut() else {
            return;
        };
        if picker.all_selected() {
            picker.selected.clear();
        } else {
            picker
                .selected
                .extend(picker.available.iter().map(|model| model.id.clone()));
        }
        self.refresh_model_picker_list();
    }

    fn apply_profile_model_picker(&mut self) {
        let Some(picker) = self.chat.model_picker.clone() else {
            return;
        };
        if picker.selected.is_empty() {
            return;
        }
        let Some(profile_index) = self
            .chat
            .settings_draft
            .profiles
            .iter()
            .position(|profile| profile.id == picker.profile_id)
        else {
            self.chat.model_picker = None;
            self.render_chat_full();
            return;
        };
        let profile = &mut self.chat.settings_draft.profiles[profile_index];
        let old_models = std::mem::take(&mut profile.models);
        let picked: Vec<crate::chat::llm::ModelInfo> = picker
            .available
            .iter()
            .filter(|model| picker.selected.contains(model.id.as_str()))
            .cloned()
            .collect();
        let new_models = crate::chat::panel_settings::merge_picked_models(&old_models, &picked);
        let count = new_models.len();
        profile.models = new_models;
        if !profile
            .models
            .iter()
            .any(|model| model.id.trim() == profile.chat_model.trim())
        {
            profile.chat_model = profile
                .models
                .first()
                .map(|model| model.id.clone())
                .unwrap_or_default();
        }
        if !profile.completion_model.trim().is_empty()
            && !profile
                .models
                .iter()
                .any(|model| model.id.trim() == profile.completion_model.trim())
        {
            profile.completion_model.clear();
        }
        self.chat.model_picker = None;
        self.chat.connection_test = None;
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Updated model list: {count} model(s)."),
            UiLocale::Zh => format!("已更新模型列表（{count} 个模型）。"),
        });
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn profile_model_add(&mut self, index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        if let Some(profile) = self.chat.settings_draft.profiles.get_mut(index) {
            profile
                .models
                .push(crate::chat::panel_settings::ModelProfile {
                    id: String::new(),
                    display_name: String::new(),
                    context_window: 0,
                    max_output_tokens: 0,
                    input_text: true,
                    input_image: false,
                    reasoning: false,
                    reasoning_levels: Vec::new(),
                    reasoning_selected: None,
                    supported_parameters: Vec::new(),
                });
            self.render_chat_full();
            self.sync_settings_inputs();
        }
    }

    fn profile_model_delete(&mut self, profile_index: usize, model_index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(profile) = self.chat.settings_draft.profiles.get_mut(profile_index) else {
            return;
        };
        if model_index >= profile.models.len() {
            return;
        }
        let removed = profile.models.remove(model_index);
        if !removed.id.is_empty() && profile.chat_model.trim() == removed.id.trim() {
            profile.chat_model = profile
                .models
                .first()
                .map(|model| model.id.clone())
                .unwrap_or_default();
        }
        if !removed.id.is_empty() && profile.completion_model.trim() == removed.id.trim() {
            profile.completion_model.clear();
        }
        self.chat.connection_test = None;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn reasoning_level_add(&mut self, profile_index: usize, model_index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(model) = self
            .chat
            .settings_draft
            .profiles
            .get_mut(profile_index)
            .and_then(|profile| profile.models.get_mut(model_index))
        else {
            return;
        };
        let preferred = ["low", "medium", "high", "max", "minimal", "xhigh", "off"];
        let tier = preferred
            .iter()
            .chain(crate::chat::panel_settings::REASONING_TIERS.iter())
            .find(|tier| {
                !model
                    .reasoning_levels
                    .iter()
                    .any(|level| level.tier.eq_ignore_ascii_case(tier))
            })
            .copied()
            .unwrap_or("medium")
            .to_owned();
        model
            .reasoning_levels
            .push(crate::chat::panel_settings::ReasoningLevel::from_tier(tier));
        model.reasoning = true;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn reasoning_level_delete(
        &mut self,
        profile_index: usize,
        model_index: usize,
        level_index: usize,
    ) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(model) = self
            .chat
            .settings_draft
            .profiles
            .get_mut(profile_index)
            .and_then(|profile| profile.models.get_mut(model_index))
        else {
            return;
        };
        if level_index >= model.reasoning_levels.len() {
            return;
        }
        model.reasoning_levels.remove(level_index);
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn start_fetch_profile_models(&mut self, index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(profile) = self.chat.settings_draft.profiles.get(index).cloned() else {
            return;
        };
        let mut effective = self.config.clone();
        self.chat.settings_draft.apply_to(&mut effective);
        crate::chat::panel_settings::apply_profile_to_config(&profile, &mut effective);
        let cfg = ChatModelConfig::resolve(&effective);
        if cfg.base_url.trim().is_empty() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Set the provider Base URL before fetching models.".to_owned(),
                UiLocale::Zh => "请先填写该服务的 Base URL 再获取模型。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        let name = if profile.name.trim().is_empty() {
            profile.provider.clone()
        } else {
            profile.name.clone()
        };
        let profile_id = profile.id.clone();
        self.chat.model_picker = None;
        self.chat.pending_models_profile = Some(profile_id.clone());
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Fetching models from {name}…"),
            UiLocale::Zh => format!("正在从 {name} 获取可用模型…"),
        });
        self.render_chat_full();
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatProfileModelsGetSecret {
                            profile_id,
                            cfg: effective,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_profile_models(profile_id, effective, None),
        }
    }

    fn spawn_profile_models(&mut self, profile_id: String, cfg: PluginConfig, key: Option<String>) {
        let tx = self.worker_tx.clone();
        tokio::spawn(async move {
            let result = crate::chat::llm::list_models(&cfg, key.as_deref()).await;
            let _ = tx.send(WorkerEvent::ProfileModels { profile_id, result });
        });
    }

    pub(super) fn chat_profile_models_event(
        &mut self,
        profile_id: String,
        result: Result<Vec<crate::chat::llm::ModelInfo>, String>,
    ) {
        if !self.chat.settings_mode || !self.chat.open {
            return;
        }
        if self.chat.pending_models_profile.as_deref() != Some(profile_id.as_str()) {
            return;
        }
        self.chat.pending_models_profile = None;
        let Some(index) = self
            .chat
            .settings_draft
            .profiles
            .iter()
            .position(|profile| profile.id == profile_id)
        else {
            return;
        };
        match result {
            Ok(models) => {
                let mut available: Vec<crate::chat::llm::ModelInfo> = Vec::new();
                for mut model in models {
                    let id = model.id.trim().to_owned();
                    if id.is_empty()
                        || available
                            .iter()
                            .any(|entry: &crate::chat::llm::ModelInfo| entry.id == id)
                    {
                        continue;
                    }
                    model.id = id;
                    if model.display_name.trim().is_empty() {
                        model.display_name = model.id.clone();
                    }
                    available.push(model);
                }
                if available.is_empty() {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Could not fetch models: empty model list".to_owned(),
                        UiLocale::Zh => "获取模型失败：模型列表为空".to_owned(),
                    });
                } else {
                    let profile = &self.chat.settings_draft.profiles[index];
                    let selected: std::collections::HashSet<String> = profile
                        .models
                        .iter()
                        .filter_map(|model| {
                            let id = model.id.trim();
                            (!id.is_empty() && available.iter().any(|entry| entry.id == id))
                                .then(|| id.to_owned())
                        })
                        .collect();
                    let provider_name = if profile.name.trim().is_empty() {
                        profile.provider.clone()
                    } else {
                        profile.name.trim().to_owned()
                    };
                    let total = available.len();
                    self.chat.model_picker = Some(crate::chat::ModelPickerState {
                        profile_id,
                        provider_name,
                        available,
                        selected,
                        query: String::new(),
                    });
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => {
                            format!("Found {total} available model(s) — choose models to include.")
                        }
                        UiLocale::Zh => {
                            format!("获取到 {total} 个可用模型——请勾选要加入列表的模型。")
                        }
                    });
                }
            }
            Err(err) => {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Could not fetch models: {err}"),
                    UiLocale::Zh => format!("获取模型失败：{err}"),
                });
            }
        }
        self.render_chat_full();
    }

    fn reveal_chat_node(&mut self, id: &str) {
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
            "winc/reveal",
            json!({ "page": page::PAGE_ID, "id": id, "place": "top" }),
        );
    }

    fn document_for_abs_path(&self, abs_path: &str) -> Option<(u64, u64)> {
        let target = abs_path.replace('\\', "/");
        self.docs.iter().find_map(|(id, doc)| {
            let path = doc.path.as_ref()?.to_string_lossy().replace('\\', "/");
            if path.eq_ignore_ascii_case(&target) {
                Some((*id, doc.revision))
            } else {
                None
            }
        })
    }

    fn send_line_marks_for_path(&mut self, abs_path: &str, marks: Vec<Value>) {
        let Some((document, revision)) = self.document_for_abs_path(abs_path) else {
            return;
        };
        self.rpc.notify(
            "winc/setLineMarks",
            json!({
                "document": document,
                "revision": revision,
                "marks": marks
            }),
        );
    }

    fn refresh_edited_line_marks(&mut self, abs_path: &str) {
        let marks = self
            .chat
            .edited_paths
            .iter()
            .find(|file| file.abs == abs_path)
            .map(|file| {
                let mut marks = Vec::new();
                for hunk in file.hunks.iter().filter(|hunk| hunk.active) {
                    if hunk.orig_len == 0 && !hunk.new_lines.is_empty() {
                        let start = hunk.orig_start + 1;
                        let end = (start + hunk.new_lines.len()).max(start + 1);
                        marks.push(json!({ "kind": "added", "start": start, "end": end }));
                    } else if hunk.new_lines.is_empty() && hunk.orig_len > 0 {
                        marks.push(json!({ "kind": "deleted", "start": hunk.orig_start + 1 }));
                    } else {
                        let start = hunk.orig_start + 1;
                        let end = (start + hunk.new_lines.len().max(1)).max(start + 1);
                        marks.push(json!({ "kind": "modified", "start": start, "end": end }));
                    }
                }
                marks
            })
            .unwrap_or_default();
        self.send_line_marks_for_path(abs_path, marks);
    }

    fn clear_all_edited_marks(&mut self) {
        let paths: Vec<String> = self
            .chat
            .edited_paths
            .iter()
            .map(|file| file.abs.clone())
            .collect();
        for path in paths {
            self.send_line_marks_for_path(&path, Vec::new());
        }
    }

    fn next_edit_notice(&mut self, message: &str) {
        self.rpc.show_notice(message);
        if self.chat.open {
            self.chat.session.notice = Some(message.to_owned());
            self.render_chat_full();
        }
    }

    pub(super) fn start_next_edit(&mut self) {
        if self.chat.next_edit_pending {
            return;
        }
        let Some(cursor) = self.cursor.clone() else {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: place the cursor in a text editor first.",
                UiLocale::Zh => "下一处编辑：请先把光标放到文本编辑器中。",
            });
            return;
        };
        if cursor.has_selection || cursor.multi_cursor {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: place a single cursor (clear the selection) first.",
                UiLocale::Zh => "下一处编辑：请先取消选区，只保留单个光标。",
            });
            return;
        }
        let Some(doc) = self.docs.get(cursor.document) else {
            return;
        };
        if doc.read_only || doc.desynced {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: the file is read-only or out of sync.",
                UiLocale::Zh => "下一处编辑：文件只读或文档未同步。",
            });
            return;
        }
        if doc.path.is_none() || self.workspace_root.is_none() {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: save the file inside a workspace folder first.",
                UiLocale::Zh => "下一处编辑：请先把文件保存到工作区目录内。",
            });
            return;
        }
        let before = doc.rope.to_string();
        if before.chars().count() > 60_000 {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: file is too large (max 60000 chars).",
                UiLocale::Zh => "下一处编辑：文件过大（最多 6 万字符）。",
            });
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        if cfg.model.trim().is_empty() {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: configure a chat model first.",
                UiLocale::Zh => "下一处编辑：请先配置对话模型。",
            });
            return;
        }
        let document = doc.id;
        let revision = doc.revision;
        self.chat.next_edit_pending = true;
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::NextEditGetSecret {
                            cfg,
                            document,
                            revision,
                            before,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_next_edit(cfg, String::new(), document, revision, before),
        }
    }

    fn spawn_next_edit(
        &mut self,
        cfg: ChatModelConfig,
        api_key: String,
        document: u64,
        revision: u64,
        before: String,
    ) {
        let Some(doc) = self.docs.get(document) else {
            self.chat.next_edit_pending = false;
            return;
        };
        if doc.revision != revision {
            self.chat.next_edit_pending = false;
            return;
        }
        let Some(path) = doc.path.clone() else {
            self.chat.next_edit_pending = false;
            return;
        };
        let Some(root) = self.workspace_root.clone() else {
            self.chat.next_edit_pending = false;
            return;
        };
        let display = path
            .strip_prefix(&root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|| {
                crate::autocomplete::lsp_context::format_display_path(&path, Some(&root))
            });
        let (line, column) = self
            .cursor
            .as_ref()
            .filter(|c| c.document == document)
            .map(|c| (c.position.line, c.position.column))
            .unwrap_or((1, 1));
        let mut user = format!(
            "File: {display}\nCursor: line {line}, column {column}\n\nCurrent file:\n```\n{before}\n```\n"
        );
        if let Some(terminal) = self.terminal_history.latest_text(800) {
            user.push_str("\nRecent terminal output:\n");
            user.push_str(&terminal);
            user.push('\n');
        }
        let system = "You are a next-edit prediction engine inside the Winc editor. Given the current file and cursor position, propose the single most likely next edit. Return ONLY a patch in this exact format:\n*** Begin Patch\n*** Update File: <path>\n@@\n-old line\n+new line\n*** End Patch\nIf no edit is needed, reply exactly NO_EDIT.";
        let messages = vec![
            ChatMessage::new("system", system),
            ChatMessage::new("user", user),
        ];
        let Some(client) = self.chat_client.clone() else {
            self.chat.next_edit_pending = false;
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: HTTP client unavailable.",
                UiLocale::Zh => "下一处编辑：HTTP 客户端不可用。",
            });
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = client
                .chat_stream(&cfg, &api_key, &messages, None, None, |_| {})
                .await
                .map(|turn| turn.content)
                .map_err(|err| format!("{}: {}", err.short_label(), err.detail()));
            let _ = tx.send(WorkerEvent::NextEdit {
                tab_id,
                document,
                revision,
                before,
                result,
            });
        });
        self.next_edit_notice(match self.locale {
            UiLocale::En => "Predicting next edit…",
            UiLocale::Zh => "正在预测下一处编辑…",
        });
    }

    pub(super) fn chat_next_edit_event(
        &mut self,
        document: u64,
        revision: u64,
        before: String,
        result: Result<String, String>,
    ) {
        self.chat.next_edit_pending = false;
        let Some(doc) = self.docs.get(document).cloned() else {
            return;
        };
        if doc.revision != revision || doc.rope.chars().ne(before.chars()) {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit discarded: the document changed.",
                UiLocale::Zh => "文档已变化，已丢弃下一处编辑建议。",
            });
            return;
        }
        let Some(path) = doc.path.clone() else {
            return;
        };
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            return;
        };
        let resolved = path.canonicalize().unwrap_or(path);
        if !resolved.starts_with(&root_canon) {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: file is outside the workspace.",
                UiLocale::Zh => "下一处编辑：文件不在工作区内。",
            });
            return;
        }
        let display = tools::display_rel(&root, &resolved);
        let text = match result {
            Ok(text) => text,
            Err(err) => {
                self.next_edit_notice(&match self.locale {
                    UiLocale::En => format!("Next edit failed: {err}"),
                    UiLocale::Zh => format!("下一处编辑失败：{err}"),
                });
                return;
            }
        };
        if text.trim().eq_ignore_ascii_case("NO_EDIT") {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "No next edit suggested.",
                UiLocale::Zh => "模型认为暂不需要下一处编辑。",
            });
            return;
        }
        let Some(patch) = extract_patch_block(&text) else {
            self.next_edit_notice(match self.locale {
                UiLocale::En => "Next edit: the model did not return a patch block.",
                UiLocale::Zh => "下一处编辑：模型没有返回补丁块。",
            });
            return;
        };
        let hunks = match tools::parse_apply_patch(patch) {
            Ok((_, tools::PatchAction::Update { hunks, .. })) => hunks,
            Ok(_) => {
                self.next_edit_notice(match self.locale {
                    UiLocale::En => "Next edit: only Update File patches are supported.",
                    UiLocale::Zh => "下一处编辑：仅支持 Update File 补丁。",
                });
                return;
            }
            Err(err) => {
                self.next_edit_notice(&match self.locale {
                    UiLocale::En => format!("Next edit patch is invalid: {err}"),
                    UiLocale::Zh => format!("下一处编辑补丁无效：{err}"),
                });
                return;
            }
        };
        match tools::apply_patch_hunks(&before, &hunks) {
            Ok(after) if after != before => {
                let call = ToolCall {
                    id: "next_edit".to_owned(),
                    name: "next_edit".to_owned(),
                    arguments: String::new(),
                };
                self.stage_write(call, &resolved, &display, Some(before), after);
            }
            Ok(_) => {
                self.next_edit_notice(match self.locale {
                    UiLocale::En => "Next edit proposed no changes.",
                    UiLocale::Zh => "下一处编辑没有产生变更。",
                });
            }
            Err(err) => {
                self.next_edit_notice(&match self.locale {
                    UiLocale::En => format!("Next edit patch did not apply: {err}"),
                    UiLocale::Zh => format!("下一处编辑补丁无法应用：{err}"),
                });
            }
        }
    }

    fn start_chat_export(&mut self, action: &str) {
        if self.chat.export_pending {
            return;
        }
        let Some(root) = self.workspace_root.clone() else {
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => "Open a workspace folder before exporting.".to_owned(),
                UiLocale::Zh => "请先打开工作区文件夹再导出。".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        let export_all = self.chat.history_mode
            || matches!(action, "export_all_md" | "export_json" | "export_all_html");
        let stamp = export_timestamp();
        let (text, filename) = if action == "export_json" {
            match crate::chat::export::history_json(&self.chat.session.conversations) {
                Ok(text) => (text, format!("winc-complete-history-{stamp}.json")),
                Err(err) => {
                    self.chat.session.last_error = Some(format!("Export failed: {err}"));
                    self.render_chat_full();
                    return;
                }
            }
        } else if action == "export_html" {
            let conv = self.chat.session.current();
            let slug = crate::chat::export::slug(&conv.title);
            (
                crate::chat::export::conversation_html(conv),
                format!("winc-complete-chat-{slug}-{stamp}.html"),
            )
        } else if action == "export_all_html" {
            (
                crate::chat::export::history_html(&self.chat.session.conversations),
                format!("winc-complete-history-{stamp}.html"),
            )
        } else if export_all {
            (
                crate::chat::export::history_markdown(&self.chat.session.conversations),
                format!("winc-complete-history-{stamp}.md"),
            )
        } else {
            let conv = self.chat.session.current();
            let slug = crate::chat::export::slug(&conv.title);
            (
                crate::chat::export::conversation_markdown(conv),
                format!("winc-complete-chat-{slug}-{stamp}.md"),
            )
        };
        let abs_path = root.join(&filename).to_string_lossy().replace('\\', "/");
        let id = self.alloc_id();
        self.chat.export_pending = true;
        self.chat.session.last_error = None;
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Exporting to {filename}…"),
            UiLocale::Zh => format!("正在导出到 {filename}…"),
        });
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatExportWrite {
                    abs_path: abs_path.clone(),
                    display_path: filename,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs_path, "text": text }),
        );
        self.render_chat_full();
    }

    fn save_panel_settings(&mut self) {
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

    fn reset_panel_settings(&mut self) {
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
                self.chat.mcp_checks.clear();
                self.chat.mcp_open_server = None;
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
    fn start_connection_test(&mut self) {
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

    fn spawn_connection_test(&mut self, seq: u64, cfg: ChatModelConfig, key: String) {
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

    pub(super) fn chat_connection_test_event(&mut self, seq: u64, result: Result<String, String>) {
        if seq != self.chat.connection_test_seq || !self.chat.settings_mode {
            return;
        }
        self.chat.connection_test = Some(match result {
            Ok(detail) => ConnectionTest::Success(detail),
            Err(err) => ConnectionTest::Error(err),
        });
        self.render_chat_full();
    }

    fn chat_action_recent(&mut self, id: &str) -> bool {
        let now = Instant::now();
        if let Some((prev, at)) = &self.chat.last_action {
            if prev == id && now.duration_since(*at) < Duration::from_millis(200) {
                return true;
            }
        }
        self.chat.last_action = Some((id.to_owned(), now));
        false
    }

    fn active_reasoning_levels(&self) -> Vec<crate::chat::panel_settings::ReasoningLevel> {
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

    fn active_saved_model_profile(&self) -> Option<crate::chat::panel_settings::ModelProfile> {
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

    fn persist_reasoning_selection(&mut self, selection: Option<&str>) {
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

    fn quick_model_state(&self) -> (Vec<crate::chat::panel_settings::QuickModelChoice>, usize) {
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
    fn apply_agent_choice(&mut self, backend: &str, agent: Option<&str>) {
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
                    true,
                    true,
                    Some((backend_eff, agent_eff.clone())),
                );
                if backend_eff == crate::config::AgentBackend::Builtin {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Switched to Built-in Agent.".to_owned(),
                        UiLocale::Zh => "已切换到内置 Agent。".to_owned(),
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
                    self.chat.settings_tab = 3;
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

    fn open_model_settings(&mut self) {
        self.chat.settings_mode = true;
        self.chat.history_mode = false;
        self.chat.settings_tab = 0;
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

    fn apply_quick_model_choice(&mut self, index: usize) {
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

    fn reasoning_effort_for_request(&self) -> Option<String> {
        let levels = self.active_reasoning_levels();
        self.chat
            .reasoning_effort
            .as_ref()
            .filter(|effort| levels.iter().any(|level| level.api_value == **effort))
            .cloned()
    }

    pub(super) fn render_chat_full(&mut self) {
        if self.background_dispatch {
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        let label = if self.chat.agent_mode
            && self.active_acp_backend()
        {
            format!("ACP · {}", self.active_acp_label())
        } else {
            format!("{}/{}", cfg.provider.as_str(), cfg.model)
        };
        let approval_args = if let Some(pending) = &self.chat.acp_permission {
            Some((pending.summary.clone(), pending.detail.clone()))
        } else {
            self.chat.pending_approval.as_ref().map(|p| {
                let detail = self.agent_approval_details(&p.call.name, &p.args);
                (p.summary.clone(), detail)
            })
        };
        let pending = approval_args
            .as_ref()
            .map(|(s, a)| (s.as_str(), a.as_str()));
        let approval_policy = if self.chat.agent_mode
            && self.active_acp_backend()
        {
            None
        } else {
            Some(approval_policy_name(self.config.approval_policy))
        };
        let settings_draft = if self.chat.settings_mode {
            Some(&self.chat.settings_draft)
        } else {
            None
        };
        if !self.chat.settings_mode {
            self.chat.connection_test = None;
        }
        let connection_test = self.chat.connection_test.as_ref();
        let pricing_overrides = crate::chat::cost::load_pricing_overrides(
            self.workspace_root
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new("")),
        );
        let acp_menu = self.acp_menu_view();
        let mcp_servers = self.mcp_server_views();
        let acp_agent_mode =
            self.chat.agent_mode && self.active_acp_backend();
        let logs_tab = self.chat.settings_mode && self.chat.settings_tab == 5;
        if logs_tab && self.chat.log_view.is_none() {
            self.chat.log_view = Some(crate::logging::read_log_tail(LOG_VIEW_MAX_CHARS));
        }
        let log_path = crate::logging::log_file_path()
            .to_string_lossy()
            .into_owned();
        let log_text = if logs_tab {
            self.chat.log_view.as_deref()
        } else {
            None
        };
        let session_tabs = self.session_tab_views();
        let reasoning_levels = if acp_agent_mode {
            Vec::new()
        } else {
            self.active_reasoning_levels()
        };
        let reasoning_effort = self.chat.reasoning_effort.as_deref().filter(|effort| {
            reasoning_levels
                .iter()
                .any(|level| level.api_value == *effort)
        });
        let (quick_models, quick_model_index) = if acp_agent_mode {
            (Vec::new(), 0)
        } else {
            self.quick_model_state()
        };
        let opts = page::ChatViewOptions {
            model_label: &label,
            locale: self.locale,
            history_mode: self.chat.history_mode,
            settings_mode: self.chat.settings_mode,
            agent_mode: self.chat.agent_mode,
            concise_chat: self.config.concise_chat,
            pending_approval: pending,
            edited_paths: &self.chat.edited_paths,
            settings_draft,
            settings_tab: self.chat.settings_tab,
            session_tabs: &session_tabs,
            log_path: Some(&log_path),
            log_text,
            model_picker: self.chat.model_picker.as_ref(),
            acp_option_picker: self.chat.acp_option_picker.as_ref(),
            acp_session_picker: self.chat.acp_session_picker.as_ref(),
            acp_queue: &self.chat.acp_queue,
            acp_subagents: &self.chat.acp_subagents,
            acp_subagent_open: self.chat.acp_subagent_open,
            has_overrides: self
                .panel_settings
                .as_ref()
                .is_some_and(|saved| !saved.is_empty()),
            api_key_present: self.api_key.is_some(),
            approval_policy,
            quick_models: &quick_models,
            quick_model_index,
            reasoning_levels: &reasoning_levels,
            reasoning_effort,
            connection_test,
            todo_items: &self.chat.todo_items,
            acp_compaction: self.chat.acp_compaction.as_ref(),
            background_terminals: &self.chat.background_terminals,
            background_terminal_exits: &self.chat.background_terminal_exits,
            mcp_servers: &mcp_servers,
            pricing_overrides: &pricing_overrides,
            acp_menu: Some(&acp_menu),
            workspace_root: self.workspace_root.as_deref(),
            context_window_override: self.config.context_window,
        };
        let nodes = page::build_nodes(&self.chat.session, &opts);
        self.sync_pictures_before_render();
        self.rpc.notify(
            "winc/render",
            json!({ "page": page::PAGE_ID, "nodes": nodes }),
        );
        self.sync_pictures_after_render();
        self.chat.dirty_full = false;
        self.chat.dirty_stream = false;
        self.chat.flush_at = None;
    }

    /// Re-renders only the message list (`chat_root`) so typing in the search box does not
    /// replace or blur the focused input.
    fn render_chat_root_update(&mut self) {
        if self.background_dispatch {
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        let label = if self.chat.agent_mode
            && self.active_acp_backend()
        {
            format!("ACP · {}", self.active_acp_label())
        } else {
            format!("{}/{}", cfg.provider.as_str(), cfg.model)
        };
        let approval_args = if let Some(pending) = &self.chat.acp_permission {
            Some((pending.summary.clone(), pending.detail.clone()))
        } else {
            self.chat.pending_approval.as_ref().map(|p| {
                let detail = self.agent_approval_details(&p.call.name, &p.args);
                (p.summary.clone(), detail)
            })
        };
        let pending = approval_args
            .as_ref()
            .map(|(s, a)| (s.as_str(), a.as_str()));
        let pricing_overrides = crate::chat::cost::load_pricing_overrides(
            self.workspace_root
                .as_deref()
                .unwrap_or_else(|| std::path::Path::new("")),
        );
        let node = page::chat_root_node(
            &self.chat.session,
            self.locale,
            self.chat.agent_mode,
            self.config.concise_chat,
            pending,
            &self.chat.edited_paths,
            &self.chat.todo_items,
            self.chat.acp_compaction.as_ref(),
            &self.chat.background_terminals,
            &self.chat.background_terminal_exits,
            &self.chat.acp_subagents,
            self.chat.acp_subagent_open,
            &label,
            &pricing_overrides,
        );
        self.sync_pictures_before_render();
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::CHAT_ROOT_ID,
                "node": node
            }),
        );
        self.sync_pictures_after_render();
    }

    fn flush_chat(&mut self) {
        if self.chat.dirty_full {
            self.render_chat_full();
            return;
        }
        if self.chat.dirty_stream && self.chat.session.streaming && self.chat.open {
            self.rpc.notify(
                "winc/update",
                json!({
                    "page": page::PAGE_ID,
                    "id": page::STREAM_NODE_ID,
                    "node": page::stream_markdown_node(&self.chat.session.stream_buf)
                }),
            );
        }
        self.chat.dirty_stream = false;
    }

    fn set_chat_input(&self, value: &str) {
        self.rpc.notify(
            "winc/setInput",
            json!({ "page": page::PAGE_ID, "id": page::INPUT_ID, "value": value }),
        );
    }

    fn set_page_input(&self, id: &str, value: &str) {
        if !self.chat.open || !self.chat.settings_mode {
            return;
        }
        self.rpc.notify(
            "winc/setInput",
            json!({ "page": page::PAGE_ID, "id": id, "value": value }),
        );
    }

    /// Winc keeps the current text of existing page input ids across renders. After the plugin
    /// changes the draft programmatically (metadata backfill, reset, row/profile removal), push
    /// the draft values back into any visible input fields so they do not display stale text.
    fn sync_settings_inputs(&self) {
        if !self.chat.open || !self.chat.settings_mode {
            return;
        }
        let draft = &self.chat.settings_draft;
        for (p_index, profile) in draft.profiles.iter().enumerate() {
            self.set_page_input(&format!("prof:{p_index}:name"), &profile.name);
            self.set_page_input(&format!("prof:{p_index}:base_url"), &profile.base_url);
            for (m_index, model) in profile.models.iter().enumerate() {
                self.set_page_input(&format!("model:{p_index}:{m_index}:id"), &model.id);
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:name"),
                    &model.display_name,
                );
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:ctx"),
                    &model.context_window.to_string(),
                );
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:max"),
                    &model.max_output_tokens.to_string(),
                );
                for (level_index, level) in model.reasoning_levels.iter().enumerate() {
                    self.set_page_input(
                        &format!("model:{p_index}:{m_index}:api:{level_index}"),
                        &level.api_value,
                    );
                }
                self.set_page_input(
                    &format!("model:{p_index}:{m_index}:params"),
                    &crate::chat::panel_settings::format_tag_list(&model.supported_parameters),
                );
            }
        }
        for (id, value) in [
            ("set_rules_file", draft.rules_file.as_str()),
            ("set_acp_command", draft.acp_command.as_str()),
            ("set_acp_init_command", draft.acp_init_command.as_str()),
            ("set_embedding_model", draft.embedding_model.as_str()),
            ("set_embedding_base_url", draft.embedding_base_url.as_str()),
            ("set_config_file", draft.config_file.as_str()),
            ("set_debounce_ms", draft.debounce_ms.as_str()),
            ("set_candidates", draft.candidates.as_str()),
            ("set_context_window", draft.context_window.as_str()),
            ("set_disabled_languages", draft.disabled_languages.as_str()),
            ("set_always_allow_tools", draft.always_allow_tools.as_str()),
        ] {
            self.set_page_input(id, value);
        }
    }

    pub(super) fn focus_chat_input(&mut self) {
        self.focus_page_input(page::INPUT_ID);
    }

    fn focus_page_input(&mut self, input_id: &str) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            id,
            "winc/focus",
            json!({ "page": page::PAGE_ID, "id": input_id, "at": "end" }),
        );
    }

    fn show_chat_page(&mut self, focus: bool) {
        if self.chat.open {
            return;
        }
        if !self.capabilities.show_page_supported {
            // Winc 0.4.0 has no `winc/showPage`: the action still attaches context / starts the
            // turn, but the user has to open the panel from the tab bar button.
            self.rpc.show_notice(match self.locale {
                UiLocale::En => "Open the panel with the chat button on the tab bar.",
                UiLocale::Zh => "请点击标签栏的对话按钮打开面板。",
            });
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatShowPage,
            },
        );
        self.rpc.request(
            id,
            "winc/showPage",
            json!({ "page": page::PAGE_ID, "focus": focus }),
        );
    }

    fn start_chat_turn(&mut self) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            if self.chat.session.streaming && self.acp_can_queue() {
                self.enqueue_acp_followup();
            }
            return;
        }
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        let input = self.chat.session.draft.trim().to_owned();
        if input.is_empty() && self.chat.session.attached_images.is_empty() {
            return;
        }
        let acp_backend =
            self.chat.agent_mode && self.active_acp_backend();
        let acp_command = self.acp_advertises_command(&input);
        if !acp_command && input.eq_ignore_ascii_case("/clear") {
            self.chat.session.clear_current();
            self.clear_acp_queue();
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.render_chat_full();
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/help") {
            self.chat.session.show_help = true;
            self.chat.session.draft.clear();
            self.chat.session.last_error = None;
            self.chat.session.notice = None;
            self.set_chat_input("");
            self.chat.history_mode = false;
            self.render_chat_full();
            self.reveal_chat_node("slash_panel");
            return;
        }
        if !acp_command && !acp_backend && crate::chat::has_mcp_prompt_prefix(&input) {
            self.start_mcp_prompt_turn(&input);
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/export html") {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.start_chat_export("export_html");
            return;
        }
        if !acp_command
            && (input.eq_ignore_ascii_case("/export md")
                || input.eq_ignore_ascii_case("/export markdown"))
        {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.start_chat_export("export");
            return;
        }
        if !acp_command && input.to_ascii_lowercase().starts_with("/export") {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Usage: /export md or /export html".to_owned(),
                UiLocale::Zh => "用法：/export md 或 /export html".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/compact") {
            let result = self.chat.session.compact_current(2);
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match result {
                Some((summarized, kept)) => match self.locale {
                    UiLocale::En => {
                        format!("Compacted {summarized} messages into a summary ({kept} kept).")
                    }
                    UiLocale::Zh => {
                        format!("已将 {summarized} 条较早消息压缩为摘要（保留 {kept} 条）。")
                    }
                },
                None => match self.locale {
                    UiLocale::En => {
                        "Not enough history to compact (needs more than 2 user turns).".to_owned()
                    }
                    UiLocale::Zh => "历史较短，无需压缩（需要超过 2 轮对话）。".to_owned(),
                },
            });
            self.render_chat_full();
            return;
        }

        if !acp_command
            && mentions::parse_mentions(&input)
                .iter()
                .any(|mention| matches!(mention, Mention::Codebase))
        {
            if let Some(pending) = &self.chat.codebase_lookup {
                if pending.created.elapsed() < Duration::from_secs(20) {
                    return;
                }
                self.chat.codebase_lookup = None;
            }
            if let (Some(cfg), Some(index)) =
                (self.embedding_config(), self.embeddings_index.clone())
            {
                let query = input
                    .split_whitespace()
                    .filter(|token| !token.eq_ignore_ascii_case("@codebase"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let query = if query.trim().is_empty() {
                    input.clone()
                } else {
                    query
                };
                self.chat.codebase_lookup = Some(crate::chat::PendingCodebaseLookup {
                    input: input.clone(),
                    created: Instant::now(),
                });
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Searching codebase…".to_owned(),
                    UiLocale::Zh => "正在检索代码库…".to_owned(),
                });
                let tx = self.worker_tx.clone();
                let tab_id = self.active_tab_id;
                let event_input = input.clone();
                tokio::spawn(async move {
                    let result = async {
                        let client = reqwest::Client::builder()
                            .connect_timeout(Duration::from_secs(10))
                            .timeout(Duration::from_secs(30))
                            .build()
                            .map_err(|e| e.to_string())?;
                        let mut vectors = crate::autocomplete::embeddings::fetch_embeddings(
                            &client,
                            &cfg,
                            &[query],
                        )
                        .await?;
                        let vector = vectors
                            .pop()
                            .ok_or_else(|| "embedding response was empty".to_owned())?;
                        let results = crate::autocomplete::embeddings::search(&index, &vector, 5);
                        if results.is_empty() {
                            Err("no matching codebase chunks found".to_owned())
                        } else {
                            Ok(crate::autocomplete::embeddings::format_results(
                                &results, 9000,
                            ))
                        }
                    }
                    .await;
                    let _ = tx.send(WorkerEvent::CodebaseReady {
                        tab_id,
                        input: event_input,
                        result,
                    });
                });
                self.render_chat_full();
                return;
            }
        }

        if let Some(lookup) = &self.chat.symbol_lookup {
            if lookup.created.elapsed() < Duration::from_secs(8) {
                return;
            }
            self.chat.symbol_lookup = None;
        }
        let symbols: Vec<String> = mentions::parse_mentions(&input)
            .into_iter()
            .filter_map(|mention| match mention {
                Mention::Symbol(name) => Some(name),
                _ => None,
            })
            .collect();
        if !symbols.is_empty() {
            if let Some((document, revision, uri)) = self.active_lsp_document() {
                let id = self.alloc_id();
                self.chat.symbol_lookup = Some(crate::chat::PendingSymbolLookup {
                    input: input.clone(),
                    symbols: symbols.clone(),
                    document,
                    created: Instant::now(),
                });
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatResolveSymbols,
                    },
                );
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Resolving symbols: {}…", symbols.join(", ")),
                    UiLocale::Zh => format!("正在解析符号：{}…", symbols.join(", ")),
                });
                self.render_chat_full();
                self.rpc.lsp_request(
                    id,
                    document,
                    revision,
                    "textDocument/documentSymbol",
                    json!({ "textDocument": { "uri": uri } }),
                );
                return;
            }
        }
        self.begin_chat_turn(input, Vec::new());
    }

    fn start_mcp_prompt_turn(&mut self, input: &str) {
        if let Some(pending) = &self.chat.mcp_prompt_lookup {
            if pending.created.elapsed() < Duration::from_secs(30) {
                return;
            }
            self.chat.mcp_prompt_lookup = None;
        }
        let Some((server, name, rest)) = crate::chat::parse_mcp_prompt_command(input) else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Usage: /mcp:<server>:<name> [key=value ...] [text]".to_owned(),
                UiLocale::Zh => "用法：/mcp:<服务器>:<名称> [key=value ...] [文本]".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        let prompt = self
            .chat
            .mcp_prompts
            .iter()
            .find(|(prompt_server, prompt)| prompt_server == server && prompt.name == name)
            .map(|(_, prompt)| prompt.clone());
        let connection = self
            .chat
            .mcp_connections
            .iter()
            .find(|(server_name, _)| server_name == server)
            .map(|(_, connection)| connection.clone());
        let (Some(prompt), Some(connection)) = (prompt, connection) else {
            let connected = self
                .chat
                .mcp_connections
                .iter()
                .any(|(server_name, _)| server_name == server);
            self.chat.session.notice = Some(match (connected, self.locale) {
                (true, UiLocale::En) => format!("Unknown MCP prompt: {server}/{name}"),
                (true, UiLocale::Zh) => format!("未知的 MCP 提示词：{server}/{name}"),
                (false, UiLocale::En) => format!("MCP server `{server}` is not connected."),
                (false, UiLocale::Zh) => format!("MCP 服务器 `{server}` 未连接。"),
            });
            self.render_chat_full();
            return;
        };
        let parsed = parse_mcp_prompt_arguments(rest, &prompt);
        let missing: Vec<&str> = prompt
            .arguments
            .iter()
            .filter(|arg| {
                arg.required
                    && !parsed.arguments.get(&arg.name).is_some_and(|value| {
                        value.as_str().is_some_and(|text| !text.trim().is_empty())
                    })
            })
            .map(|arg| arg.name.as_str())
            .collect();
        if !missing.is_empty() {
            let usage_args = prompt
                .arguments
                .iter()
                .map(|arg| {
                    if arg.required {
                        format!("{}=<value>", arg.name)
                    } else {
                        format!("[{}=<value>]", arg.name)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let usage = if usage_args.is_empty() {
                format!("/mcp:{server}:{name}")
            } else {
                format!("/mcp:{server}:{name} {usage_args}")
            };
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "Missing required MCP prompt argument(s): {}. Usage: {usage}",
                    missing.join(", ")
                ),
                UiLocale::Zh => format!(
                    "缺少必需的 MCP 提示词参数：{}。用法：{usage}",
                    missing.join(", ")
                ),
            });
            self.render_chat_full();
            return;
        }
        let draft = input.trim().to_owned();
        self.chat.mcp_prompt_lookup = Some(crate::chat::PendingMcpPrompt {
            original_rest: rest.to_owned(),
            draft,
            server: server.to_owned(),
            name: name.to_owned(),
            extra: parsed.extra.clone(),
            created: Instant::now(),
        });
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Rendering MCP prompt {server}/{name}…"),
            UiLocale::Zh => format!("正在渲染 MCP 提示词 {server}/{name}…"),
        });
        self.render_chat_full();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let original_rest = rest.to_owned();
        let prompt_name = name.to_owned();
        let arguments = Value::Object(parsed.arguments);
        tokio::task::spawn_blocking(move || {
            let result = connection.get_prompt(&prompt_name, arguments);
            let _ = tx.send(WorkerEvent::McpPromptReady {
                tab_id,
                original_rest,
                result,
            });
        });
    }

    pub(super) fn chat_mcp_prompt_event(
        &mut self,
        original_rest: String,
        result: Result<String, String>,
    ) {
        if !self
            .chat
            .mcp_prompt_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.original_rest == original_rest)
        {
            return;
        }
        let Some(lookup) = self.chat.mcp_prompt_lookup.take() else {
            return;
        };
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        match result {
            Ok(text) => {
                let mut prompt_text = text.trim().to_owned();
                if prompt_text.is_empty() {
                    prompt_text = match self.locale {
                        UiLocale::En => "(empty MCP prompt result)".to_owned(),
                        UiLocale::Zh => "（MCP 提示词返回空结果）".to_owned(),
                    };
                }
                if !lookup.extra.trim().is_empty() {
                    prompt_text.push_str("\n\n");
                    prompt_text.push_str(lookup.extra.trim());
                }
                self.chat.session.notice = None;
                self.begin_chat_turn(prompt_text, Vec::new());
            }
            Err(err) => {
                self.chat.session.draft = lookup.draft.clone();
                self.set_chat_input(&lookup.draft);
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => {
                        format!("MCP prompt {}/{}: {err}", lookup.server, lookup.name)
                    }
                    UiLocale::Zh => {
                        format!("MCP 提示词 {}/{}：{err}", lookup.server, lookup.name)
                    }
                });
                self.render_chat_full();
            }
        }
    }

    fn active_lsp_document(&self) -> Option<(u64, u64, String)> {
        let document = self.cursor.as_ref()?.document;
        if !self.has_attached_lsp(document) {
            return None;
        }
        let doc = self.docs.get(document)?;
        let path = doc.path.as_deref()?;
        Some((document, doc.revision, file_uri_from_path(path)))
    }

    fn on_symbol_lookup_response(&mut self, msg: &Value) {
        let Some(lookup) = self.chat.symbol_lookup.take() else {
            return;
        };
        let lsp_result = msg.get("result").and_then(|result| result.get("result"));
        let mut resolved: Vec<(String, ContextItem)> = Vec::new();
        if let (Some(result), Some(doc)) = (lsp_result, self.docs.get(lookup.document)) {
            let encoding = self
                .lsp
                .get(&lookup.document)
                .and_then(|value| *value)
                .unwrap_or(LspEncoding::Utf16);
            let symbols = parse_lsp_document_symbols(result);
            let display = doc
                .path
                .as_deref()
                .map(|path| {
                    crate::autocomplete::lsp_context::format_display_path(
                        path,
                        self.workspace_root.as_deref(),
                    )
                })
                .unwrap_or_else(|| doc.name.clone());
            for wanted in &lookup.symbols {
                let found = symbols
                    .iter()
                    .find(|symbol| symbol.name.eq_ignore_ascii_case(wanted))
                    .or_else(|| {
                        let lower = wanted.to_lowercase();
                        symbols
                            .iter()
                            .find(|symbol| symbol.name.to_lowercase().contains(&lower))
                    });
                let Some(symbol) = found else {
                    continue;
                };
                let Some((start, end)) = lsp_range_to_chars(
                    doc,
                    (symbol.start_line, symbol.start_character),
                    (symbol.end_line, symbol.end_character),
                    encoding,
                ) else {
                    continue;
                };
                if end <= start {
                    continue;
                }
                let code = doc.rope.slice(start..end).to_string();
                let label = if symbol.start_line == symbol.end_line {
                    format!("{display}:{}", symbol.start_line + 1)
                } else {
                    format!(
                        "{display}:{}-{}",
                        symbol.start_line + 1,
                        symbol.end_line + 1
                    )
                };
                resolved.push((
                    wanted.clone(),
                    ContextItem {
                        label,
                        code: tools::truncate_output(&code, 12_000),
                        target: None,
                    },
                ));
            }
        }
        self.chat.session.notice = None;
        self.begin_chat_turn(lookup.input, resolved);
    }

    pub(super) fn chat_codebase_event(&mut self, input: String, result: Result<String, String>) {
        if !self
            .chat
            .codebase_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.input == input)
        {
            return;
        }
        self.chat.codebase_lookup = None;
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        let mut error = None;
        match result {
            Ok(code) => self.chat.session.attach_context(ContextItem {
                label: "codebase".to_owned(),
                code,
                target: None,
            }),
            Err(err) => error = Some(err),
        }
        self.begin_chat_turn(input, Vec::new());
        if let Some(err) = error {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!("@codebase: {err}"),
                UiLocale::Zh => format!("@codebase：{err}"),
            });
            self.render_chat_full();
        }
    }

    fn begin_chat_turn(&mut self, input: String, resolved_symbols: Vec<(String, ContextItem)>) {
        self.chat.session.notice = None;
        let acp_command = self.acp_advertises_command(&input);
        let mention_notice = if acp_command {
            None
        } else {
            self.resolve_mentions(&input, &resolved_symbols);
            let notice = self.chat.session.notice.take();
            self.auto_attach_context();
            notice
        };
        let acp_backend =
            self.chat.agent_mode && self.active_acp_backend();
        if !acp_backend {
            if let Some(model) = self.active_saved_model_profile() {
                let has_images = !self.chat.session.attached_images.is_empty();
                if has_images && !model.input_image {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => {
                            "The active model does not support image input. Enable \"Image\" for this model in panel settings or remove the attached image.".to_owned()
                        }
                        UiLocale::Zh => {
                            "当前模型不支持图片输入。请在面板设置中为该模型勾选“图片”，或移除附加的图片。".to_owned()
                        }
                    });
                    self.render_chat_full();
                    return;
                }
                if !model.input_text && !has_images {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => {
                            "The active model does not support text input; attach an image instead."
                                .to_owned()
                        }
                        UiLocale::Zh => "当前模型不支持文本输入，请附加图片后再发送。".to_owned(),
                    });
                    self.render_chat_full();
                    return;
                }
            }
            if self.chat.agent_mode && !self.config.supports_tools() {
                self.chat.session.last_error = Some(match self.locale {
                    UiLocale::En => {
                        "The active model does not advertise tool support (supported_parameters lacks \"tools\"). Switch to Chat mode or choose another model.".to_owned()
                    }
                    UiLocale::Zh => {
                        "当前模型的 supported_parameters 未声明 \"tools\"，不支持 Agent 工具调用。请切换到 Chat 模式或更换模型。".to_owned()
                    }
                });
                self.render_chat_full();
                return;
            }
        }
        let custom_commands = commands::load_commands(self.workspace_root.as_deref());
        self.chat.session.custom_commands =
            custom_commands.iter().map(|c| c.name.clone()).collect();
        let auto_compacted = if acp_command {
            None
        } else {
            self.chat.session.auto_compact_if_needed()
        };
        let turn_target = self.chat.session.attached.iter().find_map(|i| i.target);
        let prepared = if acp_command {
            self.chat.session.prepare_user_turn_raw(&input)
        } else {
            self.chat
                .session
                .prepare_user_turn_with_commands(&input, &custom_commands)
        };
        let Some((expanded, context)) = prepared else {
            return;
        };
        if mention_notice.is_some() {
            self.chat.session.notice = mention_notice;
        }
        if let Some((summarized, kept)) = auto_compacted {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "Auto-compacted {summarized} older messages into a summary ({kept} kept)."
                ),
                UiLocale::Zh => {
                    format!("已自动将 {summarized} 条较早消息压缩为摘要（保留 {kept} 条）。")
                }
            });
        }
        let acp_blocks = if self.chat.agent_mode
            && self.active_acp_backend()
        {
            let mut blocks: Vec<Value> = context
                .iter()
                .map(|item| {
                    crate::acp::context_resource_block(
                        &item.label,
                        &item.code,
                        self.workspace_root.as_deref(),
                    )
                })
                .collect();
            if !expanded.trim().is_empty() {
                blocks.push(json!({ "type": "text", "text": expanded.clone() }));
            }
            if let Some(last_user) = self
                .chat
                .session
                .current()
                .messages
                .iter()
                .rev()
                .find(|message| message.role == "user")
            {
                for image in &last_user.images {
                    if image.is_svg() {
                        blocks.push(json!({
                            "type": "text",
                            "text": format!("[SVG image: {}]", image.name)
                        }));
                        continue;
                    }
                    match image.acp_block() {
                        Ok(block) => blocks.push(block),
                        Err(err) => blocks.push(json!({
                            "type": "text",
                            "text": format!("[image unavailable: {} ({err})]", image.name)
                        })),
                    }
                }
            }
            Some(blocks)
        } else {
            None
        };
        self.chat.pending_apply_target = turn_target;
        self.chat.turn_expanded = expanded;
        self.chat.turn_context = context;
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        if let Some(blocks) = acp_blocks {
            self.chat.agent_turn_active = false;
            self.chat.agent_steps = 0;
            self.chat.pending_tool_calls.clear();
            self.chat.agent_in_flight.clear();
            self.chat.pending_approval = None;
            self.chat.acp_permission = None;
            self.set_chat_input("");
            self.render_chat_full();
            log_debug!("acp turn seq={}", seq);
            self.start_acp_prompt(seq, blocks);
            return;
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        if self.chat.agent_mode {
            self.chat.agent_turn_active = true;
            self.chat.agent_steps = 0;
            self.chat.pending_tool_calls.clear();
            self.chat.agent_in_flight.clear();
            self.chat.pending_approval = None;
        }
        self.set_chat_input("");
        self.render_chat_full();
        log_debug!(
            "chat turn seq={} agent={} model={}",
            seq,
            self.chat.agent_mode,
            cfg.model
        );
        self.dispatch_chat_model(seq, cfg);
    }

    /// Resolves `@file:path`, `@symbol:name`, and `@path/to/file` mentions into chat context.
    fn resolve_mentions(&mut self, input: &str, resolved_symbols: &[(String, ContextItem)]) {
        let mentions = mentions::parse_mentions(input);
        if mentions.is_empty() {
            return;
        }
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            return;
        };
        self.sensitive.refresh();
        for mention in mentions {
            let item = match mention {
                Mention::File { path, start, end } => {
                    let resolved = match tools::resolve_path(&root, &path) {
                        Ok(p) => p,
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@file:{path}: {err}"));
                            continue;
                        }
                    };
                    let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
                    let check = root.join(rel);
                    let name = check.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if self.sensitive.is_sensitive(Some(&check), name) {
                        self.chat.session.notice =
                            Some(format!("@file:{path}: blocked by privacy policy"));
                        continue;
                    }
                    match tools::read_file_text(&root, &resolved, &self.docs) {
                        Ok(text) => {
                            let label = tools::display_rel(&root, &resolved);
                            let (label, code) = match (start, end) {
                                (None, _) => (label, text),
                                (Some(start), end) => {
                                    let end = end.unwrap_or(start);
                                    match mentions::slice_line_range(&text, start, end) {
                                        Ok(slice) => {
                                            let total = text.lines().count();
                                            let shown_end = end.min(total);
                                            let label = if start == shown_end {
                                                format!("{label}:{start}")
                                            } else {
                                                format!("{label}:{start}-{shown_end}")
                                            };
                                            (label, slice)
                                        }
                                        Err(err) => {
                                            self.chat.session.notice =
                                                Some(format!("@file:{path}: {err}"));
                                            continue;
                                        }
                                    }
                                }
                            };
                            ContextItem {
                                label,
                                code: tools::truncate_output(&code, 12_000),
                                target: None,
                            }
                        }
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@file:{path}: {err}"));
                            continue;
                        }
                    }
                }
                Mention::Symbol(name) => {
                    if let Some((_, item)) = resolved_symbols
                        .iter()
                        .find(|(symbol, _)| symbol.eq_ignore_ascii_case(&name))
                    {
                        item.clone()
                    } else {
                        match tools::execute_read_tool(
                            "grep_search",
                            &json!({ "pattern": name, "case_sensitive": true }),
                            &root,
                            &self.docs,
                            &self.sensitive,
                        ) {
                            Ok(matches) => ContextItem {
                                label: format!("symbol:{name}"),
                                code: matches,
                                target: None,
                            },
                            Err(err) => {
                                self.chat.session.notice = Some(format!("@symbol:{name}: {err}"));
                                continue;
                            }
                        }
                    }
                }
                Mention::Codebase => {
                    if self
                        .chat
                        .session
                        .attached
                        .iter()
                        .any(|item| item.label == "codebase")
                    {
                        continue;
                    }
                    if self.config.embedding_model.trim().is_empty() {
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => {
                                "Configure embeddingModel to enable semantic @codebase search."
                                    .to_owned()
                            }
                            UiLocale::Zh => {
                                "请先在设置中配置 embeddingModel 以启用 @codebase 语义检索。"
                                    .to_owned()
                            }
                        });
                    }
                    continue;
                }
                Mention::Prompt(name) => match commands::load_prompt_file(Some(&root), &name) {
                    Ok(text) => ContextItem {
                        label: format!("prompt:{name}"),
                        code: text,
                        target: None,
                    },
                    Err(err) => {
                        self.chat.session.notice = Some(format!("@prompt:{name}: {err}"));
                        continue;
                    }
                },
                Mention::Terminal => {
                    let Some(text) = self.terminal_history.latest_text(12_000) else {
                        self.chat.session.notice = Some(match self.locale {
                            UiLocale::En => {
                                "@terminal: no recent command output available.".to_owned()
                            }
                            UiLocale::Zh => "@terminal：暂无可用的命令输出。".to_owned(),
                        });
                        continue;
                    };
                    ContextItem {
                        label: "terminal".to_owned(),
                        code: text,
                        target: None,
                    }
                }
                Mention::Clipboard => match crate::chat::context_extras::read_clipboard_text() {
                    Ok(text) => ContextItem {
                        label: "clipboard".to_owned(),
                        code: text,
                        target: None,
                    },
                    Err(err) => {
                        self.chat.session.notice = Some(format!("@clipboard: {err}"));
                        continue;
                    }
                },
                Mention::Image(path) => {
                    let resolved = match tools::resolve_path(&root, &path) {
                        Ok(path) => path,
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@image:{path}: {err}"));
                            continue;
                        }
                    };
                    let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
                    let check_path = root.join(rel);
                    let name = check_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("");
                    if self.sensitive.is_sensitive(Some(&check_path), name) {
                        self.chat.session.notice =
                            Some(format!("@image:{path}: blocked by privacy policy"));
                        continue;
                    }
                    match crate::chat::image::ImageAttachment::from_path(&resolved) {
                        Ok(image) => {
                            if let Err(err) = self.chat.session.attach_image(image) {
                                self.chat.session.notice = Some(format!("@image:{path}: {err}"));
                            }
                        }
                        Err(err) => {
                            self.chat.session.notice = Some(format!("@image:{path}: {err}"));
                        }
                    }
                    continue;
                }
            };
            self.chat.session.attach_context(item);
        }
    }

    /// Attaches the active editor selection (or whole file) when the user sent no explicit
    /// context. Controlled by the `autoContext` setting; never attaches sensitive/ignored files.
    fn auto_attach_context(&mut self) {
        if !self.config.auto_context || !self.chat.session.attached.is_empty() {
            return;
        }
        let Some(cursor) = self.cursor.clone() else {
            return;
        };
        let Some(doc) = self.docs.get(cursor.document) else {
            return;
        };
        let name = doc.name.clone();
        let path = doc.path.clone();
        if self.sensitive.is_sensitive(path.as_deref(), &name) {
            return;
        }
        let (code, label, target) = if cursor.has_selection && !cursor.multi_cursor {
            let start = cursor.selection_start;
            let end = cursor.selection_end;
            let (Some(start_char), Some(end_char)) =
                (doc.position_to_char(start), doc.position_to_char(end))
            else {
                return;
            };
            if end_char <= start_char {
                return;
            }
            let code = doc.rope.slice(start_char..end_char).to_string();
            if code.trim().is_empty() {
                return;
            }
            let label = if start.line == end.line {
                format!("{name}:{}", start.line)
            } else {
                format!("{name}:{}-{}", start.line, end.line)
            };
            (
                code,
                label,
                Some(ApplyTarget {
                    document: cursor.document,
                    start,
                    end,
                }),
            )
        } else {
            let code = doc.rope.to_string();
            if code.trim().is_empty() {
                return;
            }
            (code, format!("{name} (current file)"), None)
        };
        self.chat.session.attach_context(ContextItem {
            label,
            code: tools::truncate_output(&code, 12_000),
            target,
        });
    }

    fn active_workspace_rel(&self) -> Option<String> {
        let document = self.cursor.as_ref()?.document;
        let doc = self.docs.get(document)?;
        let path = doc.path.as_deref()?;
        let root = self.workspace_root.as_deref()?;
        if let Ok(rel) = path.strip_prefix(root) {
            return Some(rel.to_string_lossy().replace('\\', "/"));
        }
        Some(tools::display_rel(root, path))
    }

    fn attach_open_files(&mut self) {
        let docs: Vec<(String, String)> = self
            .docs
            .iter()
            .map(|(_, doc)| {
                let label = doc
                    .path
                    .as_deref()
                    .map(|p| {
                        crate::autocomplete::lsp_context::format_display_path(
                            p,
                            self.workspace_root.as_deref(),
                        )
                    })
                    .unwrap_or_else(|| doc.name.clone());
                (label, doc.rope.to_string())
            })
            .collect();
        if docs.is_empty() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "No open editor files to attach.".to_owned(),
                UiLocale::Zh => "没有可附加的已打开文件。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        for (label, text) in docs.into_iter().take(6) {
            self.chat.session.attach_context(ContextItem {
                label,
                code: tools::truncate_output(&text, 12_000),
                target: None,
            });
        }
        self.render_chat_full();
    }

    fn show_rename_input(&mut self, conv_id: u64) {
        let Some(conv) = self
            .chat
            .session
            .conversations
            .iter()
            .find(|c| c.id == conv_id)
        else {
            return;
        };
        let current_title = conv.title.clone();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatRename { id: conv_id },
            },
        );
        let title = match self.locale {
            UiLocale::En => "Rename conversation",
            UiLocale::Zh => "重命名对话",
        };
        self.rpc.request(
            id,
            "winc/showInput",
            json!({ "title": title, "value": current_title }),
        );
    }

    /// Removes the last plain assistant reply and asks the model again with the same history
    /// (and the attached context of that turn when still available).
    fn retry_last_turn(&mut self) {
        let idx = self.chat.session.current().messages.len().checked_sub(1);
        if let Some(idx) = idx {
            self.retry_turn(idx);
        }
    }

    fn retry_turn(&mut self, idx: usize) {
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
        {
            return;
        }
        let Some(expanded) = self.chat.session.retry_from_assistant(idx) else {
            return;
        };
        let context = if self.chat.turn_expanded == expanded {
            std::mem::take(&mut self.chat.turn_context)
        } else {
            Vec::new()
        };
        self.chat.pending_apply_target = None;
        self.chat.turn_expanded = expanded;
        self.chat.turn_context = context;
        let cfg = ChatModelConfig::resolve(&self.config);
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        if self.chat.agent_mode {
            self.chat.agent_turn_active = true;
            self.chat.agent_steps = 0;
            self.chat.pending_tool_calls.clear();
            self.chat.agent_in_flight.clear();
            self.chat.pending_approval = None;
        } else {
            self.chat.agent_turn_active = false;
        }
        self.render_chat_full();
        self.dispatch_chat_model(seq, cfg);
    }

    fn dispatch_chat_model(&mut self, seq: u64, cfg: ChatModelConfig) {
        self.chat.stream_model = Some(cfg.model.clone());
        let base_system = if self.chat.agent_mode {
            tools::agent_system_prompt(self.workspace_root.as_deref())
        } else {
            CHAT_SYSTEM_PROMPT.to_owned()
        };
        let active_rel = self.active_workspace_rel();
        let loaded_rules = rules::load_rules(
            self.workspace_root.as_deref(),
            &self.config.rules_file,
            active_rel.as_deref(),
        );
        let system = rules::append_rules(base_system, loaded_rules.as_ref());
        let (max_messages, tools) = if self.chat.agent_mode {
            let tools_supported = cfg.supported_parameters.is_empty()
                || cfg
                    .supported_parameters
                    .iter()
                    .any(|parameter| parameter.eq_ignore_ascii_case("tools"));
            if tools_supported {
                let mut schemas = tools::tool_schemas();
                if let Some(array) = schemas.as_array_mut() {
                    for tool in &self.chat.mcp_tools {
                        array.push(crate::mcp::tool_schema(tool));
                    }
                }
                (60usize, Some(schemas))
            } else {
                (60usize, None)
            }
        } else {
            (20usize, None)
        };
        let mut messages = self.chat.session.build_model_messages(
            &system,
            max_messages,
            &self.chat.turn_context,
            &self.chat.turn_expanded,
        );
        // Keep the request inside the model window (with room for the response). System
        // messages and the newest turn are preserved; older turns are dropped whole.
        let window =
            crate::chat::cost::context_window_for_model(&cfg.model, self.config.context_window);
        if window > 0 {
            let reserve = (window / 5).max(1024);
            let budget = window.saturating_sub(reserve).max(512) as usize;
            crate::chat::session::trim_messages_to_budget(&mut messages, budget);
        }
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatGetSecret {
                            seq,
                            cfg,
                            messages,
                            tools,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_chat_task(seq, cfg, String::new(), messages, tools),
        }
    }

    fn spawn_chat_task(
        &mut self,
        seq: u64,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
        tools: Option<Value>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            self.finish_chat_error("chat HTTP client unavailable".to_owned());
            return;
        };
        let reasoning_effort = self.reasoning_effort_for_request();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let handle = tokio::spawn(async move {
            let delta_tx = tx.clone();
            let result = client
                .chat_stream(
                    &cfg,
                    &key,
                    &messages,
                    tools.as_ref(),
                    reasoning_effort.as_deref(),
                    move |d| {
                        let _ = delta_tx.send(WorkerEvent::ChatDelta {
                            tab_id,
                            seq,
                            text: d.to_owned(),
                        });
                    },
                )
                .await;
            let _ = tx.send(WorkerEvent::ChatDone {
                tab_id,
                seq,
                result,
            });
        });
        self.chat.task = Some(handle);
    }

    pub(super) fn finish_chat_error(&mut self, err: String) {
        self.chat.session.finish_stream(Err(err));
        self.chat.agent_turn_active = false;
        self.chat.agent_steps = 0;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.acp_permission = None;
        self.chat.pending_apply_target = None;
        self.acp_pause_queue();
        self.render_chat_full();
    }

    fn stop_chat_stream(&mut self) {
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        if self.chat.agent_mode
            && self.active_acp_backend()
            && self.chat.session.streaming
        {
            self.acp_pause_queue();
            self.stop_acp_turn();
        }
        let was_active = self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.session.streaming;
        self.chat.agent_turn_active = false;
        self.chat.agent_steps = 0;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.pending_apply_target = None;
        self.chat.acp_prompt_blocks = None;
        self.chat.acp_auth_retry = None;
        self.chat.acp_pending_prompt = None;
        let stopped = self.chat.session.stop_stream();
        if stopped || was_active {
            self.chat.stream_seq = self.chat.stream_seq.wrapping_add(1);
            if was_active {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Stopped.".to_owned(),
                    UiLocale::Zh => "已停止。".to_owned(),
                });
            }
            self.render_chat_full();
        }
    }

    // ---------------------------------------------------------------------
    // Agent tool loop
    // ---------------------------------------------------------------------

    fn process_next_tool_call(&mut self) {
        if !self.chat.agent_turn_active {
            return;
        }
        loop {
            let Some(call) = self.chat.pending_tool_calls.front().cloned() else {
                if !self.chat.agent_in_flight.is_empty() {
                    return;
                }
                if self.chat.agent_steps >= tools::MAX_AGENT_STEPS {
                    let msg = format!(
                        "Stopped: reached the maximum of {} agent steps.",
                        tools::MAX_AGENT_STEPS
                    );
                    self.chat.session.finish_stream(Ok(msg));
                    self.chat.agent_turn_active = false;
                    self.chat.agent_steps = 0;
                    self.chat.pending_apply_target = None;
                    self.chat.agent_in_flight.clear();
                    self.render_chat_full();
                    return;
                }
                self.chat.agent_steps += 1;
                let cfg = ChatModelConfig::resolve(&self.config);
                self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
                let seq = self.chat.next_seq;
                self.chat.stream_seq = seq;
                self.chat.session.set_stream_buf("");
                self.render_chat_full();
                self.dispatch_chat_model(seq, cfg);
                return;
            };
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            let mcp_tool = self
                .chat
                .mcp_tools
                .iter()
                .find(|tool| tool.exposed_name == call.name)
                .cloned();
            if !tools::is_known_tool(&call.name) && mcp_tool.is_none() {
                self.chat.pending_tool_calls.pop_front();
                self.append_agent_tool_result(&call.id, &format!("Unknown tool: {}", call.name));
                continue;
            }
            if !args.is_object() {
                self.chat.pending_tool_calls.pop_front();
                self.append_agent_tool_result(
                    &call.id,
                    "Invalid tool arguments: expected a JSON object.",
                );
                continue;
            }
            if (tools::needs_approval(&call.name) || mcp_tool.is_some())
                && !self.chat.agent_always_allow.contains(&call.name)
                && !self
                    .config
                    .always_allow_tools
                    .iter()
                    .any(|name| name == &call.name)
                && (tools::always_requires_approval(&call.name)
                    || !self.config.approval_policy.allows(&call.name))
            {
                if !self.chat.agent_in_flight.is_empty() {
                    return;
                }
                self.chat.pending_tool_calls.pop_front();
                let summary = match &mcp_tool {
                    Some(tool) => crate::mcp::approval_summary(tool),
                    None => tools::summarize_args(&call.name, &args),
                };
                self.chat.pending_approval = Some(PendingApproval {
                    call,
                    args,
                    summary,
                });
                self.render_chat_full();
                self.reveal_chat_node("approval_card");
                return;
            }
            if Self::is_parallel_read_tool(&call.name) {
                self.chat.pending_tool_calls.pop_front();
                self.execute_parallel_read_tool(call, args);
                continue;
            }
            if !self.chat.agent_in_flight.is_empty() {
                return;
            }
            self.chat.pending_tool_calls.pop_front();
            self.execute_tool_call(call, args);
            return;
        }
    }

    fn is_parallel_read_tool(name: &str) -> bool {
        matches!(name, "read_file" | "list_dir" | "grep_search" | "file_glob")
    }

    fn execute_parallel_read_tool(&mut self, call: ToolCall, args: Value) {
        self.chat.agent_in_flight.insert(call.id.clone());
        let docs = self.docs.clone();
        let workspace_root = self.workspace_root.clone();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let call_id = call.id.clone();
        let name = call.name.clone();
        tokio::task::spawn_blocking(move || {
            let result = match workspace_root {
                Some(root) => {
                    let mut sensitive = crate::privacy::SensitiveMatcher::new();
                    sensitive.set_workspace_root(Some(root.clone()));
                    tools::execute_read_tool(&name, &args, &root, &docs, &sensitive)
                }
                None => Err("no workspace folder is open.".to_owned()),
            };
            let _ = tx.send(WorkerEvent::AgentRead {
                tab_id,
                call_id,
                result,
            });
        });
    }

    fn complete_agent_tool_call(&mut self, call_id: &str, content: &str) {
        self.chat.agent_in_flight.remove(call_id);
        self.append_agent_tool_result(call_id, content);
        self.process_next_tool_call();
    }

    pub(super) fn chat_agent_read_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active || !self.chat.agent_in_flight.contains(&call_id) {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.complete_agent_tool_call(&call_id, &text);
    }

    pub(super) fn chat_agent_subagent_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.complete_agent_tool_call(&call_id, &text);
    }

    fn append_agent_tool_result(&mut self, call_id: &str, content: &str) {
        let clipped = tools::truncate_output(content, tools::MAX_TOOL_RESULT_CHARS);
        self.chat.session.push_tool_result(call_id, &clipped);
        self.render_chat_full();
    }

    fn execute_tool_call(&mut self, call: ToolCall, args: Value) {
        match call.name.as_str() {
            "read_file" | "list_dir" | "grep_search" | "file_glob" => {
                self.sensitive.refresh();
                let Some(root) = self.workspace_root.clone() else {
                    self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
                    self.process_next_tool_call();
                    return;
                };
                let result =
                    tools::execute_read_tool(&call.name, &args, &root, &self.docs, &self.sensitive);
                let text = match result {
                    Ok(text) => text,
                    Err(err) => format!("Error: {err}"),
                };
                self.append_agent_tool_result(&call.id, &text);
                self.process_next_tool_call();
            }
            "edit_file" | "create_file" => self.execute_write_tool(call, args),
            "apply_patch" => self.execute_patch_tool(call, args),
            "delete_file" | "move_file" => self.execute_delete_move_tool(call, args),
            "search_codebase" => self.execute_codebase_search_tool(call, args),
            "run_editor_command" => self.execute_editor_command_tool(call, args),
            "send_editor_keys" => self.execute_editor_keys_tool(call, args),
            "get_diagnostics" | "get_symbols" | "find_references" => {
                self.execute_lsp_tool(call, args)
            }
            "run_command" => self.execute_run_tool(call, args),
            "run_background_command" => self.execute_background_command_tool(call, args),
            "read_terminal_output" => self.execute_read_terminal_output_tool(call, args),
            "fetch_url" => self.execute_fetch_tool(call, args),
            "spawn_subagent" => self.execute_subagent_tool(call, args),
            "update_todo" => self.execute_todo_tool(call, args),
            other => {
                let name = other.to_owned();
                if self
                    .chat
                    .mcp_tools
                    .iter()
                    .any(|tool| tool.exposed_name == name)
                {
                    self.execute_mcp_tool(call, args);
                } else {
                    self.append_agent_tool_result(&call.id, &format!("Unknown tool: {name}"));
                    self.process_next_tool_call();
                }
            }
        }
    }

    pub(super) fn refresh_mcp(&mut self) {
        self.stop_mcp();
        let Some(root) = self.workspace_root.clone() else {
            self.chat.mcp_configs.clear();
            self.chat.mcp_failed.clear();
            return;
        };
        self.chat.mcp_generation = self.chat.mcp_generation.wrapping_add(1);
        let generation = self.chat.mcp_generation;
        let disabled = self.chat.mcp_disabled.clone();
        let tx = self.worker_tx.clone();
        tokio::task::spawn_blocking(move || {
            let configs = match crate::mcp::load_configs(&root) {
                Ok(configs) => configs,
                Err(err) => {
                    crate::log_warn!("mcp config: {}", err);
                    Vec::new()
                }
            };
            let (connections, tools, failed) = if configs.is_empty() {
                (Vec::new(), Vec::new(), Vec::new())
            } else {
                let (connections, tools, failed) =
                    crate::mcp::connect_servers_report(&configs, &root, &disabled);
                (connections, tools, failed)
            };
            let mut prompts = Vec::new();
            for (server, connection) in &connections {
                if let Ok(list) = connection.list_prompts() {
                    for prompt in list {
                        prompts.push((server.clone(), prompt));
                    }
                }
            }
            let _ = tx.send(WorkerEvent::McpReady {
                generation,
                configs,
                connections,
                tools,
                prompts,
                failed,
            });
        });
    }

    pub(super) fn stop_mcp(&mut self) {
        self.chat.mcp_generation = self.chat.mcp_generation.wrapping_add(1);
        self.mcp_poll_at = None;
        self.chat.mcp_refresh_notice = false;
        self.chat.mcp_tools.clear();
        self.chat.mcp_prompts.clear();
        self.chat.mcp_prompt_lookup = None;
        page::set_mcp_prompts(Vec::new());
        for (_, connection) in self.chat.mcp_connections.drain(..) {
            connection.stop();
        }
    }

    /// Entries shown in the MCP settings section in order: the built-in `winc` server (when a
    /// workspace is open and no user server uses that name) followed by configured servers.
    fn mcp_entries(&self) -> Vec<(String, Option<crate::mcp::McpServerConfig>)> {
        let mut entries = Vec::new();
        if let Some(root) = self.workspace_root.as_deref() {
            let has_user_winc = self
                .chat
                .mcp_configs
                .iter()
                .any(|config| config.name == crate::workspace_mcp::SERVER_NAME);
            if !has_user_winc {
                let extra: Vec<std::path::PathBuf> = self
                    .workspace_folders
                    .iter()
                    .filter(|folder| folder.is_dir())
                    .cloned()
                    .collect();
                if let Some(config) = crate::mcp::builtin_winc_server_config(root, &extra) {
                    entries.push((config.name.clone(), Some(config)));
                }
            }
        }
        for config in &self.chat.mcp_configs {
            entries.push((config.name.clone(), Some(config.clone())));
        }
        entries
    }

    fn mcp_server_views(&self) -> Vec<page::McpServerView> {
        let entries = self.mcp_entries();
        entries
            .into_iter()
            .map(|(name, config)| {
                let builtin = name == crate::workspace_mcp::SERVER_NAME
                    && !self.chat.mcp_configs.iter().any(|c| c.name == name);
                let enabled = !self.chat.mcp_disabled.iter().any(|off| off == &name);
                let connected = self
                    .chat
                    .mcp_connections
                    .iter()
                    .any(|(server, _)| server == &name);
                let tools = self
                    .chat
                    .mcp_tools
                    .iter()
                    .filter(|tool| tool.server == name)
                    .count();
                let prompts = self
                    .chat
                    .mcp_prompts
                    .iter()
                    .filter(|(server, _)| server == &name)
                    .count();
                let failed = self
                    .chat
                    .mcp_failed
                    .iter()
                    .find(|(server, _)| server == &name)
                    .map(|(_, error)| error.clone());
                let check = self.chat.mcp_checks.get(&name);
                let (status, detail) = if !enabled {
                    ("disabled".to_owned(), String::new())
                } else if matches!(check, Some(crate::chat::McpCheckState::Running)) {
                    ("checking".to_owned(), String::new())
                } else if let Some(crate::chat::McpCheckState::Ok(tools)) = check {
                    ("ok".to_owned(), tools.join(", "))
                } else if let Some(crate::chat::McpCheckState::Failed(error)) = check {
                    ("check_failed".to_owned(), error.clone())
                } else if let Some(error) = failed {
                    ("failed".to_owned(), error)
                } else if connected {
                    ("connected".to_owned(), String::new())
                } else {
                    ("not_connected".to_owned(), String::new())
                };
                let transport = config
                    .as_ref()
                    .map(|config| match config.transport {
                        crate::mcp::McpTransport::Stdio => "stdio".to_owned(),
                        crate::mcp::McpTransport::Http => "http".to_owned(),
                        crate::mcp::McpTransport::Sse => "sse".to_owned(),
                    })
                    .unwrap_or_else(|| "stdio".to_owned());
                let endpoint = config
                    .as_ref()
                    .map(|config| config.endpoint_label().to_owned())
                    .unwrap_or_default();
                page::McpServerView {
                    name: name.clone(),
                    tools,
                    prompts,
                    transport,
                    endpoint,
                    enabled,
                    builtin,
                    status,
                    detail,
                    open: self.chat.mcp_open_server.as_deref() == Some(name.as_str()),
                }
            })
            .collect()
    }

    pub(super) fn chat_mcp_check_event(
        &mut self,
        name: String,
        result: Result<Vec<String>, String>,
    ) {
        let state = match result {
            Ok(tools) => crate::chat::McpCheckState::Ok(tools),
            Err(error) => crate::chat::McpCheckState::Failed(error),
        };
        self.chat.mcp_checks.insert(name, state);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn with_preserved_prefs(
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

    pub(super) fn acp_prefs_for_active_agent(&self) -> Vec<(String, String)> {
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

    pub(super) fn remember_acp_option(&mut self, id: &str, value: &str) {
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

    fn persist_mcp_disabled(&mut self) {
        let mut saved = self.panel_settings.clone().unwrap_or_default();
        saved.mcp_disabled =
            (!self.chat.mcp_disabled.is_empty()).then(|| self.chat.mcp_disabled.clone());
        let result = if saved.is_empty() {
            crate::chat::panel_settings::remove_stored().map(|_| None)
        } else {
            saved.clone().save().map(|_| Some(saved))
        };
        match result {
            Ok(saved) => self.panel_settings = saved,
            Err(err) => {
                self.chat.session.last_error = Some(format!("settings save failed: {err}"));
            }
        }
    }

    fn mcp_toggle_server(&mut self, index: usize, enabled: bool) {
        let entries = self.mcp_entries();
        let Some((name, _)) = entries.get(index) else {
            return;
        };
        let name = name.clone();
        self.chat.mcp_disabled.retain(|off| off != &name);
        if !enabled {
            self.chat.mcp_disabled.push(name.clone());
        }
        self.chat.mcp_checks.remove(&name);
        self.persist_mcp_disabled();
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!(
                "MCP server {name} {}.",
                if enabled { "enabled" } else { "disabled" }
            ),
            UiLocale::Zh => format!(
                "MCP 服务器 {name} 已{}。",
                if enabled { "启用" } else { "禁用" }
            ),
        });
        if self.active_acp_backend() && self.chat.acp.is_some() {
            let note = match self.locale {
                UiLocale::En => "MCP servers changed — reopen the ACP session to apply.",
                UiLocale::Zh => "MCP 服务器已变更——重新打开 ACP 会话后生效。",
            };
            let current = self.chat.session.notice.take().unwrap_or_default();
            self.chat.session.notice = Some(format!("{current}\n{note}"));
        }
        self.refresh_mcp();
        self.render_chat_full();
    }

    fn spawn_mcp_check(&mut self, name: String, config: crate::mcp::McpServerConfig) {
        self.chat
            .mcp_checks
            .insert(name.clone(), crate::chat::McpCheckState::Running);
        let root = self
            .workspace_root
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let tx = self.worker_tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = crate::mcp::check_server(&config, &root);
            let _ = tx.send(WorkerEvent::McpCheck { name, result });
        });
    }

    fn mcp_check_server(&mut self, index: usize) {
        let entries = self.mcp_entries();
        let Some((name, Some(config))) = entries.get(index) else {
            return;
        };
        let (name, config) = (name.clone(), config.clone());
        self.spawn_mcp_check(name, config);
        self.render_chat_full();
    }

    fn mcp_check_all(&mut self) {
        let entries = self.mcp_entries();
        let disabled = self.chat.mcp_disabled.clone();
        let mut checks = Vec::new();
        for (name, config) in entries {
            let Some(config) = config else { continue };
            if disabled.iter().any(|off| off == &name) {
                continue;
            }
            checks.push((name, config));
        }
        for (name, config) in checks {
            self.spawn_mcp_check(name, config);
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn mcp_edit_config(&mut self) {
        let Some(root) = self.workspace_root.clone() else {
            return;
        };
        let preferred = root.join(".winc-complete").join("mcp.json");
        let fallback = root.join(".mcp.json");
        let path = if preferred.is_file() {
            preferred
        } else if fallback.is_file() {
            fallback
        } else {
            let made = preferred
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| {
                    std::fs::write(
                        &preferred,
                        "{\n  \"mcpServers\": {\n  }\n}\n",
                    )
                });
            if let Err(err) = made {
                self.chat.session.last_error = Some(match self.locale {
                    UiLocale::En => format!("Could not create mcp.json: {err}"),
                    UiLocale::Zh => format!("无法创建 mcp.json：{err}"),
                });
                self.render_chat_full();
                return;
            }
            preferred
        };
        self.rpc.notify(
            "winc/openFile",
            json!({
                "path": path.to_string_lossy().replace('\\', "/"),
                "line": 1,
                "view": "text"
            }),
        );
    }

    pub(super) fn poll_mcp_changes(&mut self) {
        let changed = self.chat.mcp_connections.iter().any(|(_, connection)| {
            connection.take_tools_changed() || connection.take_resources_changed()
        });
        if changed {
            log_debug!("mcp list_changed notification; reconnecting servers");
            self.refresh_mcp();
            return;
        }
        if !self.chat.mcp_connections.is_empty() {
            self.mcp_poll_at = Some(Instant::now() + Duration::from_secs(2));
        }
    }

    pub(super) fn chat_mcp_ready(
        &mut self,
        generation: u64,
        configs: Vec<crate::mcp::McpServerConfig>,
        connections: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)>,
        tools: Vec<crate::mcp::McpTool>,
        prompts: Vec<(String, crate::mcp::McpPrompt)>,
        failed: Vec<(String, String)>,
    ) {
        if generation != self.chat.mcp_generation {
            for (_, connection) in connections {
                connection.stop();
            }
            return;
        }
        let servers = connections.len();
        let tool_count = tools.len();
        let prompt_count = prompts.len();
        self.chat.mcp_configs = configs;
        self.chat.mcp_failed = failed;
        self.chat.mcp_checks.clear();
        self.chat.mcp_connections = connections;
        self.chat.mcp_tools = tools;
        self.chat.mcp_prompts = prompts;
        page::set_mcp_prompts(self.chat.mcp_prompts.clone());
        self.mcp_poll_at = (!self.chat.mcp_connections.is_empty())
            .then(|| Instant::now() + Duration::from_secs(2));
        log_debug!(
            "mcp ready: {} servers, {} tools, {} prompts",
            servers,
            tool_count,
            prompt_count
        );
        let refresh_notice = self.chat.mcp_refresh_notice;
        self.chat.mcp_refresh_notice = false;
        if refresh_notice {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "MCP refreshed: {servers} server(s), {tool_count} tool(s), {prompt_count} prompt(s)."
                ),
                UiLocale::Zh => format!(
                    "MCP 已刷新：{servers} 个服务器、{tool_count} 个工具、{prompt_count} 个提示词。"
                ),
            });
        }
        if self.chat.open && (self.chat.settings_mode || refresh_notice) {
            self.render_chat_full();
        }
    }

    fn execute_mcp_tool(&mut self, call: ToolCall, args: Value) {
        let Some(tool) = self
            .chat
            .mcp_tools
            .iter()
            .find(|tool| tool.exposed_name == call.name)
            .cloned()
        else {
            self.append_agent_tool_result(
                &call.id,
                &format!("Error: unknown MCP tool {}", call.name),
            );
            self.process_next_tool_call();
            return;
        };
        let Some(connection) = self
            .chat
            .mcp_connections
            .iter()
            .find(|(name, _)| name == &tool.server)
            .map(|(_, connection)| connection.clone())
        else {
            self.append_agent_tool_result(
                &call.id,
                &format!("Error: MCP server '{}' is not connected.", tool.server),
            );
            self.process_next_tool_call();
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let call_id = call.id.clone();
        let original_name = tool.original_name.clone();
        tokio::task::spawn_blocking(move || {
            let result = connection
                .call_tool(&original_name, args)
                .and_then(|value| crate::mcp::format_tool_result(&value));
            let _ = tx.send(WorkerEvent::McpCall {
                tab_id,
                call_id,
                result,
            });
        });
    }

    pub(super) fn chat_mcp_call_event(&mut self, call_id: String, result: Result<String, String>) {
        if !self.chat.agent_turn_active {
            return;
        }
        let connection_lost = result.as_ref().err().is_some_and(|err| {
            let lower = err.to_ascii_lowercase();
            lower.contains("closed")
                || lower.contains("disconnected")
                || lower.contains("ended")
                || lower.contains("stopped")
                || lower.contains("timed out")
        });
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call_id, &text);
        if connection_lost {
            log_warn!("mcp connection lost during tool call; reconnecting");
            self.refresh_mcp();
        }
        self.process_next_tool_call();
    }

    fn execute_fetch_tool(&mut self, call: ToolCall, args: Value) {
        let url = args
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if url.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: url is required.");
            self.process_next_tool_call();
            return;
        }
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        let call_id = call.id.clone();
        tokio::spawn(async move {
            let result = crate::chat::fetch::fetch_url(&url).await;
            let _ = tx.send(WorkerEvent::AgentFetch {
                tab_id,
                call_id,
                result,
            });
        });
    }

    fn execute_subagent_tool(&mut self, call: ToolCall, args: Value) {
        let task = args
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if task.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: task is required.");
            self.process_next_tool_call();
            return;
        }
        let max_steps = args
            .get("max_steps")
            .and_then(Value::as_u64)
            .unwrap_or(4)
            .clamp(1, 8) as usize;
        let cfg = ChatModelConfig::resolve(&self.config);
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::AgentSubagentGetSecret {
                            call_id: call.id.clone(),
                            cfg,
                            task,
                            max_steps,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_subagent_task(call.id.clone(), cfg, String::new(), task, max_steps),
        }
    }

    fn spawn_subagent_task(
        &mut self,
        call_id: String,
        cfg: ChatModelConfig,
        key: String,
        task: String,
        max_steps: usize,
    ) {
        let Some(client) = self.chat_client.clone() else {
            self.append_agent_tool_result(&call_id, "Error: chat HTTP client unavailable.");
            self.process_next_tool_call();
            return;
        };
        let reasoning_effort = self.reasoning_effort_for_request();
        let workspace_root = self.workspace_root.clone();
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = run_subagent_loop(
                client,
                cfg,
                key,
                task,
                max_steps,
                reasoning_effort,
                workspace_root,
            )
            .await;
            let _ = tx.send(WorkerEvent::AgentSubagent {
                tab_id,
                call_id,
                result,
            });
        });
    }

    fn execute_todo_tool(&mut self, call: ToolCall, args: Value) {
        match tools::parse_todo_items(&args) {
            Ok(items) => {
                let summary = tools::todo_summary(&items);
                self.chat.todo_items = items;
                self.append_agent_tool_result(&call.id, &summary);
            }
            Err(err) => self.append_agent_tool_result(&call.id, &format!("Error: {err}")),
        }
        self.process_next_tool_call();
    }

    pub(super) fn chat_agent_fetch_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call_id, &text);
        self.process_next_tool_call();
    }

    fn execute_write_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let input_path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = match tools::resolve_path(&root, input_path) {
            Ok(path) => path,
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
                return;
            }
        };
        let display = tools::display_rel(&root, &resolved);
        let rel = resolved.strip_prefix(&root_canon).unwrap_or(&resolved);
        let check_path = root.join(rel);
        let name = check_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check_path), name) {
            self.append_agent_tool_result(&call.id, "Error: blocked by privacy policy.");
            self.process_next_tool_call();
            return;
        }
        let (before, new_text) = match call.name.as_str() {
            "edit_file" => {
                if !resolved.exists() {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: file does not exist (use create_file to create it).",
                    );
                    self.process_next_tool_call();
                    return;
                }
                let current = match tools::read_file_text(&root, &resolved, &self.docs) {
                    Ok(text) => text,
                    Err(err) => {
                        self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                        self.process_next_tool_call();
                        return;
                    }
                };
                let old = args.get("old_string").and_then(Value::as_str).unwrap_or("");
                let new = args.get("new_string").and_then(Value::as_str).unwrap_or("");
                let replace_all = args
                    .get("replace_all")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                match tools::apply_edit_text(&current, old, new, replace_all) {
                    Ok(text) => (Some(current), text),
                    Err(err) => {
                        self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                        self.process_next_tool_call();
                        return;
                    }
                }
            }
            _ => {
                if resolved.exists() {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: file already exists (use edit_file to modify it).",
                    );
                    self.process_next_tool_call();
                    return;
                }
                (
                    None,
                    args.get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                )
            }
        };

        self.stage_write(call, &resolved, &display, before, new_text);
    }

    fn prepare_patch_actions(
        &self,
        root: &std::path::Path,
        root_canon: &std::path::Path,
        patch: &str,
    ) -> Result<(Vec<StagedPatchWrite>, Vec<DirectPatchAction>), String> {
        let parsed = tools::parse_apply_patch_files(patch)?;
        let mut staged = Vec::new();
        let mut direct = Vec::new();
        let check_privacy = |resolved: &std::path::Path| -> Result<(), String> {
            let rel = resolved.strip_prefix(root_canon).unwrap_or(resolved);
            let check_path = root.join(rel);
            let name = check_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if self.sensitive.is_sensitive(Some(&check_path), name) {
                return Err("blocked by privacy policy.".to_owned());
            }
            Ok(())
        };
        for (input_path, action) in parsed {
            match action {
                tools::PatchAction::Update { hunks, .. } => {
                    let resolved = tools::resolve_path(root, &input_path)?;
                    check_privacy(&resolved)?;
                    if !resolved.exists() {
                        return Err(
                            "file does not exist (use *** Add File: to create it).".to_owned()
                        );
                    }
                    let current = tools::read_file_text(root, &resolved, &self.docs)?;
                    let after = tools::apply_patch_hunks(&current, &hunks)?;
                    staged.push(StagedPatchWrite {
                        abs_path: resolved.to_string_lossy().replace('\\', "/"),
                        display_path: tools::display_rel(root, &resolved),
                        before: Some(current),
                        after,
                    });
                }
                tools::PatchAction::Add { content, .. } => {
                    let resolved = tools::resolve_path(root, &input_path)?;
                    check_privacy(&resolved)?;
                    if resolved.exists() {
                        return Err(
                            "file already exists (use *** Update File: to modify it).".to_owned()
                        );
                    }
                    staged.push(StagedPatchWrite {
                        abs_path: resolved.to_string_lossy().replace('\\', "/"),
                        display_path: tools::display_rel(root, &resolved),
                        before: None,
                        after: content,
                    });
                }
                tools::PatchAction::Delete { .. } => {
                    let resolved = tools::resolve_path(root, &input_path)?;
                    check_privacy(&resolved)?;
                    if !resolved.exists() {
                        return Err(format!(
                            "{} does not exist",
                            tools::display_rel(root, &resolved)
                        ));
                    }
                    if resolved.is_dir() {
                        return Err(
                            "*** Delete File: only removes files, not directories".to_owned()
                        );
                    }
                    direct.push(DirectPatchAction::Delete {
                        path: resolved.clone(),
                        display: tools::display_rel(root, &resolved),
                    });
                }
                tools::PatchAction::Move { path, to, hunks } => {
                    let from = tools::resolve_path(root, &path)?;
                    check_privacy(&from)?;
                    if !from.exists() {
                        return Err(format!(
                            "{} does not exist",
                            tools::display_rel(root, &from)
                        ));
                    }
                    if from.is_dir() {
                        return Err("*** Move to: only moves files, not directories".to_owned());
                    }
                    let dest = tools::resolve_path(root, &to)?;
                    check_privacy(&dest)?;
                    let from_display = tools::display_rel(root, &from);
                    let to_display = tools::display_rel(root, &dest);
                    if dest == from {
                        return Err("source and destination are identical".to_owned());
                    }
                    if dest.exists() {
                        return Err(format!("{to_display} already exists"));
                    }
                    if dest.is_dir() {
                        return Err(format!("{to_display} is a directory"));
                    }
                    let content = if hunks.is_empty() {
                        None
                    } else {
                        let current = tools::read_file_text(root, &from, &self.docs)?;
                        Some(tools::apply_patch_hunks(&current, &hunks)?)
                    };
                    direct.push(DirectPatchAction::Move {
                        from,
                        from_display,
                        to: dest,
                        to_display,
                        content,
                    });
                }
            }
        }
        Ok((staged, direct))
    }

    fn execute_patch_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let patch = args.get("patch").and_then(Value::as_str).unwrap_or("");
        let (staged, direct) = match self.prepare_patch_actions(&root, &root_canon, patch) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
                return;
            }
        };
        let mut messages = Vec::new();
        for action in direct {
            match action {
                DirectPatchAction::Delete { path, display } => match std::fs::remove_file(&path) {
                    Ok(()) => {
                        let abs = path.to_string_lossy().replace('\\', "/");
                        self.chat.edited_paths.retain(|entry| entry.abs != abs);
                        messages.push(format!("Deleted {display}"));
                    }
                    Err(err) => {
                        messages.push(format!("Error: failed to delete {display}: {err}"));
                    }
                },
                DirectPatchAction::Move {
                    from,
                    from_display,
                    to,
                    to_display,
                    content,
                } => {
                    if let Some(parent) = to.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let moved = std::fs::rename(&from, &to).or_else(|_| {
                        std::fs::copy(&from, &to)
                            .and_then(|_| std::fs::remove_file(&from))
                            .map(|_| ())
                    });
                    match moved {
                        Ok(()) => {
                            let mut line = format!("Moved {from_display} -> {to_display}");
                            if let Some(text) = content {
                                match std::fs::write(&to, &text) {
                                    Ok(()) => {
                                        let abs = to.to_string_lossy().replace('\\', "/");
                                        self.chat.edited_paths.retain(|entry| entry.abs != abs);
                                        line.push_str(" (with edits)");
                                    }
                                    Err(err) => {
                                        line = format!(
                                            "Error: moved {from_display} -> {to_display} but failed to write edits: {err}"
                                        );
                                    }
                                }
                            }
                            messages.push(line);
                        }
                        Err(err) => messages.push(format!(
                            "Error: failed to move {from_display} -> {to_display}: {err}"
                        )),
                    }
                }
            }
        }
        if staged.is_empty() {
            let text = if messages.is_empty() {
                "Patched 0 files".to_owned()
            } else {
                messages.join("\n")
            };
            self.append_agent_tool_result(&call.id, &text);
            self.process_next_tool_call();
        } else {
            self.send_patch_write(call.id.clone(), staged, 0, messages);
        }
    }

    fn send_patch_write(
        &mut self,
        call_id: String,
        files: Vec<StagedPatchWrite>,
        index: usize,
        results: Vec<String>,
    ) {
        let Some(file) = files.get(index) else {
            if self.chat.agent_turn_active {
                self.append_agent_tool_result(&call_id, &results.join("\n"));
                self.process_next_tool_call();
            } else {
                self.render_chat_full();
            }
            return;
        };
        let abs_path = file.abs_path.clone();
        let after = file.after.clone();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentPatchWrite {
                    call_id,
                    files,
                    index,
                    results,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs_path, "text": after }),
        );
    }

    fn on_agent_patch_write_response(
        &mut self,
        call_id: &str,
        files: Vec<StagedPatchWrite>,
        index: usize,
        mut results: Vec<String>,
        msg: &Value,
    ) {
        let Some(file) = files.get(index).cloned() else {
            return;
        };
        let result = if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            format!("Error: failed to write {}: {detail}", file.display_path)
        } else {
            if let Some(existing) = self
                .chat
                .edited_paths
                .iter_mut()
                .find(|e| e.abs == file.abs_path)
            {
                existing.before = file.before.clone();
                existing.after = file.after.clone();
                existing.refresh_hunks();
            } else {
                self.chat.edited_paths.push(EditedFile::new(
                    file.abs_path.clone(),
                    file.display_path.clone(),
                    file.before.clone(),
                    file.after.clone(),
                ));
            }
            self.refresh_edited_line_marks(&file.abs_path);
            format!("Patched {}", file.display_path)
        };
        results.push(result);
        if index + 1 < files.len() && self.chat.agent_turn_active {
            self.send_patch_write(call_id.to_owned(), files, index + 1, results);
            return;
        }
        if !self.chat.agent_turn_active {
            self.render_chat_full();
            return;
        }
        self.append_agent_tool_result(call_id, &results.join("\n"));
        self.process_next_tool_call();
    }

    fn stage_write(
        &mut self,
        call: ToolCall,
        resolved: &std::path::Path,
        display: &str,
        before: Option<String>,
        after: String,
    ) {
        let abs_path = resolved.to_string_lossy().replace('\\', "/");
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentWrite {
                    call_id: call.id.clone(),
                    abs_path: abs_path.clone(),
                    display_path: display.to_owned(),
                    tool: call.name.clone(),
                    before,
                    after: after.clone(),
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs_path, "text": after }),
        );
    }

    fn execute_codebase_search_tool(&mut self, call: ToolCall, args: Value) {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if query.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: query is required.");
            self.process_next_tool_call();
            return;
        }
        let top_k = args
            .get("top_k")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 10) as usize;
        if let (Some(cfg), Some(index)) = (self.embedding_config(), self.embeddings_index.clone()) {
            let tx = self.worker_tx.clone();
            let tab_id = self.active_tab_id;
            let call_id = call.id.clone();
            tokio::spawn(async move {
                let result = async {
                    let client = reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .timeout(Duration::from_secs(30))
                        .build()
                        .map_err(|e| e.to_string())?;
                    let mut vectors =
                        crate::autocomplete::embeddings::fetch_embeddings(&client, &cfg, &[query])
                            .await?;
                    let vector = vectors
                        .pop()
                        .ok_or_else(|| "embedding response was empty".to_owned())?;
                    let results = crate::autocomplete::embeddings::search(&index, &vector, top_k);
                    if results.is_empty() {
                        Ok("No matching codebase chunks found.".to_owned())
                    } else {
                        Ok(crate::autocomplete::embeddings::format_results(
                            &results, 12_000,
                        ))
                    }
                }
                .await;
                let _ = tx.send(WorkerEvent::AgentCodebase {
                    tab_id,
                    call_id,
                    result,
                });
            });
            return;
        }
        // Lexical fallback when no embedding index is configured.
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let pattern = query
            .split_whitespace()
            .find(|word| word.chars().count() >= 3)
            .unwrap_or(query.as_str())
            .to_owned();
        let text = match tools::execute_read_tool(
            "grep_search",
            &json!({ "pattern": pattern, "case_sensitive": false }),
            &root,
            &self.docs,
            &self.sensitive,
        ) {
            Ok(matches) => format!(
                "Semantic index unavailable (configure embeddingModel for @codebase); text search results for `{pattern}`:\n{matches}"
            ),
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call.id, &text);
        self.process_next_tool_call();
    }

    pub(super) fn chat_agent_codebase_event(
        &mut self,
        call_id: String,
        result: Result<String, String>,
    ) {
        if !self.chat.agent_turn_active {
            return;
        }
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call_id, &text);
        self.process_next_tool_call();
    }

    fn execute_editor_command_tool(&mut self, call: ToolCall, args: Value) {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if command.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: command is required.");
            self.process_next_tool_call();
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::EditorCommand {
                    call_id: call.id.clone(),
                    command: command.clone(),
                },
            },
        );
        self.rpc
            .request(id, "winc/runCommand", json!({ "command": command }));
    }

    fn execute_editor_keys_tool(&mut self, call: ToolCall, args: Value) {
        let keys = args
            .get("keys")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if keys.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: keys is required.");
            self.process_next_tool_call();
            return;
        }
        if keys.len() > 256 {
            self.append_agent_tool_result(&call.id, "Error: keys is too long (max 256 bytes).");
            self.process_next_tool_call();
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::EditorKeys {
                    call_id: call.id.clone(),
                    keys: keys.clone(),
                },
            },
        );
        self.rpc
            .request(id, "winc/sendKeys", json!({ "keys": keys }));
    }

    /// Approval card detail with extra size/existing-destination context for destructive tools.
    fn agent_approval_details(&self, name: &str, args: &Value) -> String {
        let mut detail = tools::approval_details(name, args);
        if !matches!(name, "delete_file" | "move_file") {
            return detail;
        }
        let Some(root) = self.workspace_root.as_deref() else {
            return detail;
        };
        let path_arg = args.get("path").and_then(Value::as_str).unwrap_or("");
        if let Ok(path) = tools::resolve_path(root, path_arg) {
            if let Ok(meta) = std::fs::metadata(&path) {
                if meta.is_file() {
                    detail.push_str(&format!("\nsource size: {} bytes", meta.len()));
                }
            }
        }
        if name == "move_file" {
            let to_arg = args.get("to").and_then(Value::as_str).unwrap_or("");
            if let Ok(dest) = tools::resolve_path(root, to_arg) {
                if let Ok(meta) = std::fs::metadata(&dest) {
                    if meta.is_file() {
                        detail.push_str(&format!(
                            "\ndestination exists ({} bytes) — overwrite = {}",
                            meta.len(),
                            args.get("overwrite")
                                .and_then(Value::as_bool)
                                .unwrap_or(false)
                        ));
                    }
                }
            }
        }
        detail
    }

    fn execute_delete_move_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let input_path = args.get("path").and_then(Value::as_str).unwrap_or("");
        let resolved = match tools::resolve_path(&root, input_path) {
            Ok(path) => path,
            Err(err) => {
                self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                self.process_next_tool_call();
                return;
            }
        };
        let display = tools::display_rel(&root, &resolved);
        let allowed = |resolved: &std::path::Path| -> bool {
            let rel = resolved.strip_prefix(&root_canon).unwrap_or(resolved);
            let check_path = root.join(rel);
            let name = check_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            !self.sensitive.is_sensitive(Some(&check_path), name)
        };
        if !allowed(&resolved) {
            self.append_agent_tool_result(&call.id, "Error: blocked by privacy policy.");
            self.process_next_tool_call();
            return;
        }
        let result = if call.name == "delete_file" {
            if !resolved.exists() {
                Err(format!("{display} does not exist"))
            } else if resolved.is_dir() {
                Err("delete_file only removes files, not directories".to_owned())
            } else {
                std::fs::remove_file(&resolved)
                    .map(|_| format!("Deleted {display}"))
                    .map_err(|err| format!("delete failed: {err}"))
            }
        } else {
            let to_input = args.get("to").and_then(Value::as_str).unwrap_or("").trim();
            let overwrite = args
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match tools::resolve_path(&root, to_input) {
                Err(err) => Err(err),
                Ok(dest) => {
                    let dest_display = tools::display_rel(&root, &dest);
                    if dest == resolved {
                        Err("source and destination are identical".to_owned())
                    } else if !resolved.exists() {
                        Err(format!("{display} does not exist"))
                    } else if resolved.is_dir() {
                        Err("move_file only moves files, not directories".to_owned())
                    } else if dest.exists() && !overwrite {
                        Err(format!(
                            "{dest_display} already exists (set overwrite=true to replace it)"
                        ))
                    } else if !allowed(&dest) {
                        Err(format!("{dest_display} is blocked by privacy policy"))
                    } else if dest.is_dir() {
                        Err(format!("{dest_display} is a directory"))
                    } else {
                        if let Some(parent) = dest.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        let moved = std::fs::rename(&resolved, &dest).or_else(|_| {
                            std::fs::copy(&resolved, &dest)
                                .and_then(|_| std::fs::remove_file(&resolved))
                                .map(|_| ())
                        });
                        moved
                            .map(|_| format!("Moved {display} -> {dest_display}"))
                            .map_err(|err| format!("move failed: {err}"))
                    }
                }
            }
        };
        let text = match result {
            Ok(text) => text,
            Err(err) => format!("Error: {err}"),
        };
        self.append_agent_tool_result(&call.id, &text);
        self.process_next_tool_call();
    }

    fn execute_lsp_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let (Some(root), Ok(root_canon)) = (
            self.workspace_root.clone(),
            self.workspace_root
                .as_ref()
                .map(|p| p.canonicalize())
                .unwrap_or(Err(std::io::Error::other("no workspace"))),
        ) else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let Some((document, doc_path)) = self.resolve_agent_document(&root, &root_canon, &args)
        else {
            self.append_agent_tool_result(
                &call.id,
                "Error: file is not open in the editor (LSP tools require an open document).",
            );
            self.process_next_tool_call();
            return;
        };
        let revision = self.docs.get(document).map(|d| d.revision).unwrap_or(0);
        let uri = file_uri_from_path(&doc_path);
        match call.name.as_str() {
            "get_symbols" => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::AgentSymbols {
                            call_id: call.id.clone(),
                        },
                    },
                );
                self.rpc.request(
                    id,
                    "winc/getSymbols",
                    json!({ "document": document, "revision": revision }),
                );
            }
            "get_diagnostics" | "find_references" => {
                if !self.has_attached_lsp(document) {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: no language server is attached to this document.",
                    );
                    self.process_next_tool_call();
                    return;
                }
                let kind = if call.name == "get_diagnostics" {
                    AgentLspKind::Diagnostics
                } else {
                    AgentLspKind::References
                };
                let params = if kind == AgentLspKind::Diagnostics {
                    json!({ "textDocument": { "uri": uri } })
                } else {
                    let line = args.get("line").and_then(Value::as_u64).unwrap_or(0);
                    let column = args.get("column").and_then(Value::as_u64).unwrap_or(0);
                    let Some(doc) = self.docs.get(document) else {
                        self.append_agent_tool_result(&call.id, "Error: document unavailable.");
                        self.process_next_tool_call();
                        return;
                    };
                    let encoding = self
                        .lsp
                        .get(&document)
                        .and_then(|v| v.as_ref().copied())
                        .unwrap_or(LspEncoding::Utf16);
                    let Some((lsp_line, lsp_char)) = to_lsp_position(
                        doc,
                        Position {
                            line: line.min(usize::MAX as u64) as usize,
                            column: column.min(usize::MAX as u64) as usize,
                        },
                        encoding,
                    ) else {
                        self.append_agent_tool_result(&call.id, "Error: invalid line/column.");
                        self.process_next_tool_call();
                        return;
                    };
                    json!({
                        "textDocument": { "uri": uri },
                        "position": { "line": lsp_line, "character": lsp_char },
                        "context": {
                            "includeDeclaration": args.get("include_declaration")
                                .and_then(Value::as_bool).unwrap_or(false)
                        }
                    })
                };
                let method = if kind == AgentLspKind::Diagnostics {
                    "textDocument/diagnostic"
                } else {
                    "textDocument/references"
                };
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::AgentLsp {
                            call_id: call.id.clone(),
                            kind,
                        },
                    },
                );
                self.rpc.lsp_request(id, document, revision, method, params);
            }
            other => {
                self.append_agent_tool_result(&call.id, &format!("Unknown tool: {other}"));
                self.process_next_tool_call();
            }
        }
    }

    /// Resolves the open editor document targeted by an LSP-backed agent tool.
    fn resolve_agent_document(
        &self,
        root: &std::path::Path,
        root_canon: &std::path::Path,
        args: &Value,
    ) -> Option<(u64, std::path::PathBuf)> {
        let input = args
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if input.is_empty() {
            let document = self
                .cursor
                .as_ref()
                .map(|c| c.document)
                .or_else(|| self.docs.iter().next().map(|(id, _)| *id))?;
            let path = self.docs.get(document)?.path.clone()?;
            return Some((document, path));
        }
        let resolved = tools::resolve_path(root, input).ok()?;
        let rel = resolved.strip_prefix(root_canon).unwrap_or(&resolved);
        let check_path = root.join(rel);
        let name = check_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check_path), name) {
            return None;
        }
        let (id, doc) = self.docs.iter().find(|(_, d)| {
            d.path
                .as_ref()
                .and_then(|p| p.canonicalize().ok())
                .is_some_and(|p| p == resolved)
        })?;
        Some((*id, doc.path.clone()?))
    }

    fn active_display_path(&self) -> String {
        self.cursor
            .as_ref()
            .map(|c| c.document)
            .or_else(|| self.docs.iter().next().map(|(id, _)| *id))
            .and_then(|id| self.docs.get(id))
            .and_then(|d| d.path.as_deref())
            .map(|p| {
                crate::autocomplete::lsp_context::format_display_path(
                    p,
                    self.workspace_root.as_deref(),
                )
            })
            .unwrap_or_else(|| "editor".to_owned())
    }

    fn show_edited_diff(&mut self, idx: usize) {
        let Some(file) = self.chat.edited_paths.get(idx).cloned() else {
            return;
        };
        let (left_title, right_title) = match self.locale {
            UiLocale::En => ("Before", "After"),
            UiLocale::Zh => ("修改前", "修改后"),
        };
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentDiff,
            },
        );
        self.rpc.request(
            id,
            "winc/showDiff",
            json!({
                "title": file.display,
                "id": format!("winc-complete-diff-{idx}"),
                "left": { "title": left_title, "text": file.before.unwrap_or_default() },
                "right": { "title": right_title, "text": file.after }
            }),
        );
    }

    fn execute_run_tool(&mut self, call: ToolCall, args: Value) {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if command.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: command is required.");
            self.process_next_tool_call();
            return;
        }
        let timeout = args
            .get("timeout")
            .and_then(Value::as_u64)
            .unwrap_or(30)
            .clamp(1, 120);
        let mut params = json!({
            "argv": tools::shell_argv(&command),
            "timeout": timeout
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
                request: PendingRpcRequest::AgentRun {
                    call_id: call.id.clone(),
                    command: command.clone(),
                },
            },
        );
        self.rpc.request(id, "winc/run", params);
    }

    /// Closes all tracked background terminals and clears their card/status state.
    pub(super) fn clear_background_terminals(&mut self) {
        let ids: Vec<u64> = self
            .chat
            .background_terminals
            .drain(..)
            .map(|(id, _)| id)
            .collect();
        for id in ids {
            let request_id = self.alloc_id();
            self.pending.insert(
                request_id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::Ignore,
                },
            );
            self.rpc
                .request(request_id, "winc/closeTerminal", json!({ "id": id }));
        }
        self.chat.background_terminal_exits.clear();
    }

    fn background_terminal_control(&mut self, id: u64, action: BackgroundTerminalAction) {
        if !self
            .chat
            .background_terminals
            .iter()
            .any(|(terminal_id, _)| *terminal_id == id)
        {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!("Background terminal #{id} is no longer tracked."),
                UiLocale::Zh => format!("后台终端 #{id} 已不在跟踪列表中。"),
            });
            self.render_chat_full();
            return;
        }
        let method = match action {
            BackgroundTerminalAction::Show => "winc/showTerminal",
            BackgroundTerminalAction::Kill => "winc/killTerminal",
            BackgroundTerminalAction::Close => "winc/closeTerminal",
        };
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::BackgroundTerminalControl { id, action },
            },
        );
        self.rpc.request(request_id, method, json!({ "id": id }));
    }

    fn on_background_terminal_control(
        &mut self,
        id: u64,
        action: BackgroundTerminalAction,
        msg: &Value,
    ) {
        let error = msg
            .get("error")
            .and_then(|err| err.get("message"))
            .and_then(Value::as_str);
        let notice = if let Some(err) = error {
            match self.locale {
                UiLocale::En => format!("Terminal #{id} action failed: {err}"),
                UiLocale::Zh => format!("终端 #{id} 操作失败：{err}"),
            }
        } else {
            match action {
                BackgroundTerminalAction::Show => match self.locale {
                    UiLocale::En => format!("Showing terminal #{id}."),
                    UiLocale::Zh => format!("已显示终端 #{id}。"),
                },
                BackgroundTerminalAction::Kill => match self.locale {
                    UiLocale::En => format!("Kill requested for terminal #{id}."),
                    UiLocale::Zh => format!("已请求终止终端 #{id}。"),
                },
                BackgroundTerminalAction::Close => {
                    self.chat
                        .background_terminals
                        .retain(|(terminal_id, _)| *terminal_id != id);
                    self.chat.background_terminal_exits.remove(&id);
                    match self.locale {
                        UiLocale::En => format!("Closed terminal #{id}."),
                        UiLocale::Zh => format!("已关闭终端 #{id}。"),
                    }
                }
            }
        };
        self.chat.session.notice = Some(notice);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn execute_background_command_tool(&mut self, call: ToolCall, args: Value) {
        self.sensitive.refresh();
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if command.is_empty() {
            self.append_agent_tool_result(&call.id, "Error: command is required.");
            self.process_next_tool_call();
            return;
        }
        let Some(root) = self.workspace_root.clone() else {
            self.append_agent_tool_result(&call.id, "Error: no workspace folder is open.");
            self.process_next_tool_call();
            return;
        };
        let Ok(root_canon) = root.canonicalize() else {
            self.append_agent_tool_result(&call.id, "Error: workspace root unavailable.");
            self.process_next_tool_call();
            return;
        };
        let cwd_input = args.get("cwd").and_then(Value::as_str).unwrap_or("").trim();
        let cwd = if cwd_input.is_empty() {
            root_canon.clone()
        } else {
            match tools::resolve_path(&root, cwd_input) {
                Ok(path) => path,
                Err(err) => {
                    self.append_agent_tool_result(&call.id, &format!("Error: {err}"));
                    self.process_next_tool_call();
                    return;
                }
            }
        };
        if !cwd.is_dir() {
            self.append_agent_tool_result(&call.id, "Error: cwd must be an existing directory.");
            self.process_next_tool_call();
            return;
        }
        let rel = cwd.strip_prefix(&root_canon).unwrap_or(&cwd);
        let check_path = root.join(rel);
        let name = check_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if self.sensitive.is_sensitive(Some(&check_path), name) {
            self.append_agent_tool_result(&call.id, "Error: blocked by privacy policy.");
            self.process_next_tool_call();
            return;
        }
        let params = json!({
            "argv": tools::background_argv(&command),
            "cwd": { "path": cwd.to_string_lossy().replace('\\', "/") },
            "title": tools::background_terminal_title(&command),
            "show": true,
            "save": "none"
        });
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentBackgroundOpen {
                    call_id: call.id.clone(),
                    command: command.clone(),
                },
            },
        );
        self.rpc.request(id, "winc/openTerminal", params);
    }

    fn execute_read_terminal_output_tool(&mut self, call: ToolCall, args: Value) {
        let terminal_id = match args.get("id") {
            None | Some(Value::Null) => match self.chat.latest_background_terminal() {
                Some(id) => id,
                None => {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: no background terminal is tracked. Start one with run_background_command first.",
                    );
                    self.process_next_tool_call();
                    return;
                }
            },
            Some(value) => match value.as_u64() {
                Some(id) => id,
                None => {
                    self.append_agent_tool_result(
                        &call.id,
                        "Error: id must be a non-negative integer.",
                    );
                    self.process_next_tool_call();
                    return;
                }
            },
        };
        let limit = tools::clamp_terminal_limit(args.get("limit").and_then(Value::as_u64));
        if !self
            .chat
            .background_terminals
            .iter()
            .any(|(id, _)| *id == terminal_id)
        {
            self.append_agent_tool_result(
                &call.id,
                &format!("Error: terminal {terminal_id} is not tracked by run_background_command."),
            );
            self.process_next_tool_call();
            return;
        }
        let request_id = self.alloc_id();
        self.pending.insert(
            request_id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentTerminalOutput {
                    call_id: call.id.clone(),
                    id: terminal_id,
                },
            },
        );
        self.rpc.request(
            request_id,
            "winc/terminalOutput",
            json!({ "id": terminal_id, "limit": limit }),
        );
    }

    fn on_agent_write_response(
        &mut self,
        call_id: &str,
        abs_path: &str,
        display_path: &str,
        tool: &str,
        staged: (Option<String>, String),
        msg: &Value,
    ) {
        let (before, after) = staged;
        let result = if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            format!("Error: failed to write {display_path}: {detail}")
        } else {
            // Record the staged edit even if the turn was stopped while the write was in
            // flight, so the user can still keep or undo it (and inspect its diff).
            if let Some(existing) = self
                .chat
                .edited_paths
                .iter_mut()
                .find(|e| e.abs == abs_path)
            {
                existing.before = before;
                existing.after = after;
                existing.refresh_hunks();
            } else {
                self.chat.edited_paths.push(EditedFile::new(
                    abs_path.to_owned(),
                    display_path.to_owned(),
                    before,
                    after,
                ));
            }
            match tool {
                "create_file" => format!("Created {display_path}"),
                "apply_patch" => format!("Patched {display_path}"),
                "next_edit" => format!("Applied next edit to {display_path}"),
                _ => format!("Edited {display_path}"),
            }
        };
        if msg.get("error").is_none() {
            self.refresh_edited_line_marks(abs_path);
        }
        if tool == "next_edit" && msg.get("error").is_none() {
            if let Some(idx) = self
                .chat
                .edited_paths
                .iter()
                .position(|file| file.abs == abs_path)
            {
                self.show_edited_diff(idx);
            }
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "Next edit staged — review the diff and keep or undo it.".to_owned()
                }
                UiLocale::Zh => "下一处编辑已暂存——请查看差异并选择保留或撤销。".to_owned(),
            });
        }
        if !self.chat.agent_turn_active {
            self.render_chat_full();
            return;
        }
        self.append_agent_tool_result(call_id, &result);
        self.process_next_tool_call();
    }

    fn on_agent_run_response(&mut self, call_id: &str, command: &str, msg: &Value) {
        let text = if let Some(err) = msg.get("error") {
            format!(
                "Error: {}",
                err.get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("command failed")
            )
        } else {
            tools::format_run_result(msg.get("result").unwrap_or(&Value::Null))
        };
        self.terminal_history.push(command, text.clone());
        if !self.chat.agent_turn_active {
            return;
        }
        self.append_agent_tool_result(call_id, &text);
        self.process_next_tool_call();
    }

    fn undo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
        let (abs, display, content, prev_after, remaining) = {
            let Some(file) = self.chat.edited_paths.get_mut(file_idx) else {
                return;
            };
            let Some(hunk) = file.hunks.get_mut(hunk_idx) else {
                return;
            };
            if !hunk.active {
                return;
            }
            hunk.active = false;
            let remaining = file.hunks.iter().filter(|hunk| hunk.active).count();
            let content = crate::chat::hunks::rebuild_content(
                file.before.as_deref().unwrap_or(""),
                &file.hunks,
            );
            let prev_after = file.after.clone();
            if remaining > 0 {
                file.after = content.clone();
            }
            (
                file.abs.clone(),
                file.display.clone(),
                content,
                prev_after,
                remaining,
            )
        };
        let id = self.alloc_id();
        if remaining == 0 {
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::AgentRevertFile {
                        abs: abs.clone(),
                        hunk_index: hunk_idx,
                    },
                },
            );
            self.rpc
                .request(id, "winc/rejectChanges", json!({ "paths": [abs] }));
        } else {
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::AgentHunkWrite {
                        abs: abs.clone(),
                        prev_after,
                        hunk_index: hunk_idx,
                        prev_active: true,
                    },
                },
            );
            self.rpc.request(
                id,
                "winc/writeFile",
                json!({ "path": abs, "text": content }),
            );
            let _ = display;
        }
        self.render_chat_full();
    }

    fn redo_agent_hunk(&mut self, file_idx: usize, hunk_idx: usize) {
        let (abs, content, prev_after) = {
            let Some(file) = self.chat.edited_paths.get_mut(file_idx) else {
                return;
            };
            let Some(hunk) = file.hunks.get_mut(hunk_idx) else {
                return;
            };
            if hunk.active {
                return;
            }
            hunk.active = true;
            let content = crate::chat::hunks::rebuild_content(
                file.before.as_deref().unwrap_or(""),
                &file.hunks,
            );
            let prev_after = file.after.clone();
            file.after = content.clone();
            (file.abs.clone(), content, prev_after)
        };
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentHunkWrite {
                    abs: abs.clone(),
                    prev_after,
                    hunk_index: hunk_idx,
                    prev_active: false,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs, "text": content }),
        );
        self.render_chat_full();
    }

    fn on_agent_hunk_write_response(
        &mut self,
        abs: &str,
        prev_after: &str,
        hunk_index: usize,
        prev_active: bool,
        msg: &Value,
    ) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("write failed");
            if let Some(file) = self.chat.edited_paths.iter_mut().find(|f| f.abs == abs) {
                file.after = prev_after.to_owned();
                if let Some(hunk) = file.hunks.get_mut(hunk_index) {
                    hunk.active = prev_active;
                }
            }
            self.chat.session.last_error = Some(match (prev_active, self.locale) {
                (true, UiLocale::En) => format!("Undo hunk failed: {detail}"),
                (true, UiLocale::Zh) => format!("撤销该块失败：{detail}"),
                (false, UiLocale::En) => format!("Redo hunk failed: {detail}"),
                (false, UiLocale::Zh) => format!("恢复该块失败：{detail}"),
            });
        } else {
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match (prev_active, self.locale) {
                (true, UiLocale::En) => "Undid one hunk in the staged file.".to_owned(),
                (true, UiLocale::Zh) => "已撤销暂存文件中的一块修改。".to_owned(),
                (false, UiLocale::En) => "Reapplied one hunk in the staged file.".to_owned(),
                (false, UiLocale::Zh) => "已恢复暂存文件中的一块修改。".to_owned(),
            });
            self.refresh_edited_line_marks(abs);
        }
        self.render_chat_full();
    }

    fn on_agent_revert_file_response(&mut self, abs: &str, hunk_index: usize, msg: &Value) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("revert failed");
            if let Some(file) = self.chat.edited_paths.iter_mut().find(|f| f.abs == abs) {
                if let Some(hunk) = file.hunks.get_mut(hunk_index) {
                    hunk.active = true;
                }
            }
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => format!("Undo hunk failed: {detail}"),
                UiLocale::Zh => format!("撤销该块失败：{detail}"),
            });
        } else {
            self.chat.edited_paths.retain(|file| file.abs != abs);
            self.send_line_marks_for_path(abs, Vec::new());
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Reverted all changes to the file.".to_owned(),
                UiLocale::Zh => "已撤销该文件的全部修改。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    fn review_agent_changes(&mut self, keep: bool) {
        if self.chat.edited_paths.is_empty() {
            return;
        }
        let paths: Vec<String> = self
            .chat
            .edited_paths
            .iter()
            .map(|e| e.abs.clone())
            .collect();
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AgentReview { keep },
            },
        );
        let method = if keep {
            "winc/keepChanges"
        } else {
            "winc/rejectChanges"
        };
        self.rpc.request(id, method, json!({ "paths": paths }));
    }

    fn on_agent_review_response(&mut self, keep: bool, msg: &Value) {
        if let Some(err) = msg.get("error") {
            let detail = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("review failed");
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => format!("Change review failed: {detail}"),
                UiLocale::Zh => format!("保留/撤销修改失败：{detail}"),
            });
        } else {
            self.clear_all_edited_marks();
            self.chat.edited_paths.clear();
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match (keep, self.locale) {
                (true, UiLocale::En) => "Kept the agent's changes.".to_owned(),
                (true, UiLocale::Zh) => "已保留智能体的修改。".to_owned(),
                (false, UiLocale::En) => "Reverted the agent's changes.".to_owned(),
                (false, UiLocale::Zh) => "已撤销智能体的修改。".to_owned(),
            });
        }
        self.render_chat_full();
    }

    // ---------------------------------------------------------------------
    // Editor context, apply and formatting
    // ---------------------------------------------------------------------

    fn format_chat_error(&self, raw: &str) -> String {
        let hint = match self.locale {
            UiLocale::En => "Check provider/base URL/chatModel (or a `chat` role in configFile), API key, and that the model supports tool calling in Agent mode.",
            UiLocale::Zh => "请检查模型服务地址/模型名（chatModel 或 configFile 中的 chat 角色）、API Key，以及 Agent 模式下模型是否支持工具调用。",
        };
        format!("{raw}\n{hint}")
    }

    fn request_chat_editor(&mut self, purpose: ChatEditorPurpose) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatGetEditor { purpose },
            },
        );
        self.rpc.get_editor(id, true);
    }

    fn handle_chat_editor_result(&mut self, purpose: ChatEditorPurpose, msg: &Value) {
        let Some(result) = msg.get("result").filter(|r| r.is_object()) else {
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => "No active code editor document found.".to_owned(),
                UiLocale::Zh => "没有找到当前打开的代码文档。".to_owned(),
            });
            self.render_chat_full();
            return;
        };

        match purpose {
            ChatEditorPurpose::Attach => match extract_editor_context(result) {
                Some(item) => {
                    self.chat.session.attach_context(item);
                    self.chat.session.last_error = None;
                    self.render_chat_full();
                }
                None => {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => "Could not read the current document text.".to_owned(),
                        UiLocale::Zh => "无法读取当前文档内容。".to_owned(),
                    });
                    self.render_chat_full();
                }
            },
            ChatEditorPurpose::Apply { code } => {
                let Some(document) = result.get("document").and_then(Value::as_u64) else {
                    return;
                };
                let revision = self
                    .docs
                    .get(document)
                    .map(|d| d.revision)
                    .or_else(|| result.get("revision").and_then(Value::as_u64))
                    .unwrap_or(0);
                let (start, end) = primary_selection_positions(result);
                self.send_apply_edit(document, revision, start, end, code);
            }
            ChatEditorPurpose::QuickAction { prompt } => match extract_editor_context(result) {
                Some(item) => {
                    self.chat.session.attach_context(item);
                    self.chat.session.last_error = None;
                    self.chat.history_mode = false;
                    self.chat.session.draft = prompt;
                    self.start_chat_turn();
                }
                None => {
                    self.chat.session.last_error = Some(match self.locale {
                        UiLocale::En => "Could not read the current document text.".to_owned(),
                        UiLocale::Zh => "无法读取当前文档内容。".to_owned(),
                    });
                    self.render_chat_full();
                }
            },
        }
    }

    fn start_apply_code(&mut self, msg_index: usize) {
        if self.chat.session.streaming {
            return;
        }
        let conv_id = self.chat.session.current().id;
        let code = self
            .chat
            .session
            .current()
            .messages
            .get(msg_index)
            .filter(|m| m.role == "assistant")
            .and_then(|m| extract_first_code_block(&m.content));
        let Some(code) = code else {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "No code block found in this reply.".to_owned(),
                UiLocale::Zh => "这条回复里没有代码块。".to_owned(),
            });
            self.render_chat_full();
            return;
        };

        // Prefer the selection/file range that was attached for this turn.
        if let Some(target) = self.chat.apply_targets.get(&(conv_id, msg_index)).copied() {
            if let Some(doc) = self.docs.get(target.document) {
                let revision = doc.revision;
                self.send_apply_edit(target.document, revision, target.start, target.end, code);
                return;
            }
        }
        self.request_chat_editor(ChatEditorPurpose::Apply { code });
    }

    fn send_apply_edit(
        &mut self,
        document: u64,
        revision: u64,
        start: Position,
        end: Position,
        code: String,
    ) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatApplyEdit,
            },
        );
        self.rpc.request(
            id,
            "winc/applyEdit",
            json!({
                "document": document,
                "revision": revision,
                "edits": [{
                    "start": start.to_json(),
                    "end": end.to_json(),
                    "text": code,
                    "snippet": false
                }]
            }),
        );
    }
}

fn primary_selection_positions(result: &Value) -> (Position, Position) {
    let first = result
        .get("selections")
        .and_then(Value::as_array)
        .and_then(|s| s.first());
    let start = first
        .and_then(|s| s.get("start"))
        .and_then(Position::from_json)
        .unwrap_or(Position { line: 1, column: 1 });
    let end = first
        .and_then(|s| s.get("end"))
        .and_then(Position::from_json)
        .unwrap_or(start);
    if start <= end {
        (start, end)
    } else {
        (end, start)
    }
}

fn extract_editor_context(result: &Value) -> Option<ContextItem> {
    let text = result.get("text").and_then(Value::as_str)?.to_owned();
    let name = result
        .get("path")
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            result
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "Untitled".to_owned());
    let (start, end) = primary_selection_positions(result);

    let rope = ropey::Rope::from_str(&text);
    let start_char = position_to_char(&rope, start)?;
    let end_char = position_to_char(&rope, end)?;

    let document = result.get("document").and_then(Value::as_u64);
    if start_char != end_char {
        let code = rope.slice(start_char..end_char).to_string();
        let label = if start.line == end.line {
            format!("{name}:{}", start.line)
        } else {
            format!("{name}:{}-{}", start.line, end.line)
        };
        let target = document.map(|document| ApplyTarget {
            document,
            start,
            end,
        });
        Some(ContextItem {
            label,
            code,
            target,
        })
    } else {
        // No selection: attach the whole file and insert at caret when applying.
        let label = format!("{name} (file)");
        Some(ContextItem {
            label,
            code: text,
            target: document.map(|document| ApplyTarget {
                document,
                start,
                end: start,
            }),
        })
    }
}

fn position_to_char(rope: &ropey::Rope, pos: Position) -> Option<usize> {
    let line_idx = pos.line.checked_sub(1)?;
    if line_idx >= rope.len_lines() {
        return None;
    }
    let line_start = rope.line_to_char(line_idx);
    let line = rope.line(line_idx);
    let mut content_len = line.len_chars();
    while content_len > 0
        && (line.char(content_len - 1) == '\n' || line.char(content_len - 1) == '\r')
    {
        content_len -= 1;
    }
    let off = pos.column - 1;
    if off > content_len {
        if off <= line.len_chars() {
            return Some((line_start + off).min(rope.len_chars()));
        }
        return None;
    }
    Some((line_start + off).min(rope.len_chars()))
}

fn export_timestamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn extract_patch_block(text: &str) -> Option<&str> {
    let start = text.find("*** Begin Patch")?;
    let rest = &text[start..];
    let end = rest.find("*** End Patch")? + "*** End Patch".len();
    Some(&rest[..end])
}

fn approval_policy_label(locale: UiLocale, policy: &str) -> &'static str {
    match (locale, policy) {
        (UiLocale::En, "ask") => "Ask every time",
        (UiLocale::En, "edits") => "Auto edits",
        (UiLocale::En, _) => "Auto all",
        (UiLocale::Zh, "ask") => "每次询问",
        (UiLocale::Zh, "edits") => "自动编辑",
        (UiLocale::Zh, _) => "全部允许",
    }
}

struct McpPromptArguments {
    arguments: serde_json::Map<String, Value>,
    extra: String,
}

fn split_mcp_prompt_tokens(rest: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut has_token = false;
    for ch in rest.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                has_token = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            c => {
                current.push(c);
                has_token = true;
            }
        }
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn parse_mcp_prompt_arguments(rest: &str, prompt: &crate::mcp::McpPrompt) -> McpPromptArguments {
    let mut arguments = serde_json::Map::new();
    let mut extra_tokens = Vec::new();
    for token in split_mcp_prompt_tokens(rest) {
        if let Some((key, value)) = token.split_once('=') {
            let key = key.trim();
            if !key.is_empty() && !key.contains(char::is_whitespace) {
                arguments.insert(key.to_owned(), Value::String(value.to_owned()));
                continue;
            }
        }
        extra_tokens.push(token);
    }
    // A single-argument prompt takes bare trailing text as that argument's value.
    if prompt.arguments.len() == 1 && !extra_tokens.is_empty() {
        let arg_name = &prompt.arguments[0].name;
        if !arguments.contains_key(arg_name) {
            arguments.insert(arg_name.clone(), Value::String(extra_tokens.join(" ")));
            extra_tokens.clear();
        }
    }
    McpPromptArguments {
        arguments,
        extra: extra_tokens.join(" "),
    }
}

async fn run_subagent_loop(
    client: crate::chat::llm::ChatClient,
    cfg: ChatModelConfig,
    key: String,
    task: String,
    max_steps: usize,
    reasoning_effort: Option<String>,
    workspace_root: Option<std::path::PathBuf>,
) -> Result<String, String> {
    let Some(root) = workspace_root else {
        return Err("no workspace folder is open.".to_owned());
    };
    let system = tools::subagent_system_prompt(Some(&root));
    let mut messages = vec![
        ChatMessage::new("system", system),
        ChatMessage::new("user", task),
    ];
    let schemas = tools::read_only_tool_schemas();
    let mut sensitive = crate::privacy::SensitiveMatcher::new();
    sensitive.set_workspace_root(Some(root.clone()));
    let docs = crate::host::documents::DocumentStore::default();
    for _ in 0..max_steps {
        let turn = client
            .chat_stream(
                &cfg,
                &key,
                &messages,
                Some(&schemas),
                reasoning_effort.as_deref(),
                |_| {},
            )
            .await
            .map_err(|err| format!("{}: {}", err.short_label(), err.detail()))?;
        if turn.tool_calls.is_empty() {
            let text = turn.content.trim();
            return Ok(if text.is_empty() {
                "(subagent returned an empty response)".to_owned()
            } else {
                text.to_owned()
            });
        }
        messages.push(ChatMessage::assistant_tool_calls(
            turn.content,
            turn.tool_calls.clone(),
        ));
        for call in turn.tool_calls {
            let result = if !matches!(
                call.name.as_str(),
                "read_file" | "list_dir" | "grep_search" | "file_glob"
            ) {
                format!(
                    "Error: tool {} is not allowed in read-only subagent",
                    call.name
                )
            } else {
                let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
                if !args.is_object() {
                    "Error: invalid tool arguments: expected a JSON object.".to_owned()
                } else {
                    match tools::execute_read_tool(&call.name, &args, &root, &docs, &sensitive) {
                        Ok(text) => text,
                        Err(err) => format!("Error: {err}"),
                    }
                }
            };
            let clipped = tools::truncate_output(&result, tools::MAX_TOOL_RESULT_CHARS);
            messages.push(ChatMessage::tool_result(&call.id, &clipped));
        }
    }
    Ok(format!(
        "Stopped: reached the maximum of {max_steps} subagent steps."
    ))
}
