//! Engine-side bridge for the rig-agent default backend: secret lookup, worker spawn, tool
//! batch dispatch and result forwarding back to the rig run.

use super::*;
use crate::host::agent_backend::{rig_tool_defs, run_rig_turn, RigTurnInput};

impl Engine {
    pub(in crate::host) fn dispatch_rig_turn(&mut self, seq: u64, cfg: ChatModelConfig) {
        self.chat.stream_model = Some(cfg.model.clone());
        let (messages, tools) = self.prepare_chat_model_messages(&cfg);
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::RigGetSecret {
                            seq,
                            cfg,
                            messages,
                            tools,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_rig_task(seq, cfg, String::new(), messages, tools),
        }
    }

    /// Restarts the in-flight rig turn from session history so the next model request uses the
    /// current mode's system prompt and tool schemas (used after approving a Plan).
    pub(super) fn restart_rig_turn_for_mode(&mut self) {
        if let Some(task) = self.chat.task.take() {
            task.abort();
        }
        self.chat.stream_seq = self.chat.stream_seq.wrapping_add(1);
        let seq = self.chat.stream_seq;
        self.chat.agent_turn_active = true;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        self.chat.rig_turn = None;
        self.chat.tool_batch_started_at = None;
        self.chat.turn_started_at = Some(Instant::now());
        self.chat.stream_thought.clear();
        if !self.chat.session.streaming {
            self.chat.session.begin_stream();
        } else {
            self.chat.session.stream_buf.clear();
        }
        let cfg = ChatModelConfig::resolve(&self.config);
        self.dispatch_rig_turn(seq, cfg);
        self.render_chat_full();
    }

    pub(super) fn spawn_rig_task(
        &mut self,
        seq: u64,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
        tools: Option<Value>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            self.finish_chat_error("chat HTTP client unavailable".to_owned());
            return;
        };
        let tool_defs = match &tools {
            Some(schemas) => match rig_tool_defs(schemas) {
                Ok(defs) => defs,
                Err(err) => {
                    self.finish_chat_error(format!("rig tools: {err}"));
                    return;
                }
            },
            None => Vec::new(),
        };
        let input = RigTurnInput {
            client,
            cfg,
            api_key: key,
            seq,
            tab_id: self.active_tab_id,
            tx: self.worker_tx.clone(),
            messages,
            tool_defs,
            agent_mode: self.chat.work_mode.is_agent(),
            reasoning_effort: self.reasoning_effort_for_request(),
        };
        self.chat.task = Some(tokio::spawn(run_rig_turn(input)));
    }

    pub(in crate::host) fn chat_rig_tool_calls_event(
        &mut self,
        seq: u64,
        calls: Vec<ToolCall>,
        content: String,
        usage: Option<crate::autocomplete::generate::TokenUsage>,
        tool_tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    ) {
        if seq != self.chat.stream_seq
            || !self.chat.session.streaming
            || !self.chat.agent_turn_active
        {
            return;
        }
        log_debug!(
            "rig tool batch: {}",
            calls
                .iter()
                .map(|call| call.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Some(usage) = &usage {
            self.chat.session.record_usage(usage);
        }
        let thought = std::mem::take(&mut self.chat.stream_thought);
        self.chat
            .session
            .push_assistant_tool_calls(content, calls.clone());
        if !thought.trim().is_empty() {
            self.chat.session.set_last_assistant_meta(&thought, None);
        }
        if let Some(usage) = usage {
            self.chat
                .session
                .set_last_usage_with_model(usage, self.chat.stream_model.clone());
        }
        self.chat.tool_batch_started_at = Some(Instant::now());
        let pending_calls: std::collections::HashSet<String> =
            calls.iter().map(|call| call.id.clone()).collect();
        self.chat.rig_turn = Some(crate::chat::RigTurnState {
            pending_calls,
            tool_tx,
        });
        self.chat.agent_in_flight.clear();
        self.chat.pending_tool_calls = calls.into_iter().collect();
        self.render_chat_full();
        self.process_next_tool_call();
    }

    /// Returns a completed tool result to the rig worker waiting on the current batch.
    pub(super) fn rig_bridge_tool_result(&mut self, call_id: &str, content: &str) {
        let mut batch_finished = false;
        if let Some(rig) = self.chat.rig_turn.as_mut() {
            if rig.pending_calls.remove(call_id) {
                let _ = rig.tool_tx.send((call_id.to_owned(), content.to_owned()));
                batch_finished = rig.pending_calls.is_empty();
            }
        }
        if batch_finished {
            let started = self.chat.tool_batch_started_at.take();
            if let Some(started) = started {
                let duration = started.elapsed().as_millis() as u64;
                self.chat.session.set_last_tool_calls_duration(duration);
            }
        }
    }
}
