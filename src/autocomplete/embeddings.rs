//! Self-contained workspace embeddings: chunking, batched embedding requests
//! (OpenAI-compatible and Ollama), incremental disk cache, cosine search and
//! context formatting for FIM / `@codebase` retrieval.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::privacy::SensitiveMatcher;

const CHUNK_LINES: usize = 40;
const CHUNK_OVERLAP: usize = 8;
const EMBED_BATCH_SIZE: usize = 32;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_INDEX_CHUNKS: usize = 2000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".venv",
    "venv",
    ".ssh",
    ".aws",
    ".gnupg",
];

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

/// Requests embeddings for `inputs` in batches of 32.
pub async fn fetch_embeddings(
    http: &reqwest::Client,
    cfg: &EmbeddingConfig,
    inputs: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    validate_config(cfg)?;
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let base = cfg.base_url.trim().trim_end_matches('/');
    let endpoint = if cfg.ollama {
        if base.ends_with("/api/embed") || base.ends_with("/api/embeddings") {
            base.to_owned()
        } else {
            format!("{base}/api/embed")
        }
    } else if base.ends_with("/embeddings") {
        base.to_owned()
    } else {
        format!("{base}/embeddings")
    };
    let legacy_ollama = cfg.ollama && endpoint.ends_with("/api/embeddings");

    let mut out = Vec::with_capacity(inputs.len());
    for batch in inputs.chunks(EMBED_BATCH_SIZE) {
        if legacy_ollama {
            for input in batch {
                let body = json!({ "model": cfg.model, "prompt": input });
                let value = post_json(http, cfg, &endpoint, &body).await?;
                let mut parsed = parse_ollama_embeddings(&value)?;
                let vector = parsed
                    .pop()
                    .ok_or_else(|| "Ollama embedding response was empty".to_owned())?;
                if !parsed.is_empty() {
                    return Err(
                        "Ollama legacy endpoint returned multiple embeddings for one input"
                            .to_owned(),
                    );
                }
                out.push(vector);
            }
            continue;
        }
        let body = json!({ "model": cfg.model, "input": batch });
        let value = post_json(http, cfg, &endpoint, &body).await?;
        let parsed = if cfg.ollama {
            parse_ollama_embeddings(&value)?
        } else {
            parse_openai_embeddings(&value)?
        };
        if parsed.len() != batch.len() {
            return Err(format!(
                "embedding API returned {} vectors for {} inputs",
                parsed.len(),
                batch.len()
            ));
        }
        out.extend(parsed);
    }
    Ok(out)
}

