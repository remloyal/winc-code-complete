//! Parses `@file:path[:start[-end]]`, `@symbol:name`, and `@path/to/file[:start[-end]]`
//! mentions in chat input.

use std::fs;
use std::path::Path;

use ignore::WalkBuilder;

const MAX_FILE_SUGGESTIONS: usize = 50;
const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
];

const BUILTIN_MENTIONS: &[(&str, &str)] = &[
    ("@file:", "Attach a workspace file"),
    ("@symbol:", "Attach a symbol definition"),
    ("@image:", "Attach an image file"),
    ("@prompt:", "Insert a saved prompt"),
    ("@codebase", "Search the codebase"),
    ("@terminal", "Include recent terminal output"),
    ("@clipboard", "Include clipboard text"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionSuggestionKind {
    Builtin,
    File,
    Prompt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionSuggestion {
    pub label: String,
    pub insert: String,
    pub detail: String,
    pub kind: MentionSuggestionKind,
}

/// Returns the char range of the `@` token at the cursor and matching mention suggestions.
/// Returns `None` when the token does not start with `@` or nothing matches.
pub fn mention_suggestions(
    workspace_root: Option<&Path>,
    draft: &str,
    cursor_char: usize,
) -> Option<(usize, usize, Vec<MentionSuggestion>)> {
    let chars: Vec<char> = draft.chars().collect();
    let cursor = cursor_char.min(chars.len());
    let mut start = cursor;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let token: String = chars[start..cursor].iter().collect();
    if !token.starts_with('@') {
        return None;
    }
    let token_lower = token.to_ascii_lowercase();
    let after_at = &token_lower[1..];

    let mut suggestions = Vec::new();
    for (insert, detail) in BUILTIN_MENTIONS {
        if insert[1..].to_ascii_lowercase().starts_with(after_at) {
            suggestions.push(MentionSuggestion {
                label: (*insert).to_owned(),
                insert: (*insert).to_owned(),
                detail: (*detail).to_owned(),
                kind: MentionSuggestionKind::Builtin,
            });
        }
    }

    if let Some(root) = workspace_root {
        let prompt_query = prompt_query(&token_lower);
        if let Some(query) = prompt_query {
            let prompts_dir = root.join(".winc-complete").join("prompts");
            let mut prompts: Vec<(String, String)> = Vec::new();
            if let Ok(entries) = fs::read_dir(&prompts_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    if !file_name.to_ascii_lowercase().ends_with(".md") {
                        continue;
                    }
                    let name = file_name[..file_name.len() - 3].trim();
                    if name.is_empty() {
                        continue;
                    }
                    if !query.is_empty() && !name.to_ascii_lowercase().starts_with(&query) {
                        continue;
                    }
                    prompts.push((name.to_owned(), file_name.to_owned()));
                }
            }
            prompts.sort_by(|a, b| {
                a.0.to_ascii_lowercase()
                    .cmp(&b.0.to_ascii_lowercase())
                    .then_with(|| a.0.cmp(&b.0))
            });
            for (name, file_name) in prompts {
                suggestions.push(MentionSuggestion {
                    label: name.clone(),
                    insert: format!("@prompt:{name}"),
                    detail: format!(".winc-complete/prompts/{file_name}"),
                    kind: MentionSuggestionKind::Prompt,
                });
            }
        }

        if let Some(query) = file_query(&token_lower) {
            let mut files: Vec<String> = Vec::new();
            let mut builder = WalkBuilder::new(root);
            builder
                .hidden(true)
                .git_ignore(true)
                .require_git(false)
                .add_custom_ignore_filename(".winc-completeignore")
                .max_depth(Some(16))
                .filter_entry(|entry| {
                    if entry.depth() == 0 {
                        return true;
                    }
                    if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                        let name = entry.file_name().to_string_lossy();
                        return !SKIPPED_DIRS
                            .iter()
                            .any(|dir| name.eq_ignore_ascii_case(dir));
                    }
                    true
                });
            for entry in builder.build().filter_map(Result::ok) {
                if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                    continue;
                }
                let path = entry.path();
                let Ok(relative) = path.strip_prefix(root) else {
                    continue;
                };
                let relative = relative.to_string_lossy().replace('\\', "/");
                if relative.is_empty()
                    || (!query.is_empty() && !relative.to_ascii_lowercase().starts_with(&query))
                {
                    continue;
                }
                if crate::privacy::is_sensitive_path(Some(Path::new(&relative)), &relative) {
                    continue;
                }
                files.push(relative);
                if files.len() >= MAX_FILE_SUGGESTIONS {
                    break;
                }
            }
            files.sort();
            files.dedup();
            for relative in files {
                suggestions.push(MentionSuggestion {
                    label: relative.clone(),
                    insert: format!("@file:{relative}"),
                    detail: "Workspace file".to_owned(),
                    kind: MentionSuggestionKind::File,
                });
            }
        }
    }

    if suggestions.is_empty() {
        None
    } else {
        Some((start, cursor, suggestions))
    }
}

