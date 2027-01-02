//! Background rig-agent turn loop.
//!
//! The rig `AgentRun` state machine owns turn/tool orchestration and validation; the provider
//! call still goes through `ChatClient` (preserving Winc wire/streaming behavior) and tool
//! execution is delegated back to the Engine main thread over `WorkerEvent::RigToolCalls`.

use std::collections::HashMap;
use std::sync::Arc;

use rig_agent::completion::PromptError;
use rig_agent::run::{
    prepare_request, AgentRunStep, InvalidToolCallAction, ModelTurn, ModelTurnOutcome,
    PendingToolCall, RunSpec, UnhandledInvalidToolCall,
};
use rig_agent::AgentRun;
use rig_core::completion::{ProviderCapabilities, ToolDefinition};
use rig_core::tool::{ToolOutput, ToolResult};
use tokio::sync::mpsc;

use crate::autocomplete::generate::{FimError, TokenUsage};
use crate::autocomplete::WorkerEvent;
use crate::chat::llm::{ChatClient, ChatModelConfig, ChatTurnResult};
use crate::chat::session::{ChatMessage, ToolCall};

use super::convert;

pub(in crate::host) struct RigTurnInput {
    pub client: ChatClient,
    pub cfg: ChatModelConfig,
    pub api_key: String,
    pub seq: u64,
    pub tab_id: u64,
    pub tx: mpsc::UnboundedSender<WorkerEvent>,
    pub messages: Vec<ChatMessage>,
    pub tool_defs: Vec<Arc<ToolDefinition>>,
    pub agent_mode: bool,
    pub reasoning_effort: Option<String>,
}

pub(in crate::host) async fn run_rig_turn(input: RigTurnInput) {
    let RigTurnInput {
        client,
        cfg,
        api_key,
        seq,
        tab_id,
        tx,
        messages,
        tool_defs,
        agent_mode,
        reasoning_effort,
    } = input;
    let result = drive_rig_turn(
        &client,
        &cfg,
        &api_key,
        seq,
        tab_id,
        &tx,
        &messages,
        &tool_defs,
        agent_mode,
        reasoning_effort.as_deref(),
    )
    .await;
    let _ = tx.send(WorkerEvent::ChatDone {
        tab_id,
        seq,
        result,
    });
}

