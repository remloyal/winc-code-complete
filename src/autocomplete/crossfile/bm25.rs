use std::collections::HashMap;

use crate::host::documents::DocumentState;
use crate::rpc::Position;

use super::imports::is_import_like;
use super::snippets::truncate_lines_to_chars;
use super::{CandidateSource, ContextSnippet};

const WINDOW_LINES: usize = 24;
const WINDOW_STRIDE: usize = 12;
const MAX_SNIPPETS: usize = 5;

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

pub(super) fn build_query(doc: &DocumentState, position: Position) -> HashMap<String, f64> {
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

pub(super) fn retrieve_snippets(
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
