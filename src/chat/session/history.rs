use serde_json::Value;

use super::persistence::unix_millis;
use super::*;

impl ChatSession {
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
                delegated_tasks: Vec::new(),
                subagent_tasks: Vec::new(),
                subagent_sessions: Vec::new(),
                goal: None,
                pending_plan_review: None,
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
        conv.pending_plan_review = None;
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
                delegated_tasks: Vec::new(),
                subagent_tasks: Vec::new(),
                subagent_sessions: Vec::new(),
                goal: None,
                pending_plan_review: None,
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
            conv.normalize_backend_fields();
            super::turn::trim_stored_messages(&mut conv.messages, MAX_STORED_MESSAGES);
            conv.id = self.next_id;
            self.next_id += 1;
            conv.pinned = false;
            conv.acp_session_id = None;
            conv.delegated_tasks.clear();
            conv.subagent_tasks.clear();
            conv.subagent_sessions.clear();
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

pub(super) fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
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

