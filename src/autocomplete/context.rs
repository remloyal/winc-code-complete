//! P0 FIM context extraction: prefix/suffix cropped by character budgets, with
//! line-aligned prefix starts (KV-cache friendly), top-of-file imports preserved on
//! long files, and mid-line single-line detection.

use ropey::Rope;

use crate::config::MultilineMode;
use crate::host::documents::DocumentState;
use crate::rpc::Position;

use super::postprocess::normalize_lf;

const PREFIX_ALIGN_LINES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FimContext {
    pub prefix: String,
    pub suffix: String,
    pub single_line: bool,
}

pub fn extract_fim_context(
    doc: &DocumentState,
    pos: Position,
    max_prefix_chars: usize,
    max_suffix_chars: usize,
    multiline: MultilineMode,
) -> Option<FimContext> {
    let rope = &doc.rope;
    let cursor = doc.position_to_char(pos)?;
    let total = rope.len_chars();

    let (prefix_start, preserved_imports) = if cursor <= max_prefix_chars {
        (0, String::new())
    } else {
        let initial_raw_start = cursor - max_prefix_chars;
        let initial_raw_line = rope.char_to_line(initial_raw_start);
        let max_import_chars = (max_prefix_chars / 5).clamp(256, 2048);
        let imports = extract_top_imports(rope, initial_raw_line, max_import_chars);
        let body_budget = if imports.is_empty() {
            max_prefix_chars
        } else {
            max_prefix_chars.saturating_sub(imports.chars().count() + 1)
        };

        if cursor <= body_budget {
            (0, String::new())
        } else {
            let raw_start = cursor - body_budget;
            let raw_line = rope.char_to_line(raw_start);
            let aligned_line = (raw_line.div_ceil(PREFIX_ALIGN_LINES) * PREFIX_ALIGN_LINES)
                .min(rope.char_to_line(cursor));
            let aligned_start = rope.line_to_char(aligned_line);
            let (ps, sl) = if aligned_start <= cursor && cursor - aligned_start >= body_budget / 2 {
                (aligned_start, aligned_line)
            } else {
                (raw_start, raw_line)
            };
            if sl == 0 {
                (0, String::new())
            } else {
                let final_imports = extract_top_imports(rope, sl, max_import_chars);
                (ps, final_imports)
            }
        }
    };

    let suffix_end = (cursor + max_suffix_chars).min(total);

    let body_prefix = rope.slice(prefix_start..cursor).to_string();
    let prefix = if preserved_imports.is_empty() {
        body_prefix
    } else {
        format!("{preserved_imports}\n{body_prefix}")
    };
    let suffix = rope.slice(cursor..suffix_end).to_string();

    let line_idx = rope.char_to_line(cursor);
    let line_start = rope.line_to_char(line_idx);
    let line = rope.line(line_idx);
    let col = cursor - line_start;
    let line_str = line.to_string();
    let line_trimmed_eol = line_str.trim_end_matches(['\r', '\n']);
    let after_cursor_on_line: String = line_trimmed_eol.chars().skip(col).collect();

    let has_trailing_code = is_meaningful_trailing_code(&after_cursor_on_line);
    let single_line = match multiline {
        MultilineMode::Never => true,
        MultilineMode::Always => false,
        MultilineMode::Auto => has_trailing_code,
    };

    Some(FimContext {
        prefix,
        suffix,
        single_line,
    })
}

