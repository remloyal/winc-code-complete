use super::*;
use serde_json::json;
use tokio::time::{Duration, Instant};

use crate::log_debug;

/// External ACP backend: a long-lived agent process per tab with protocol updates and permissions.
pub(super) struct AcpDriver;

impl BackendDriver for AcpDriver {
    fn caps(&self) -> BackendCaps {
        BackendCaps {
            can_queue: true,
            owns_process: true,
            supports_sessions: true,
            supports_tools: true,
            raw_prompt: true,
        }
    }

    fn start_turn(&self, engine: &mut Engine, seq: u64) {
        let mut blocks: Vec<serde_json::Value> = engine
            .chat
            .turn_context
            .iter()
            .map(|item| {
                crate::acp::context_resource_block(
                    &item.label,
                    &item.code,
                    engine.workspace_root.as_deref(),
                )
            })
            .collect();
        if !engine.chat.turn_expanded.trim().is_empty() {
            blocks.push(json!({ "type": "text", "text": engine.chat.turn_expanded.clone() }));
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
        engine.chat.agent_turn_active = false;
        engine.chat.agent_steps = 0;
        engine.chat.pending_tool_calls.clear();
        engine.chat.agent_in_flight.clear();
        engine.chat.pending_approval = None;
        engine.chat.acp_permissions.clear();
        engine.chat.acp_pref_queue.clear();
        engine.set_chat_input("");
        engine.render_chat_full();
        log_debug!("acp turn seq={}", seq);
        engine.start_acp_prompt(seq, blocks);
    }

    fn cancel(&self, engine: &mut Engine) {
        let acp_streaming = engine.chat.session.streaming;
        if !acp_streaming
            && engine.chat.acp_prompt_in_flight
            && engine.chat.acp_stop_sent_at.is_some()
            && engine.chat.acp.is_some()
        {
            // Second Stop while the agent still has not answered: force restart it.
            engine.acp_force_restart_after_stop(
                "ACP agent was stuck and has been restarted.",
                "ACP agent 未响应停止，已重启。",
            );
            return;
        }
        if let Some(task) = engine.chat.task.take() {
            task.abort();
        }
        if acp_streaming {
            engine.acp_pause_queue();
            engine.stop_acp_turn();
            let now = Instant::now();
            let timeout = std::env::var("WINC_COMPLETE_ACP_STOP_TIMEOUT_MS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|ms| ms.clamp(50, 60_000))
                .map(Duration::from_millis)
                .unwrap_or_else(|| Duration::from_secs(4));
            engine.chat.acp_stop_sent_at = Some(now);
            engine.chat.acp_stop_deadline = Some(now + timeout);
        }
        let was_active = turn_was_active(engine);
        stop_stream_tail(engine, was_active);
    }

    fn can_queue(&self, engine: &Engine) -> bool {
        engine.chat.acp.is_some() || engine.chat.acp_prewarm_seq.is_some()
    }

    fn enqueue_followup(&self, engine: &mut Engine) {
        engine.enqueue_acp_followup();
    }

    fn after_turn(&self, engine: &mut Engine, cancelled: bool) {
        engine.acp_queue_after_turn(cancelled);
    }

    fn answer_approval(&self, engine: &mut Engine, action: ApprovalAction) -> bool {
        if !engine.chat.acp_permissions.is_empty() {
            let decision = match action {
                ApprovalAction::AllowOnce => crate::acp::PermissionDecision::AllowOnce,
                ApprovalAction::AllowAlways => crate::acp::PermissionDecision::AllowAlways,
                ApprovalAction::Deny => crate::acp::PermissionDecision::Deny,
            };
            engine.answer_acp_permission(decision);
            return true;
        }
        engine.answer_builtin_approval(action)
    }
}
