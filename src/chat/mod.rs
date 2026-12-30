//! Continue-style Chat panel: model streaming, context attach, slash commands,
//! code apply and session history.

pub mod llm;
pub mod page;
pub mod session;

use std::collections::HashMap;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio::time::Instant;

use session::{ApplyTarget, ChatSession};

#[derive(Debug)]
pub enum ChatEditorPurpose {
    Attach,
    Apply { code: String },
}

pub struct ChatRuntime {
    pub session: ChatSession,
    pub open: bool,
    pub dirty_full: bool,
    pub dirty_stream: bool,
    pub flush_at: Option<Instant>,
    pub stream_seq: u64,
    pub next_seq: u64,
    pub history_mode: bool,
    pub last_action: Option<(String, Instant)>,
    pub apply_targets: HashMap<(u64, usize), ApplyTarget>,
    pub pending_apply_target: Option<ApplyTarget>,
    pub task: Option<JoinHandle<()>>,
}

impl Default for ChatRuntime {
    fn default() -> Self {
        Self {
            session: ChatSession::default(),
            open: false,
            dirty_full: false,
            dirty_stream: false,
            flush_at: None,
            stream_seq: 0,
            next_seq: 1,
            history_mode: false,
            last_action: None,
            apply_targets: HashMap::new(),
            pending_apply_target: None,
            task: None,
        }
    }
}

pub const CHAT_FLUSH_INTERVAL: Duration = Duration::from_millis(70);
