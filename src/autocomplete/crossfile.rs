//! Cross-file context engine: LSP-resolved definitions, recently edited ranges, open
//! tabs, workspace-bounded imports and BM25-ranked snippets, assembled into a
//! KV-cache-stable header (pinned per line bucket / epoch / budget).

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ropey::Rope;

use crate::autocomplete::lsp_context::{format_display_path, LspDefinitionEntry, LspDiagnostic};
use crate::host::documents::{DocumentState, DocumentStore};
use crate::privacy::SensitiveMatcher;
use crate::rpc::Position;

const MAX_DISK_FILE_BYTES: u64 = 64 * 1024;
const WINDOW_LINES: usize = 24;
const WINDOW_STRIDE: usize = 12;
const MAX_SNIPPETS: usize = 5;
const MAX_IMPORT_FILES: usize = 8;
const PIN_LINE_BUCKET: usize = 16;
const PIN_TTL: Duration = Duration::from_secs(45);
const LSP_TTL: Duration = Duration::from_secs(60);
const RECENT_EDIT_MAX: usize = 16;
const RECENT_EDIT_RADIUS: usize = 5;

const COMMON_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "this",
    "that",
    "from",
    "import",
    "return",
    "function",
    "const",
    "let",
    "var",
    "def",
    "class",
    "self",
    "true",
    "false",
    "none",
    "null",
    "pub",
    "use",
    "fn",
    "struct",
    "enum",
    "impl",
    "mod",
    "crate",
    "super",
    "else",
    "while",
    "match",
    "async",
    "await",
    "try",
    "catch",
    "throw",
    "new",
    "int",
    "str",
    "bool",
    "void",
    "string",
    "number",
    "boolean",
    "any",
    "value",
    "result",
    "error",
    "data",
    "item",
    "items",
    "list",
    "dict",
    "len",
    "print",
    "args",
    "kwargs",
    "type",
    "interface",
    "func",
    "package",
    "end",
    "do",
    "switch",
    "case",
    "break",
    "continue",
    "and",
    "or",
    "not",
    "is",
    "in",
    "of",
    "as",
];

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

    pub fn record_lsp_definition(&mut self, entry: LspDefinitionEntry) {
        self.lsp_defs.retain(|(e, _)| {
            !(e.symbol == entry.symbol
                && e.path == entry.path
                && e.start_line == entry.start_line
                && e.hover == entry.hover)
        });
        self.lsp_defs.push_front((entry, Instant::now()));
        while self.lsp_defs.len() > 24 {
            self.lsp_defs.pop_back();
        }
        self.pinned = None;
    }

    pub fn clear_lsp_defs(&mut self) {
        self.lsp_defs.clear();
        self.diagnostics.clear();
        self.pinned = None;
    }

    pub fn record_diagnostics(&mut self, doc: u64, items: Vec<LspDiagnostic>) {
        self.diagnostics.retain(|(d, _, _)| *d != doc);
        self.diagnostics.push_front((doc, items, Instant::now()));
        while self.diagnostics.len() > 4 {
            self.diagnostics.pop_back();
        }
        self.pinned = None;
    }

    /// True when diagnostics for `doc` were fetched recently, so prefetch can be skipped.
    pub fn has_recent_diagnostics(&self, doc: u64) -> bool {
        let now = Instant::now();
        self.diagnostics
            .iter()
            .any(|(d, _, at)| *d == doc && now.duration_since(*at) < Duration::from_secs(30))
    }

    /// True when a recent (within 30s) LSP entry exists for `symbol`, so duplicate
    /// prefetch requests can be skipped.
    pub fn has_recent_lsp_symbol(&self, symbol: &str) -> bool {
        let now = Instant::now();
        self.lsp_defs
            .iter()
            .any(|(e, at)| e.symbol == symbol && now.duration_since(*at) < Duration::from_secs(30))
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

fn rope_prefix_chars(rope: &Rope, max_chars: usize) -> String {
    let end = rope.len_chars().min(max_chars);
    rope.slice(0..end).to_string()
}

fn extract_lines_around(rope: &Rope, line_1based: usize, radius: usize) -> Option<String> {
    let line_idx = line_1based.checked_sub(1)?;
    let len_lines = rope.len_lines();
    if line_idx >= len_lines {
        return None;
    }
    let start = line_idx.saturating_sub(radius);
    let end = (line_idx + radius + 1).min(len_lines);
    if start >= end {
        return None;
    }
    let start_char = rope.line_to_char(start);
    let end_char = if end >= len_lines {
        rope.len_chars()
    } else {
        rope.line_to_char(end)
    };
    if start_char >= end_char {
        return None;
    }
    let text = rope.slice(start_char..end_char).to_string();
    let text = text.trim_end().to_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn truncate_lines_to_chars(content: &str, max_chars: usize) -> String {
    if content.chars().count() <= max_chars {
        return content.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for line in content.lines() {
        let len = line.chars().count() + 1;
        if used + len > max_chars {
            break;
        }
        out.push_str(line);
        out.push('\n');
        used += len;
    }
    if out.is_empty() {
        return content.chars().take(max_chars).collect();
    }
    out.trim_end_matches('\n').to_owned()
}

// ---------------------------------------------------------------------------
// Import resolution
// ---------------------------------------------------------------------------

fn is_import_like(trimmed: &str) -> bool {
    trimmed.starts_with("import ")
        || trimmed.starts_with("import{")
        || trimmed.starts_with("import(")
        || trimmed.starts_with("from ")
        || trimmed.starts_with("use ")
        || trimmed.starts_with("pub use ")
        || trimmed.starts_with("pub(crate) use ")
        || trimmed.starts_with("extern crate ")
        || trimmed.starts_with("#include ")
        || trimmed.starts_with("using ")
        || trimmed.starts_with("require(")
        || (trimmed.starts_with("const ") && trimmed.contains("require("))
        || (trimmed.starts_with("export ") && trimmed.contains(" from "))
        || (trimmed.starts_with("mod ") && trimmed.ends_with(';'))
}

fn resolve_import_paths(doc: &DocumentState, workspace_root: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(doc_path) = doc.path.as_ref() else {
        return out;
    };
    let Some(doc_dir) = doc_path.parent() else {
        return out;
    };
    let root = workspace_root.unwrap_or(doc_dir);
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let scan_lines = doc.rope.len_lines().min(120);

    for idx in 0..scan_lines {
        let raw = doc.rope.line(idx).to_string();
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // Rust `mod foo;` and `use` statements.
        if let Some(rest) = line.strip_prefix("mod ").and_then(|r| r.strip_suffix(';')) {
            let name = rest.trim();
            if is_simple_module(name) {
                push_candidates(&mut out, &mut seen, doc_dir.join(name), &root_canon);
            }
            continue;
        }
        if line.starts_with("use ")
            || line.starts_with("pub use ")
            || line.starts_with("pub(crate) use ")
        {
            if let Some((module, _)) = parse_rust_use(line) {
                let base = if let Some(rest) = module.strip_prefix("super::") {
                    doc_dir.join(rest.replace("::", "/"))
                } else if let Some(rest) = module.strip_prefix("self::") {
                    doc_dir.join(rest.replace("::", "/"))
                } else if let Some(rest) = module.strip_prefix("crate::") {
                    root.join(rest.replace("::", "/"))
                } else {
                    root.join(module.replace("::", "/"))
                };
                push_candidates(&mut out, &mut seen, base.clone(), &root_canon);
                // Also try crate `src/` layout and doc-relative layout.
                if let Some(rest) = module.strip_prefix("crate::") {
                    push_candidates(
                        &mut out,
                        &mut seen,
                        root.join("src").join(rest.replace("::", "/")),
                        &root_canon,
                    );
                }
                push_candidates(
                    &mut out,
                    &mut seen,
                    doc_dir.join(module.replace("::", "/")),
                    &root_canon,
                );
                if out.len() >= MAX_IMPORT_FILES {
                    return out;
                }
            }
            continue;
        }
        // Python imports.
        if line.starts_with("from ") || line.starts_with("import ") {
            for (module, level) in parse_python_import(line) {
                let mut base = if level > 0 {
                    let mut dir = doc_dir.to_path_buf();
                    for _ in 1..level {
                        dir = dir.parent().map(Path::to_path_buf).unwrap_or(dir);
                    }
                    dir.join(module.replace('.', "/"))
                } else {
                    root.join(module.replace('.', "/"))
                };
                push_candidates(&mut out, &mut seen, base.clone(), &root_canon);
                if level == 0 {
                    base = doc_dir.join(module.replace('.', "/"));
                    push_candidates(&mut out, &mut seen, base, &root_canon);
                }
                if out.len() >= MAX_IMPORT_FILES {
                    return out;
                }
            }
            continue;
        }
        // JS/TS/C/C++ quoted module paths.
        for quoted in extract_quoted_paths(line) {
            if quoted.starts_with('.') || line.starts_with("#include") {
                let base = doc_dir.join(&quoted);
                push_candidates(&mut out, &mut seen, base, &root_canon);
                if out.len() >= MAX_IMPORT_FILES {
                    return out;
                }
            }
        }
    }
    out
}

fn is_simple_module(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_rust_use(line: &str) -> Option<(String, String)> {
    let rest = line
        .strip_prefix("pub(crate) use ")
        .or_else(|| line.strip_prefix("pub use "))
        .or_else(|| line.strip_prefix("use "))?;
    let rest = rest.split(';').next()?.trim();
    let module = rest
        .split('{')
        .next()
        .unwrap_or(rest)
        .trim_end_matches(':')
        .trim();
    if module.is_empty() {
        return None;
    }
    let first = module.split("::").next().unwrap_or("");
    if !matches!(first, "crate" | "self" | "super") && module.split("::").count() < 2 {
        // A plain `use foo;` is usually a crate; still try local module files.
    }
    Some((module.to_owned(), String::new()))
}

fn parse_python_import(line: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if let Some(rest) = line.strip_prefix("from ") {
        let Some((module, _)) = rest.split_once(" import ") else {
            return out;
        };
        let module = module.trim();
        let level = module.chars().take_while(|c| *c == '.').count();
        let name = module.trim_start_matches('.').trim();
        if !name.is_empty() {
            out.push((name.to_owned(), level));
        }
    } else if let Some(rest) = line.strip_prefix("import ") {
        for item in rest.split(',') {
            let module = item.split_whitespace().next().unwrap_or("");
            if !module.is_empty() {
                out.push((module.to_owned(), 0));
            }
        }
    }
    out
}

fn extract_quoted_paths(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    for quote in ['\'', '"'] {
        let mut rest = line;
        while let Some(start) = rest.find(quote) {
            let after = &rest[start + 1..];
            let Some(end) = after.find(quote) else {
                break;
            };
            let value = &after[..end];
            if !value.is_empty() {
                out.push(value.to_owned());
            }
            rest = &after[end + 1..];
        }
    }
    out
}

fn push_candidates(
    out: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    base: PathBuf,
    root_canon: &Path,
) {
    let mut candidates = vec![base.clone()];
    if base.extension().is_none() {
        for ext in [
            "rs", "py", "ts", "tsx", "js", "jsx", "go", "c", "h", "cpp", "hpp", "java", "rb",
        ] {
            candidates.push(base.with_extension(ext));
        }
        candidates.push(base.join("mod.rs"));
        candidates.push(base.join("index.ts"));
        candidates.push(base.join("index.tsx"));
        candidates.push(base.join("index.js"));
        candidates.push(base.join("__init__.py"));
    }
    for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        let Ok(canon) = candidate.canonicalize() else {
            continue;
        };
        if !canon.starts_with(root_canon) {
            continue;
        }
        if seen.insert(canon.clone()) {
            out.push(candidate);
            if out.len() >= MAX_IMPORT_FILES {
                return;
            }
        }
    }
}

fn path_within(path: &Path, root: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s).to_owned();
        if cfg!(windows) {
            s.to_ascii_lowercase()
        } else {
            s
        }
    };
    norm(path).starts_with(&norm(root))
}

// ---------------------------------------------------------------------------
// BM25-style retrieval
// ---------------------------------------------------------------------------

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|s| s.len() >= 3)
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| !COMMON_WORDS.contains(&s.as_str()))
        .collect()
}

