//! Self-contained workspace embeddings: chunking, batched embedding requests
//! (OpenAI-compatible and Ollama), incremental disk cache, cosine search and
//! context formatting for FIM / `@codebase` retrieval.
#![allow(dead_code)]

mod cache;
mod client;
mod index;
mod search;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[allow(unused_imports)]
pub use cache::{load_index, save_index};
pub use client::fetch_embeddings;
#[allow(unused_imports)]
pub use index::{chunk_text, index_workspace};
pub use search::{format_results, search};

#[derive(Debug, Clone, Default)]
pub struct EmbeddingConfig {
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub ollama: bool,
    pub cache_path: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IndexedChunk {
    pub path: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
    pub vector: Vec<f32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileStamp {
    pub mtime_ms: u64,
    pub size: u64,
    pub hash: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmbeddingIndex {
    pub model: String,
    pub files: BTreeMap<String, FileStamp>,
    pub chunks: Vec<IndexedChunk>,
}