/// Splits `text` into overlapping line chunks (1-based inclusive line numbers).
pub fn chunk_text(text: &str, max_lines: usize) -> Vec<(usize, usize, String)> {
    if max_lines == 0 {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let overlap = CHUNK_OVERLAP.min(max_lines.saturating_sub(1));
    let step = max_lines.saturating_sub(overlap).max(1);
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < lines.len() {
        let end = (start + max_lines).min(lines.len());
        let chunk = lines[start..end].join("\n");
        if !chunk.trim().is_empty() {
            out.push((start + 1, end, chunk));
        }
        if end >= lines.len() {
            break;
        }
        start += step;
    }
    out
}

/// Scans a workspace, reuses unchanged chunks from the cache, embeds changed files
/// and persists the resulting index to `cfg.cache_path`.
pub async fn index_workspace(
    http: &reqwest::Client,
    cfg: &EmbeddingConfig,
    workspace: &Path,
) -> Result<EmbeddingIndex, String> {
    validate_config(cfg)?;
    if !workspace.is_dir() {
        return Err(format!(
            "workspace is not a directory: {}",
            workspace.display()
        ));
    }
    let cached = load_index(&cfg.cache_path).filter(|index| index.model == cfg.model);
    let mut sensitive = SensitiveMatcher::new();
    sensitive.set_workspace_root(Some(workspace.to_path_buf()));
    let cache_canon = cfg.cache_path.canonicalize().ok();

    let mut files: Vec<(String, PathBuf)> = collect_workspace_files(workspace)
        .into_iter()
        .filter(|path| {
            if path == &cfg.cache_path {
                return false;
            }
            if let Some(cache) = &cache_canon {
                if path.canonicalize().ok().as_deref() == Some(cache.as_path()) {
                    return false;
                }
            }
            true
        })
        .filter_map(|path| {
            let rel = path
                .strip_prefix(workspace)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            (!rel.is_empty()).then_some((rel, path))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut files_map = BTreeMap::new();
    let mut candidates: Vec<Candidate> = Vec::new();
    for (rel, path) in files {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if sensitive.is_sensitive(Some(&path), name) {
            continue;
        }
        let Some((stamp, content)) = read_text_file(&path) else {
            continue;
        };
        let unchanged = cached
            .as_ref()
            .is_some_and(|index| index.files.get(&rel) == Some(&stamp));
        files_map.insert(rel.clone(), stamp);
        if unchanged {
            if let Some(index) = &cached {
                let mut reused: Vec<&IndexedChunk> = index
                    .chunks
                    .iter()
                    .filter(|chunk| chunk.path == rel)
                    .collect();
                reused.sort_by(|a, b| {
                    a.start_line
                        .cmp(&b.start_line)
                        .then_with(|| a.end_line.cmp(&b.end_line))
                });
                for chunk in reused {
                    candidates.push(Candidate::Ready(chunk.clone()));
                }
            }
            continue;
        }
        for (start_line, end_line, text) in chunk_text(&content, CHUNK_LINES) {
            candidates.push(Candidate::Pending {
                path: rel.clone(),
                start_line,
                end_line,
                text,
            });
        }
    }

    candidates.truncate(MAX_INDEX_CHUNKS);
    let pending_texts: Vec<String> = candidates
        .iter()
        .filter_map(|candidate| match candidate {
            Candidate::Pending { text, .. } => Some(text.clone()),
            Candidate::Ready(_) => None,
        })
        .collect();
    let vectors = if pending_texts.is_empty() {
        Vec::new()
    } else {
        fetch_embeddings(http, cfg, &pending_texts).await?
    };
    let mut vector_iter = vectors.into_iter();
    let mut chunks = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        match candidate {
            Candidate::Ready(chunk) => chunks.push(chunk),
            Candidate::Pending {
                path,
                start_line,
                end_line,
                text,
            } => {
                let vector = vector_iter
                    .next()
                    .ok_or_else(|| "embedding API returned too few vectors".to_owned())?;
                chunks.push(IndexedChunk {
                    path,
                    start_line,
                    end_line,
                    text,
                    vector,
                });
            }
        }
    }
    if vector_iter.next().is_some() {
        return Err("embedding API returned too many vectors".to_owned());
    }
    chunks.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.start_line.cmp(&b.start_line))
            .then_with(|| a.end_line.cmp(&b.end_line))
    });
    let index = EmbeddingIndex {
        model: cfg.model.clone(),
        files: files_map,
        chunks,
    };
    save_index(&cfg.cache_path, &index)?;
    Ok(index)
}

pub fn load_index(path: &Path) -> Option<EmbeddingIndex> {
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_index(path: &Path, index: &EmbeddingIndex) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "failed to create embedding cache directory {}: {e}",
                    parent.display()
                )
            })?;
        }
    }
    let json = serde_json::to_vec(index)
        .map_err(|e| format!("failed to serialize embedding index: {e}"))?;
    fs::write(path, json)
        .map_err(|e| format!("failed to write embedding cache {}: {e}", path.display()))
}

