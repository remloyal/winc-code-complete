use std::fs;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::*;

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
            slash_selected: 0,
            slash_closed: false,
            slash_keys_declared: false,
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
        let mut stored: StoredHistory = serde_json::from_str(&text).ok()?;
        for conv in &mut stored.conversations {
            conv.normalize_backend_fields();
        }
        Some(stored)
    }

    pub(super) fn trim_messages(&mut self) {
        let current = self.current_mut();
        super::turn::trim_stored_messages(&mut current.messages, MAX_STORED_MESSAGES);
    }

    pub(super) fn prune_conversations(&mut self) {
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

/// Path of the persisted open-tab layout (ordered tabs, active tab, per-tab Chat/Agent mode).
/// Derived from the chat history path so test/isolated history paths stay isolated too.
pub fn tabs_state_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("WINC_COMPLETE_TABS_STATE").filter(|s| !s.is_empty()) {
        return PathBuf::from(custom);
    }
    default_history_path().with_extension("tabs.json")
}

pub(super) fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

