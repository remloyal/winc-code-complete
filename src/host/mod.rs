//! Winc code-plugin protocol host and autocomplete state machine.
//!
//! Dispatches `winc/*` notifications and response messages, tracks open documents, the
//! caret, settings/secrets, schedules debounced FIM requests, and drives ghost text.

mod acp_panel;
mod agent_backend;
pub mod chat_panel;
pub mod documents;
pub mod editor;
pub mod format;
pub mod ghost;
pub mod path_links;
pub mod status;
mod engine;

pub use engine::Engine;

#[allow(unused_imports)]
pub(in crate::host) use engine::{
    API_KEY_POLL_INTERVAL, API_KEY_POLL_MAX_TICKS, API_KEY_RECHECK_COOLDOWN, Capabilities,
    DEFAULT_MAX_GHOST_BYTES, DEFAULT_MAX_GHOST_LINES, MIN_GHOST_PROTOCOL_REVISION, PENDING_RPC_TTL,
    PendingRpcEntry, PendingRpcRequest, PendingTrigger, TRANSIENT_ERROR_COOLDOWN,
};
#[allow(unused_imports)]
pub(super) use engine::{
    AgentLspKind, BackgroundTerminalAction, ChatChooseFilePurpose, OpenTab, StagedPatchWrite,
};
