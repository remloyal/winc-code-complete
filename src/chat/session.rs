//! Chat session model: conversations, attached code context, slash commands,
//! model message assembly and local JSON persistence.

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::rpc::Position;

const MAX_CONVERSATIONS: usize = 20;
const MAX_STORED_MESSAGES: usize = 60;
const HISTORY_SENT_TURNS: usize = 20;
const MAX_CONTEXT_CHARS: usize = 12_000;
pub const CHAT_SYSTEM_PROMPT: &str =
    "You are a helpful coding assistant inside the Winc editor. Answer concisely. \
     When returning code that should replace or insert code, put it in a fenced code block \
     with language tag (for example ```rust). Do not wrap the whole answer in backticks.";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: content.into(),
        }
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredHistory {
    conversations: Vec<Conversation>,
    active: usize,
    next_id: u64,
}

pub struct ChatSession {
    pub conversations: Vec<Conversation>,
    pub active: usize,
    next_id: u64,
    pub draft: String,
    pub attached: Vec<ContextItem>,
    pub streaming: bool,
    pub stream_buf: String,
    pub last_error: Option<String>,
    pub notice: Option<String>,
    history_path: PathBuf,
}

impl Default for ChatSession {
    fn default() -> Self {
        Self::load(default_history_path())
    }
}

impl ChatSession {
    pub fn load(history_path: PathBuf) -> Self {
        let mut session = Self {
            conversations: Vec::new(),
            active: 0,
            next_id: 1,
            draft: String::new(),
            attached: Vec::new(),
            streaming: false,
            stream_buf: String::new(),
            last_error: None,
            notice: None,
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
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.save();
    }

    pub fn switch_conversation(&mut self, conversation_id: u64) {
        if self.streaming {
            return;
        }
        if let Some(idx) = self
            .conversations
            .iter()
            .position(|c| c.id == conversation_id)
        {
            self.active = idx;
            self.attached.clear();
            self.last_error = None;
            self.notice = None;
            self.save();
        }
    }

    pub fn clear_current(&mut self) {
        if self.streaming {
            return;
        }
        self.current_mut().messages.clear();
        self.attached.clear();
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.save();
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

    /// Appends the user turn (expanding a slash command) and prepares the model messages.
    /// Returns `(model_messages, clean_user_text)`; caller should clear `attached` on success.
    pub fn begin_user_turn(&mut self, input: &str) -> Option<(Vec<ChatMessage>, String)> {
        let raw = input.trim();
        if raw.is_empty() || self.streaming {
            return None;
        }
        let expanded = expand_slash_command(raw);
        let context = std::mem::take(&mut self.attached);
        let model_content = build_user_content(&expanded, &context);

        self.current_mut()
            .messages
            .push(ChatMessage::new("user", expanded.clone()));
        if self.current().messages.len() == 1 {
            self.current_mut().title = short_title(&expanded);
        }
        self.current_mut().updated_at = unix_millis();

        let history = &self.current().messages;
        let start = history.len().saturating_sub(HISTORY_SENT_TURNS);
        let mut model_messages = Vec::with_capacity(HISTORY_SENT_TURNS + 1);
        model_messages.push(ChatMessage::new("system", CHAT_SYSTEM_PROMPT));
        for m in &history[start..] {
            if m.role != "user" && m.role != "assistant" {
                continue;
            }
            model_messages.push(m.clone());
        }
        // Embed context into the last user message sent to the model (display stays clean).
        let has_attached_blocks = model_content.len() > expanded.len();
        if has_attached_blocks {
            if let Some(last) = model_messages.last_mut() {
                if last.role == "user" {
                    last.content = model_content;
                }
            }
        }
        self.draft.clear();
        self.last_error = None;
        self.notice = None;
        self.trim_messages();
        self.save();
        Some((model_messages, expanded))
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
        if let Ok(text) = serde_json::to_string(&stored) {
            let _ = fs::write(&self.history_path, text);
        }
    }

    fn read_stored(&self) -> Option<StoredHistory> {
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

pub fn expand_slash_command(input: &str) -> String {
    let (cmd, rest) = match input.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim()),
        None => (input, ""),
    };
    let instruction = match cmd.to_ascii_lowercase().as_str() {
        "/explain" => "Explain this code clearly and concisely. Point out key behavior and edge cases.",
        "/fix" => "Find and fix bugs in this code. Reply with the corrected code in a fenced code block and a one-line summary.",
        "/test" => "Write focused unit tests for this code. Put the tests in fenced code blocks and keep explanations brief.",
        "/doc" | "/docs" => "Add concise doc comments to this code. Return the updated code in a fenced code block.",
        "/refactor" => "Refactor this code for clarity without changing behavior. Return the code in a fenced code block.",
        _ => return input.to_owned(),
    };
    if rest.is_empty() {
        instruction.to_owned()
    } else {
        format!("{instruction}\n\n{rest}")
    }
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
        let (model_msgs, clean) = session.begin_user_turn("return a").unwrap();
        assert_eq!(clean, "return a");
        // UI history has clean user text, model payload carries the code block.
        assert_eq!(
            session.current().messages.last().unwrap().content,
            "return a"
        );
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
        session.begin_user_turn("hello").unwrap();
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
    fn extracts_code_blocks() {
        let md = "Here:\n```python\ndef f():\n    return 1\n```\nDone.";
        assert_eq!(
            extract_first_code_block(md).as_deref(),
            Some("def f():\n    return 1")
        );
        assert_eq!(extract_first_code_block("no code"), None);
        assert_eq!(extract_first_code_block("```\n\n```"), None);
    }
}