/// Cosine-similarity search over indexed chunks, ordered by descending score.
pub fn search<'a>(
    index: &'a EmbeddingIndex,
    query_vec: &[f32],
    top_k: usize,
) -> Vec<(f32, &'a IndexedChunk)> {
    if query_vec.is_empty() || top_k == 0 {
        return Vec::new();
    }
    let query_norm = vector_norm(query_vec);
    if query_norm == 0.0 || !query_norm.is_finite() {
        return Vec::new();
    }
    let mut scored: Vec<(f32, &IndexedChunk)> = Vec::new();
    for chunk in &index.chunks {
        if chunk.vector.len() != query_vec.len() {
            continue;
        }
        let chunk_norm = vector_norm(&chunk.vector);
        if chunk_norm == 0.0 || !chunk_norm.is_finite() {
            continue;
        }
        let dot: f64 = query_vec
            .iter()
            .zip(&chunk.vector)
            .map(|(a, b)| (*a as f64) * (*b as f64))
            .sum();
        let score = (dot / (query_norm * chunk_norm)) as f32;
        if score.is_finite() {
            scored.push((score, chunk));
        }
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.path.cmp(&b.1.path))
            .then_with(|| a.1.start_line.cmp(&b.1.start_line))
            .then_with(|| a.1.end_line.cmp(&b.1.end_line))
    });
    scored.truncate(top_k);
    scored
}

/// Formats search results as `// path:start-end (score 0.87)` blocks.
pub fn format_results(results: &[(f32, &IndexedChunk)], max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for (score, chunk) in results {
        if used >= max_chars {
            break;
        }
        let score = if *score == 0.0 { 0.0f32 } else { *score };
        let block = format!(
            "// {}:{}-{} (score {:.2})\n{}\n\n",
            chunk.path,
            chunk.start_line,
            chunk.end_line,
            score,
            chunk.text.trim_end()
        );
        let block_chars = block.chars().count();
        let remaining = max_chars - used;
        if block_chars <= remaining {
            out.push_str(&block);
            used += block_chars;
        } else {
            if used == 0 {
                out.extend(block.chars().take(remaining));
            }
            break;
        }
    }
    out
}

enum Candidate {
    Ready(IndexedChunk),
    Pending {
        path: String,
        start_line: usize,
        end_line: usize,
        text: String,
    },
}

fn validate_config(cfg: &EmbeddingConfig) -> Result<(), String> {
    if cfg.base_url.trim().is_empty() {
        return Err("embedding base_url is empty".to_owned());
    }
    if cfg.model.trim().is_empty() {
        return Err("embedding model is empty".to_owned());
    }
    Ok(())
}

async fn post_json(
    http: &reqwest::Client,
    cfg: &EmbeddingConfig,
    endpoint: &str,
    body: &Value,
) -> Result<Value, String> {
    let mut builder = http.post(endpoint).json(body);
    if !cfg.ollama && !cfg.api_key.trim().is_empty() {
        builder = builder.bearer_auth(cfg.api_key.trim());
    }
    let result = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let response = builder
            .send()
            .await
            .map_err(|e| format!("embedding request failed: {e}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| format!("embedding response read failed: {e}"))?;
        Ok::<(reqwest::StatusCode, String), String>((status, text))
    })
    .await;
    let (status, text) = match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            return Err(format!(
                "embedding request timed out after {}s",
                REQUEST_TIMEOUT.as_secs()
            ))
        }
    };
    if !status.is_success() {
        return Err(format!(
            "embedding API HTTP {}: {}",
            status.as_u16(),
            extract_error_message(&text)
        ));
    }
    serde_json::from_str::<Value>(&text)
        .map_err(|e| format!("invalid embedding response JSON: {e}"))
}

