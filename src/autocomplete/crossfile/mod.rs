//! Cross-file context engine: LSP-resolved definitions, recently edited ranges, open
//! tabs, workspace-bounded imports and BM25-ranked snippets, assembled into a
//! KV-cache-stable header (pinned per line bucket / epoch / budget).

mod bm25;
mod imports;
mod lsp;
mod snippets;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::autocomplete::lsp_context::{format_display_path, LspDefinitionEntry, LspDiagnostic};
use crate::host::documents::{DocumentState, DocumentStore};
use crate::privacy::SensitiveMatcher;
use crate::rpc::Position;

use bm25::{build_query, retrieve_snippets};
use imports::{path_within, resolve_import_paths};
use snippets::{extract_lines_around, rope_prefix_chars, truncate_lines_to_chars};

const MAX_DISK_FILE_BYTES: u64 = 64 * 1024;
const PIN_LINE_BUCKET: usize = 16;
const PIN_TTL: Duration = Duration::from_secs(45);
const LSP_TTL: Duration = Duration::from_secs(60);
const RECENT_EDIT_MAX: usize = 16;
const RECENT_EDIT_RADIUS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSnippet {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone)]
struct RecentEdit {
    doc: u64,
    position: Position,
}

struct PinnedHeader {
    document: u64,
    line_bucket: usize,
    epoch: u64,
    budget: usize,
    created_at: Instant,
    header: String,
}

struct CandidateSource {
    display_path: String,
    content: String,
    path: Option<PathBuf>,
}

pub struct ContextEngine {
    workspace_root: Option<PathBuf>,
    lsp_defs: VecDeque<(LspDefinitionEntry, Instant)>,
    diagnostics: VecDeque<(u64, Vec<LspDiagnostic>, Instant)>,
    recent_edits: VecDeque<RecentEdit>,
    disk_cache: HashMap<PathBuf, String>,
    epoch: u64,
    pinned: Option<PinnedHeader>,
}

impl Default for ContextEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ContextEngine {
    pub fn new() -> Self {
        Self {
            workspace_root: None,
            lsp_defs: VecDeque::new(),
            diagnostics: VecDeque::new(),
            recent_edits: VecDeque::new(),
            disk_cache: HashMap::new(),
            epoch: 0,
            pinned: None,
        }
    }

    pub fn set_workspace_root(&mut self, root: Option<PathBuf>) {
        if self.workspace_root != root {
            self.workspace_root = root;
            self.disk_cache.clear();
            self.lsp_defs.clear();
            self.diagnostics.clear();
            self.recent_edits.clear();
            self.bump_epoch();
        }
    }

    pub fn bump_epoch(&mut self) {
        self.epoch += 1;
        self.pinned = None;
    }

    pub fn record_edit(&mut self, doc: u64, position: Position) {
        if self
            .recent_edits
            .front()
            .is_some_and(|e| e.doc == doc && e.position.line == position.line)
        {
            return;
        }
        self.recent_edits.push_front(RecentEdit { doc, position });
        while self.recent_edits.len() > RECENT_EDIT_MAX {
            self.recent_edits.pop_back();
        }
    }

    pub fn read_disk_cached(&mut self, path: &Path) -> Option<String> {
        if let Some(root) = &self.workspace_root {
            if !path_within(path, root) {
                return None;
            }
        }
        if let Some(content) = self.disk_cache.get(path) {
            return Some(content.clone());
        }
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_DISK_FILE_BYTES {
            return None;
        }
        let content = fs::read_to_string(path).ok()?;
        self.disk_cache.insert(path.to_path_buf(), content.clone());
        Some(content)
    }

    /// Builds the cross-file context header for a completion at `position`.
    pub fn build_header(
        &mut self,
        doc: &DocumentState,
        position: Position,
        docs: &DocumentStore,
        sensitive: &SensitiveMatcher,
        budget: usize,
        manual: bool,
    ) -> String {
        if budget < 128 {
            return String::new();
        }
        let bucket = position.line / PIN_LINE_BUCKET;
        if !manual {
            if let Some(pin) = &self.pinned {
                if pin.document == doc.id
                    && pin.line_bucket == bucket
                    && pin.epoch == self.epoch
                    && pin.budget == budget
                    && pin.created_at.elapsed() < PIN_TTL
                {
                    return pin.header.clone();
                }
            }
        }
        let header = self.compute_header(doc, position, docs, sensitive, budget);
        self.pinned = Some(PinnedHeader {
            document: doc.id,
            line_bucket: bucket,
            epoch: self.epoch,
            budget,
            created_at: Instant::now(),
            header: header.clone(),
        });
        header
    }

