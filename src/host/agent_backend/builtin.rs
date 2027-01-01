use super::*;
use crate::chat::llm::ChatModelConfig;
use crate::log_debug;

/// Built-in model backend: stateless HTTP provider calls with an Engine-side tool loop.
pub(super) struct BuiltinDriver;

impl BackendDriver for BuiltinDriver {
    fn caps(&self) -> BackendCaps {
        BackendCaps {
            can_queue: false,
            owns_process: false,
            supports_sessions: false,
            supports_tools: true,
            raw_prompt: false,
        }
    }

    fn start_turn(&self, engine: &mut Engine, seq: u64) {
        let cfg = ChatModelConfig::resolve(&engine.config);
        if engine.chat.agent_mode {
            engine.chat.agent_turn_active = true;
            engine.chat.agent_steps = 0;
            engine.chat.pending_tool_calls.clear();
            engine.chat.agent_in_flight.clear();
            engine.chat.pending_approval = None;
        }
        engine.set_chat_input("");
        engine.render_chat_full();
        log_debug!(
            "chat turn seq={} agent={} model={}",
            seq,
            engine.chat.agent_mode,
            cfg.model
        );
        engine.dispatch_chat_model(seq, cfg);
    }

    fn cancel(&self, engine: &mut Engine) {
        let was_active = turn_was_active(engine);
        if let Some(task) = engine.chat.task.take() {
            task.abort();
        }
        stop_stream_tail(engine, was_active);
    }

    fn can_queue(&self, _engine: &Engine) -> bool {
        false
    }

    fn enqueue_followup(&self, _engine: &mut Engine) {}

    fn after_turn(&self, _engine: &mut Engine, _cancelled: bool) {}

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
