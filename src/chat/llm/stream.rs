use std::collections::BTreeMap;

use serde_json::Value;

use crate::autocomplete::generate::TokenUsage;
use crate::chat::session::ToolCall;

use super::ollama;
use super::openai;
use super::types::ChatTurnResult;

pub(super) const MAX_STREAM_LINE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Default)]
struct ToolCallAccum {
    id: Option<String>,
    name: String,
    arguments: String,
}

pub(super) struct ToolCallDelta {
    pub(super) index: usize,
    pub(super) id: Option<String>,
    pub(super) name: Option<String>,
    pub(super) arguments: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct CompleteToolCall {
    pub(super) name: String,
    pub(super) arguments: String,
}

#[derive(Default)]
pub(super) struct StreamState {
    acc: String,
    reasoning: String,
    pub(super) usage: Option<TokenUsage>,
    tool_acc: BTreeMap<usize, ToolCallAccum>,
    complete_tools: Vec<CompleteToolCall>,
}

impl StreamState {
    /// Returns `true` when the stream is logically done.
    pub(super) fn push<F: FnMut(&str), R: FnMut(&str)>(
        &mut self,
        event: ChatStreamEvent,
        on_delta: &mut F,
        on_reasoning: &mut R,
    ) -> bool {
        match event {
            ChatStreamEvent::Done => true,
            ChatStreamEvent::Ignore => false,
            ChatStreamEvent::Chunk {
                delta,
                reasoning,
                usage,
                done,
                tool_deltas,
                complete_tools,
            } => {
                if let Some(u) = usage {
                    self.usage = Some(u);
                }
                if let Some(r) = reasoning {
                    if !r.is_empty() {
                        self.reasoning.push_str(&r);
                        on_reasoning(&r);
                    }
                }
                if let Some(d) = delta {
                    if !d.is_empty() {
                        self.acc.push_str(&d);
                        on_delta(&d);
                    }
                }
                for td in tool_deltas {
                    let entry = self.tool_acc.entry(td.index).or_default();
                    if let Some(id) = td.id {
                        entry.id = Some(id);
                    }
                    if let Some(name) = td.name {
                        entry.name.push_str(&name);
                    }
                    if let Some(arguments) = td.arguments {
                        entry.arguments.push_str(&arguments);
                    }
                }
                self.complete_tools.extend(complete_tools);
                done
            }
        }
    }

    pub(super) fn finish(self, usage: Option<TokenUsage>) -> ChatTurnResult {
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        for (idx, acc) in self.tool_acc {
            if acc.name.is_empty() {
                continue;
            }
            tool_calls.push(ToolCall {
                id: acc.id.unwrap_or_else(|| format!("call_{idx}")),
                name: acc.name,
                arguments: acc.arguments,
            });
        }
        if tool_calls.is_empty() {
            for (i, c) in self.complete_tools.into_iter().enumerate() {
                tool_calls.push(ToolCall {
                    id: format!("call_{}", i + 1),
                    name: c.name,
                    arguments: c.arguments,
                });
            }
        }
        ChatTurnResult {
            content: self.acc,
            tool_calls,
            usage,
            reasoning: self.reasoning,
        }
    }
}

pub(super) enum ChatStreamEvent {
    Chunk {
        delta: Option<String>,
        reasoning: Option<String>,
        usage: Option<TokenUsage>,
        done: bool,
        tool_deltas: Vec<ToolCallDelta>,
        complete_tools: Vec<CompleteToolCall>,
    },
    Done,
    Ignore,
}

pub(super) fn parse_chat_stream_line(line: &str, is_ollama: bool) -> ChatStreamEvent {
    if line.is_empty() {
        return ChatStreamEvent::Ignore;
    }
    if is_ollama {
        ollama::parse_stream_line(line)
    } else {
        openai::parse_stream_line(line)
    }
}

pub(super) fn extract_chat_json(
    val: &Value,
    is_ollama: bool,
) -> (
    Option<String>,
    Option<String>,
    Vec<CompleteToolCall>,
    Option<TokenUsage>,
) {
    let content = val
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            if is_ollama {
                val.pointer("/message/content")
                    .and_then(Value::as_str)
                    .or_else(|| val.get("response").and_then(Value::as_str))
                    .map(str::to_owned)
            } else {
                None
            }
        });
    let reasoning = if is_ollama {
        val.pointer("/message/thinking")
            .and_then(Value::as_str)
            .or_else(|| val.pointer("/response/thinking").and_then(Value::as_str))
            .or_else(|| val.get("thinking").and_then(Value::as_str))
            .or_else(|| {
                val.pointer("/message/reasoning_content")
                    .and_then(Value::as_str)
            })
    } else {
        val.pointer("/choices/0/message/reasoning_content")
            .and_then(Value::as_str)
            .or_else(|| {
                val.pointer("/choices/0/message/reasoning")
                    .and_then(Value::as_str)
            })
    }
    .filter(|s| !s.is_empty())
    .map(str::to_owned);
    let mut tools = Vec::new();
    let tool_calls = val
        .pointer("/choices/0/message/tool_calls")
        .and_then(Value::as_array)
        .or_else(|| {
            if is_ollama {
                val.pointer("/message/tool_calls").and_then(Value::as_array)
            } else {
                None
            }
        });
    if let Some(arr) = tool_calls {
        for item in arr {
            let name = item
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if name.is_empty() {
                continue;
            }
            let arguments = match item.pointer("/function/arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) if !other.is_null() => other.to_string(),
                _ => "{}".to_owned(),
            };
            tools.push(CompleteToolCall { name, arguments });
        }
    }
    let usage = parse_usage(val.get("usage")).or_else(|| {
        let prompt = val
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let out = val.get("eval_count").and_then(Value::as_u64).unwrap_or(0);
        (prompt > 0 || out > 0).then_some(TokenUsage {
            cache_write_tokens: 0,
            prompt_tokens: prompt,
            completion_tokens: out,
            cache_hit_tokens: 0,
            cache_miss_tokens: prompt,
        })
    });
    (content, reasoning, tools, usage)
}

pub(super) fn parse_usage(usage: Option<&Value>) -> Option<TokenUsage> {
    let u = usage?;
    let prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
    let completion_tokens = u
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if prompt_tokens == 0 && completion_tokens == 0 {
        return None;
    }
    let cache_hit_tokens = u
        .get("prompt_cache_hit_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            u.pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);
    let cache_miss_tokens = u
        .get("prompt_cache_miss_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| prompt_tokens.saturating_sub(cache_hit_tokens));
    Some(TokenUsage {
            cache_write_tokens: 0,
        prompt_tokens,
        completion_tokens,
        cache_hit_tokens,
        cache_miss_tokens,
    })
}

pub(super) fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(m) = v.pointer("/error/message").and_then(Value::as_str) {
            return m.to_owned();
        }
        if let Some(m) = v.get("error").and_then(Value::as_str) {
            return m.to_owned();
        }
        if let Some(m) = v.get("message").and_then(Value::as_str) {
            return m.to_owned();
        }
    }
    body.chars().take(300).collect()
}
