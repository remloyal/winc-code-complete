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
        seq: u64,
        text: String,
    },
    ChatDone {
        seq: u64,
        result: Result<crate::chat::llm::ChatTurnResult, FimError>,
    },
    ChatTest {
        seq: u64,
        result: Result<String, String>,
    },
    /// Dynamic model list fetched for a provider profile's "fetch models" button.
    ProfileModels {
        profile_id: String,
        result: Result<Vec<crate::chat::llm::ModelInfo>, String>,
    },
    AgentFetch {
        call_id: String,
        result: Result<String, String>,
    },
    AgentRead {
        call_id: String,
        result: Result<String, String>,
    },
    AgentSubagent {
        call_id: String,
        result: Result<String, String>,
    },
    McpReady {
        generation: u64,
        connections: Vec<(String, std::sync::Arc<crate::mcp::McpConnection>)>,
        tools: Vec<crate::mcp::McpTool>,
        prompts: Vec<(String, crate::mcp::McpPrompt)>,
    },
    McpCall {
        call_id: String,
        result: Result<String, String>,
    },
    McpPromptReady {
        original_rest: String,
        result: Result<String, String>,
    },
    /// Background conversation title generation finished.
    ChatTitle {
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
        input: String,
        result: Result<String, String>,
    },
    /// Next-edit prediction finished.
    NextEdit {
        document: u64,
        revision: u64,
        before: String,
        result: Result<String, String>,
    },
    /// Agent `search_codebase` tool finished.
    AgentCodebase {
        call_id: String,
        result: Result<String, String>,
    },
    Acp {
        event: crate::acp::AcpEvent,
    },
}