/// Normalizes line endings, strips control characters (keeping tabs/newlines), and
/// limits clipboard text to `max_chars` Unicode characters.
pub fn sanitize_clipboard(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let normalized = normalize_lf(text);
    let mut out = String::new();
    let mut count = 0usize;
    for ch in normalized.chars() {
        if ch != '\n' && ch != '\t' && ch.is_control() {
            continue;
        }
        if count >= max_chars {
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// Builds the optional extra-context header from recent terminal output and clipboard.
/// Blocks are separated by a blank line; empty inputs are omitted.
pub fn extra_context_header(
    terminal: Option<&str>,
    clipboard: Option<&str>,
    max_clipboard_chars: usize,
) -> String {
    let mut blocks: Vec<String> = Vec::new();
    if let Some(terminal) = terminal {
        let terminal = normalize_lf(terminal);
        let terminal = terminal.trim_end_matches('\n');
        if !terminal.trim().is_empty() {
            blocks.push(format!("// Recent terminal output:\n{terminal}"));
        }
    }
    if let Some(clipboard) = clipboard {
        let clip = sanitize_clipboard(clipboard, max_clipboard_chars);
        let clip = clip.trim_end_matches('\n');
        if !clip.trim().is_empty() {
            blocks.push(format!("// Clipboard:\n{clip}"));
        }
    }
    blocks.join("\n\n")
}

fn extract_top_imports(rope: &Rope, before_line: usize, max_chars: usize) -> String {
    if before_line == 0 || max_chars == 0 {
        return String::new();
    }
    let scan_end = before_line.min(120).min(rope.len_lines());
    let mut out = String::new();
    let mut used_chars = 0usize;
    let mut in_multiline_import = false;
    let mut paren_depth = 0i32;
    let mut brace_depth = 0i32;

    for idx in 0..scan_end {
        let raw_line = rope.line(idx).to_string();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();

        let take = if in_multiline_import {
            true
        } else {
            is_import_header_line(trimmed)
        };

        if take {
            let line_chars = line.chars().count() + 1;
            if used_chars + line_chars > max_chars {
                break;
            }
            out.push_str(line);
            out.push('\n');
            used_chars += line_chars;

            for ch in trimmed.chars() {
                match ch {
                    '(' => paren_depth += 1,
                    ')' => paren_depth -= 1,
                    '{' => brace_depth += 1,
                    '}' => brace_depth -= 1,
                    _ => {}
                }
            }
            let open_delim = paren_depth > 0 || brace_depth > 0 || trimmed.ends_with('\\');
            in_multiline_import = open_delim;
            if !in_multiline_import {
                paren_depth = 0;
                brace_depth = 0;
            }
        }
    }

    out
}

fn is_import_header_line(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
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
        || trimmed.starts_with("package ")
        || trimmed.starts_with("require(")
        || (trimmed.starts_with("const ") && trimmed.contains("require("))
        || (trimmed.starts_with("export ") && trimmed.contains(" from "))
}

fn is_meaningful_trailing_code(rest_of_line: &str) -> bool {
    let trimmed = rest_of_line.trim();
    if trimmed.is_empty() {
        return false;
    }
    !trimmed
        .chars()
        .all(|c| matches!(c, ')' | ']' | '}' | ';' | ',' | '"' | '\'' | '`'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> DocumentState {
        DocumentState {
            id: 1,
            revision: 1,
            path: None,
            name: "t.py".into(),
            language: "python".into(),
            read_only: false,
            rope: Rope::from_str(text),
            desynced: false,
        }
    }

    #[test]
    fn crops_prefix_and_suffix_around_cursor() {
        let d = doc("def f():\n    a = 1\n    return a\n");
        let ctx = extract_fim_context(
            &d,
            Position {
                line: 3,
                column: 13,
            },
            1000,
            1000,
            MultilineMode::Auto,
        )
        .unwrap();
        assert_eq!(ctx.prefix, "def f():\n    a = 1\n    return a");
        assert_eq!(ctx.suffix, "\n");
        assert!(!ctx.single_line);

        let mid = extract_fim_context(
            &d,
            Position { line: 3, column: 5 },
            1000,
            1000,
            MultilineMode::Auto,
        )
        .unwrap();
        assert_eq!(mid.prefix, "def f():\n    a = 1\n    ");
        assert_eq!(mid.suffix, "return a\n");
        assert!(mid.single_line);
    }

    #[test]
    fn mid_line_code_sets_single_line_in_auto_mode() {
        let d = doc("x = foo\n");
        let ctx = extract_fim_context(
            &d,
            Position { line: 1, column: 6 },
            100,
            100,
            MultilineMode::Auto,
        )
        .unwrap();
        assert!(ctx.single_line);
        let never = extract_fim_context(
            &d,
            Position { line: 1, column: 8 },
            100,
            100,
            MultilineMode::Never,
        )
        .unwrap();
        assert!(never.single_line);
        let always = extract_fim_context(
            &d,
            Position { line: 1, column: 6 },
            100,
            100,
            MultilineMode::Always,
        )
        .unwrap();
        assert!(!always.single_line);
    }

    #[test]
    fn preserves_imports_on_long_files() {
        let mut text = String::from("import os\nimport sys\n");
        for i in 0..200 {
            text.push_str(&format!("value_{i} = {i}\n"));
        }
        let d = doc(&text);
        let last_line = d.rope.len_lines();
        let ctx = extract_fim_context(
            &d,
            Position {
                line: last_line,
                column: 1,
            },
            200,
            200,
            MultilineMode::Auto,
        )
        .unwrap();
        assert!(ctx.prefix.starts_with("import os\nimport sys\n"));
        assert!(ctx.prefix.ends_with("value_199 = 199\n"));
    }

    #[test]
    fn extra_context_header_combines_and_separates_blocks() {
        assert_eq!(extra_context_header(None, None, 100), "");
        assert_eq!(extra_context_header(Some("  \n"), None, 100), "");
        assert_eq!(extra_context_header(None, Some(" \r\n"), 100), "");
        assert_eq!(
            extra_context_header(Some("ok\nfail"), None, 100),
            "// Recent terminal output:\nok\nfail"
        );
        assert_eq!(
            extra_context_header(None, Some("let x = 1;"), 100),
            "// Clipboard:\nlet x = 1;"
        );
        assert_eq!(
            extra_context_header(Some("out"), Some("clip"), 100),
            "// Recent terminal output:\nout\n\n// Clipboard:\nclip"
        );
    }

    #[test]
    fn extra_context_header_normalizes_and_truncates_clipboard() {
        assert_eq!(
            extra_context_header(None, Some("a\r\nb"), 100),
            "// Clipboard:\na\nb"
        );
        assert_eq!(
            extra_context_header(None, Some("abcd"), 2),
            "// Clipboard:\nab"
        );
        assert_eq!(extra_context_header(None, Some("abcdef"), 0), "");
        assert_eq!(
            extra_context_header(Some("term\r\nline"), Some("clip"), 10),
            "// Recent terminal output:\nterm\nline\n\n// Clipboard:\nclip"
        );
    }

    #[test]
    fn sanitize_clipboard_strips_controls_and_limits_chars() {
        assert_eq!(sanitize_clipboard("a\r\nb\x07c\td", 100), "a\nbc\td");
        assert_eq!(sanitize_clipboard("你好世界", 2), "你好");
        assert_eq!(sanitize_clipboard("abc", 0), "");
        assert_eq!(sanitize_clipboard("a\rb", 100), "a\nb");
    }
}