fn tokenize_counts(text: &str) -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    for token in tokenize(text) {
        *counts.entry(token).or_insert(0) += 1;
    }
    counts
}

fn add_query_terms(weights: &mut HashMap<String, f64>, text: &str, weight: f64) {
    for token in tokenize(text) {
        let entry = weights.entry(token).or_insert(0.0);
        if weight > *entry {
            *entry = weight;
        }
    }
}

fn build_query(doc: &DocumentState, position: Position) -> HashMap<String, f64> {
    let mut weights = HashMap::new();
    let Some(cursor) = doc.position_to_char(position) else {
        return weights;
    };
    let line_idx = doc.rope.char_to_line(cursor);
    let line_start = doc.rope.line_to_char(line_idx);
    let current_prefix = doc.rope.slice(line_start..cursor).to_string();
    add_query_terms(&mut weights, &current_prefix, 2.0);
    for back in 1..=3 {
        if line_idx >= back {
            let line = doc.rope.line(line_idx - back).to_string();
            add_query_terms(&mut weights, &line, 1.0);
        }
    }
    for idx in 0..doc.rope.len_lines().min(40) {
        let line = doc.rope.line(idx).to_string();
        if is_import_like(line.trim()) {
            add_query_terms(&mut weights, &line, 0.4);
        }
    }
    weights
}

