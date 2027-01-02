use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::autocomplete::generate::TokenUsage;
use crate::chat::image::ImageAttachment;
use crate::rpc::Position;

pub const CHAT_SYSTEM_PROMPT: &str =
    "You are a helpful coding assistant inside the Winc editor. Answer concisely. \
     When returning code that should replace or insert code, put it in a fenced code block \
     with language tag (for example ```rust). Do not wrap the whole answer in backticks.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum GoalPhase {
    #[default]
    Active,
    Paused,
    Blocked,
    Complete,
}

impl GoalPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            GoalPhase::Active => "active",
            GoalPhase::Paused => "paused",
            GoalPhase::Blocked => "blocked",
            GoalPhase::Complete => "complete",
        }
    }
}

/// Persistent long-running objective for a conversation in Goal mode.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GoalState {
    pub objective: String,
    #[serde(default)]
    pub phase: GoalPhase,
    #[serde(default)]
    pub rounds: u32,
    /// Optional manual round cap; `None` (default) means unlimited autonomous rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

impl GoalState {
    pub fn new(objective: impl Into<String>) -> Self {
        Self {
            objective: objective.into(),
            phase: GoalPhase::Active,
            rounds: 1,
            max_rounds: None,
            blocker: None,
            updated_at: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.phase == GoalPhase::Active
    }
}

/// Plan submitted through `exit_plan_mode`, waiting for user approval or continued planning.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingPlanReview {
    pub call_id: String,
    pub plan: String,
}

/// A tool call requested by the model (OpenAI `tool_calls` item).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON argument string as produced by the model.
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Token usage reported for this assistant reply (not sent to the model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Images attached to a user message (OpenAI/Anthropic multimodal content).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ImageAttachment>,
    /// Model that produced this assistant reply (for cost estimates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Starred/pinned message shown in the pinned-messages summary.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Model reasoning/thought associated with this assistant step (not sent to the model).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub thought: String,
    /// Elapsed work time for this assistant step or tool batch in milliseconds (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Goal round number for automatic Goal-mode continuation prompts (display as muted row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_round: Option<u32>,
}

impl ChatMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            usage: None,
            images: Vec::new(),
            model: None,
            pinned: false,
            thought: String::new(),
            duration_ms: None,
            goal_round: None,
        }
    }

    pub fn assistant_tool_calls(content: impl Into<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.into(),
            tool_calls,
            tool_call_id: None,
            usage: None,
            images: Vec::new(),
            model: None,
            pinned: false,
            thought: String::new(),
            duration_ms: None,
            goal_round: None,
        }
    }

    pub fn tool_result(tool_call_id: &str, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_owned(),
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.to_owned()),
            usage: None,
            images: Vec::new(),
            model: None,
            pinned: false,
            thought: String::new(),
            duration_ms: None,
            goal_round: None,
        }
    }

    /// OpenAI/Ollama wire shape. Assistant messages with tool calls carry `content: null`
    /// when they have no prose; tool messages carry `tool_call_id`. User messages with
    /// images become a content array with `text` and `image_url` parts.
    pub fn to_wire(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("role".to_owned(), json!(self.role));
        if self.role == "assistant" && !self.tool_calls.is_empty() {
            if self.content.is_empty() {
                map.insert("content".to_owned(), Value::Null);
            } else {
                map.insert("content".to_owned(), json!(self.content));
            }
            let calls: Vec<Value> = self
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments }
                    })
                })
                .collect();
            map.insert("tool_calls".to_owned(), Value::Array(calls));
        } else if !self.images.is_empty() && self.role == "user" {
            let mut parts = Vec::new();
            if !self.content.is_empty() {
                parts.push(json!({ "type": "text", "text": self.content }));
            }
            for image in &self.images {
                if image.is_svg() {
                    parts.push(json!({
                        "type": "text",
                        "text": format!("[SVG image: {}]", image.name)
                    }));
                    continue;
                }
                match image.openai_part() {
                    Ok(part) => parts.push(part),
                    Err(err) => parts.push(json!({
                        "type": "text",
                        "text": format!("[image unavailable: {} ({err})]", image.name)
                    })),
                }
            }
            map.insert("content".to_owned(), Value::Array(parts));
        } else {
            map.insert("content".to_owned(), json!(self.content));
        }
        if let Some(id) = &self.tool_call_id {
            map.insert("tool_call_id".to_owned(), json!(id));
        }
        Value::Object(map)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplyTarget {
    pub document: u64,
    pub start: Position,
    pub end: Position,
}

#[derive(Debug, Clone)]
pub struct ContextItem {
    pub label: String,
    pub code: String,
    pub target: Option<ApplyTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: u64,
    pub title: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub updated_at: u64,
    /// Local summary of compacted earlier messages (injected as a system message).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Pinned conversations sort first in the history list.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// True after a manual rename; agent-provided session titles must not override it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_locked: bool,
    /// ACP agent session associated with this conversation, resumed when reopening it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_session_id: Option<String>,
    /// Per-conversation agent backend override (`rig` / `acp`); None uses global config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_backend: Option<String>,
    /// Per-conversation ACP agent preset override; None uses global config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_agent: Option<String>,
    /// Delegated ACP task cards persisted with the conversation (completed state only on restore).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegated_tasks: Vec<crate::chat::DelegatedAcpTask>,
    /// Default-agent subagent task cards persisted with the conversation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_tasks: Vec<crate::chat::SubagentTask>,
    /// Named persistent default-agent subagent conversations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_sessions: Vec<crate::chat::SubagentSession>,
    /// Persistent Goal-mode objective and progress for this conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalState>,
    /// Plan submitted in Plan mode awaiting approval; persisted so review survives restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_plan_review: Option<PendingPlanReview>,
}

impl Conversation {
    /// Normalizes legacy backend values and restores ACP backend overrides on older saved chats.
    pub fn normalize_backend_fields(&mut self) {
        if self.agent_backend.as_deref() == Some("builtin") {
            self.agent_backend = Some("rig".to_owned());
        }
        if self.agent_backend.is_none()
            && (self.acp_session_id.is_some() || self.acp_agent.is_some())
        {
            self.agent_backend = Some("acp".to_owned());
        }
        if let Some(preset) = self.acp_agent.as_deref() {
            let normalized = crate::config::normalize_acp_agent_preset(preset);
            if normalized != preset {
                self.acp_agent = Some(normalized.to_owned());
            }
        }
    }
}

/// Per-tab UI/stream state held in `ChatSession` so switching open tabs restores each
/// conversation's draft, attachments, streaming buffer and notices.
#[derive(Default)]
pub struct SessionUiState {
    pub draft: String,
    pub attached: Vec<ContextItem>,
    pub attached_images: Vec<ImageAttachment>,
    pub streaming: bool,
    pub stream_buf: String,
    pub last_error: Option<String>,
    pub notice: Option<String>,
    pub usage: TokenUsage,
    pub pending_delete: Option<u64>,
    pub show_help: bool,
    pub slash_selected: usize,
    pub slash_closed: bool,
    pub slash_keys_declared: bool,
}

