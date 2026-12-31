//! Extracts clickable `path:line[:column]` references from tool results so the chat panel
//! can offer `winc/openFile` navigation buttons.
#![allow(dead_code)]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathLink {
    pub path: String,
    pub line: usize,
    pub column: usize,
    pub label: String,
}

pub fn extract_path_links(text: &str, limit: usize) -> Vec<PathLink> {
    let mut links: Vec<PathLink> = Vec::new();
    for raw in text.split_whitespace() {
        if links.len() >= limit {
            break;
        }
        let token = raw.trim_matches(|c: char| {
            matches!(
                c,
                '`' | '"'
                    | '\''
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '<'
                    | '>'
                    | ','
                    | ';'
                    | ':'
                    | '.'
                    | '*'
                    | '|'
            )
        });
        if token.is_empty() || token.contains("://") || token.starts_with('@') {
            continue;
        }
        let Some(link) = parse_path_link(token) else {
            continue;
        };
        if links
            .iter()
            .any(|existing| existing.path == link.path && existing.line == link.line)
        {
            continue;
        }
        links.push(link);
    }
    links
}

fn parse_path_link(token: &str) -> Option<PathLink> {
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() < 2 {
        return None;
    }
    let mut end = parts.len();
    let mut column = 1usize;
    let Ok(last) = parts[end - 1].parse::<usize>() else {
        return None;
    };
    let mut line = last;
    end -= 1;
    if end >= 2 {
        if let Ok(prev) = parts[end - 1].parse::<usize>() {
            column = line.max(1);
            line = prev;
            end -= 1;
        }
    }
    if line == 0 || end == 0 {
        return None;
    }
    let path = parts[..end].join(":");
    if path.is_empty() || path.ends_with('/') || path.ends_with('\\') {
        return None;
    }
    let file_like = path.contains('/') || path.contains('\\') || path.contains('.');
    if !file_like {
        return None;
    }
    let label = if column > 1 {
        format!("{path}:{line}:{column}")
    } else {
        format!("{path}:{line}")
    };
    Some(PathLink {
        path,
        line,
        column: column.max(1),
        label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_deduplicates_path_links() {
        let text = "src/main.rs:42:5: error here\nsee src/lib.rs:10 and src/main.rs:42:5\nhttps://example.com/a.rs:3\nC:/proj/a.rs:7\nplain:42\n";
        let links = extract_path_links(text, 10);
        assert_eq!(
            links,
            vec![
                PathLink {
                    path: "src/main.rs".into(),
                    line: 42,
                    column: 5,
                    label: "src/main.rs:42:5".into()
                },
                PathLink {
                    path: "src/lib.rs".into(),
                    line: 10,
                    column: 1,
                    label: "src/lib.rs:10".into()
                },
                PathLink {
                    path: "C:/proj/a.rs".into(),
                    line: 7,
                    column: 1,
                    label: "C:/proj/a.rs:7".into()
                }
            ]
        );
        assert_eq!(extract_path_links(text, 1).len(), 1);
        assert!(extract_path_links("no links here", 5).is_empty());
    }
}