    fn compute_header(
        &mut self,
        doc: &DocumentState,
        position: Position,
        docs: &DocumentStore,
        sensitive: &SensitiveMatcher,
        budget: usize,
    ) -> String {
        let root = self.workspace_root.clone();
        let display = |path: &Path| format_display_path(path, root.as_deref());
        let now = Instant::now();
        self.lsp_defs
            .retain(|(_, at)| now.duration_since(*at) < LSP_TTL);

        let mut blocks: Vec<(String, String)> = Vec::new();
        let mut used = 0usize;

        // 1. LSP-resolved definitions (hover entries only when no definition exists).
        let usable = |e: &&LspDefinitionEntry| {
            let name = e
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            !sensitive.is_sensitive(Some(&e.path), name)
        };
        let mut defs: Vec<&LspDefinitionEntry> = self
            .lsp_defs
            .iter()
            .filter(|(e, _)| !e.hover)
            .map(|(e, _)| e)
            .filter(usable)
            .collect();
        if defs.is_empty() {
            defs = self
                .lsp_defs
                .iter()
                .filter(|(e, _)| e.hover)
                .map(|(e, _)| e)
                .filter(usable)
                .collect();
        }
        defs.sort_by(|a, b| {
            a.display_path
                .cmp(&b.display_path)
                .then(a.start_line.cmp(&b.start_line))
                .then(a.symbol.cmp(&b.symbol))
        });
        defs.dedup_by(|a, b| {
            a.symbol == b.symbol && a.display_path == b.display_path && a.start_line == b.start_line
        });
        let lsp_budget = (budget * 45 / 100).max(256);
        for entry in defs.into_iter().take(3) {
            let content = truncate_lines_to_chars(&entry.content, lsp_budget.min(1200));
            let title = format!("{} ({})", entry.display_path, entry.symbol);
            let block_len = title.chars().count() + content.chars().count() + 8;
            if used + block_len > budget && !blocks.is_empty() {
                break;
            }
            used += block_len;
            blocks.push((title, content));
        }

        // 2. Recently edited ranges in the current document.
        let recent_budget = (budget / 4).max(200);
        let mut recent_positions: Vec<Position> = Vec::new();
        for edit in &self.recent_edits {
            if edit.doc != doc.id {
                continue;
            }
            if recent_positions
                .iter()
                .any(|p| p.line.abs_diff(edit.position.line) <= RECENT_EDIT_RADIUS)
            {
                continue;
            }
            recent_positions.push(edit.position);
            if recent_positions.len() >= 2 {
                break;
            }
        }
        let current_display = doc
            .path
            .as_deref()
            .map(display)
            .unwrap_or_else(|| doc.name.clone());

        // 1b. LSP diagnostics near the cursor.
        let now = Instant::now();
        if let Some((_, items, _)) = self
            .diagnostics
            .iter()
            .find(|(d, _, at)| *d == doc.id && now.duration_since(*at) < LSP_TTL)
        {
            let near: Vec<&LspDiagnostic> = items
                .iter()
                .filter(|d| d.line.abs_diff(position.line) <= 40)
                .take(5)
                .collect();
            if !near.is_empty() {
                let joined = near
                    .iter()
                    .map(|d| {
                        format!(
                            "{current_display}:{}:{}: [{}] {}",
                            d.line, d.column, d.severity, d.message
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let content = truncate_lines_to_chars(&joined, (budget / 4).clamp(200, 800));
                let title = format!("{current_display} (diagnostics)");
                let block_len = title.chars().count() + content.chars().count() + 8;
                if used + block_len <= budget || blocks.is_empty() {
                    used += block_len;
                    blocks.push((title, content));
                }
            }
        }

        for pos in recent_positions {
            if let Some(snippet) = extract_lines_around(&doc.rope, pos.line, RECENT_EDIT_RADIUS) {
                let content = truncate_lines_to_chars(&snippet, recent_budget.min(900));
                let title = format!("{current_display} (recent edits)");
                let block_len = title.chars().count() + content.chars().count() + 8;
                if used + block_len > budget {
                    break;
                }
                used += block_len;
                blocks.push((title, content));
            }
        }

        // 3. BM25-ranked snippets from open tabs and workspace-bounded imports.
        if used < budget {
            let query = build_query(doc, position);
            let mut sources: Vec<CandidateSource> = Vec::new();
            for (id, other) in docs.iter() {
                if *id == doc.id || other.rope.len_chars() == 0 {
                    continue;
                }
                if sensitive.is_sensitive(other.path.as_deref(), &other.name) {
                    continue;
                }
                let content = rope_prefix_chars(&other.rope, MAX_DISK_FILE_BYTES as usize);
                let display_path = other
                    .path
                    .as_deref()
                    .map(display)
                    .unwrap_or_else(|| other.name.clone());
                sources.push(CandidateSource {
                    display_path,
                    content,
                    path: other.path.clone(),
                });
            }
            for path in resolve_import_paths(doc, root.as_deref()) {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if sensitive.is_sensitive(Some(&path), name) {
                    continue;
                }
                if sources.iter().any(|s| s.path.as_ref() == Some(&path)) {
                    continue;
                }
                if let Some(content) = self.read_disk_cached(&path) {
                    sources.push(CandidateSource {
                        display_path: display(&path),
                        content,
                        path: Some(path),
                    });
                }
            }
            let remaining = budget.saturating_sub(used);
            let snippets = retrieve_snippets(&query, &sources, remaining);
            for snippet in snippets {
                let block_len = snippet.path.chars().count() + snippet.content.chars().count() + 8;
                if used + block_len > budget && !blocks.is_empty() {
                    break;
                }
                used += block_len;
                blocks.push((snippet.path, snippet.content));
            }
        }

        let mut header = String::new();
        for (title, content) in blocks {
            header.push_str("// ");
            header.push_str(&title);
            header.push('\n');
            header.push_str(content.trim_end());
            header.push_str("\n\n");
        }
        header
    }
}
