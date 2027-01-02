//! Chat/Agent backend driven by rig-agent's sans-I/O `AgentRun` loop.
//!
//! Model transport stays on Winc's `ChatClient`; tool approval/execution, MCP, staged writes,
//! context and persistence stay in the Engine. The worker only owns the rig run state machine.

mod convert;
mod worker;

pub(in crate::host) use convert::tool_defs_from_schemas;
pub(in crate::host) use worker::{run_rig_turn, RigTurnInput};

use super::*;
use crate::chat::llm::ChatModelConfig;
use crate::log_debug;

pub(super) fn start_turn(engine: &mut Engine, seq: u64) {
    let cfg = ChatModelConfig::resolve(&engine.config);
    if engine.chat.work_mode.is_agent() {
        engine.chat.agent_turn_active = true;
        engine.chat.pending_tool_calls.clear();
        engine.chat.agent_in_flight.clear();
        engine.chat.pending_approval = None;
        engine.chat.rig_turn = None;
    }
    engine.set_chat_input("");
    engine.render_chat_full();
    log_debug!(
        "rig turn seq={} agent={} model={}",
        seq,
        engine.chat.work_mode.is_agent(),
        cfg.model
    );
    engine.dispatch_rig_turn(seq, cfg);
}

pub(super) fn cancel(engine: &mut Engine) {
    let was_active = turn_was_active(engine);
    if let Some(task) = engine.chat.task.take() {
        task.abort();
    }
    stop_stream_tail(engine, was_active);
}
