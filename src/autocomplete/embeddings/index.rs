use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use ignore::WalkBuilder;

use crate::privacy::SensitiveMatcher;

use super::cache::{load_index, save_index};
use super::client::{fetch_embeddings, validate_config};
use super::{EmbeddingConfig, EmbeddingIndex, FileStamp, IndexedChunk};

const CHUNK_LINES: usize = 40;
const CHUNK_OVERLAP: usize = 8;
const MAX_FILE_BYTES: u64 = 256 * 1024;
const MAX_INDEX_CHUNKS: usize = 2000;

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

enum Candidate {
    Ready(IndexedChunk),
    Pending {
        path: String,
        start_line: usize,
        end_line: usize,
        text: String,
    },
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
