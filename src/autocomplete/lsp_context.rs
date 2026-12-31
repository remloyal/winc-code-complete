//! Helpers for using Winc's attached language servers as completion context
//! (`winc/lspServers` + `winc/lspRequest`).

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::host::documents::DocumentState;
use crate::rpc::Position;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LspEncoding {
    Utf8,
    #[default]
    Utf16,
    Utf32,
}

impl LspEncoding {
    pub fn from_name(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "utf-8" | "utf8" => Self::Utf8,
            "utf-32" | "utf32" => Self::Utf32,
            _ => Self::Utf16,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspTargetSymbol {
    pub symbol: String,
    /// 1-based Winc position of the symbol to query.
    pub position: Position,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspLocation {
    pub path: PathBuf,
    /// 1-based start line.
    pub start_line: usize,
    /// 1-based end line.
    pub end_line: usize,
}

#[derive(Debug, Clone)]
pub struct LspDefinitionEntry {
    pub symbol: String,
    pub path: PathBuf,
    pub display_path: String,
    pub start_line: usize,
    pub content: String,
    /// Hover entries are used only when no definition entry exists for the symbol.
    pub hover: bool,
}

/// Converts a 1-based Winc `(line, char_column)` position into a 0-based LSP `{line, character}`
/// using the server's negotiated position encoding.
pub fn to_lsp_position(
    doc: &DocumentState,
    pos: Position,
    encoding: LspEncoding,
) -> Option<(u32, u32)> {
    let line_idx = pos.line.checked_sub(1)?;
    if line_idx >= doc.rope.len_lines() {
        return None;
    }
    let line = doc.rope.line(line_idx);
    let target_chars = pos.column.checked_sub(1)?;
    let character = match encoding {
        LspEncoding::Utf32 => target_chars,
        LspEncoding::Utf8 => line.chars().take(target_chars).map(char::len_utf8).sum(),
        LspEncoding::Utf16 => line.chars().take(target_chars).map(char::len_utf16).sum(),
    };
    Some((line_idx as u32, character as u32))
}

/// Finds the most relevant identifier before the cursor to query via `typeDefinition` /
/// `definition` / `hover`. On member access (`book.|`, `book.spr|`, `FimClient::comp|`) the
/// receiver is preferred, since its type definition lists all fields and methods.
pub fn find_lsp_query_symbol(doc: &DocumentState, pos: Position) -> Option<LspTargetSymbol> {
    let line_idx = pos.line.checked_sub(1)?;
    if line_idx >= doc.rope.len_lines() {
        return None;
    }
    let line_str = doc.rope.line(line_idx).to_string();
    let line_trimmed = line_str.trim_end_matches(['\r', '\n']);
    let col0 = pos.column.checked_sub(1)?;
    let prefix_chars: Vec<char> = line_trimmed.chars().take(col0).collect();
    if prefix_chars.is_empty() {
        return None;
    }

    // Typing an identifier right after `.` / `::` / `->`: prefer querying the receiver.
    let mut cur_end = prefix_chars.len();
    while cur_end > 0 && is_ident_char(prefix_chars[cur_end - 1]) {
        cur_end -= 1;
    }
    if cur_end > 0 && matches!(prefix_chars[cur_end - 1], '.' | ':' | '>') {
        let mut recv_end = cur_end;
        while recv_end > 0 && matches!(prefix_chars[recv_end - 1], '.' | ':' | '-' | '>') {
            recv_end -= 1;
        }
        if let Some((sym, col1)) = extract_ident_ending_at(&prefix_chars, recv_end) {
            return Some(LspTargetSymbol {
                symbol: sym,
                position: Position {
                    line: pos.line,
                    column: col1,
                },
            });
        }
    }

    let mut i = prefix_chars.len();
    while i > 0
        && (prefix_chars[i - 1].is_whitespace()
            || matches!(prefix_chars[i - 1], '.' | ':' | '(' | '[' | '<' | '-' | '>'))
    {
        i -= 1;
    }
    let (sym, col1) = extract_ident_ending_at(&prefix_chars, i)?;
    Some(LspTargetSymbol {
        symbol: sym,
        position: Position {
            line: pos.line,
            column: col1,
        },
    })
}

fn extract_ident_ending_at(chars: &[char], end: usize) -> Option<(String, usize)> {
    if end == 0 {
        return None;
    }
    let mut start = end;
    while start > 0 && is_ident_char(chars[start - 1]) {
        start -= 1;
    }
    if start == end || !is_ident_start(chars[start]) {
        return None;
    }
    let sym: String = chars[start..end].iter().collect();
    if sym.len() < 2 || is_skip_keyword(&sym) {
        return None;
    }
    Some((sym, start + 1))
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_skip_keyword(s: &str) -> bool {
    matches!(
        s,
        "let"
            | "mut"
            | "pub"
            | "fn"
            | "if"
            | "else"
            | "for"
            | "in"
            | "while"
            | "match"
            | "return"
            | "const"
            | "var"
            | "def"
            | "class"
            | "import"
            | "from"
            | "async"
            | "await"
            | "true"
            | "false"
            | "null"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
    )
}

/// One language-server diagnostic relevant to completion context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDiagnostic {
    /// 1-based line.
    pub line: usize,
    /// 1-based column.
    pub column: usize,
    pub severity: &'static str,
    pub message: String,
}

/// Parses LSP `textDocument/diagnostic` (`{ kind, items: [...] }` or `items` array) into
/// diagnostics sorted by severity then line.
pub fn parse_lsp_diagnostics(lsp_result: &Value) -> Vec<LspDiagnostic> {
    let items = lsp_result
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| lsp_result.as_array());
    let Some(items) = items else {
        return Vec::new();
    };
    let mut out: Vec<LspDiagnostic> = items
        .iter()
        .filter_map(|item| {
            let line = item.pointer("/range/start/line")?.as_u64()? as usize + 1;
            let column = item
                .pointer("/range/start/character")
                .and_then(Value::as_u64)
                .map(|n| n as usize + 1)
                .unwrap_or(1);
            let severity = match item.get("severity").and_then(Value::as_u64) {
                Some(1) => "error",
                Some(2) => "warning",
                Some(3) => "info",
                _ => "hint",
            };
            let message = item
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("")
                .replace(['\r', '\n'], " ");
            let message: String = message.trim().chars().take(180).collect();
            if message.is_empty() {
                return None;
            }
            Some(LspDiagnostic {
                line,
                column,
                severity,
                message,
            })
        })
        .collect();
    out.sort_by_key(|d| {
        (
            match d.severity {
                "error" => 0,
                "warning" => 1,
                "info" => 2,
                _ => 3,
            },
            d.line,
            d.column,
        )
    });
    out
}

/// Parses LSP `Location | Location[] | LocationLink[]` from a `winc/lspRequest` reply's
/// `result.result`.
pub fn parse_lsp_locations(lsp_result: &Value) -> Vec<LspLocation> {
    let mut out = Vec::new();
    match lsp_result {
        Value::Object(map) => {
            if let Some(loc) = parse_single_location(map) {
                out.push(loc);
            }
        }
        Value::Array(items) => {
            for item in items {
                if let Some(map) = item.as_object() {
                    if let Some(loc) = parse_single_location(map) {
                        out.push(loc);
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn parse_single_location(map: &serde_json::Map<String, Value>) -> Option<LspLocation> {
    let uri = map
        .get("targetUri")
        .or_else(|| map.get("uri"))
        .and_then(Value::as_str)?;
    let range = map
        .get("targetRange")
        .or_else(|| map.get("targetSelectionRange"))
        .or_else(|| map.get("range"))?;
    let start_line = range.get("start")?.get("line")?.as_u64()? as usize + 1;
    let end_line = range
        .get("end")
        .and_then(|e| e.get("line"))
        .and_then(Value::as_u64)
        .map(|l| l as usize + 1)
        .unwrap_or(start_line);
    let path = file_uri_to_path(uri)?;
    Some(LspLocation {
        path,
        start_line,
        end_line,
    })
}

/// Extracts compact hover signature text from an LSP `textDocument/hover` response.
pub fn parse_lsp_hover_text(lsp_result: &Value) -> Option<String> {
    let contents = lsp_result.get("contents")?;
    let raw = match contents {
        Value::String(s) => s.clone(),
        Value::Object(map) => map.get("value").and_then(Value::as_str)?.to_owned(),
        Value::Array(arr) => arr
            .iter()
            .filter_map(|v| {
                v.as_str().map(ToOwned::to_owned).or_else(|| {
                    v.get("value")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };

    // Prefer the first fenced code block (clean type/fn signature without prose).
    if let Some((_, after_fence)) = raw.split_once("```") {
        let after_lang = after_fence
            .split_once('\n')
            .map(|(_, rest)| rest)
            .unwrap_or(after_fence);
        if let Some((code, _)) = after_lang.split_once("```") {
            let trimmed = code.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.lines().take(10).collect::<Vec<_>>().join("\n"));
            }
        }
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.lines().take(6).collect::<Vec<_>>().join("\n"))
    }
}

pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path_part) = if let Some(after_slash) = rest.strip_prefix('/') {
        ("", format!("/{after_slash}"))
    } else if let Some((h, p)) = rest.split_once('/') {
        (h, format!("/{p}"))
    } else {
        return None;
    };

    let decoded = percent_decode(&path_part);
    if decoded.is_empty() {
        return None;
    }

    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        let decoded_host = percent_decode(host);
        return Some(PathBuf::from(format!("//{decoded_host}{decoded}")));
    }

    if is_windows_drive_uri_path(&decoded) {
        return Some(PathBuf::from(&decoded[1..]));
    }

    Some(PathBuf::from(decoded))
}

/// Builds a `file://` URI from a local path (Windows drive paths become `file:///C:/...`).
pub fn file_uri_from_path(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('\\', "/");
    if !s.starts_with('/') {
        s = format!("/{s}");
    }
    let mut out = String::from("file://");
    for ch in s.chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            _ => out.push(ch),
        }
    }
    out
}

fn is_windows_drive_uri_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes.len() == 3 || bytes[3] == b'/' || bytes[3] == b'\\')
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn format_display_path(path: &Path, workspace_root: Option<&Path>) -> String {
    if let Some(root) = workspace_root {
        if let Ok(rel) = path.strip_prefix(root) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().replace('\\', "/"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDocumentSymbol {
    pub name: String,
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

fn lsp_symbol_range(value: &Value) -> Option<(u32, u32, u32, u32)> {
    let range = value
        .get("range")
        .or_else(|| value.pointer("/location/range"))?;
    let number = |point: &Value, key: &str| {
        point
            .get(key)
            .and_then(Value::as_u64)
            .map(|value| value as u32)
    };
    let start = range.get("start")?;
    let end = range.get("end")?;
    Some((
        number(start, "line")?,
        number(start, "character")?,
        number(end, "line")?,
        number(end, "character")?,
    ))
}

/// Parses `DocumentSymbol[]` (including nested `children`) or `SymbolInformation[]` replies.
pub fn parse_lsp_document_symbols(value: &Value) -> Vec<LspDocumentSymbol> {
    fn walk(items: &[Value], out: &mut Vec<LspDocumentSymbol>, depth: usize) {
        if depth > 16 {
            return;
        }
        for item in items {
            let Some(name) = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
            else {
                continue;
            };
            if let Some((start_line, start_character, end_line, end_character)) =
                lsp_symbol_range(item)
            {
                out.push(LspDocumentSymbol {
                    name: name.to_owned(),
                    start_line,
                    start_character,
                    end_line,
                    end_character,
                });
            }
            if let Some(children) = item.get("children").and_then(Value::as_array) {
                walk(children, out, depth + 1);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(items) = value.as_array() {
        walk(items, &mut out, 0);
    }
    out
}

/// Converts a 0-based LSP range to character offsets in the open document's rope.
pub fn lsp_range_to_chars(
    doc: &DocumentState,
    start: (u32, u32),
    end: (u32, u32),
    encoding: LspEncoding,
) -> Option<(usize, usize)> {
    let start_char = lsp_position_to_char(doc, start.0, start.1, encoding)?;
    let end_char = lsp_position_to_char(doc, end.0, end.1, encoding)?;
    if end_char < start_char {
        return None;
    }
    Some((start_char, end_char.min(doc.rope.len_chars())))
}

fn lsp_position_to_char(
    doc: &DocumentState,
    line: u32,
    character: u32,
    encoding: LspEncoding,
) -> Option<usize> {
    let line_idx = line as usize;
    if line_idx >= doc.rope.len_lines() {
        return None;
    }
    let line_start = doc.rope.line_to_char(line_idx);
    let line_text = doc.rope.line(line_idx);
    let mut chars = 0usize;
    let mut units = 0u32;
    for ch in line_text.chars() {
        if units >= character || ch == '\n' || ch == '\r' {
            break;
        }
        units += match encoding {
            LspEncoding::Utf8 => ch.len_utf8() as u32,
            LspEncoding::Utf16 => ch.len_utf16() as u32,
            LspEncoding::Utf32 => 1,
        };
        chars += 1;
    }
    Some((line_start + chars).min(doc.rope.len_chars()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ropey::Rope;
    use serde_json::json;

    fn make_doc(text: &str) -> DocumentState {
        DocumentState {
            id: 1,
            revision: 1,
            path: Some(PathBuf::from("C:\\repo\\src\\a.rs")),
            name: "a.rs".into(),
            language: "rust".into(),
            read_only: false,
            rope: Rope::from_str(text),
            desynced: false,
        }
    }

    #[test]
    fn finds_receiver_and_identifier_symbols() {
        let d = make_doc("fn f() {\n    book.spr\n}\n");
        let t = find_lsp_query_symbol(
            &d,
            Position {
                line: 2,
                column: 13,
            },
        )
        .unwrap();
        assert_eq!(t.symbol, "book");
        assert_eq!(t.position, Position { line: 2, column: 5 });

        let d = make_doc("fn f() {\n    let x: OrderBook\n}\n");
        let t = find_lsp_query_symbol(
            &d,
            Position {
                line: 2,
                column: 21,
            },
        )
        .unwrap();
        assert_eq!(t.symbol, "OrderBook");

        let d = make_doc("fn f() {\n    compute_score(\n}\n");
        let t = find_lsp_query_symbol(
            &d,
            Position {
                line: 2,
                column: 18,
            },
        )
        .unwrap();
        assert_eq!(t.symbol, "compute_score");
    }

    #[test]
    fn converts_utf16_positions_with_emoji() {
        let d = make_doc("let s = \"😀x\";\n");
        // After the emoji: 1-based char column 13 -> UTF-16 units 1+1+2? line: l e t   s   =   "  😀 x " ;
        // chars: 1 l,2 e,3 t,4 ' ',5 s,6 ' ',7 =,8 ' ',9 ",10 😀,11 x,12 ",13 ;
        let (line, character) = to_lsp_position(
            &d,
            Position {
                line: 1,
                column: 12,
            },
            LspEncoding::Utf16,
        )
        .unwrap();
        assert_eq!(line, 0);
        assert_eq!(character, 12); // 10 chars before + 1 extra for emoji (2 UTF-16 units)
        let (_, utf8) = to_lsp_position(
            &d,
            Position {
                line: 1,
                column: 12,
            },
            LspEncoding::Utf8,
        )
        .unwrap();
        assert_eq!(utf8, 14); // emoji is 4 bytes (+3 over 1)
    }

    #[test]
    fn parses_locations_and_hover() {
        let loc = json!([{ "uri": "file:///C:/repo/src/b.rs", "range": { "start": { "line": 9, "character": 0 }, "end": { "line": 12, "character": 1 } } }]);
        let parsed = parse_lsp_locations(&loc);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].path, PathBuf::from("C:\\repo\\src\\b.rs"));
        assert_eq!(parsed[0].start_line, 10);
        assert_eq!(parsed[0].end_line, 13);

        let link = json!({ "targetUri": "file:///home/u/a.py", "targetRange": { "start": { "line": 1, "character": 0 }, "end": { "line": 2, "character": 0 } } });
        let parsed = parse_lsp_locations(&link);
        assert_eq!(parsed[0].path, PathBuf::from("/home/u/a.py"));

        let hover = json!({ "contents": { "kind": "markdown", "value": "```rust\nfn foo(x: i32) -> bool\n```\nDetails" } });
        assert_eq!(
            parse_lsp_hover_text(&hover).as_deref(),
            Some("fn foo(x: i32) -> bool")
        );
    }

    #[test]
    fn builds_file_uris() {
        assert_eq!(
            file_uri_from_path(Path::new("C:\\repo\\a b.rs")),
            "file:///C:/repo/a%20b.rs"
        );
        assert_eq!(
            file_uri_from_path(Path::new("/home/u/a.py")),
            "file:///home/u/a.py"
        );
    }

    #[test]
    fn parses_and_sorts_diagnostics() {
        let parsed = parse_lsp_diagnostics(&json!({
            "kind": "full",
            "items": [
                {
                    "range": { "start": { "line": 4, "character": 2 } },
                    "severity": 2,
                    "message": "unused variable"
                },
                {
                    "range": { "start": { "line": 1, "character": 0 } },
                    "severity": 1,
                    "message": "cannot find value `x`\n(second line)"
                }
            ]
        }));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].severity, "error");
        assert_eq!(parsed[0].line, 2);
        assert_eq!(parsed[0].message, "cannot find value `x` (second line)");
        assert_eq!(parsed[1].severity, "warning");
        assert_eq!(parsed[1].column, 3);
        assert!(parse_lsp_diagnostics(&json!(null)).is_empty());
    }

    #[test]
    fn parses_document_symbols_and_extracts_ranges() {
        let symbols = parse_lsp_document_symbols(&json!([
            {
                "name": "Impl",
                "kind": 5,
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 4, "character": 1 } },
                "selectionRange": { "start": { "line": 0, "character": 5 }, "end": { "line": 0, "character": 9 } },
                "children": [
                    {
                        "name": "method",
                        "kind": 6,
                        "range": { "start": { "line": 1, "character": 4 }, "end": { "line": 3, "character": 5 } },
                        "selectionRange": { "start": { "line": 1, "character": 8 }, "end": { "line": 1, "character": 14 } }
                    }
                ]
            },
            {
                "name": "free_fn",
                "kind": 12,
                "location": {
                    "uri": "file:///tmp/a.rs",
                    "range": { "start": { "line": 6, "character": 0 }, "end": { "line": 8, "character": 1 } }
                }
            }
        ]));
        let names: Vec<&str> = symbols.iter().map(|symbol| symbol.name.as_str()).collect();
        assert_eq!(names, ["Impl", "method", "free_fn"]);
        assert_eq!(
            (
                symbols[0].start_line,
                symbols[0].end_line,
                symbols[0].end_character
            ),
            (0, 4, 1)
        );
        assert_eq!(
            (
                symbols[2].start_line,
                symbols[2].start_character,
                symbols[2].end_line
            ),
            (6, 0, 8)
        );

        let doc = DocumentState {
            id: 1,
            revision: 1,
            path: None,
            name: "main.rs".to_owned(),
            language: "rust".to_owned(),
            read_only: false,
            rope: Rope::from_str("fn foo() {\n    let x = \"😀\";\n}\n"),
            desynced: false,
        };
        let (start, end) = lsp_range_to_chars(&doc, (0, 0), (2, 1), LspEncoding::Utf16).unwrap();
        assert_eq!(
            doc.rope.slice(start..end).to_string(),
            "fn foo() {\n    let x = \"😀\";\n}"
        );
        // Emoji occupies two UTF-16 units: character 13..15 selects it.
        let (start, end) = lsp_range_to_chars(&doc, (1, 13), (1, 15), LspEncoding::Utf16).unwrap();
        assert_eq!(doc.rope.slice(start..end).to_string(), "😀");
        let (start, end) = lsp_range_to_chars(&doc, (1, 13), (1, 17), LspEncoding::Utf8).unwrap();
        assert_eq!(doc.rope.slice(start..end).to_string(), "😀");
        assert!(lsp_range_to_chars(&doc, (9, 0), (9, 1), LspEncoding::Utf16).is_none());
    }
}
