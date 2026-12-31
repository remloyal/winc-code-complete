//! Cursor state derived from `winc/selectionChanged` (after `winc/watchSelection`).

use serde_json::Value;

use crate::rpc::Position;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorState {
    pub document: u64,
    pub revision: u64,
    pub position: Position,
    /// Normalized primary selection bounds (`selection_start <= selection_end`).
    pub selection_start: Position,
    pub selection_end: Position,
    pub has_selection: bool,
    pub multi_cursor: bool,
}

/// Parses `winc/selectionChanged`:
/// - `None` means malformed;
/// - `Some(None)` means no text document is active (null document);
/// - `Some(Some(cursor))` is the primary caret.
pub fn parse_selection_changed(params: &Value) -> Option<Option<CursorState>> {
    if params.get("document").is_none_or(Value::is_null) {
        return Some(None);
    }
    let doc_id = params.get("document")?.as_u64()?;
    let revision = params.get("revision")?.as_u64()?;
    let selections = params.get("selections")?.as_array()?;
    let primary = selections.first()?;
    let start = primary.get("start").and_then(Position::from_json)?;
    let end = primary.get("end").and_then(Position::from_json)?;
    let reversed = primary
        .get("reversed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let head = if reversed { start } else { end };
    let (selection_start, selection_end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    Some(Some(CursorState {
        document: doc_id,
        revision,
        position: head,
        selection_start,
        selection_end,
        has_selection: start != end,
        multi_cursor: selections.len() > 1,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_primary_caret_and_selection_flags() {
        let params = json!({
            "document": 7,
            "revision": 3,
            "selections": [
                { "start": { "line": 2, "column": 4 }, "end": { "line": 2, "column": 9 }, "reversed": true }
            ],
            "visibleLines": { "start": 1, "end": 20 }
        });
        let cursor = parse_selection_changed(&params).unwrap().unwrap();
        assert_eq!(cursor.document, 7);
        assert_eq!(cursor.position, Position { line: 2, column: 4 });
        assert_eq!(cursor.selection_start, Position { line: 2, column: 4 });
        assert_eq!(cursor.selection_end, Position { line: 2, column: 9 });
        assert!(cursor.has_selection);
        assert!(!cursor.multi_cursor);
        assert!(parse_selection_changed(&json!({ "document": null }))
            .unwrap()
            .is_none());
    }
}
