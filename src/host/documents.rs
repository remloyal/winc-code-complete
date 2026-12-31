//! Documents synchronised from Winc (`main.documents: ["*"]`), stored as ropes with
//! revision tracking and incremental patch application.

use std::collections::HashMap;
use std::path::PathBuf;

use ropey::Rope;
use serde_json::Value;

use crate::rpc::Position;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextChange {
    pub start: Position,
    pub end: Position,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct DocumentState {
    pub id: u64,
    pub revision: u64,
    pub path: Option<PathBuf>,
    pub name: String,
    pub language: String,
    pub read_only: bool,
    pub rope: Rope,
    pub desynced: bool,
}

impl DocumentState {
    pub fn position_to_char(&self, pos: Position) -> Option<usize> {
        let line_idx = pos.line.checked_sub(1)?;
        if line_idx >= self.rope.len_lines() {
            return None;
        }
        let line_start = self.rope.line_to_char(line_idx);
        let line = self.rope.line(line_idx);
        let max_col = line_content_chars(line);
        let col_offset = pos.column.checked_sub(1)?;
        if col_offset > max_col {
            if col_offset <= line.len_chars() {
                return Some((line_start + col_offset).min(self.rope.len_chars()));
            }
            return None;
        }
        Some((line_start + col_offset).min(self.rope.len_chars()))
    }

    pub fn apply_full_text(&mut self, revision: u64, text: &str) {
        self.rope = Rope::from_str(text);
        self.revision = revision;
        self.desynced = false;
    }

    /// Applies incremental changes. Returns `false` if `baseRevision` mismatched or a range was invalid.
    pub fn apply_changes(
        &mut self,
        revision: u64,
        base_revision: Option<u64>,
        changes: &[TextChange],
    ) -> bool {
        if let Some(base) = base_revision {
            if base != self.revision {
                self.desynced = true;
                return false;
            }
        }
        for change in changes {
            let Some(start) = self.position_to_char(change.start) else {
                self.desynced = true;
                return false;
            };
            let Some(end) = self.position_to_char(change.end) else {
                self.desynced = true;
                return false;
            };
            if start > end {
                self.desynced = true;
                return false;
            }
            if start < end {
                self.rope.remove(start..end);
            }
            if !change.text.is_empty() {
                self.rope.insert(start, &change.text);
            }
        }
        self.revision = revision;
        self.desynced = false;
        true
    }
}

/// Character length of a line without its trailing CR/LF.
pub fn line_content_chars(line: ropey::RopeSlice<'_>) -> usize {
    let mut len = line.len_chars();
    if len > 0 && line.char(len - 1) == '\n' {
        len -= 1;
        if len > 0 && line.char(len - 1) == '\r' {
            len -= 1;
        }
    } else if len > 0 && line.char(len - 1) == '\r' {
        len -= 1;
    }
    len
}

#[derive(Default, Clone)]
pub struct DocumentStore {
    docs: HashMap<u64, DocumentState>,
}

impl DocumentStore {
    /// Upserts a document from `winc/documentOpened` or a `winc/getEditor` resync result.
    pub fn open_from_params(&mut self, params: &Value) -> Option<u64> {
        let id = params.get("document")?.as_u64()?;
        let revision = params.get("revision")?.as_u64()?;
        let text = params.get("text")?.as_str()?;
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let path = params
            .get("path")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let language = params
            .get("language")
            .and_then(Value::as_str)
            .unwrap_or("plaintext")
            .to_owned();
        let read_only = params
            .get("readOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        self.docs.insert(
            id,
            DocumentState {
                id,
                revision,
                path,
                name,
                language,
                read_only,
                rope: Rope::from_str(text),
                desynced: false,
            },
        );
        Some(id)
    }

    pub fn close(&mut self, id: u64) {
        self.docs.remove(&id);
    }

    pub fn get(&self, id: u64) -> Option<&DocumentState> {
        self.docs.get(&id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut DocumentState> {
        self.docs.get_mut(&id)
    }

    pub fn ids(&self) -> Vec<u64> {
        self.docs.keys().copied().collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &DocumentState)> {
        self.docs.iter()
    }
}

pub fn parse_changes(value: &Value) -> Option<Vec<TextChange>> {
    let arr = value.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let start = Position::from_json(item.get("start")?)?;
        let end = Position::from_json(item.get("end")?)?;
        let text = item.get("text")?.as_str()?.to_owned();
        out.push(TextChange { start, end, text });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_doc(text: &str) -> DocumentState {
        DocumentState {
            id: 1,
            revision: 1,
            path: None,
            name: "test".into(),
            language: "rust".into(),
            read_only: false,
            rope: Rope::from_str(text),
            desynced: false,
        }
    }

    #[test]
    fn applies_unicode_incremental_edit() {
        let mut doc = make_doc("fn main() {\n    let s = \"héllo\";\n}\n");
        let changes = vec![TextChange {
            start: Position {
                line: 2,
                column: 14,
            },
            end: Position {
                line: 2,
                column: 19,
            },
            text: "wörld".into(),
        }];
        assert!(doc.apply_changes(2, Some(1), &changes));
        assert_eq!(
            doc.rope.to_string(),
            "fn main() {\n    let s = \"wörld\";\n}\n"
        );
        assert_eq!(doc.revision, 2);
        assert!(!doc.desynced);
    }

    #[test]
    fn marks_desync_on_base_revision_mismatch() {
        let mut doc = make_doc("abc");
        let changes = vec![TextChange {
            start: Position { line: 1, column: 1 },
            end: Position { line: 1, column: 1 },
            text: "x".into(),
        }];
        assert!(!doc.apply_changes(5, Some(3), &changes));
        assert!(doc.desynced);
        assert_eq!(doc.rope.to_string(), "abc");
    }

    #[test]
    fn position_conversion_handles_line_ends() {
        let doc = make_doc("ab\ncd\n");
        assert_eq!(
            doc.position_to_char(Position { line: 1, column: 1 }),
            Some(0)
        );
        assert_eq!(
            doc.position_to_char(Position { line: 1, column: 3 }),
            Some(2)
        );
        assert_eq!(
            doc.position_to_char(Position { line: 2, column: 3 }),
            Some(5)
        );
        assert_eq!(
            doc.position_to_char(Position { line: 3, column: 1 }),
            Some(6)
        );
        assert_eq!(doc.position_to_char(Position { line: 9, column: 1 }), None);
    }
}
