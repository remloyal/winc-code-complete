//! Active turn dispatch for the rig-agent (Chat/default Agent) and external ACP backends.
//!
//! All conversation/turn state stays in `TabState` and `ChatSession`, while shared orchestration
//! (tabs, page rendering, approvals, cleanup) remains on `Engine`.

mod acp;
mod delegation;
mod rig;
mod routing;

pub(in crate::host) use delegation::cleanup_delegated_tab_state;
pub(in crate::host) use rig::{run_rig_turn, tool_defs_from_schemas as rig_tool_defs, RigTurnInput};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::host) enum ApprovalAction {
    AllowOnce,
    AllowAlways,
    Deny,
}

/// Whether the current tab is running Agent mode through an external ACP agent.
pub(in crate::host) fn acp_backend_active(engine: &Engine) -> bool {
    engine.chat.work_mode.is_agent() && engine.active_acp_backend()
}

/// Starts a prepared turn through the active backend.
pub(in crate::host) fn start_active_turn(engine: &mut Engine, seq: u64) {
    if acp_backend_active(engine) {
        acp::start_turn(engine, seq);
    } else {
        rig::start_turn(engine, seq);
    }
}

/// Cancels the active turn through the active backend.
pub(in crate::host) fn cancel_active_turn(engine: &mut Engine) {
    if acp_backend_active(engine) {
        acp::cancel(engine);
    } else {
        rig::cancel(engine);
    }
}

fn turn_was_active(engine: &Engine) -> bool {
    engine.chat.agent_turn_active
        || engine.chat.pending_approval.is_some()
        || engine.chat.session.streaming
}

/// Shared tail for cancelling the active turn after backend-specific work is done.
fn stop_stream_tail(engine: &mut Engine, was_active: bool) {
    engine.cancel_default_subagent_tasks();
    engine.cancel_delegated_acp_tasks();
    engine.chat.clear_turn_state();
    if was_active {
        let _ = engine.chat.session.take_pending_plan_review();
    }
    engine.chat.acp_prompt_blocks = None;
    engine.chat.acp_auth_retry = None;
    engine.chat.acp_pending_prompt = None;
    let stopped = engine.chat.session.stop_stream();
    if stopped || was_active {
        engine.chat.stream_seq = engine.chat.stream_seq.wrapping_add(1);
        if was_active {
            if engine.chat.work_mode.is_goal() && engine.pause_active_goal() {
                engine.chat.session.notice = Some(match engine.locale {
                    crate::i18n::UiLocale::En => "Stopped — goal paused.".to_owned(),
                    crate::i18n::UiLocale::Zh => "已停止 — 目标已暂停。".to_owned(),
                });
            } else {
                engine.chat.session.notice = Some(match engine.locale {
                    crate::i18n::UiLocale::En => "Stopped.".to_owned(),
                    crate::i18n::UiLocale::Zh => "已停止。".to_owned(),
                });
            }
        }
        engine.render_chat_full();
    }
}

impl Engine {
    /// Unified approval-answer entry point used by the page actions: delegated ACP permissions
    /// first, then the tool approval card.
    pub(in crate::host) fn answer_approval_action(&mut self, action: ApprovalAction) -> bool {
        if !self.chat.acp_permissions.is_empty() {
            let decision = match action {
                ApprovalAction::AllowOnce => crate::acp::PermissionDecision::AllowOnce,
                ApprovalAction::AllowAlways => crate::acp::PermissionDecision::AllowAlways,
                ApprovalAction::Deny => crate::acp::PermissionDecision::Deny,
            };
            self.answer_acp_permission(decision);
            return true;
        }
        self.answer_tool_approval(action)
    }

    /// Unified stop/cancel entry point for the active turn.
    pub(in crate::host) fn cancel_active_turn(&mut self) {
        cancel_active_turn(self);
    }
}
