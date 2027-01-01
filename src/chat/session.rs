//! Chat session model: conversations, attached code context, slash commands,
//! model message assembly and local JSON persistence.

use std::fs;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::autocomplete::generate::TokenUsage;
use crate::chat::image::ImageAttachment;
use crate::rpc::Position;

const MAX_CONVERSATIONS: usize = 20;
const MAX_STORED_MESSAGES: usize = 60;
const MAX_CONTEXT_CHARS: usize = 12_000;
const MAX_SUMMARY_CHARS: usize = 2000;
const AUTO_COMPACT_MESSAGES: usize = 40;
const AUTO_COMPACT_CHARS: usize = 80_000;
pub const CHAT_SYSTEM_PROMPT: &str =
    "You are a helpful coding assistant inside the Winc editor. Answer concisely. \
     When returning code that should replace or insert code, put it in a fenced code block \
     with language tag (for example ```rust). Do not wrap the whole answer in backticks.";

/// A tool call requested by the model (OpenAI `tool_calls` item).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON argument string as produced by the model.
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Token usage reported for this assistant reply (not sent to the model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Images attached to a user message (OpenAI/Anthropic multimodal content).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    /// Model that produced this assistant reply (for cost estimates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Starred/pinned message shown in the pinned-messages summary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

impl ChatMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            usage: None,
            images: Vec::new(),
            model: None,
            pinned: false,
        }
    }

    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            usage: None,
            images: Vec::new(),
            model: None,
            pinned: false,
        }
    }

    pub fn tool_result(tool_call_id: &str, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.to_owned()),
            usage: None,
            images: Vec::new(),
            model: None,
            pinned: false,
        }
    }

    /// OpenAI/Ollama wire shape. Assistant messages with tool calls carry `content: null`
    /// when they have no prose; tool messages carry `tool_call_id`. User messages with
    /// images become a content array with `text` and `image_url` parts.
    pub fn to_wire(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("role".to_owned(), json!(self.role));
        if self.role == "assistant" && !self.tool_calls.is_empty() {
            if self.content.is_empty() {
                map.insert("content".to_owned(), Value::Null);
            } else {
                map.insert("content".to_owned(), json!(self.content));
            }
            let calls: Vec<Value> = self
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments }
                    })
                })
                .collect();
            map.insert("tool_calls".to_owned(), Value::Array(calls));
        } else if !self.images.is_empty() && self.role == "user" {
            let mut parts = Vec::new();
            if !self.content.is_empty() {
                parts.push(json!({ "type": "text", "text": self.content }));
            }
            for image in &self.images {
                if image.is_svg() {
                    parts.push(json!({
                        "type": "text",
                        "text": format!("[SVG image: {}]", image.name)
                    }));
                    continue;
                }
                match image.openai_part() {
                    Ok(part) => parts.push(part),
                    Err(err) => parts.push(json!({
                        "type": "text",
                        "text": format!("[image unavailable: {} ({err})]", image.name)
                    })),
                }
            }
            map.insert("content".to_owned(), Value::Array(parts));
        } else {
            map.insert("content".to_owned(), json!(self.content));
        }
        if let Some(id) = &self.tool_call_id {
            map.insert("tool_call_id".to_owned(), json!(id));
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplyTarget {
    pub document: u64,
    pub start: Position,
    pub end: Position,
}

#[derive(Debug, Clone)]
pub struct ContextItem {
    pub label: String,
    pub code: String,
    pub target: Option<ApplyTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: u64,
    pub title: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub updated_at: u64,
    /// Local summary of compacted earlier messages (injected as a system message).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Pinned conversations sort first in the history list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// True after a manual rename; agent-provided session titles must not override it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_locked: bool,
    /// ACP agent session associated with this conversation, resumed when reopening it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_session_id: Option<String>,
    /// Per-conversation agent backend override (`builtin` / `acp`); None uses global config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_backend: Option<String>,
    /// Per-conversation ACP agent preset override; None uses global config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredHistory {
    conversations: Vec<Conversation>,
    active: usize,
    next_id: u64,
}

/// Cross-process lock file around reading/writing the single chat history JSON file.
struct HistoryLock {
    path: PathBuf,
}

impl HistoryLock {
    fn acquire(history_path: &Path) -> Option<Self> {
        let mut lock_name = history_path.as_os_str().to_owned();
        lock_name.push(".lock");
        let path = PathBuf::from(lock_name);
        for _ in 0..100 {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Some(Self { path }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = fs::metadata(&path) {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().unwrap_or_default() > Duration::from_secs(10) {
                                let _ = fs::remove_file(&path);
                                continue;
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for HistoryLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Per-tab UI/stream state held in `ChatSession` so switching open tabs restores each
/// conversation's draft, attachments, streaming buffer and notices.
#[derive(Default)]
pub struct SessionUiState {
    pub draft: String,
    pub attached: Vec<ContextItem>,
    pub attached_images: Vec<ImageAttachment>,
    pub streaming: bool,
    pub stream_buf: String,
    pub last_error: Option<String>,
    pub notice: Option<String>,
    pub usage: TokenUsage,
    pub pending_delete: Option<u64>,
    pub show_help: bool,
}

pub struct ChatSession {
    pub conversations: Vec<Conversation>,
    pub active: usize,
    next_id: u64,
    pub draft: String,
    pub attached: Vec<ContextItem>,
    /// Images attached to the next user message (not persisted until sent).
    pub attached_images: Vec<ImageAttachment>,
    pub streaming: bool,
    pub stream_buf: String,
    pub last_error: Option<String>,
    pub notice: Option<String>,
    /// Cumulative chat token usage for this plugin session (not persisted).
    pub usage: TokenUsage,
    /// Conversation awaiting a second click to delete (history view).
    pub pending_delete: Option<u64>,
    /// History view search query (not persisted).
    pub history_query: String,
    /// Number of history conversations currently shown (not persisted).
    pub history_limit: usize,
    /// Custom slash command names loaded from the workspace (not persisted).
    pub custom_commands: Vec<String>,
    /// Custom slash command `(name, description)` pairs for the slash help palette.
    pub custom_command_entries: Vec<(String, String)>,
    /// Whether the `/help` command card is currently shown in the composer.
    pub show_help: bool,
    history_path: PathBuf,
}

impl Default for ChatSession {
    fn default() -> Self {
        Self::load(default_history_path())
    }
}

impl ChatSession {
    /// Moves the active tab's UI/stream state out, leaving empty defaults behind.
    pub fn take_ui_state(&mut self) -> SessionUiState {
        SessionUiState {
            draft: std::mem::take(&mut self.draft),
            attached: std::mem::take(&mut self.attached),
            attached_images: std::mem::take(&mut self.attached_images),
            streaming: std::mem::replace(&mut self.streaming, false),
            stream_buf: std::mem::take(&mut self.stream_buf),
            last_error: self.last_error.take(),
            notice: self.notice.take(),
            usage: std::mem::take(&mut self.usage),
            pending_delete: self.pending_delete.take(),
            show_help: std::mem::replace(&mut self.show_help, false),
        }
    }

    pub fn apply_ui_state(&mut self, state: SessionUiState) {
        self.draft = state.draft;
        self.attached = state.attached;
        self.attached_images = state.attached_images;
        self.streaming = state.streaming;
        self.stream_buf = state.stream_buf;
        self.last_error = state.last_error;
        self.notice = state.notice;
        self.usage = state.usage;
        self.pending_delete = state.pending_delete;
        self.show_help = state.show_help;
    }

    pub fn active_conversation_id(&self) -> u64 {
        self.current().id
    }

    pub fn activate_conversation(&mut self, conversation_id: u64) -> bool {
        let Some(idx) = self
            .conversations
            .iter()
            .position(|conversation| conversation.id == conversation_id)
        else {
            return false;
        };
        self.active = idx;
        true
    }

    pub fn load(history_path: PathBuf) -> Self {
        let mut session = Self {
            conversations: Vec::new(),
            active: 0,
            next_id: 1,
            draft: String::new(),
            attached: Vec::new(),
            attached_images: Vec::new(),
            streaming: false,
            stream_buf: String::new(),
            last_error: None,
            notice: None,
            usage: TokenUsage::default(),
            pending_delete: None,
            history_query: String::new(),
            history_limit: 8,
            custom_commands: Vec::new(),
            custom_command_entries: Vec::new(),
            show_help: false,
            history_path,
        };
        if let Some(file) = session.read_stored() {
            session.conversations = file.conversations;
            session.next_id = file.next_id.max(1);
            session.active = file
                .active
                .min(session.conversations.len().saturating_sub(1));
        }
        if session.conversations.is_empty() {
            session.push_empty_conversation();
        }
        session.prune_conversations();
        session
    }

    pub fn current(&self) -> &Conversation {
        &self.conversations[self.active.min(self.conversations.len() - 1)]
    }

    pub fn current_mut(&mut self) -> &mut Conversation {
        let idx = self.active.min(self.conversations.len() - 1);
        &mut self.conversations[idx]
    }

    pub fn push_empty_conversation(&mut self) {
        let now = unix_millis();
        self.conversations.insert(
            0,
            Conversation {
                id: self.next_id,
                title: "New chat".to_owned(),
                messages: Vec::new(),
                updated_at: now,
                summary: None,
                pinned: false,
                title_locked: false,
                acp_session_id: None,
                agent_backend: None,
                acp_agent: None,
            },
        );
        self.next_id += 1;
        self.active = 0;
    }

    pub fn new_conversation(&mut self) {
        if self.streaming {
            return;
        }
        self.push_empty_conversation();
        self.attached.clear();
        self.attached_images.clear();
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.pending_delete = None;
        self.usage = TokenUsage::default();
        self.show_help = false;
        self.save();
    }

    pub fn clear_current(&mut self) {
        if self.streaming {
            return;
        }
        let conv = self.current_mut();
        conv.messages.clear();
        conv.summary = None;
        conv.acp_session_id = None;
        self.attached.clear();
        self.attached_images.clear();
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.pending_delete = None;
        self.usage = TokenUsage::default();
        self.show_help = false;
        self.save();
    }

    /// Compacts older messages into a local summary, keeping the last `keep_user_turns`
    /// user turns (and all of their replies/tool messages). Returns `(summarized, kept)`.
    pub fn compact_current(&mut self, keep_user_turns: usize) -> Option<(usize, usize)> {
        if self.streaming {
            return None;
        }
        let user_indices: Vec<usize> = self
            .current()
            .messages
            .iter()
            .enumerate()
            .filter_map(|(idx, msg)| (msg.role == "user").then_some(idx))
            .collect();
        let keep = keep_user_turns.max(1);
        if user_indices.len() <= keep {
            return None;
        }
        let split = user_indices[user_indices.len() - keep];
        if split == 0 {
            return None;
        }
        let older: Vec<ChatMessage> = self.current().messages[..split].to_vec();
        let summary = summarize_messages(&older);
        let combined = match self
            .current()
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|prev| !prev.is_empty())
        {
            Some(prev) => format!("{prev}\n{summary}"),
            None => summary,
        };
        let combined = clip_summary(&combined, MAX_SUMMARY_CHARS);
        let conv = self.current_mut();
        conv.messages.drain(..split);
        conv.summary = Some(combined);
        conv.updated_at = unix_millis();
        self.last_error = None;
        self.notice = None;
        self.save();
        let kept = self.current().messages.len();
        Some((split, kept))
    }

    /// Compacts automatically when the current conversation grows too large.
    pub fn auto_compact_if_needed(&mut self) -> Option<(usize, usize)> {
        if self.streaming {
            return None;
        }
        let messages = &self.current().messages;
        let chars: usize = messages.iter().map(|m| m.content.len()).sum();
        if messages.len() <= AUTO_COMPACT_MESSAGES && chars <= AUTO_COMPACT_CHARS {
            return None;
        }
        self.compact_current(4)
    }

    pub fn delete_conversation(&mut self, conversation_id: u64) {
        if self.streaming {
            return;
        }
        self.pending_delete = None;
        if self.conversations.len() <= 1 {
            self.clear_current();
            return;
        }
        let Some(idx) = self
            .conversations
            .iter()
            .position(|c| c.id == conversation_id)
        else {
            return;
        };
        self.conversations.remove(idx);
        if self.active > idx {
            self.active -= 1;
        } else if self.active >= self.conversations.len() {
            self.active = self.conversations.len() - 1;
        }
        self.last_error = None;
        self.notice = None;
        self.save();
    }

    pub fn rename_conversation(&mut self, conversation_id: u64, title: &str) {
        if self.streaming {
            return;
        }
        let title = title.trim();
        if title.is_empty() {
            return;
        }
        if let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|c| c.id == conversation_id)
        {
            conv.title = short_title(title);
            conv.title_locked = true;
            conv.updated_at = unix_millis();
            self.save();
        }
    }

    /// Applies an authoritative session title reported by an ACP agent unless the user has
    /// manually renamed this conversation.
    pub fn set_session_title(&mut self, conversation_id: u64, title: &str) -> bool {
        let title = short_title(title);
        if title.is_empty() {
            return false;
        }
        let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|conv| conv.id == conversation_id)
        else {
            return false;
        };
        if conv.title_locked || conv.title == title {
            return false;
        }
        conv.title = title;
        self.save();
        true
    }

    /// Applies a machine-generated title only when the conversation still has `expected_title`.
    pub fn set_generated_title(
        &mut self,
        conversation_id: u64,
        expected_title: &str,
        title: &str,
    ) -> bool {
        let title = short_title(title);
        if title.is_empty() {
            return false;
        }
        let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|conv| conv.id == conversation_id)
        else {
            return false;
        };
        if conv.title_locked || conv.title != expected_title {
            return false;
        }
        conv.title = title;
        self.save();
        true
    }

    /// Records the ACP session id associated with the current conversation so reopening it
    /// can resume the agent session.
    pub fn set_current_acp_session_id(&mut self, session_id: Option<String>) {
        let conv = self.current_mut();
        if conv.acp_session_id == session_id {
            return;
        }
        conv.acp_session_id = session_id;
        self.save();
    }

    /// Records per-conversation agent backend/preset overrides; None falls back to global config.
    pub fn set_current_agent_choice(&mut self, backend: Option<String>, acp_agent: Option<String>) {
        let conv = self.current_mut();
        if conv.agent_backend == backend && conv.acp_agent == acp_agent {
            return;
        }
        conv.agent_backend = backend;
        conv.acp_agent = acp_agent;
        self.save();
    }

    /// Toggles the pinned flag of a conversation; returns the new state.
    pub fn toggle_pin_conversation(&mut self, conversation_id: u64) -> Option<bool> {
        if self.streaming {
            return None;
        }
        let conv = self
            .conversations
            .iter_mut()
            .find(|c| c.id == conversation_id)?;
        conv.pinned = !conv.pinned;
        let pinned = conv.pinned;
        self.notice = None;
        self.save();
        Some(pinned)
    }

    /// Toggles the pinned/starred flag of a message in the current conversation.
    pub fn toggle_pin_message(&mut self, idx: usize) -> Option<bool> {
        if self.streaming {
            return None;
        }
        let msg = self.current_mut().messages.get_mut(idx)?;
        msg.pinned = !msg.pinned;
        let pinned = msg.pinned;
        self.current_mut().updated_at = unix_millis();
        self.notice = None;
        self.save();
        Some(pinned)
    }

    /// Creates a new conversation containing messages `..=idx` of the current conversation.
    pub fn branch_from_message(&mut self, idx: usize) -> Option<u64> {
        if self.streaming {
            return None;
        }
        let current = self.current();
        let message = current.messages.get(idx)?;
        if message.role == "tool" {
            return None;
        }
        let messages = current.messages[..=idx].to_vec();
        let summary = current.summary.clone();
        let title = short_title(&format!("Branch: {}", current.title));
        let agent_backend = current.agent_backend.clone();
        let acp_agent = current.acp_agent.clone();
        let id = self.next_id;
        self.next_id += 1;
        self.conversations.insert(
            0,
            Conversation {
                id,
                title,
                messages,
                updated_at: unix_millis(),
                summary,
                pinned: false,
                title_locked: false,
                acp_session_id: None,
                agent_backend,
                acp_agent,
            },
        );
        self.active = 0;
        self.attached.clear();
        self.attached_images.clear();
        self.last_error = None;
        self.notice = None;
        self.pending_delete = None;
        self.show_help = false;
        self.save();
        Some(id)
    }

    /// Imports conversations from exported JSON (`{"conversations": [...]}` or an array).
    /// Returns the number of imported conversations.
    pub fn import_history_json(&mut self, text: &str) -> Result<usize, String> {
        let value: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
        let items: Vec<Value> =
            if let Some(items) = value.get("conversations").and_then(Value::as_array) {
                items.clone()
            } else if let Some(items) = value.as_array() {
                items.clone()
            } else if value.get("messages").is_some() {
                vec![value]
            } else {
                return Err("no conversations found in file".to_owned());
            };
        let mut imported: Vec<Conversation> = Vec::new();
        for item in items {
            let Ok(mut conv) = serde_json::from_value::<Conversation>(item) else {
                continue;
            };
            if conv.title.trim().is_empty() {
                conv.title = "Imported chat".to_owned();
            }
            if conv.updated_at == 0 {
                conv.updated_at = unix_millis();
            }
            if conv.messages.len() > MAX_STORED_MESSAGES {
                let drop = conv.messages.len() - MAX_STORED_MESSAGES;
                conv.messages.drain(0..drop);
            }
            conv.id = self.next_id;
            self.next_id += 1;
            conv.pinned = false;
            conv.acp_session_id = None;
            conv.agent_backend = None;
            conv.acp_agent = None;
            imported.push(conv);
        }
        if imported.is_empty() {
            return Err("no valid conversations found in file".to_owned());
        }
        let count = imported.len();
        for conv in imported.into_iter().rev() {
            self.conversations.insert(0, conv);
        }
        self.active += count;
        self.prune_conversations();
        self.active = self.active.min(self.conversations.len().saturating_sub(1));
        self.last_error = None;
        self.notice = Some(format!("Imported {count} conversation(s)."));
        self.save();
        Ok(count)
    }

    /// Attaches usage to the most recent assistant message (after a reply/tool call was pushed).
    #[allow(dead_code)]
    pub fn set_last_usage(&mut self, usage: TokenUsage) {
        self.set_last_usage_with_model(usage, None);
    }

    /// Same as [`Self::set_last_usage`], also recording the model that produced the reply.
    pub fn set_last_usage_with_model(&mut self, usage: TokenUsage, model: Option<String>) {
        let conv = self.current_mut();
        if let Some(msg) = conv
            .messages
            .last_mut()
            .filter(|msg| msg.role == "assistant")
        {
            msg.usage = Some(usage);
            if model.is_some() {
                msg.model = model;
            }
            conv.updated_at = unix_millis();
        }
        self.save();
    }

    pub fn record_usage(&mut self, usage: &TokenUsage) {
        self.usage.prompt_tokens += usage.prompt_tokens;
        self.usage.completion_tokens += usage.completion_tokens;
        self.usage.cache_hit_tokens += usage.cache_hit_tokens;
        self.usage.cache_miss_tokens += usage.cache_miss_tokens;
    }

    pub fn attach_context(&mut self, item: ContextItem) {
        if self.attached.len() >= 6 {
            self.attached.remove(0);
        }
        self.attached.push(item);
        self.notice = None;
    }

    pub fn remove_attachment(&mut self, index: usize) {
        if index < self.attached.len() {
            self.attached.remove(index);
        }
    }

    pub fn attach_image(&mut self, image: ImageAttachment) -> Result<(), String> {
        if self.attached_images.len() >= crate::chat::image::MAX_IMAGES_PER_MESSAGE {
            return Err(format!(
                "at most {} images per message",
                crate::chat::image::MAX_IMAGES_PER_MESSAGE
            ));
        }
        if self
            .attached_images
            .iter()
            .any(|existing| existing.path.eq_ignore_ascii_case(&image.path))
        {
            return Ok(());
        }
        self.attached_images.push(image);
        self.notice = None;
        Ok(())
    }

    pub fn remove_image(&mut self, index: usize) {
        if index < self.attached_images.len() {
            self.attached_images.remove(index);
        }
    }

    /// Appends the user turn (expanding a built-in slash command), clears the draft and
    /// returns `(expanded_text, attached_context)` so the caller can assemble model messages.
    #[cfg(test)]
    pub fn prepare_user_turn(&mut self, input: &str) -> Option<(String, Vec<ContextItem>)> {
        self.prepare_user_turn_with_commands(input, &[])
    }

    /// Same as [`Self::prepare_user_turn`], also expanding workspace custom slash commands.
    pub fn prepare_user_turn_with_commands(
        &mut self,
        input: &str,
        custom: &[crate::chat::commands::CustomCommand],
    ) -> Option<(String, Vec<ContextItem>)> {
        self.prepare_user_turn_inner(input, Some(custom))
    }

    /// Records a user turn without expanding plugin slash commands (used for commands owned by
    /// an external ACP agent).
    pub fn prepare_user_turn_raw(&mut self, input: &str) -> Option<(String, Vec<ContextItem>)> {
        self.prepare_user_turn_inner(input, None)
    }

    fn prepare_user_turn_inner(
        &mut self,
        input: &str,
        custom: Option<&[crate::chat::commands::CustomCommand]>,
    ) -> Option<(String, Vec<ContextItem>)> {
        let raw = input.trim();
        if (raw.is_empty() && self.attached_images.is_empty()) || self.streaming {
            return None;
        }
        let expanded = match custom {
            Some(custom) => crate::chat::commands::expand_slash_command(raw, custom),
            None => raw.to_owned(),
        };
        let context = std::mem::take(&mut self.attached);
        let images = std::mem::take(&mut self.attached_images);
        let mut user_message = ChatMessage::new("user", expanded.clone());
        user_message.images = images;
        self.current_mut().messages.push(user_message);
        if self.current().messages.len() == 1 {
            self.current_mut().title = title_from_user_text(&expanded);
        }
        self.current_mut().updated_at = unix_millis();
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.show_help = false;
        self.trim_messages();
        self.save();
        Some((expanded, context))
    }

    /// Truncates history at a plain assistant message `idx` (removing that reply and anything
    /// after it) so the model can regenerate from there. Returns the last preceding user text.
    pub fn retry_from_assistant(&mut self, idx: usize) -> Option<String> {
        if self.streaming {
            return None;
        }
        let msgs = &mut self.current_mut().messages;
        let msg = msgs.get(idx)?;
        if msg.role != "assistant" || !msg.tool_calls.is_empty() {
            return None;
        }
        let expanded = msgs[..idx]
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .map(|m| m.content.clone())?;
        msgs.truncate(idx);
        self.current_mut().updated_at = unix_millis();
        self.last_error = None;
        self.notice = None;
        self.save();
        Some(expanded)
    }

    /// Truncates history at a user message `idx` and returns its text so the composer can load
    /// it for editing and resending.
    pub fn edit_from_user(&mut self, idx: usize) -> Option<String> {
        if self.streaming {
            return None;
        }
        let msgs = &mut self.current_mut().messages;
        let text = msgs.get(idx).filter(|m| m.role == "user")?.content.clone();
        let images = msgs.get(idx).map(|m| m.images.clone()).unwrap_or_default();
        msgs.truncate(idx);
        self.attached_images = images;
        self.current_mut().updated_at = unix_millis();
        self.last_error = None;
        self.notice = None;
        self.save();
        Some(text)
    }

    /// Builds the model message list: system prompt + recent history (skipping leading
    /// orphaned tool results and repairing incomplete tool-call sequences) with `context`
    /// embedded into the newest user message.
    pub fn build_model_messages(
        &self,
        system: &str,
        max_messages: usize,
        context: &[ContextItem],
        expanded: &str,
    ) -> Vec<ChatMessage> {
        let history = sanitize_tool_history(&self.current().messages);
        let mut start = history.len().saturating_sub(max_messages.max(1));
        while start < history.len() && history[start].role == "tool" {
            start += 1;
        }
        let mut out = Vec::with_capacity(history.len() - start + 2);
        out.push(ChatMessage::new("system", system));
        if let Some(summary) = self
            .current()
            .summary
            .as_deref()
            .filter(|summary| !summary.trim().is_empty())
        {
            out.push(ChatMessage::new(
                "system",
                format!("Summary of earlier conversation (compacted):\n{summary}"),
            ));
        }
        for message in &history[start..] {
            out.push(message.clone());
        }
        if !context.is_empty() {
            let idx = out
                .iter()
                .rposition(|m| m.role == "user" && m.content == expanded)
                .or_else(|| out.iter().rposition(|m| m.role == "user"));
            if let Some(idx) = idx {
                out[idx].content = build_user_content(expanded, context);
            }
        }
        out
    }

    /// Appends an assistant message that requested tools and clears the streaming buffer.
    pub fn push_assistant_tool_calls(&mut self, content: String, tool_calls: Vec<ToolCall>) {
        self.current_mut()
            .messages
            .push(ChatMessage::assistant_tool_calls(content, tool_calls));
        self.current_mut().updated_at = unix_millis();
        self.stream_buf.clear();
        self.trim_messages();
        self.save();
    }

    /// Appends a tool result message for `tool_call_id`.
    pub fn push_tool_result(&mut self, tool_call_id: &str, content: &str) {
        self.current_mut()
            .messages
            .push(ChatMessage::tool_result(tool_call_id, content));
        self.current_mut().updated_at = unix_millis();
        self.trim_messages();
        self.save();
    }

    pub fn set_stream_buf(&mut self, text: &str) {
        self.stream_buf = text.to_owned();
    }

    pub fn begin_stream(&mut self) {
        self.streaming = true;
        self.stream_buf.clear();
        self.last_error = None;
    }

    pub fn append_delta(&mut self, text: &str) {
        if !self.streaming {
            return;
        }
        self.stream_buf.push_str(text);
    }

    pub fn finish_stream(&mut self, result: Result<String, String>) {
        self.streaming = false;
        match result {
            Ok(text) => {
                let reply = if text.trim().is_empty() {
                    std::mem::take(&mut self.stream_buf)
                } else {
                    text
                };
                if reply.trim().is_empty() {
                    self.last_error = Some("Empty response from model".to_owned());
                } else {
                    self.current_mut()
                        .messages
                        .push(ChatMessage::new("assistant", reply));
                    self.current_mut().updated_at = unix_millis();
                }
            }
            Err(err) => {
                self.last_error = Some(err);
            }
        }
        self.stream_buf.clear();
        self.trim_messages();
        self.save();
    }

    /// Stops streaming; keeps any partial text already received.
    pub fn stop_stream(&mut self) -> bool {
        if !self.streaming {
            return false;
        }
        let partial = std::mem::take(&mut self.stream_buf);
        self.streaming = false;
        if !partial.trim().is_empty() {
            self.current_mut()
                .messages
                .push(ChatMessage::new("assistant", partial));
        }
        self.save();
        true
    }

    pub fn save(&self) {
        let Some(parent) = self.history_path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let mut convs = self.conversations.clone();
        convs.truncate(MAX_CONVERSATIONS);
        let stored = StoredHistory {
            conversations: convs,
            active: self.active.min(self.conversations.len().saturating_sub(1)),
            next_id: self.next_id,
        };
        let Ok(text) = serde_json::to_string(&stored) else {
            return;
        };
        let _lock = HistoryLock::acquire(&self.history_path);
        let temp = self
            .history_path
            .with_extension(format!("tmp{}", std::process::id()));
        if fs::write(&temp, &text).is_ok() {
            if fs::rename(&temp, &self.history_path).is_err() {
                // Windows rename cannot replace an existing file; fall back to direct write.
                let _ = fs::remove_file(&temp);
                let _ = fs::write(&self.history_path, &text);
            }
        } else {
            let _ = fs::write(&self.history_path, &text);
        }
    }

    fn read_stored(&self) -> Option<StoredHistory> {
        let _lock = HistoryLock::acquire(&self.history_path);
        let text = fs::read_to_string(&self.history_path).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn trim_messages(&mut self) {
        let current = self.current_mut();
        if current.messages.len() > MAX_STORED_MESSAGES {
            let drop = current.messages.len() - MAX_STORED_MESSAGES;
            current.messages.drain(0..drop);
        }
    }

    fn prune_conversations(&mut self) {
        if self.conversations.len() > MAX_CONVERSATIONS {
            self.conversations.truncate(MAX_CONVERSATIONS);
        }
        self.active = self.active.min(self.conversations.len().saturating_sub(1));
    }
}

/// Rough token estimate: 4 chars per token rounded up, at least 1 for non-empty text.
pub fn estimate_tokens(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.chars().count().div_ceil(4).max(1)
}

/// Trims the oldest non-system history groups until the estimated token count fits
/// `max_tokens`. All system messages (including compaction summaries) and the last user
/// message with everything after it are always kept; assistant tool-call messages stay
/// grouped with their tool results, and orphan tool messages before the protected suffix
/// are skipped.
pub fn trim_messages_to_budget(messages: &mut Vec<ChatMessage>, max_tokens: usize) {
    if messages.is_empty() {
        return;
    }
    let mut remaining: usize = messages
        .iter()
        .map(|msg| estimate_tokens(&msg.content))
        .sum();
    if remaining <= max_tokens {
        return;
    }

    // Protect the last user message and following messages; otherwise the last assistant.
    let protected_start = messages
        .iter()
        .rposition(|msg| msg.role == "user")
        .or_else(|| messages.iter().rposition(|msg| msg.role == "assistant"))
        .unwrap_or(messages.len());

    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut orphan_tools: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < protected_start {
        let msg = &messages[i];
        if msg.role == "system" {
            i += 1;
            continue;
        }
        if msg.role == "tool" {
            orphan_tools.push(i);
            i += 1;
            continue;
        }
        if msg.role == "assistant" && !msg.tool_calls.is_empty() {
            let ids: Vec<&str> = msg.tool_calls.iter().map(|call| call.id.as_str()).collect();
            let mut group = vec![i];
            let mut j = i + 1;
            while j < protected_start && messages[j].role == "tool" {
                let attached = messages[j]
                    .tool_call_id
                    .as_deref()
                    .is_some_and(|id| ids.contains(&id));
                if attached {
                    group.push(j);
                } else {
                    orphan_tools.push(j);
                }
                j += 1;
            }
            groups.push(group);
            i = j;
            continue;
        }
        groups.push(vec![i]);
        i += 1;
    }

    let mut dropped = vec![false; messages.len()];
    for &idx in &orphan_tools {
        dropped[idx] = true;
        remaining = remaining.saturating_sub(estimate_tokens(&messages[idx].content));
    }
    for group in &groups {
        if remaining <= max_tokens {
            break;
        }
        for &idx in group {
            dropped[idx] = true;
            remaining = remaining.saturating_sub(estimate_tokens(&messages[idx].content));
        }
    }
    if dropped.iter().any(|value| *value) {
        let mut idx = 0;
        messages.retain(|_| {
            let keep = !dropped[idx];
            idx += 1;
            keep
        });
    }
}

/// Drops tool calls without a matching tool result and orphan tool results, so an
/// interrupted agent turn (Stop / error mid-loop) never breaks the next model request.
fn sanitize_tool_history(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::with_capacity(messages.len());
    let mut i = 0;
    while i < messages.len() {
        let msg = &messages[i];
        if msg.role == "assistant" && !msg.tool_calls.is_empty() {
            let mut j = i + 1;
            let mut resolved: Vec<String> = Vec::new();
            while j < messages.len() && messages[j].role == "tool" {
                if let Some(id) = &messages[j].tool_call_id {
                    if msg.tool_calls.iter().any(|c| &c.id == id) && !resolved.contains(id) {
                        resolved.push(id.clone());
                    }
                }
                j += 1;
            }
            let kept_calls: Vec<ToolCall> = msg
                .tool_calls
                .iter()
                .filter(|c| resolved.contains(&c.id))
                .cloned()
                .collect();
            if !kept_calls.is_empty() {
                out.push(ChatMessage::assistant_tool_calls(
                    msg.content.clone(),
                    kept_calls,
                ));
                let mut emitted: Vec<String> = Vec::new();
                for tool in &messages[i + 1..j] {
                    let Some(id) = &tool.tool_call_id else {
                        continue;
                    };
                    if resolved.contains(id) && !emitted.contains(id) {
                        emitted.push(id.clone());
                        out.push(tool.clone());
                    }
                }
            } else if !msg.content.trim().is_empty() {
                out.push(ChatMessage::new("assistant", msg.content.clone()));
            }
            i = j;
            continue;
        }
        if msg.role == "tool" {
            i += 1;
            continue;
        }
        out.push(msg.clone());
        i += 1;
    }
    out
}

fn default_history_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("WINC_COMPLETE_CHAT_HISTORY").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("winc-complete").join("chat-history.json")
}

/// Path of the persisted open-tab layout (ordered tabs, active tab, per-tab Chat/Agent mode).
/// Derived from the chat history path so test/isolated history paths stay isolated too.
pub fn tabs_state_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("WINC_COMPLETE_TABS_STATE").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    default_history_path().with_extension("tabs.json")
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn short_title(text: &str) -> String {
    let clean: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= 24 {
        return clean;
    }
    let mut out: String = clean.chars().take(23).collect();
    out.push('…');
    out
}

fn is_title_punctuation(ch: char) -> bool {
    ch.is_ascii_punctuation()
        || matches!(
            ch,
            '，' | '。'
                | '！'
                | '？'
                | '；'
                | '：'
                | '、'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '…'
                | '—'
                | '～'
                | '·'
        )
}

/// Builds a clean local title from raw user text, stripping slash commands and @mentions.
pub fn title_from_user_text(text: &str) -> String {
    let mut rest = text.trim();
    loop {
        let before = rest;
        if let Some(after_slash) = rest.strip_prefix('/') {
            let len = after_slash
                .find(char::is_whitespace)
                .unwrap_or(after_slash.len());
            let cmd = &after_slash[..len];
            if !cmd.is_empty()
                && cmd
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                rest = after_slash[len..].trim_start();
            }
        }
        if rest == before {
            break;
        }
    }
    let clean: String = rest
        .split_whitespace()
        .filter(|token| !(token.starts_with('@') && token.len() > 1))
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_whitespace() || is_title_punctuation(c))
        .to_owned();
    if clean.is_empty() {
        return "New chat".to_owned();
    }
    clip_chars(&clean, 48)
}

#[cfg(test)]
pub fn expand_slash_command(input: &str) -> String {
    crate::chat::commands::expand_slash_command(input, &[])
}

/// Case-insensitive match of a conversation title or any message content against `query`.
/// Builds a short local summary from compacted messages (user requests and tools used).
fn summarize_messages(messages: &[ChatMessage]) -> String {
    let mut user_lines: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    for message in messages {
        match message.role.as_str() {
            "user" => {
                let line = message
                    .content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !line.is_empty() {
                    let clipped = clip_chars(&line, 140);
                    if user_lines.last() != Some(&clipped) {
                        user_lines.push(clipped);
                    }
                }
            }
            "assistant" => {
                for call in &message.tool_calls {
                    if !tools.contains(&call.name) {
                        tools.push(call.name.clone());
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    if !user_lines.is_empty() {
        let show_from = user_lines.len().saturating_sub(12);
        out.push_str("Earlier user requests:\n");
        if show_from > 0 {
            out.push_str(&format!("- ({} earlier requests omitted)\n", show_from));
        }
        for line in &user_lines[show_from..] {
            out.push_str(&format!("- {line}\n"));
        }
    }
    if !tools.is_empty() {
        out.push_str(&format!("Tools used earlier: {}\n", tools.join(", ")));
    }
    if out.trim().is_empty() {
        out.push_str("(Earlier messages omitted)\n");
    }
    out.trim_end().to_owned()
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn clip_summary(summary: &str, max_chars: usize) -> String {
    if summary.chars().count() <= max_chars {
        return summary.to_owned();
    }
    let mut out: String = summary.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub fn conversation_matches_query(conv: &Conversation, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    conv.title.to_lowercase().contains(&query)
        || conv
            .messages
            .iter()
            .any(|message| message.content.to_lowercase().contains(&query))
}

fn build_user_content(instruction: &str, context: &[ContextItem]) -> String {
    if context.is_empty() {
        return instruction.to_owned();
    }
    let mut out = String::new();
    for item in context {
        let code: String = item.code.chars().take(MAX_CONTEXT_CHARS).collect();
        out.push_str("<code label=\"");
        out.push_str(&escape_attr(&item.label));
        out.push_str("\">\n");
        out.push_str(&code);
        out.push_str("\n</code>\n");
    }
    out.push('\n');
    out.push_str(instruction);
    out
}

fn escape_attr(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

/// Extracts the first fenced code block's body from markdown, or `None` when absent.
pub fn extract_first_code_block(markdown: &str) -> Option<String> {
    let start = markdown.find("```")?;
    let after_open = &markdown[start + 3..];
    // Strip the optional info string on the first line.
    let body = match after_open.find('\n') {
        Some(nl) => &after_open[nl + 1..],
        None => "",
    };
    let end = body.find("\n```").or_else(|| body.find("```"))?;
    let code = body[..end].trim_end_matches(['\r', '\n']);
    if code.trim().is_empty() {
        None
    } else {
        Some(code.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_session(name: &str) -> (PathBuf, ChatSession) {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_chat_{name}_{}.json",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        (path.clone(), ChatSession::load(path))
    }

    #[test]
    fn slash_commands_and_context_injection() {
        let text = expand_slash_command("/fix extra detail");
        assert!(text.contains("fix bugs"));
        assert!(text.contains("extra detail"));
        assert_eq!(expand_slash_command("hello"), "hello");

        let (path, mut session) = temp_session("slash");
        session.attach_context(ContextItem {
            label: "main.rs:1-3".into(),
            code: "fn f() {}".into(),
            target: None,
        });
        let (expanded, context) = session.prepare_user_turn("return a").unwrap();
        assert_eq!(expanded, "return a");
        // UI history has clean user text, model payload carries the code block.
        assert_eq!(
            session.current().messages.last().unwrap().content,
            "return a"
        );
        let model_msgs = session.build_model_messages(CHAT_SYSTEM_PROMPT, 20, &context, &expanded);
        let last = model_msgs.last().unwrap();
        assert!(last.content.contains("fn f() {}"));
        assert!(last.content.contains("return a"));
        assert_eq!(model_msgs[0].role, "system");
        assert!(session.attached.is_empty());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn streaming_and_persistence_roundtrip() {
        let (path, mut session) = temp_session("persist");
        session.prepare_user_turn("hello").unwrap();
        session.begin_stream();
        session.append_delta("partial ");
        session.append_delta("reply");
        session.finish_stream(Ok(String::new()));
        assert!(!session.streaming);
        assert_eq!(
            session.current().messages.last().unwrap().content,
            "partial reply"
        );

        let reloaded = ChatSession::load(path.clone());
        assert_eq!(reloaded.conversations.len(), 1);
        assert_eq!(reloaded.current().messages.len(), 2);
        assert_eq!(reloaded.current().title, "hello");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn stores_per_message_usage_without_sending_it_to_model() {
        let (path, mut session) = temp_session("usage");
        session.prepare_user_turn("hello").unwrap();
        session.begin_stream();
        session.append_delta("reply");
        session.finish_stream(Ok(String::new()));
        let usage = TokenUsage {
            prompt_tokens: 34,
            completion_tokens: 9,
            cache_hit_tokens: 16,
            cache_miss_tokens: 18,
        };
        session.set_last_usage(usage.clone());
        let msg = session.current().messages.last().unwrap();
        assert_eq!(msg.usage.as_ref(), Some(&usage));
        assert!(msg.to_wire().get("usage").is_none());

        let reloaded = ChatSession::load(path.clone());
        assert_eq!(
            reloaded.current().messages.last().unwrap().usage.as_ref(),
            Some(&usage)
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn serializes_tool_messages_for_wire() {
        let msg = ChatMessage::assistant_tool_calls(
            "",
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        );
        let wire = msg.to_wire();
        assert_eq!(wire["role"], "assistant");
        assert!(wire["content"].is_null());
        assert_eq!(wire["tool_calls"][0]["function"]["name"], "read_file");
        let tool = ChatMessage::tool_result("c1", "ok");
        let wire = tool.to_wire();
        assert_eq!(wire["role"], "tool");
        assert_eq!(wire["tool_call_id"], "c1");
    }

    #[test]
    fn repairs_incomplete_tool_call_history() {
        let (path, mut session) = temp_session("repair");
        session.prepare_user_turn("do it").unwrap();
        session.push_assistant_tool_calls(
            "working".to_owned(),
            vec![
                ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                },
                ToolCall {
                    id: "c2".into(),
                    name: "edit_file".into(),
                    arguments: "{}".into(),
                },
            ],
        );
        // Only the first call got a result before the turn was interrupted.
        session.push_tool_result("c1", "content");
        let msgs = session.build_model_messages("sys", 20, &[], "do it");
        let assistant = msgs
            .iter()
            .find(|m| m.role == "assistant" && !m.tool_calls.is_empty())
            .expect("assistant tool message kept");
        assert_eq!(assistant.tool_calls.len(), 1);
        assert_eq!(assistant.tool_calls[0].id, "c1");
        let wire =
            serde_json::to_string(&msgs.iter().map(|m| m.to_wire()).collect::<Vec<_>>()).unwrap();
        assert!(!wire.contains("c2"), "unresolved call leaked: {wire}");

        // An assistant message whose calls are all unresolved is dropped entirely.
        let (path2, mut session2) = temp_session("repair2");
        session2.prepare_user_turn("hi").unwrap();
        session2.push_assistant_tool_calls(
            String::new(),
            vec![ToolCall {
                id: "c9".into(),
                name: "run_command".into(),
                arguments: "{}".into(),
            }],
        );
        let msgs = session2.build_model_messages("sys", 20, &[], "hi");
        assert!(!msgs.iter().any(|m| !m.tool_calls.is_empty()));
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(path2);
    }

    #[test]
    fn pops_last_assistant_for_retry() {
        let (path, mut session) = temp_session("retry");
        session.prepare_user_turn("hello").unwrap();
        session.finish_stream(Ok("first reply".into()));
        assert_eq!(session.current().messages.len(), 2);
        let expanded = session.retry_from_assistant(1).unwrap();
        assert_eq!(expanded, "hello");
        assert_eq!(session.current().messages.len(), 1);
        // Nothing left to pop when the last message is the user turn.
        assert!(session.retry_from_assistant(0).is_none());

        // Tool-call messages are not treated as a plain reply.
        session.push_assistant_tool_calls(
            String::new(),
            vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        );
        assert!(session.retry_from_assistant(1).is_none());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn manages_conversations_and_message_editing() {
        let (path, mut session) = temp_session("manage");
        session.prepare_user_turn("first").unwrap();
        session.finish_stream(Ok("reply 1".into()));
        session.prepare_user_turn("second").unwrap();
        session.finish_stream(Ok("reply 2".into()));
        let second_id = session.current().id;
        session.new_conversation();
        session.prepare_user_turn("third").unwrap();
        let third_id = session.current().id;
        assert_eq!(session.conversations.len(), 2);

        session.rename_conversation(second_id, "Renamed chat");
        assert_eq!(
            session
                .conversations
                .iter()
                .find(|c| c.id == second_id)
                .unwrap()
                .title,
            "Renamed chat"
        );
        session.delete_conversation(third_id);
        assert_eq!(session.conversations.len(), 1);
        assert_eq!(session.current().id, second_id);

        // Editing a user message truncates everything from that turn onward.
        assert_eq!(session.edit_from_user(0), Some("first".to_owned()));
        assert_eq!(session.current().messages.len(), 0);
        assert!(session.edit_from_user(0).is_none());

        session.prepare_user_turn("fresh").unwrap();
        session.finish_stream(Ok("fresh reply".into()));
        assert_eq!(session.retry_from_assistant(1), Some("fresh".to_owned()));
        assert_eq!(session.current().messages.len(), 1);

        // Deleting the last remaining conversation clears its messages.
        session.delete_conversation(second_id);
        assert_eq!(session.conversations.len(), 1);
        assert!(session.current().messages.is_empty());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn extracts_code_blocks() {
        let md = "Here:\n```python\ndef f():\n    return 1\n```\nDone.";
        assert_eq!(
            extract_first_code_block(md).as_deref(),
            Some("def f():\n    return 1")
        );
        assert_eq!(extract_first_code_block("no code"), None);
        assert_eq!(extract_first_code_block("```\n\n```"), None);
    }

    #[test]
    fn session_title_update_respects_manual_rename() {
        let (path, mut session) = temp_session("session_title");
        let id = session.current().id;
        assert!(session.set_session_title(id, "Agent named session"));
        assert_eq!(session.current().title, "Agent named session");
        session.rename_conversation(id, "My manual title");
        assert!(!session.set_session_title(id, "Agent renamed again"));
        assert!(!session.set_generated_title(id, "My manual title", "Generated title"));
        assert_eq!(session.current().title, "My manual title");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn conversation_search_matches_title_and_messages() {
        let (path, mut session) = temp_session("search");
        session.prepare_user_turn("Deploy pipeline").unwrap();
        session.finish_stream(Ok("Use the cargo cache".into()));
        let conv = session.current().clone();
        assert!(conversation_matches_query(&conv, ""));
        assert!(conversation_matches_query(&conv, "deploy"));
        assert!(conversation_matches_query(&conv, "CARGO"));
        assert!(!conversation_matches_query(&conv, "missing"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn compacts_older_turns_into_summary_and_injects_it() {
        let (path, mut session) = temp_session("compact");
        for index in 1..=3 {
            session
                .prepare_user_turn(&format!("question {index}"))
                .unwrap();
            session.finish_stream(Ok(format!("answer {index}")));
        }
        assert_eq!(session.current().messages.len(), 6);
        // Keeping the last 2 user turns summarizes the first turn.
        let (summarized, kept) = session.compact_current(2).unwrap();
        assert_eq!((summarized, kept), (2, 4));
        let conv = session.current();
        assert!(conv.messages.iter().all(|m| m.content != "question 1"));
        let summary = conv.summary.as_deref().unwrap();
        assert!(summary.contains("question 1"), "{summary}");
        assert!(!summary.contains("question 2"), "{summary}");

        let (expanded, context) = session.prepare_user_turn("question 4").unwrap();
        let model = session.build_model_messages("system", 20, &context, &expanded);
        assert_eq!(model[0].role, "system");
        assert_eq!(model[1].role, "system");
        assert!(
            model[1]
                .content
                .contains("Summary of earlier conversation (compacted):"),
            "{}",
            model[1].content
        );
        assert!(model[1].content.contains("question 1"));
        // A third user turn (question 4 above) makes the oldest remaining turn summarizable.
        let (summarized_again, kept_again) = session.compact_current(2).unwrap();
        assert_eq!((summarized_again, kept_again), (2, 3));
        let summary = session.current().summary.as_deref().unwrap();
        assert!(
            summary.contains("question 1") && summary.contains("question 2"),
            "{summary}"
        );

        // Persisted summary survives reload.
        session.save();
        let reloaded = ChatSession::load(path.clone());
        assert!(reloaded.current().summary.is_some());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn auto_compaction_triggers_on_message_threshold() {
        let (path, mut session) = temp_session("autocompact");
        for index in 1..=22 {
            session.prepare_user_turn(&format!("turn {index}")).unwrap();
            session.finish_stream(Ok("ok".into()));
        }
        assert_eq!(session.current().messages.len(), 44);
        let (summarized, kept) = session.auto_compact_if_needed().unwrap();
        assert!(summarized >= 2, "summarized={summarized}");
        assert!(kept <= 8, "kept={kept}");
        assert!(session.current().summary.is_some());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn pins_branch_import_and_locked_saves() {
        let (path, mut session) = temp_session("pins");
        session.prepare_user_turn("first question").unwrap();
        session.finish_stream(Ok("first answer".into()));
        assert_eq!(session.toggle_pin_message(1), Some(true));
        assert_eq!(session.toggle_pin_message(1), Some(false));
        assert_eq!(session.toggle_pin_message(0), Some(true));
        let first_id = session.current().id;
        assert_eq!(session.toggle_pin_conversation(first_id), Some(true));
        let reloaded = ChatSession::load(path.clone());
        assert!(reloaded.current().messages[0].pinned);
        assert!(reloaded.current().pinned);

        let branch_id = session.branch_from_message(1).unwrap();
        assert_eq!(session.current().id, branch_id);
        assert_eq!(session.current().messages.len(), 2);
        assert!(session.current().title.starts_with("Branch"));
        assert_eq!(session.conversations.len(), 2);

        let imported = json!({
            "conversations": [{
                "id": 77,
                "title": "Imported history",
                "messages": [
                    { "role": "user", "content": "from file" },
                    { "role": "assistant", "content": "imported answer" }
                ],
                "updated_at": 123
            }]
        })
        .to_string();
        let count = session.import_history_json(&imported).unwrap();
        assert_eq!(count, 1);
        assert!(session
            .conversations
            .iter()
            .any(|conv| conv.title == "Imported history"));
        assert_eq!(session.current().id, branch_id);
        assert!(session.import_history_json("not json").is_err());

        // Concurrent saves through the lock keep the history JSON valid and remove the lock.
        let save_path = path.clone();
        let handle = std::thread::spawn(move || {
            for index in 0..5 {
                let mut other = ChatSession::load(save_path.clone());
                other
                    .prepare_user_turn(&format!("thread question {index}"))
                    .unwrap();
                other.save();
            }
        });
        session.save();
        handle.join().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert!(parsed.get("conversations").is_some());
        let mut lock_name = path.as_os_str().to_owned();
        lock_name.push(".lock");
        assert!(!PathBuf::from(lock_name).exists());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn estimates_tokens_by_chars() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens(&"a".repeat(1000)), 250);
        assert_eq!(estimate_tokens("你好世界"), 1);
        assert_eq!(estimate_tokens("你好世界啊"), 2);
        assert_eq!(estimate_tokens("   "), 1);
    }

    #[test]
    fn trims_old_messages_but_keeps_system_and_last_turn() {
        let mut messages = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user", "u1"),
            ChatMessage::new("assistant", "a1"),
            ChatMessage::new("user", "u2"),
            ChatMessage::new("assistant", "a2"),
        ];
        // Under budget: untouched.
        let original = messages.clone();
        trim_messages_to_budget(&mut messages, 10);
        assert_eq!(messages, original);

        // Drops the oldest single message first.
        trim_messages_to_budget(&mut messages, 4);
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["sys", "a1", "u2", "a2"]);

        // Tiny budget still keeps system messages and the last user/assistant exchange.
        trim_messages_to_budget(&mut messages, 0);
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["sys", "u2", "a2"]);

        // Multiple system messages (including compaction summaries) are always kept.
        let mut with_summary = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new(
                "system",
                "Summary of earlier conversation (compacted):\nold",
            ),
            ChatMessage::new("user", "x".repeat(400)),
            ChatMessage::new("user", "last"),
        ];
        trim_messages_to_budget(&mut with_summary, 1);
        let roles: Vec<&str> = with_summary.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["system", "system", "user"]);
        assert_eq!(with_summary.last().unwrap().content, "last");
        assert_eq!(
            with_summary[1].content,
            "Summary of earlier conversation (compacted):\nold"
        );
    }

    #[test]
    fn trim_keeps_tool_call_groups_together_and_skips_orphans() {
        let call = ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        };
        let mut messages = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user", "u1"),
            ChatMessage::assistant_tool_calls(String::new(), vec![call]),
            ChatMessage::tool_result("c1", "result"),
            ChatMessage::new("user", "u2"),
            ChatMessage::new("assistant", "a2"),
        ];
        // Budget 5 drops u1 but keeps the whole tool-call group.
        trim_messages_to_budget(&mut messages, 5);
        let roles: Vec<&str> = messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(
            roles,
            vec!["system", "assistant", "tool", "user", "assistant"]
        );
        // Budget 3 drops u1 then the whole assistant+tool group, never one half.
        let mut messages = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user", "u1"),
            ChatMessage::assistant_tool_calls(
                String::new(),
                vec![ToolCall {
                    id: "c1".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            ),
            ChatMessage::tool_result("c1", "result"),
            ChatMessage::new("user", "u2"),
            ChatMessage::new("assistant", "a2"),
        ];
        trim_messages_to_budget(&mut messages, 3);
        let roles: Vec<&str> = messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, vec!["system", "user", "assistant"]);
        assert_eq!(messages[1].content, "u2");
        assert_eq!(messages[2].content, "a2");

        // Orphan tool results before the last user message are dropped.
        let mut messages = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::tool_result("missing", "orphan"),
            ChatMessage::new("user", "u1"),
            ChatMessage::new("assistant", "a1"),
            ChatMessage::new("user", "u2"),
            ChatMessage::new("assistant", "a2"),
        ];
        trim_messages_to_budget(&mut messages, 4);
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["sys", "a1", "u2", "a2"]);
        assert!(messages.iter().all(|m| m.role != "tool"));
    }

    #[test]
    fn trim_protects_last_assistant_when_no_user_message() {
        let mut messages = vec![
            ChatMessage::new("system", "sys"),
            ChatMessage::new("user-role-less", "a0"),
            ChatMessage::new("assistant", "last"),
        ];
        trim_messages_to_budget(&mut messages, 0);
        let contents: Vec<&str> = messages.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["sys", "last"]);
    }

    #[test]
    fn title_from_user_text_cleans_slash_mentions_and_punctuation() {
        assert_eq!(title_from_user_text("/explain  this   code"), "this code");
        assert_eq!(
            title_from_user_text("@src/main.rs fix the bug"),
            "fix the bug"
        );
        assert_eq!(
            title_from_user_text("check @src/main.rs:12 please"),
            "check please"
        );
        assert_eq!(
            title_from_user_text("/fix @file.rs:12  修复登录页面！"),
            "修复登录页面"
        );
        assert_eq!(
            title_from_user_text("  --- hello world ...  "),
            "hello world"
        );
        assert_eq!(title_from_user_text("plain   text"), "plain text");
        assert_eq!(title_from_user_text("/explain"), "New chat");
        assert_eq!(title_from_user_text("   "), "New chat");

        let long = "中".repeat(60);
        let title = title_from_user_text(&long);
        assert_eq!(title.chars().count(), 48);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn first_user_message_uses_clean_title() {
        let (path, mut session) = temp_session("title-helper");
        session
            .prepare_user_turn("@src/main.rs 解释这个函数")
            .unwrap();
        assert_eq!(session.current().title, "解释这个函数");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn conversation_persists_per_agent_choice_overrides() {
        let (path, mut session) = temp_session("agent-choice");
        session.set_current_agent_choice(Some("acp".into()), Some("pi".into()));
        let reloaded = ChatSession::load(path.clone());
        assert_eq!(reloaded.current().agent_backend.as_deref(), Some("acp"));
        assert_eq!(reloaded.current().acp_agent.as_deref(), Some("pi"));
        let _ = fs::remove_file(path);
    }
}
