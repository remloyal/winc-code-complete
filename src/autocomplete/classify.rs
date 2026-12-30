//! Trigger classification: debounce pacing and yielding to LSP completion popups.

use crate::host::documents::DocumentState;
use crate::rpc::Position;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerPacing {
    Fast,
    Normal,
    SuppressForLsp,
}

/// Characters that typically start a new construct and should feel snappy.
pub fn is_fast_trigger(inserted: &str) -> bool {
    inserted.ends_with('\n')
        || inserted.ends_with('(')
        || inserted.ends_with('{')
        || inserted.ends_with('=')
        || inserted.ends_with(',')
        || inserted.ends_with(' ')
        || matches!(inserted, "{}" | "()")
}

/// When a language server is attached, typing `.` / `:` / `->` or an identifier prefix
/// should let the LSP completion popup win instead of competing for Tab.
pub fn is_lsp_yield_trigger(doc: &DocumentState, position: Position, inserted: &str) -> bool {
    if inserted.ends_with('.') || inserted.ends_with(':') || inserted.ends_with("->") {
        return true;
    }
    if inserted.ends_with('>') && line_prefix_ends_with(doc, position, "->") {
        return true;
    }
    let mut chars = inserted.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if c.is_alphanumeric() || c == '_')
}

fn line_prefix_ends_with(doc: &DocumentState, position: Position, suffix: &str) -> bool {
    let suffix_chars = suffix.chars().count();
    let Some(cursor) = doc.position_to_char(position) else {
        return false;
    };
    let line_idx = position.line.saturating_sub(1);
    if line_idx >= doc.rope.len_lines() {
        return false;
    }
    let line_start = doc.rope.line_to_char(line_idx);
    if cursor < line_start + suffix_chars {
        return false;
    }
    doc.rope
        .slice(cursor - suffix_chars..cursor)
        .chars()
        .eq(suffix.chars())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;

    fn doc(text: &str) -> DocumentState {
        DocumentState {
            id: 1,
            revision: 1,
            path: None,
            name: "t".into(),
            language: "rust".into(),
            read_only: false,
            rope: Rope::from_str(text),
            desynced: false,
        }
    }

    #[test]
    fn classifies_fast_and_lsp_triggers() {
        assert!(is_fast_trigger("\n"));
        assert!(is_fast_trigger("("));
        assert!(is_fast_trigger(" "));
        assert!(is_fast_trigger("{}"));
        assert!(!is_fast_trigger("x"));

        let d = doc("foo->");
        assert!(is_lsp_yield_trigger(
            &d,
            Position { line: 1, column: 6 },
            ">"
        ));
        assert!(is_lsp_yield_trigger(
            &d,
            Position { line: 1, column: 4 },
            "x"
        ));
        assert!(is_lsp_yield_trigger(
            &d,
            Position { line: 1, column: 4 },
            "."
        ));
        assert!(!is_lsp_yield_trigger(
            &d,
            Position { line: 1, column: 4 },
            "\n"
        ));
    }
}