fn prompt_query(token_lower: &str) -> Option<String> {
    if let Some(rest) = token_lower.strip_prefix("@prompt:") {
        Some(rest.to_owned())
    } else if "@prompt:".starts_with(token_lower) {
        Some(String::new())
    } else if is_non_prompt_prefix(token_lower) {
        None
    } else {
        Some(token_lower.strip_prefix('@').unwrap_or("").to_owned())
    }
}

fn file_query(token_lower: &str) -> Option<String> {
    if let Some(rest) = token_lower.strip_prefix("@file:") {
        Some(rest.to_owned())
    } else if "@file:".starts_with(token_lower) {
        Some(String::new())
    } else if is_non_file_prefix(token_lower) {
        None
    } else {
        Some(token_lower.strip_prefix('@').unwrap_or("").to_owned())
    }
}

fn is_non_prompt_prefix(token_lower: &str) -> bool {
    token_lower.starts_with("@file:")
        || token_lower.starts_with("@symbol:")
        || token_lower.starts_with("@image:")
        || matches!(token_lower, "@codebase" | "@terminal" | "@clipboard")
}

fn is_non_file_prefix(token_lower: &str) -> bool {
    token_lower.starts_with("@prompt:")
        || token_lower.starts_with("@symbol:")
        || token_lower.starts_with("@image:")
        || matches!(token_lower, "@codebase" | "@terminal" | "@clipboard")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    File {
        path: String,
        start: Option<usize>,
        end: Option<usize>,
    },
    Symbol(String),
    Image(String),
    Prompt(String),
    Codebase,
    Terminal,
    Clipboard,
}

pub fn parse_mentions(input: &str) -> Vec<Mention> {
    let mut out = Vec::new();
    for token in input.split_whitespace() {
        let token = token.trim_matches(|c: char| {
            matches!(c, '.' | ',' | ';' | ')' | ']' | '"' | '\'' | ':' | '`')
        });
        let Some(rest) = token.strip_prefix('@') else {
            continue;
        };
        if let Some(raw) = rest.strip_prefix("file:").filter(|s| !s.is_empty()) {
            out.push(parse_file_mention(raw));
        } else if let Some(path) = rest.strip_prefix("image:").filter(|s| !s.is_empty()) {
            out.push(Mention::Image(path.to_owned()));
        } else if let Some(name) = rest.strip_prefix("prompt:").filter(|s| !s.is_empty()) {
            out.push(Mention::Prompt(name.to_owned()));
        } else if let Some(name) = rest.strip_prefix("symbol:").filter(|s| !s.is_empty()) {
            out.push(Mention::Symbol(name.to_owned()));
        } else if rest.eq_ignore_ascii_case("codebase") {
            out.push(Mention::Codebase);
        } else if rest.eq_ignore_ascii_case("terminal") {
            out.push(Mention::Terminal);
        } else if rest.eq_ignore_ascii_case("clipboard") {
            out.push(Mention::Clipboard);
        } else if !rest.is_empty() && (rest.contains('/') || rest.contains('\\')) {
            out.push(parse_file_mention(rest));
        }
    }
    out
}

fn parse_file_mention(raw: &str) -> Mention {
    let (path, start, end) = split_line_range(raw);
    Mention::File {
        path: path.to_owned(),
        start,
        end,
    }
}

/// Splits a trailing `:<line>` or `:<start>-<end>` suffix from a file path.
fn split_line_range(raw: &str) -> (&str, Option<usize>, Option<usize>) {
    let Some((path, tail)) = raw.rsplit_once(':') else {
        return (raw, None, None);
    };
    if path.is_empty() || tail.is_empty() {
        return (raw, None, None);
    }
    if let Some((start, end)) = tail.split_once('-') {
        if !start.is_empty()
            && !end.is_empty()
            && start.bytes().all(|b| b.is_ascii_digit())
            && end.bytes().all(|b| b.is_ascii_digit())
        {
            if let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) {
                return (path, Some(start), Some(end));
            }
        }
    } else if tail.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(line) = tail.parse::<usize>() {
            return (path, Some(line), Some(line));
        }
    }
    (raw, None, None)
}

