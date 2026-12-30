//! Chat panel host controller: page lifecycle, streaming updates, context attach,
//! code apply, session history and secrets (implemented on `Engine`).

use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

use crate::autocomplete::WorkerEvent;
use crate::chat::llm::ChatModelConfig;
use crate::chat::page;
use crate::chat::session::{extract_first_code_block, ApplyTarget, ChatMessage, ContextItem};
use crate::chat::{ChatEditorPurpose, CHAT_FLUSH_INTERVAL};
use crate::i18n::UiLocale;
use crate::rpc::Position;
use crate::{log_debug, log_warn};

use super::{Engine, PendingRpcEntry, PendingRpcRequest};

impl Engine {
    pub fn chat_worker_event(
        &mut self,
        seq: u64,
        delta: Option<String>,
        done: Option<Result<String, String>>,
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
        if let Some(result) = done {
            self.chat.task = None;
            let conv_id = self.chat.session.current().id;
            let formatted = result.map_err(|e| self.format_chat_error(&e));
            self.chat.session.finish_stream(formatted);
            if let Some(target) = self.chat.pending_apply_target.take() {
                let msg_idx = self.chat.session.current().messages.len().saturating_sub(1);
                self.chat.apply_targets.insert((conv_id, msg_idx), target);
            }
            self.render_chat_full();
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
        if self.chat.open {
            self.render_chat_full();
        }
    }

    /// Handles chat-related Winc notifications; returns `true` if the message was consumed.
    pub fn chat_handle_notification(&mut self, method: &str, params: &Value) -> bool {
        match method {
            "winc/pageOpened"
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) =>
            {
                self.chat.open = true;
                self.chat.history_mode = false;
                self.render_chat_full();
                true
            }
            "winc/pageClosed"
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID) =>
            {
                self.chat.open = false;
                self.chat.dirty_full = false;
                self.chat.dirty_stream = false;
                self.chat.flush_at = None;
                true
            }
            "winc/input" => {
                if params.get("page").and_then(Value::as_str) == Some(page::PAGE_ID)
                    && params.get("id").and_then(Value::as_str) == Some(page::INPUT_ID)
                {
                    self.chat.session.draft = params
                        .get("value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                }
                // Do not re-render input on each keystroke (would fight IME/caret).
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
            PendingRpcRequest::ChatGetSecret { seq, cfg, messages } => {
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
                        self.chat.session.finish_stream(Err(err));
                        self.render_chat_full();
                    } else {
                        self.spawn_chat_task(seq, cfg, key, messages);
                    }
                }
            }
            PendingRpcRequest::ChatGetEditor { purpose } => {
                self.handle_chat_editor_result(purpose, msg);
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
            _ => {}
        }
    }

    fn handle_chat_action(&mut self, id: &str) {
        if self.chat_action_recent(id) {
            return;
        }
        match id {
            "new" => {
                self.chat.session.new_conversation();
                self.chat.history_mode = false;
                self.set_chat_input("");
                self.render_chat_full();
                self.focus_chat_input();
            }
            "clear" => {
                self.chat.session.clear_current();
                self.chat.history_mode = false;
                self.set_chat_input("");
                self.render_chat_full();
            }
            "history" => {
                self.chat.history_mode = !self.chat.history_mode;
                self.render_chat_full();
            }
            "attach" => self.request_chat_editor(ChatEditorPurpose::Attach),
            "send" => self.start_chat_turn(),
            "stop" => self.stop_chat_stream(),
            _ => {
                if let Some(idx_str) = id.strip_prefix("apply:") {
                    if let Ok(idx) = idx_str.parse::<usize>() {
                        self.start_apply_code(idx);
                    }
                } else if let Some(i_str) = id.strip_prefix("rmctx:") {
                    if let Ok(i) = i_str.parse::<usize>() {
                        self.chat.session.remove_attachment(i);
                        self.render_chat_full();
                    }
                } else if let Some(conv_str) = id.strip_prefix("conv:") {
                    if let Ok(conv_id) = conv_str.parse::<u64>() {
                        self.chat.session.switch_conversation(conv_id);
                        self.chat.history_mode = false;
                        self.render_chat_full();
                    }
                }
            }
        }
    }

    fn chat_action_recent(&mut self, id: &str) -> bool {
        let now = Instant::now();
        if let Some((prev, at)) = &self.chat.last_action {
            if prev == id && now.duration_since(*at) < Duration::from_millis(250) {
                return true;
            }
        }
        self.chat.last_action = Some((id.to_owned(), now));
        false
    }

    fn render_chat_full(&mut self) {
        let cfg = ChatModelConfig::resolve(&self.config);
        let label = format!("{}/{}", cfg.provider.as_str(), cfg.model);
        let nodes = page::build_nodes(
            &self.chat.session,
            &label,
            self.locale,
            self.chat.history_mode,
        );
        self.rpc.notify(
            "winc/render",
            json!({ "page": page::PAGE_ID, "nodes": nodes }),
        );
        self.chat.dirty_full = false;
        self.chat.dirty_stream = false;
        self.chat.flush_at = None;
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

    fn focus_chat_input(&mut self) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            id,
            "winc/focus",
            json!({ "page": page::PAGE_ID, "id": page::INPUT_ID, "at": "end" }),
        );
    }

