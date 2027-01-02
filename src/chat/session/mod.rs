//! Chat session model: conversations, attached code context, slash commands,
//! model message assembly and local JSON persistence.

mod compact;
mod context;
mod history;
mod persistence;
mod turn;
mod types;

#[cfg(test)]
mod tests;

pub use history::{conversation_matches_query, title_from_user_text};
pub use persistence::tabs_state_path;
#[allow(unused_imports)]
pub use turn::{estimate_tokens, extract_first_code_block, trim_messages_to_budget};
#[cfg(test)]
pub use turn::expand_slash_command;
pub use types::{
    ApplyTarget, ChatMessage, Conversation, ContextItem, GoalPhase, GoalState, SessionUiState,
    ToolCall, CHAT_SYSTEM_PROMPT, DEFAULT_GOAL_MAX_ROUNDS,
};

use std::path::PathBuf;

use crate::autocomplete::generate::TokenUsage;
use crate::chat::image::ImageAttachment;

const MAX_CONVERSATIONS: usize = 20;
const MAX_STORED_MESSAGES: usize = 200;
const MAX_CONTEXT_CHARS: usize = 12_000;
const MAX_SUMMARY_CHARS: usize = 2000;
const AUTO_COMPACT_MESSAGES: usize = 40;
const AUTO_COMPACT_CHARS: usize = 80_000;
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
    /// Highlighted slash-palette entry for keyboard navigation (not persisted).
    pub slash_selected: usize,
    /// True after Escape closed the slash palette until the draft changes again.
    pub slash_closed: bool,
    /// Whether the last rendered composer input declared slash navigation keys.
    pub slash_keys_declared: bool,
    history_path: PathBuf,
}

