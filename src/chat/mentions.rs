//! Parses `@file:path[:start[-end]]`, `@symbol:name`, and `@path/to/file[:start[-end]]`
//! mentions in chat input.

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
}