fn rig_error(err: PromptError) -> FimError {
    FimError::Network(match err {
        PromptError::Provider(error) => error.to_string(),
        other => other.to_string(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn drive_rig_turn(
    client: &ChatClient,
    cfg: &ChatModelConfig,
    api_key: &str,
    seq: u64,
    tab_id: u64,
    tx: &mpsc::UnboundedSender<WorkerEvent>,
    messages: &[ChatMessage],
    tool_defs: &[Arc<ToolDefinition>],
    agent_mode: bool,
    reasoning_effort: Option<&str>,
) -> Result<ChatTurnResult, FimError> {
    let mut converted = convert::messages_to_rig(messages);
    // A resumed run (after Plan approval) starts from a trailing tool result; otherwise the
    // newest user message is the rig prompt and trailing tool results stay in history.
    let prompt_idx = if messages.last().is_some_and(|m| m.role == "tool") {
        Some(messages.len() - 1)
    } else {
        messages.iter().rposition(|m| m.role == "user")
    };
    let Some(prompt_idx) = prompt_idx else {
        return Err(FimError::Network(
            "rig: conversation has no user prompt message".to_owned(),
        ));
    };
    let prompt = converted.remove(prompt_idx);
    let spec = RunSpec {
        // No fixed tool-step limit in Agent mode; the turn ends when the model answers or the
        // user presses Stop.
        max_turns: Some(if agent_mode { usize::MAX } else { 1 }),
        max_invalid_tool_call_retries: 2,
        unhandled_invalid_tool_call: UnhandledInvalidToolCall::Ignore,
        ..RunSpec::new()
    };
    let mut run = AgentRun::from_spec(&spec, Arc::unwrap_or_clone(prompt), Some(converted));
    let capabilities = ProviderCapabilities::new();
    let mut last_usage: Option<TokenUsage> = None;
    let mut last_content = String::new();

    loop {
        let step = run.next_step().map_err(rig_error)?;
        match step {
            AgentRunStep::Done(response) => {
                return Ok(ChatTurnResult {
                    content: response.output(),
                    tool_calls: Vec::new(),
                    usage: last_usage,
                    reasoning: String::new(),
                });
            }
            AgentRunStep::CallModel {
                prompt,
                history,
                turn,
            } => {
                let prepared = prepare_request(
                    &spec,
                    &capabilities,
                    prompt,
                    &history,
                    tool_defs.to_vec(),
                    run.output_tool_name(),
                    None,
                )
                .map_err(|err| FimError::Network(format!("rig prepare: {err}")))?;
                run.advertise_tools(turn, prepared.request.tools.clone());
                run.set_previous_model(format!("{}:{}", cfg.provider.as_str(), cfg.model).into());
                let (chat_messages, tools_json) = convert::request_to_chat(&prepared.request);
                let mut emitted_reasoning = false;
                let turn_result = client
                    .chat_stream(
                        cfg,
                        api_key,
                        &chat_messages,
                        tools_json.as_ref(),
                        reasoning_effort,
                        |delta| {
                            let _ = tx.send(WorkerEvent::ChatDelta {
                                tab_id,
                                seq,
                                text: delta.to_owned(),
                            });
                        },
                        |delta| {
                            emitted_reasoning = true;
                            let _ = tx.send(WorkerEvent::ChatReasoning {
                                tab_id,
                                seq,
                                text: delta.to_owned(),
                            });
                        },
                    )
                    .await?;
                if !emitted_reasoning && !turn_result.reasoning.is_empty() {
                    let _ = tx.send(WorkerEvent::ChatReasoning {
                        tab_id,
                        seq,
                        text: turn_result.reasoning.clone(),
                    });
                }
                last_usage = turn_result.usage.clone();
                last_content = turn_result.content.clone();
                let response = convert::turn_to_response(&turn_result, cfg);
                let mut outcome = run
                    .model_response(ModelTurn::from_response(response, prepared.policy))
                    .map_err(rig_error)?;
                loop {
                    match outcome {
                        ModelTurnOutcome::Continue { .. } | ModelTurnOutcome::TurnRetried => break,
                        ModelTurnOutcome::NeedsResolution(context) => {
                            let feedback = format!(
                                "Unknown or unavailable tool `{}`. Use only the provided tools.",
                                context.tool_name
                            );
                            outcome = run
                                .resolve_invalid_tool_call(InvalidToolCallAction::retry(feedback))
                                .map_err(rig_error)?;
                        }
                    }
                }
            }
            AgentRunStep::CallTools { calls } => {
                if calls.is_empty() {
                    continue;
                }
                // Give every call in this batch a distinct engine-facing id so duplicate model
                // ids cannot stall result collection, then match answers by batch position.
                let mut used_ids = std::collections::HashSet::new();
                let mut descriptors = Vec::with_capacity(calls.len());
                for (idx, pending) in calls.iter().enumerate() {
                    let raw_id = match pending {
                        PendingToolCall::Execute(call) => call.id().to_string(),
                        PendingToolCall::Malformed(call) => call.id().to_string(),
                        _ => {
                            return Err(FimError::Network(
                                "rig: unsupported pending tool call variant".to_owned(),
                            ));
                        }
                    };
                    let mut id = if raw_id.trim().is_empty() {
                        format!("call_{}", idx + 1)
                    } else {
                        raw_id
                    };
                    let mut suffix = 1usize;
                    while !used_ids.insert(id.clone()) {
                        id = format!("{id}_{suffix}");
                        suffix += 1;
                    }
                    let descriptor = match pending {
                        PendingToolCall::Execute(call) => ToolCall {
                            id,
                            name: call.name().as_str().to_owned(),
                            arguments: serde_json::to_string(&call.arguments())
                                .unwrap_or_else(|_| "{}".to_owned()),
                        },
                        PendingToolCall::Malformed(call) => ToolCall {
                            id,
                            name: call.name().as_str().to_owned(),
                            arguments: call.raw_arguments().to_owned(),
                        },
                        _ => {
                            return Err(FimError::Network(
                                "rig: unsupported pending tool call variant".to_owned(),
                            ));
                        }
                    };
                    descriptors.push(descriptor);
                }
                let (tool_tx, mut tool_rx) = mpsc::unbounded_channel::<(String, String)>();
                let _ = tx.send(WorkerEvent::RigToolCalls {
                    tab_id,
                    seq,
                    calls: descriptors.clone(),
                    content: std::mem::take(&mut last_content),
                    usage: last_usage.take(),
                    tool_tx,
                });
                let mut results: HashMap<String, String> = HashMap::new();
                while results.len() < descriptors.len() {
                    match tool_rx.recv().await {
                        Some((id, text)) => {
                            results.insert(id, text);
                        }
                        None => {
                            return Err(FimError::Network(
                                "rig: tool execution was cancelled".to_owned(),
                            ));
                        }
                    }
                }
                let mut answers = Vec::with_capacity(calls.len());
                for (pending, descriptor) in calls.into_iter().zip(descriptors.iter()) {
                    match pending {
                        PendingToolCall::Execute(call) => {
                            let text = results.get(&descriptor.id).cloned().unwrap_or_default();
                            answers.push(call.answer(ToolResult::success(ToolOutput::text(text))));
                        }
                        PendingToolCall::Malformed(call) => {
                            let reason = results
                                .get(&descriptor.id)
                                .cloned()
                                .unwrap_or_else(|| "Invalid tool arguments.".to_owned());
                            answers.push(call.answer(Some(InvalidToolCallAction::skip(reason))));
                        }
                        _ => {
                            return Err(FimError::Network(
                                "rig: unsupported pending tool call variant".to_owned(),
                            ));
                        }
                    }
                }
                run.answer_all(answers).map_err(rig_error)?;
            }
        }
    }
}