fn term_matches(token: &str, term: &str) -> bool {
    token == term || (term.len() >= 4 && token.starts_with(term))
}

fn tf_for(counts: &HashMap<String, usize>, term: &str) -> f64 {
    let mut tf = 0.0;
    for (token, count) in counts {
        if term_matches(token, term) {
            tf += *count as f64;
        }
    }
    tf
}

fn retrieve_snippets(
    query: &HashMap<String, f64>,
    sources: &[CandidateSource],
    budget_chars: usize,
) -> Vec<ContextSnippet> {
    if query.is_empty() || budget_chars < 128 {
        return Vec::new();
    }
    struct Window {
        source_idx: usize,
        start_line: usize,
        end_line: usize,
        score: f64,
    }

    let mut windows: Vec<(Window, HashMap<String, usize>)> = Vec::new();
    for (si, source) in sources.iter().enumerate() {
        let lines: Vec<&str> = source.content.lines().collect();
        if lines.is_empty() {
            continue;
        }
        let mut start = 0usize;
        while start < lines.len() {
            let end = (start + WINDOW_LINES).min(lines.len());
            let text = lines[start..end].join("\n");
            let counts = tokenize_counts(&text);
            let any = query.keys().any(|term| tf_for(&counts, term) > 0.0);
            if any {
                windows.push((
                    Window {
                        source_idx: si,
                        start_line: start,
                        end_line: end,
                        score: 0.0,
                    },
                    counts,
                ));
            }
            if end == lines.len() {
                break;
            }
            start += WINDOW_STRIDE;
        }
    }
    if windows.is_empty() {
        return Vec::new();
    }
    let n = windows.len() as f64;
    let mut term_df: HashMap<&str, f64> = HashMap::new();
    for term in query.keys() {
        let df = windows
            .iter()
            .filter(|(_, counts)| tf_for(counts, term) > 0.0)
            .count() as f64;
        term_df.insert(term.as_str(), df.max(1.0));
    }
    for (window, counts) in &mut windows {
        let doc_len = ((window.end_line - window.start_line) * 8).max(1) as f64;
        let mut score = 0.0;
        for (term, weight) in query {
            let tf = tf_for(counts, term);
            if tf == 0.0 {
                continue;
            }
            let df = *term_df.get(term.as_str()).unwrap_or(&1.0);
            let idf = (1.0 + (n - df + 0.5) / (df + 0.5)).ln();
            let denom = tf + 1.2 * (1.0 - 0.75 + 0.75 * doc_len / 60.0);
            score += weight * idf * (tf * 2.2) / denom;
        }
        window.score = score;
    }

    let mut best: HashMap<usize, Window> = HashMap::new();
    for (window, _) in windows {
        let replace = match best.get(&window.source_idx) {
            Some(previous) => window.score > previous.score,
            None => true,
        };
        if replace {
            best.insert(window.source_idx, window);
        }
    }
    let mut ranked: Vec<Window> = best.into_values().filter(|w| w.score > 0.0).collect();
    ranked.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.source_idx.cmp(&b.source_idx))
    });

    let per_snippet_budget = (budget_chars / 2).max(256);
    let mut picked: Vec<(String, String)> = Vec::new();
    let mut used = 0usize;
    for window in ranked.into_iter().take(MAX_SNIPPETS) {
        let source = &sources[window.source_idx];
        let lines: Vec<&str> = source.content.lines().collect();
        let content = lines[window.start_line..window.end_line].join("\n");
        let content = truncate_lines_to_chars(&content, per_snippet_budget);
        let block_len = source.display_path.chars().count() + content.chars().count() + 8;
        if used + block_len > budget_chars && !picked.is_empty() {
            continue;
        }
        used += block_len;
        picked.push((source.display_path.clone(), content));
    }
    // Deterministic order so the prefix stays byte-identical across keystrokes.
    picked.sort_by(|a, b| a.0.cmp(&b.0));
    picked
        .into_iter()
        .map(|(path, content)| ContextSnippet { path, content })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc_state(id: u64, path: &str, text: &str) -> DocumentState {
        DocumentState {
            id,
            revision: 1,
            path: Some(PathBuf::from(path)),
            name: Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_owned(),
            language: "python".into(),
            read_only: false,
            rope: Rope::from_str(text),
            desynced: false,
        }
    }

    #[test]
    fn retrieves_open_tab_and_recent_edits() {
        let mut docs = DocumentStore::default();
        docs.open_from_params(&json!({
            "document": 1,
            "revision": 1,
            "name": "main.py",
            "path": "C:\\repo\\src\\main.py",
            "language": "python",
            "readOnly": false,
            "text": "def add(a, b):\n    return helper_value\n"
        }))
        .unwrap();
        docs.open_from_params(&json!({
            "document": 2,
            "revision": 1,
            "name": "helpers.py",
            "path": "C:\\repo\\src\\helpers.py",
            "language": "python",
            "readOnly": false,
            "text": "def helper_value():\n    return 42\n"
        }))
        .unwrap();

        let mut ctx = ContextEngine::new();
        ctx.set_workspace_root(Some(PathBuf::from("C:\\repo")));
        let sensitive = SensitiveMatcher::new();
        let current = docs.get(1).unwrap().clone();
        let pos = Position {
            line: 2,
            column: 24,
        }; // end of "    return helper_value"
        ctx.record_edit(
            1,
            Position {
                line: 2,
                column: 12,
            },
        );
        let header = ctx.build_header(&current, pos, &docs, &sensitive, 4096, true);
        assert!(header.contains("helper_value"), "header: {header}");
        assert!(header.contains("helpers.py"), "header: {header}");
        assert!(header.contains("recent edits"), "header: {header}");

        // Diagnostics near the cursor are included; far-away ones are omitted.
        ctx.record_diagnostics(
            1,
            vec![
                LspDiagnostic {
                    line: 2,
                    column: 5,
                    severity: "error",
                    message: "undefined name `helper_value`".into(),
                },
                LspDiagnostic {
                    line: 200,
                    column: 1,
                    severity: "warning",
                    message: "far away warning".into(),
                },
            ],
        );
        let header = ctx.build_header(&current, pos, &docs, &sensitive, 4096, true);
        assert!(header.contains("(diagnostics)"), "header: {header}");
        assert!(
            header.contains("[error] undefined name"),
            "header: {header}"
        );
        assert!(!header.contains("far away warning"), "header: {header}");
        assert!(ctx.has_recent_diagnostics(1));
    }

    #[test]
    fn excludes_sensitive_open_tabs() {
        let mut docs = DocumentStore::default();
        docs.open_from_params(&json!({
            "document": 1, "revision": 1, "name": "main.py", "path": "C:\\repo\\main.py",
            "language": "python", "readOnly": false,
            "text": "x = helper_value\n"
        }))
        .unwrap();
        docs.open_from_params(&json!({
            "document": 2, "revision": 1, "name": ".env", "path": "C:\\repo\\.env",
            "language": "plaintext", "readOnly": false,
            "text": "API_KEY=helper_value\n"
        }))
        .unwrap();
        let mut ctx = ContextEngine::new();
        ctx.set_workspace_root(Some(PathBuf::from("C:\\repo")));
        let sensitive = SensitiveMatcher::new();
        let current = docs.get(1).unwrap().clone();
        let header = ctx.build_header(
            &current,
            Position {
                line: 1,
                column: 17,
            },
            &docs,
            &sensitive,
            4096,
            true,
        );
        assert!(!header.contains(".env"), "header: {header}");
        assert!(!header.contains("API_KEY"), "header: {header}");
    }

    #[test]
    fn resolves_python_imports_from_workspace() {
        let root =
            std::env::temp_dir().join(format!("winc_complete_imports_{}", std::process::id()));
        let _ = fs::create_dir_all(root.join("utils"));
        fs::write(
            root.join("utils/calc.py"),
            "def compute_tax(amount):\n    return amount * 0.1\n",
        )
        .unwrap();
        fs::write(root.join(".winc-completeignore"), "ignored.py\n").unwrap();
        fs::write(
            root.join("utils/ignored.py"),
            "def compute_tax_secret():\n    pass\n",
        )
        .unwrap();
        let doc_path = root.join("app.py");
        fs::write(&doc_path, "").unwrap();
        let doc = doc_state(
            1,
            &doc_path.to_string_lossy(),
            "from utils.calc import compute_tax\n\ndef run():\n    compute_tax\n",
        );
        let mut docs = DocumentStore::default();
        docs.open_from_params(&json!({
            "document": 1, "revision": 1, "name": "app.py",
            "path": doc_path.to_string_lossy(), "language": "python",
            "readOnly": false, "text": "from utils.calc import compute_tax\n\ndef run():\n    compute_tax\n"
        }))
        .unwrap();
        let mut ctx = ContextEngine::new();
        ctx.set_workspace_root(Some(root.clone()));
        let mut sensitive = SensitiveMatcher::new();
        sensitive.set_workspace_root(Some(root.clone()));
        let header = ctx.build_header(
            &doc,
            Position {
                line: 4,
                column: 16,
            },
            &docs,
            &sensitive,
            4096,
            true,
        );
        assert!(header.contains("compute_tax(amount)"), "header: {header}");
        assert!(header.contains("utils/calc.py"), "header: {header}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_header_stays_stable_within_bucket() {
        let mut docs = DocumentStore::default();
        docs.open_from_params(&json!({
            "document": 1, "revision": 1, "name": "main.py", "path": "C:\\repo\\main.py",
            "language": "python", "readOnly": false, "text": "def f():\n    pass\n"
        }))
        .unwrap();
        let current = docs.get(1).unwrap().clone();
        let mut ctx = ContextEngine::new();
        let sensitive = SensitiveMatcher::new();
        ctx.record_edit(1, Position { line: 2, column: 5 });
        let a = ctx.build_header(
            &current,
            Position { line: 2, column: 9 },
            &docs,
            &sensitive,
            4096,
            false,
        );
        // Second build within the same line bucket returns the pinned copy.
        let b = ctx.build_header(
            &current,
            Position { line: 2, column: 8 },
            &docs,
            &sensitive,
            4096,
            false,
        );
        assert_eq!(a, b);
        assert!(!a.is_empty());
    }
}
