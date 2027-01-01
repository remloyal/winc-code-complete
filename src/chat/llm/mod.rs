//! Streaming chat completion client (OpenAI-compatible `/chat/completions` and
//! Ollama native `/api/chat`), resolving the `chat` role from config or settings.

mod client;
mod models;
mod ollama;
mod openai;
mod stream;
mod types;

#[cfg(test)]
mod tests;

pub use client::ChatClient;
pub use models::{list_models, ModelInfo};
#[allow(unused_imports)]
pub use types::{
    resolve_chat_endpoint, ChatModelConfig, ChatTurnResult, CODESTRAL_DEFAULT_CHAT_MODEL,
    DEEPSEEK_CHAT_BASE, DEEPSEEK_DEFAULT_CHAT_MODEL, OLLAMA_DEFAULT_CHAT_MODEL,
};