    fn show_chat_page(&mut self, focus: bool) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.request(
            id,
            "winc/showPage",
            json!({ "page": page::PAGE_ID, "focus": focus }),
        );
    }

    fn start_chat_turn(&mut self) {
        if self.chat.session.streaming {
            return;
        }
        let input = self.chat.session.draft.trim().to_owned();
        if input.is_empty() {
            return;
        }
        if input.eq_ignore_ascii_case("/clear") {
            self.chat.session.clear_current();
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.render_chat_full();
            return;
        }

        let turn_target = self.chat.session.attached.iter().find_map(|i| i.target);
        let Some((messages, _clean)) = self.chat.session.begin_user_turn(&input) else {
            return;
        };
        self.chat.pending_apply_target = turn_target;
        let cfg = ChatModelConfig::resolve(&self.config);
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        self.set_chat_input("");
        self.render_chat_full();
        log_debug!(
            "chat turn seq={} model={} msgs={}",
            seq,
            cfg.model,
            messages.len()
        );

        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        request: PendingRpcRequest::ChatGetSecret { seq, cfg, messages },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_chat_task(seq, cfg, String::new(), messages),
        }
    }

    fn spawn_chat_task(
        &mut self,
        seq: u64,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            self.chat
                .session
                .finish_stream(Err("chat HTTP client unavailable".to_owned()));
            self.render_chat_full();
            return;
        };
        let tx = self.worker_tx.clone();
        let handle = tokio::spawn(async move {
            let delta_tx = tx.clone();
            let result = client
                .chat_stream(&cfg, &key, &messages, move |d| {
                    let _ = delta_tx.send(WorkerEvent::ChatDelta {
                        seq,
                        text: d.to_owned(),
                    });
                })
                .await;
            let _ = tx.send(WorkerEvent::ChatDone { seq, result });
        });
        self.chat.task = Some(handle);
    }

    fn stop_chat_stream(&mut self) {
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        if self.chat.session.stop_stream() {
            self.chat.stream_seq = self.chat.stream_seq.wrapping_add(1);
            self.render_chat_full();
        }
    }

    fn format_chat_error(&self, raw: &str) -> String {
        let hint = match self.locale {
            UiLocale::En => {
                "Check provider/base URL/chatModel (or a `chat` role in configFile), and API key."
            }
            UiLocale::Zh => {
                "请检查模型服务地址/模型名（chatModel 或 configFile 中的 chat 角色）以及 API Key。"
            }
        };
        format!("{raw}\n{hint}")
    }

    fn request_chat_editor(&mut self, purpose: ChatEditorPurpose) {
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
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
        // Re-focus chat input afterwards isn't needed; user sees applied code.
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