fn parse_openai_embeddings(value: &Value) -> Result<Vec<Vec<f32>>, String> {
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` in OpenAI embedding response".to_owned())?;
    let mut entries: Vec<(usize, usize, Vec<f32>)> = Vec::with_capacity(data.len());
    for (position, item) in data.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(Value::as_u64)
            .map(|i| i as usize)
            .unwrap_or(position);
        let embedding = item
            .get("embedding")
            .ok_or_else(|| "missing `embedding` in OpenAI embedding response".to_owned())?;
        entries.push((index, position, parse_vector(embedding)?));
    }
    entries.sort_by_key(|(index, position, _)| (*index, *position));
    Ok(entries.into_iter().map(|(_, _, vector)| vector).collect())
}

fn parse_ollama_embeddings(value: &Value) -> Result<Vec<Vec<f32>>, String> {
    if let Some(embeddings) = value.get("embeddings").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(embeddings.len());
        for embedding in embeddings {
            out.push(parse_vector(embedding)?);
        }
        return Ok(out);
    }
    if let Some(embedding) = value.get("embedding") {
        return Ok(vec![parse_vector(embedding)?]);
    }
    Err("missing `embeddings` in Ollama embedding response".to_owned())
}

fn parse_vector(value: &Value) -> Result<Vec<f32>, String> {
    let array = value
        .as_array()
        .ok_or_else(|| "embedding is not an array".to_owned())?;
    let mut vector = Vec::with_capacity(array.len());
    for item in array {
        let number = item
            .as_f64()
            .ok_or_else(|| "embedding contains a non-numeric value".to_owned())?;
        vector.push(number as f32);
    }
    Ok(vector)
}

fn extract_error_message(body: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if let Some(message) = value.pointer("/error/message").and_then(Value::as_str) {
            return message.to_owned();
        }
        if let Some(message) = value.get("error").and_then(Value::as_str) {
            return message.to_owned();
        }
        if let Some(message) = value.get("message").and_then(Value::as_str) {
            return message.to_owned();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty error response".to_owned()
    } else {
        trimmed.chars().take(300).collect()
    }
}

fn collect_workspace_files(workspace: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut builder = WalkBuilder::new(workspace);
    builder
        .hidden(true)
        .git_ignore(true)
        .require_git(false)
        .add_custom_ignore_filename(".winc-completeignore")
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                let name = entry.file_name().to_string_lossy();
                return !is_skipped_dir(&name);
            }
            true
        });
    for entry in builder.build().filter_map(Result::ok) {
        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            files.push(entry.into_path());
        }
    }
    files
}

fn is_skipped_dir(name: &str) -> bool {
    SKIPPED_DIRS
        .iter()
        .any(|skipped| name.eq_ignore_ascii_case(skipped))
}

fn read_text_file(path: &Path) -> Option<(FileStamp, String)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return None;
    }
    if bytes.contains(&0) {
        return None;
    }
    let hash = hash_bytes(&bytes);
    let size = bytes.len() as u64;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let text = String::from_utf8(bytes).ok()?;
    Some((
        FileStamp {
            mtime_ms,
            size,
            hash,
        },
        text,
    ))
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn vector_norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|value| (*value as f64) * (*value as f64))
        .sum::<f64>()
        .sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    type MockHandler = Arc<dyn Fn(&str, &str) -> (u16, String) + Send + Sync>;
    type RequestLog = Arc<Mutex<Vec<(String, Value)>>>;

    fn temp_path(name: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "winc_complete_embeddings_{name}_{}_{id}",
            std::process::id()
        ))
    }

    async fn spawn_mock_server(handler: MockHandler) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_length = 0usize;
                    loop {
                        let Ok(n) = socket.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = find_bytes(&buf, b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let head = String::from_utf8_lossy(&buf[..pos]);
                                for line in head.lines() {
                                    if let Some((name, value)) = line.split_once(':') {
                                        if name.eq_ignore_ascii_case("content-length") {
                                            content_length = value.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if buf.len() >= end + content_length {
                                break;
                            }
                        }
                    }
                    let Some(end) = header_end else {
                        return;
                    };
                    let head = String::from_utf8_lossy(&buf[..end - 4]).to_string();
                    let body_end = buf.len().min(end + content_length);
                    let body = String::from_utf8_lossy(&buf[end..body_end]).to_string();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_owned();
                    let (status, response_body) = handler(&path, &body);
                    let reason = match status {
                        200 => "OK",
                        400 => "Bad Request",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                        response_body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), handle)
    }

    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    #[test]
    fn chunks_lines_with_overlap_and_skips_blank() {
        let text = (1..=50)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let chunks = chunk_text(&text, 40);
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].0, chunks[0].1), (1, 40));
        assert_eq!((chunks[1].0, chunks[1].1), (33, 50));
        let first_lines: Vec<&str> = chunks[0].2.lines().collect();
        let second_lines: Vec<&str> = chunks[1].2.lines().collect();
        assert_eq!(first_lines.len(), 40);
        assert_eq!(second_lines.len(), 18);
        assert_eq!(&first_lines[32..40], &second_lines[0..8]);
        assert!(chunks[0].2.starts_with("line 1\n"));
        assert!(chunks[1].2.ends_with("line 50"));
        assert!(chunk_text("", 40).is_empty());
        assert!(chunk_text("   \n\t\n", 40).is_empty());
        assert!(chunk_text("line 1\nline 2", 0).is_empty());

        let mut lines = vec![""; 44];
        lines.push("code();");
        let blank_then_code = lines.join("\n");
        let chunks = chunk_text(&blank_then_code, 40);
        assert_eq!(chunks.len(), 1);
        assert_eq!((chunks[0].0, chunks[0].1), (33, 45));
        assert!(chunks[0].2.ends_with("code();"));
    }

    #[test]
    fn searches_cosine_and_skips_invalid_vectors() {
        let make = |path: &str, vector: Vec<f32>| IndexedChunk {
            path: path.to_owned(),
            start_line: 1,
            end_line: 2,
            text: "text".to_owned(),
            vector,
        };
        let index = EmbeddingIndex {
            model: "m".to_owned(),
            files: BTreeMap::new(),
            chunks: vec![
                make("src/c.rs", vec![0.0, 1.0]),
                make("src/a.rs", vec![1.0, 0.0]),
                make("src/b.rs", vec![0.8, 0.6]),
                make("src/zero.rs", vec![0.0, 0.0]),
                make("src/mismatch.rs", vec![1.0, 0.0, 0.0]),
            ],
        };
        let results = search(&index, &[1.0, 0.0], 10);
        assert_eq!(results.len(), 3);
        assert_eq!(results[0].1.path, "src/a.rs");
        assert!((results[0].0 - 1.0).abs() < 1e-5);
        assert_eq!(results[1].1.path, "src/b.rs");
        assert!((results[1].0 - 0.8).abs() < 1e-5);
        assert_eq!(results[2].1.path, "src/c.rs");
        assert!(results[2].0.abs() < 1e-5);
        let top1 = search(&index, &[1.0, 0.0], 1);
        assert_eq!(top1.len(), 1);
        assert_eq!(top1[0].1.path, "src/a.rs");
        assert!(search(&index, &[0.0, 0.0], 5).is_empty());
        assert!(search(&index, &[], 5).is_empty());
        assert!(search(&index, &[1.0, 0.0], 0).is_empty());
    }

    #[test]
    fn saves_and_loads_index() {
        let dir = temp_path("cache_dir");
        let path = dir.join("nested/index.json");
        let mut files = BTreeMap::new();
        files.insert(
            "src/main.rs".to_owned(),
            FileStamp {
                mtime_ms: 123,
                size: 45,
                hash: 0xdead_beef,
            },
        );
        let index = EmbeddingIndex {
            model: "model-x".to_owned(),
            files,
            chunks: vec![IndexedChunk {
                path: "src/main.rs".to_owned(),
                start_line: 1,
                end_line: 3,
                text: "fn main() {}".to_owned(),
                vector: vec![0.5, -0.25],
            }],
        };
        save_index(&path, &index).unwrap();
        let loaded = load_index(&path).unwrap();
        assert_eq!(loaded.model, index.model);
        assert_eq!(loaded.files, index.files);
        assert_eq!(loaded.chunks, index.chunks);
        assert!(load_index(&temp_path("missing_index.json")).is_none());
        fs::write(&path, b"not json").unwrap();
        assert!(load_index(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_results_with_header_and_truncates() {
        let chunks = [
            IndexedChunk {
                path: "src/a.rs".to_owned(),
                start_line: 1,
                end_line: 2,
                text: "fn a() {\n}\n".to_owned(),
                vector: vec![1.0],
            },
            IndexedChunk {
                path: "src/b.rs".to_owned(),
                start_line: 10,
                end_line: 11,
                text: "fn b() {}".to_owned(),
                vector: vec![0.5],
            },
        ];
        let results = [(0.87f32, &chunks[0]), (0.5f32, &chunks[1])];
        let out = format_results(&results, 1000);
        assert!(out.contains("// src/a.rs:1-2 (score 0.87)"), "out: {out}");
        assert!(out.contains("fn a() {"), "out: {out}");
        assert!(out.contains("// src/b.rs:10-11 (score 0.50)"), "out: {out}");
        let truncated = format_results(&results, 24);
        assert_eq!(truncated.chars().count(), 24);
        assert!(
            truncated.starts_with("// src/a.rs:1-2 (score "),
            "out: {truncated}"
        );
        assert!(format_results(&results, 0).is_empty());
        assert!(format_results(&results[..0], 100).is_empty());
        let second_start = out.find("// src/b.rs").unwrap();
        let only_first = format_results(&results, second_start);
        assert!(only_first.contains("src/a.rs"));
        assert!(!only_first.contains("src/b.rs"));
    }

    #[tokio::test]
    async fn fetch_embeddings_openai_batches_and_parses_response() {
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let handler: MockHandler = Arc::new(move |path: &str, body: &str| {
            let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            log.lock().unwrap().push((path.to_owned(), value.clone()));
            let inputs = value
                .get("input")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut data: Vec<Value> = inputs
                .iter()
                .enumerate()
                .map(|(i, input)| {
                    let len = input.as_str().map(str::len).unwrap_or(0) as f32;
                    json!({"index": i, "embedding": [len, i as f32]})
                })
                .collect();
            data.reverse();
            (200, json!({"data": data}).to_string())
        });
        let (base, server) = spawn_mock_server(handler).await;
        let cfg = EmbeddingConfig {
            model: "embed-model".to_owned(),
            base_url: format!("{base}/v1/"),
            api_key: "test-key".to_owned(),
            ollama: false,
            cache_path: temp_path("openai_cache.json"),
        };
        let inputs: Vec<String> = (0..33).map(|i| format!("text-{i}")).collect();
        let vectors = fetch_embeddings(&reqwest::Client::new(), &cfg, &inputs)
            .await
            .unwrap();
        assert_eq!(vectors.len(), 33);
        for (i, vector) in vectors.iter().enumerate() {
            assert_eq!(vector.len(), 2);
            assert_eq!(vector[0], inputs[i].len() as f32);
            assert_eq!(vector[1], (i % 32) as f32);
        }
        let recorded = requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert!(recorded.iter().all(|(path, _)| path == "/v1/embeddings"));
        assert_eq!(recorded[0].1["model"], json!("embed-model"));
        assert_eq!(recorded[0].1["input"].as_array().unwrap().len(), 32);
        assert_eq!(recorded[1].1["input"].as_array().unwrap().len(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn fetch_embeddings_ollama_embed_response() {
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let handler: MockHandler = Arc::new(move |path: &str, body: &str| {
            let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            log.lock().unwrap().push((path.to_owned(), value.clone()));
            let inputs = value
                .get("input")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let embeddings: Vec<Value> = inputs
                .iter()
                .enumerate()
                .map(|(i, input)| {
                    let len = input.as_str().map(str::len).unwrap_or(0) as f32;
                    json!([len, 2.0 + i as f32])
                })
                .collect();
            (200, json!({"embeddings": embeddings}).to_string())
        });
        let (base, server) = spawn_mock_server(handler).await;
        let cfg = EmbeddingConfig {
            model: "nomic-embed-text".to_owned(),
            base_url: format!("{base}/"),
            api_key: String::new(),
            ollama: true,
            cache_path: temp_path("ollama_cache.json"),
        };
        let inputs = vec!["alpha".to_owned(), "beta".to_owned()];
        let vectors = fetch_embeddings(&reqwest::Client::new(), &cfg, &inputs)
            .await
            .unwrap();
        assert_eq!(vectors, vec![vec![5.0, 2.0], vec![4.0, 3.0]]);
        let recorded = requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].0, "/api/embed");
        assert_eq!(recorded[0].1["model"], json!("nomic-embed-text"));
        server.abort();
    }

    #[tokio::test]
    async fn fetch_embeddings_ollama_legacy_response() {
        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let handler: MockHandler = Arc::new(move |path: &str, body: &str| {
            let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            log.lock().unwrap().push((path.to_owned(), value.clone()));
            let prompt = value.get("prompt").and_then(Value::as_str).unwrap_or("");
            (
                200,
                json!({"embedding": [prompt.len() as f32, 7.0]}).to_string(),
            )
        });
        let (base, server) = spawn_mock_server(handler).await;
        let cfg = EmbeddingConfig {
            model: "legacy-model".to_owned(),
            base_url: format!("{base}/api/embeddings"),
            api_key: String::new(),
            ollama: true,
            cache_path: temp_path("ollama_legacy_cache.json"),
        };
        let inputs = vec!["one".to_owned(), "three".to_owned()];
        let vectors = fetch_embeddings(&reqwest::Client::new(), &cfg, &inputs)
            .await
            .unwrap();
        assert_eq!(vectors, vec![vec![3.0, 7.0], vec![5.0, 7.0]]);
        let recorded = requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert!(recorded.iter().all(|(path, _)| path == "/api/embeddings"));
        assert_eq!(recorded[0].1["prompt"], json!("one"));
        assert_eq!(recorded[1].1["prompt"], json!("three"));
        server.abort();
    }

    #[tokio::test]
    async fn fetch_embeddings_reports_http_errors_and_invalid_config() {
        let handler: MockHandler =
            Arc::new(|_path, _body| (500, json!({"error": {"message": "boom"}}).to_string()));
        let (base, server) = spawn_mock_server(handler).await;
        let cfg = EmbeddingConfig {
            model: "m".to_owned(),
            base_url: format!("{base}/v1"),
            api_key: String::new(),
            ollama: false,
            cache_path: temp_path("error_cache.json"),
        };
        let err = fetch_embeddings(&reqwest::Client::new(), &cfg, &["x".to_owned()])
            .await
            .unwrap_err();
        assert!(err.contains("500"), "err: {err}");
        assert!(err.contains("boom"), "err: {err}");
        server.abort();

        let no_base = EmbeddingConfig {
            base_url: "  ".to_owned(),
            ..cfg.clone()
        };
        assert!(
            fetch_embeddings(&reqwest::Client::new(), &no_base, &["x".to_owned()])
                .await
                .is_err()
        );
        let no_model = EmbeddingConfig {
            model: " ".to_owned(),
            ..cfg
        };
        assert!(
            fetch_embeddings(&reqwest::Client::new(), &no_model, &["x".to_owned()])
                .await
                .is_err()
        );
        assert!(fetch_embeddings(&reqwest::Client::new(), &no_model, &[])
            .await
            .is_err());
    }

    #[tokio::test]
    async fn indexes_workspace_and_reuses_cache_incrementally() {
        let root = temp_path("workspace");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::write(
            root.join("src/a.rs"),
            "fn a() {\n    let marker_a = 1;\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("src/b.rs"),
            "fn b() {\n    let marker_b = 2;\n}\n",
        )
        .unwrap();
        fs::write(root.join("src/big.txt"), vec![b'a'; 300 * 1024]).unwrap();
        fs::write(root.join("src/blob.bin"), [0u8, 1, 2, 255]).unwrap();
        fs::write(root.join(".env"), "SECRET=1\n").unwrap();
        fs::write(root.join("node_modules/pkg.js"), "module.exports = 1;\n").unwrap();
        fs::write(root.join("dist/out.js"), "console.log(1);\n").unwrap();
        fs::write(root.join(".winc-completeignore"), "ignored.rs\n").unwrap();
        fs::write(root.join("ignored.rs"), "fn ignored() {}\n").unwrap();
        fs::write(root.join(".gitignore"), "gitignored.rs\n").unwrap();
        fs::write(root.join("gitignored.rs"), "fn gitignored() {}\n").unwrap();

        let requests: RequestLog = Arc::new(Mutex::new(Vec::new()));
        let phase = Arc::new(AtomicBool::new(false));
        let handler: MockHandler = {
            let requests = requests.clone();
            let phase = phase.clone();
            Arc::new(move |path: &str, body: &str| {
                let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                requests
                    .lock()
                    .unwrap()
                    .push((path.to_owned(), value.clone()));
                let inputs = value
                    .get("input")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let data: Vec<Value> = inputs
                    .iter()
                    .enumerate()
                    .map(|(i, input)| {
                        let text = input.as_str().unwrap_or("");
                        let embedding = if phase.load(Ordering::SeqCst) {
                            json!([999.0, 2.0])
                        } else {
                            json!([text.len() as f32, 1.0])
                        };
                        json!({"index": i, "embedding": embedding})
                    })
                    .collect();
                (200, json!({"data": data}).to_string())
            })
        };
        let (base, server) = spawn_mock_server(handler).await;
        let cache_path = temp_path("workspace_cache.json");
        let cfg = EmbeddingConfig {
            model: "workspace-model".to_owned(),
            base_url: format!("{base}/v1"),
            api_key: String::new(),
            ollama: false,
            cache_path: cache_path.clone(),
        };

        let first = index_workspace(&reqwest::Client::new(), &cfg, &root)
            .await
            .unwrap();
        assert_eq!(first.model, "workspace-model");
        let paths: Vec<&str> = first.files.keys().map(String::as_str).collect();
        assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);
        assert_eq!(first.chunks.len(), 2);
        assert!(first.chunks.iter().any(|chunk| chunk.path == "src/a.rs"));
        assert!(first.chunks.iter().any(|chunk| chunk.path == "src/b.rs"));
        assert!(cache_path.is_file());
        let loaded = load_index(&cache_path).unwrap();
        assert_eq!(loaded.model, first.model);
        assert_eq!(loaded.files, first.files);
        assert_eq!(loaded.chunks.len(), first.chunks.len());

        let top = search(&first, &first.chunks[0].vector, 1);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].1.path, first.chunks[0].path);
        assert!((top[0].0 - 1.0).abs() < 1e-5);

        let recorded = requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].1["input"].as_array().unwrap().len(), 2);
        let saved_b_vector = first
            .chunks
            .iter()
            .find(|chunk| chunk.path == "src/b.rs")
            .unwrap()
            .vector
            .clone();

        requests.lock().unwrap().clear();
        phase.store(true, Ordering::SeqCst);
        fs::write(
            root.join("src/a.rs"),
            "fn a() {\n    let marker_a = 99;\n    let extra = true;\n}\n",
        )
        .unwrap();
        let second = index_workspace(&reqwest::Client::new(), &cfg, &root)
            .await
            .unwrap();
        assert_eq!(second.files.len(), 2);
        let recorded = requests.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1);
        let inputs: Vec<String> = recorded[0].1["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_owned())
            .collect();
        assert!(inputs.iter().any(|text| text.contains("marker_a")));
        assert!(!inputs.iter().any(|text| text.contains("marker_b")));
        let a_chunk = second
            .chunks
            .iter()
            .find(|chunk| chunk.path == "src/a.rs")
            .unwrap();
        assert_eq!(a_chunk.vector, vec![999.0, 2.0]);
        let b_chunk = second
            .chunks
            .iter()
            .find(|chunk| chunk.path == "src/b.rs")
            .unwrap();
        assert_eq!(b_chunk.vector, saved_b_vector);

        server.abort();
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_file(&cache_path);
    }
}
