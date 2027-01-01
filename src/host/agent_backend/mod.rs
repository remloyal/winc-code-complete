//! Unified session orchestration facade for the built-in and ACP backends.
//!
//! Backend drivers are stateless adapters: all conversation/turn state stays in `TabState` and
//! `ChatSession`, while shared orchestration (tabs, page rendering, approvals, cleanup) remains
//! on `Engine`. This keeps backend branching out of turn/action call sites and provides the seam
//! for delegated ACP tasks and the rig engine.

mod acp;
mod builtin;
mod delegation;
mod routing;

pub(in crate::host) use delegation::cleanup_delegated_tab_state;

use super::Engine;
use serde_json::{json, Value};

/// Builds the ACP prompt blocks (context resources, expanded text, images) shared by the main
/// ACP backend and routed delegated turns.
pub(super) fn acp_prompt_blocks(
    engine: &Engine,
    expanded: &str,
    context: &[crate::chat::session::ContextItem],
) -> Vec<Value> {
    let mut blocks: Vec<Value> = context
        .iter()
        .map(|item| {
            crate::acp::context_resource_block(
                &item.label,
                &item.code,
                engine.workspace_root.as_deref(),
            )
        })
        .collect();
    if !expanded.trim().is_empty() {
        blocks.push(json!({ "type": "text", "text": expanded.to_owned() }));
    }
    if let Some(last_user) = engine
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
    blocks
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::host) struct BackendCaps {
    /// Follow-up messages can be queued while a turn is streaming.
    pub can_queue: bool,
    /// The backend owns an external child process.
    pub owns_process: bool,
    /// Sessions can be listed/loaded/resumed/forked.
    pub supports_sessions: bool,
    /// Model tool schemas/loop can run on this backend's session.
    pub supports_tools: bool,
    /// Prompts are sent as raw ACP prompt blocks (skip built-in model/tool pre-checks).
    pub raw_prompt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::host) enum ApprovalAction {
    AllowOnce,
    AllowAlways,
    Deny,
}

pub(in crate::host) trait BackendDriver {
    fn caps(&self) -> BackendCaps;
    fn start_turn(&self, engine: &mut Engine, seq: u64);
    fn cancel(&self, engine: &mut Engine);
    fn can_queue(&self, engine: &Engine) -> bool;
    fn enqueue_followup(&self, engine: &mut Engine);
    fn after_turn(&self, engine: &mut Engine, cancelled: bool);
    fn answer_approval(&self, engine: &mut Engine, action: ApprovalAction) -> bool;
}

/// Resolves the active driver. Chat mode is always served by the built-in model path even when
/// the persisted Agent backend is ACP.
pub(in crate::host) fn active_driver(engine: &Engine) -> Box<dyn BackendDriver> {
    if engine.chat.agent_mode && engine.active_acp_backend() {
        Box::new(acp::AcpDriver)
    } else {
        Box::new(builtin::BuiltinDriver)
    }
}

fn turn_was_active(engine: &Engine) -> bool {
    engine.chat.agent_turn_active
        || engine.chat.pending_approval.is_some()
        || engine.chat.session.streaming
}

/// Shared tail for cancelling the active turn after backend-specific work is done.
fn stop_stream_tail(engine: &mut Engine, was_active: bool) {
    engine.cancel_delegated_acp_tasks();
    engine.chat.clear_turn_state();
    engine.chat.acp_prompt_blocks = None;
    engine.chat.acp_auth_retry = None;
    engine.chat.acp_pending_prompt = None;
    let stopped = engine.chat.session.stop_stream();
    if stopped || was_active {
        engine.chat.stream_seq = engine.chat.stream_seq.wrapping_add(1);
        if was_active {
            engine.chat.session.notice = Some(match engine.locale {
                crate::i18n::UiLocale::En => "Stopped.".to_owned(),
                crate::i18n::UiLocale::Zh => "已停止。".to_owned(),
            });
        }
        engine.render_chat_full();
    }
}

impl Engine {
    /// Unified approval-answer entry point used by the page actions.
    pub(in crate::host) fn answer_approval_action(&mut self, action: ApprovalAction) -> bool {
        active_driver(self).answer_approval(self, action)
    }

    /// Unified stop/cancel entry point for the active turn.
    pub(in crate::host) fn cancel_active_turn(&mut self) {
        active_driver(self).cancel(self);
    }
}