/// Extracts inclusive 1-based line numbers `start..=end` from `text` (clamped to the
/// file length) for `@file:path:start-end` context.
pub fn slice_line_range(text: &str, start: usize, end: usize) -> Result<String, String> {
    if start == 0 || end == 0 {
        return Err("line numbers start at 1".to_owned());
    }
    if end < start {
        return Err(format!("invalid line range {start}-{end}"));
    }
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Err("file is empty".to_owned());
    }
    if start > lines.len() {
        return Err(format!(
            "line {start} is beyond end of file ({} lines)",
            lines.len()
        ));
    }
    let end = end.min(lines.len());
    let mut out = lines[start - 1..end].join("\n");
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_workspace(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_mentions_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".winc-complete/prompts")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("src/lib.rs"), "pub fn lib() {}").unwrap();
        fs::write(root.join("README.md"), "# readme").unwrap();
        fs::write(root.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(root.join("ignored.txt"), "ignored").unwrap();
        fs::write(root.join(".env"), "SECRET=1").unwrap();
        fs::write(root.join("secret.pem"), "-----BEGIN").unwrap();
        fs::write(root.join("credentials.json"), "{}").unwrap();
        fs::write(root.join(".winc-complete/prompts/review.md"), "Review").unwrap();
        fs::write(root.join(".winc-complete/prompts/ship.md"), "Ship").unwrap();
        root
    }

    fn file(path: &str, start: Option<usize>, end: Option<usize>) -> Mention {
        Mention::File {
            path: path.into(),
            start,
            end,
        }
    }

    #[test]
    fn parses_file_and_symbol_mentions() {
        assert_eq!(
            parse_mentions(
                "Explain @file:src/main.rs and @symbol:resolve_chat_endpoint, plus @src/config.rs."
            ),
            vec![
                file("src/main.rs", None, None),
                Mention::Symbol("resolve_chat_endpoint".into()),
                file("src/config.rs", None, None),
            ]
        );
        assert!(parse_mentions("email user@example.com and @hello").is_empty());
        assert_eq!(
            parse_mentions("look at @image:src/shot.png please"),
            vec![Mention::Image("src/shot.png".into())]
        );
        assert_eq!(
            parse_mentions("use @codebase @terminal and @clipboard"),
            vec![Mention::Codebase, Mention::Terminal, Mention::Clipboard]
        );
        assert_eq!(
            parse_mentions("follow @prompt:review and @prompt:docs/style.md"),
            vec![
                Mention::Prompt("review".into()),
                Mention::Prompt("docs/style.md".into())
            ]
        );
    }

    #[test]
    fn parses_file_line_ranges() {
        assert_eq!(
            parse_mentions("Look at @file:src/main.rs:10-20, @file:src/lib.rs:7 and @src/a.rs:3-5"),
            vec![
                file("src/main.rs", Some(10), Some(20)),
                file("src/lib.rs", Some(7), Some(7)),
                file("src/a.rs", Some(3), Some(5)),
            ]
        );
        // Malformed ranges stay part of the path.
        assert_eq!(
            parse_mentions("@file:notes:v1.txt"),
            vec![file("notes:v1.txt", None, None)]
        );
    }

    #[test]
    fn slices_line_ranges_and_clamps() {
        let text = "one\ntwo\nthree\nfour\n";
        assert_eq!(slice_line_range(text, 2, 3).unwrap(), "two\nthree\n");
        assert_eq!(slice_line_range(text, 1, 1).unwrap(), "one\n");
        assert_eq!(slice_line_range(text, 3, 99).unwrap(), "three\nfour\n");
        assert!(slice_line_range(text, 0, 1).is_err());
        assert!(slice_line_range(text, 3, 2).is_err());
        assert!(slice_line_range(text, 5, 6)
            .unwrap_err()
            .contains("4 lines"));
        assert!(slice_line_range("", 1, 1).is_err());
    }

    #[test]
    fn mentions_builtin_suggestions_ranges_and_cursor_safety() {
        let (start, end, items) = mention_suggestions(None, "describe @te", 12).unwrap();
        assert_eq!((start, end), (9, 12));
        assert_eq!(items[0].kind, MentionSuggestionKind::Builtin);
        assert_eq!(items[0].insert, "@terminal");
        assert!(!items[0].label.is_empty());
        assert!(!items[0].detail.is_empty());

        let (start, end, items) = mention_suggestions(None, "请 @CODE", 7).unwrap();
        assert_eq!((start, end), (2, 7));
        assert_eq!(items[0].insert, "@codebase");

        let (_, _, items) = mention_suggestions(None, "@", 1).unwrap();
        let inserts: Vec<&str> = items.iter().map(|s| s.insert.as_str()).collect();
        assert_eq!(
            inserts,
            vec![
                "@file:",
                "@symbol:",
                "@image:",
                "@prompt:",
                "@codebase",
                "@terminal",
                "@clipboard"
            ]
        );
        assert!(items
            .iter()
            .all(|s| s.kind == MentionSuggestionKind::Builtin));

        // Cursor before the token end uses the token up to the cursor.
        let (start, end, items) = mention_suggestions(None, "hi @te", 5).unwrap();
        assert_eq!((start, end), (3, 5));
        assert!(items.iter().any(|s| s.insert == "@terminal"));

        // Unicode draft uses char indices, not byte offsets.
        let draft = "你好 @te";
        let cursor = draft.chars().count();
        let (start, end, items) = mention_suggestions(None, draft, cursor).unwrap();
        assert_eq!((start, end), (3, 6));
        assert!(items.iter().any(|s| s.insert == "@terminal"));

        // Out-of-range cursor clamps safely.
        let (start, end, items) = mention_suggestions(None, "@te", 999).unwrap();
        assert_eq!((start, end), (0, 3));
        assert!(items.iter().any(|s| s.insert == "@terminal"));

        assert!(mention_suggestions(None, "plain text", 5).is_none());
        assert!(mention_suggestions(None, "@zzzz", 5).is_none());
        assert!(mention_suggestions(None, "", 0).is_none());
        assert!(mention_suggestions(None, "@te", 0).is_none());
    }

    #[test]
    fn mentions_prompt_files() {
        let root = temp_workspace("prompts");
        let draft = "use @prompt:re";
        let cursor = draft.chars().count();
        let (start, end, items) = mention_suggestions(Some(&root), draft, cursor).unwrap();
        assert_eq!((start, end), (4, cursor));
        let review = items
            .iter()
            .find(|s| s.insert == "@prompt:review")
            .expect("review prompt suggestion");
        assert_eq!(review.kind, MentionSuggestionKind::Prompt);
        assert!(review.label.contains("review"));
        assert!(review.detail.contains("review.md"));
        assert!(!items.iter().any(|s| s.insert == "@prompt:ship"));

        // Bare prefix after @ also matches prompt names.
        let items = mention_suggestions(Some(&root), "@rev", 4).unwrap().2;
        assert!(items.iter().any(|s| s.insert == "@prompt:review"));

        let items = mention_suggestions(Some(&root), "@prompt:", 8).unwrap().2;
        let names: Vec<&str> = items
            .iter()
            .filter(|s| s.kind == MentionSuggestionKind::Prompt)
            .map(|s| s.label.as_str())
            .collect();
        assert_eq!(names, vec!["review", "ship"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mentions_workspace_files_and_skips_sensitive_or_ignored() {
        let root = temp_workspace("files");
        let draft = "check @file:src";
        let cursor = draft.chars().count();
        let (start, end, items) = mention_suggestions(Some(&root), draft, cursor).unwrap();
        assert_eq!((start, end), (6, cursor));
        let files: Vec<&str> = items
            .iter()
            .filter(|s| s.kind == MentionSuggestionKind::File)
            .map(|s| s.insert.as_str())
            .collect();
        assert_eq!(files, vec!["@file:src/lib.rs", "@file:src/main.rs"]);
        let main = items
            .iter()
            .find(|s| s.insert == "@file:src/main.rs")
            .unwrap();
        assert_eq!(main.label, "src/main.rs");

        // Bare @path prefix also suggests workspace files.
        let items = mention_suggestions(Some(&root), "@src", 4).unwrap().2;
        assert!(items
            .iter()
            .any(|s| s.kind == MentionSuggestionKind::File && s.insert == "@file:src/main.rs"));

        // Sensitive, ignored and hidden files are not suggested.
        assert!(mention_suggestions(Some(&root), "@file:ignored", 13).is_none());
        assert!(mention_suggestions(Some(&root), "@file:secret", 12).is_none());
        assert!(mention_suggestions(Some(&root), "@file:credentials", 17).is_none());
        assert!(mention_suggestions(Some(&root), "@file:.env", 10).is_none());

        let items = mention_suggestions(Some(&root), "@file:", 6).unwrap().2;
        let files: Vec<&str> = items
            .iter()
            .filter(|s| s.kind == MentionSuggestionKind::File)
            .map(|s| s.insert.as_str())
            .collect();
        assert_eq!(
            files,
            vec!["@file:README.md", "@file:src/lib.rs", "@file:src/main.rs"]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mentions_limit_workspace_files_to_fifty() {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_mentions_limit_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("many")).unwrap();
        for index in 0..60 {
            fs::write(root.join(format!("many/f{index:02}.txt")), "x").unwrap();
        }
        let items = mention_suggestions(Some(&root), "@file:many/", 11)
            .unwrap()
            .2;
        let count = items
            .iter()
            .filter(|s| s.kind == MentionSuggestionKind::File)
            .count();
        assert_eq!(count, 50);
        let _ = fs::remove_dir_all(&root);
    }
}
