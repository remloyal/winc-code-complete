//! FIM autocomplete pipeline and background worker events.

pub mod cache;
pub mod classify;
pub mod context;
pub mod crossfile;
pub mod embeddings;
pub mod generate;
pub mod lsp_context;
pub mod postprocess;
pub mod templates;

use crate::rpc::Position;

use self::generate::{FimError, FimResponse};

/// Events sent by the background FIM task back to the engine.
#[derive(Debug)]
pub enum WorkerEvent {
    Partial {
        seq: u64,
        document: u64,
        revision: u64,
        position: Position,
        suffix: String,
        single_line: bool,
        raw: String,
    },
    Done {
        seq: u64,
        document: u64,
        revision: u64,
        position: Position,
        suffix: String,
        single_line: bool,
        cache_key: u64,
        candidates: Vec<String>,
        result: Result<FimResponse, FimError>,
    },
    ChatDelta {
        tab_id: u64,
        seq: u64,
        text: String,
    },
    /// Streaming model reasoning/thinking delta (shown separately from assistant text).
    ChatReasoning {
        tab_id: u64,
        seq: u64,
        text: String,
    },
    ChatDone {
        tab_id: u64,
        seq: u64,
        result: Result<crate::chat::llm::ChatTurnResult, FimError>,
    },
    /// One rig-agent model turn requested tool calls; the Engine executes them and sends each
    /// result back through `tool_tx`.
    RigToolCalls {
        tab_id: u64,
        seq: u64,
        calls: Vec<crate::chat::session::ToolCall>,
        content: String,
        usage: Option<crate::autocomplete::generate::TokenUsage>,
        tool_tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    },
    ChatTest {
        tab_id: u64,
        seq: u64,
        result: Result<String, String>,
    },
    /// Dynamic model list fetched for a provider profile's "fetch models" button.
    ProfileModels {
        profile_id: String,
        result: Result<Vec<crate::chat::llm::ModelInfo>, String>,
    },
    AgentFetch {
        tab_id: u64,
        seq: u64,
        call_id: String,
        result: Result<String, String>,
    },
    AgentRead {
        tab_id: u64,
        seq: u64,
        call_id: String,
        result: Result<String, String>,
    },
    AgentSubagent {
        tab_id: u64,
        seq: u64,
        call_id: String,
        result: Result<String, String>,
    },
    /// Default-agent subagent progress step.
    AgentSubagentProgress {
        tab_id: u64,
        seq: u64,
        call_id: String,
        step: String,
    },
    /// Default-agent subagent requests a workspace tool executed by the Engine.
    AgentSubagentToolRequest {
        tab_id: u64,
        seq: u64,
        parent_call_id: String,
        sub_call_id: String,
        name: String,
        arguments: String,
        reply: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    },
    McpReady {
        generation: u64,
        configs: Vec<crate::mcp::McpServerConfig>,
        connections: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)>,
        tools: Vec<crate::mcp::McpTool>,
        prompts: Vec<(String, crate::mcp::McpPrompt)>,
        failed: Vec<(String, String)>,
    },
    McpCall {
        tab_id: u64,
        seq: u64,
        call_id: String,
        result: Result<String, String>,
    },
    McpPromptReady {
        tab_id: u64,
        original_rest: String,
        result: Result<String, String>,
    },
    /// Background conversation title generation finished.
    ChatTitle {
        tab_id: u64,
        conversation_id: u64,
        generation: u64,
        old_title: String,
        result: Result<String, String>,
    },
    /// Background workspace embedding index build finished.
    EmbeddingsReady {
        generation: u64,
        result: Result<crate::autocomplete::embeddings::EmbeddingIndex, String>,
    },
    /// `@codebase` semantic lookup finished.
    CodebaseReady {
        tab_id: u64,
        input: String,
        result: Result<String, String>,
    },
    /// Next-edit prediction finished.
    NextEdit {
        tab_id: u64,
        document: u64,
        revision: u64,
        before: String,
        result: Result<String, String>,
    },
    /// Agent `search_codebase` tool finished.
    AgentCodebase {
        tab_id: u64,
        seq: u64,
        call_id: String,
        result: Result<String, String>,
    },
    /// Background MCP resources/prompts browser request finished.
    McpBrowserLoaded {
        tab_id: u64,
        request_id: u64,
        server: String,
        kind: String,
        result: Result<serde_json::Value, String>,
    },
    Acp {
        tab_id: u64,
        event: crate::acp::AcpEvent,
    },
    /// Incoming JSON-RPC message from a plugin-initiated delegated ACP task connection.
    DelegatedAcp {
        tab_id: u64,
        task_id: u64,
        incoming: crate::acp::Incoming,
    },
    /// Optional decision-model routing result for a paused default-agent turn.
    RouteDecision {
        tab_id: u64,
        seq: u64,
        result: Result<String, String>,
    },
    /// A delegated ACP task established its session id.
    DelegatedAcpSession {
        tab_id: u64,
        task_id: u64,
        session_id: String,
    },
    /// A delegated ACP task finished (final assistant text or error message).
    DelegatedAcpDone {
        tab_id: u64,
        task_id: u64,
        result: Result<String, String>,
    },
}
