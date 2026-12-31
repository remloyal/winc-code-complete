//! Parses `@file:path`, `@symbol:name`, and `@path/to/file` mentions in chat input.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    File(String),
    Symbol(String),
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
        if let Some(path) = rest.strip_prefix("file:").filter(|s| !s.is_empty()) {
            out.push(Mention::File(path.to_owned()));
        } else if let Some(name) = rest.strip_prefix("symbol:").filter(|s| !s.is_empty()) {
            out.push(Mention::Symbol(name.to_owned()));
        } else if !rest.is_empty() && (rest.contains('/') || rest.contains('\\')) {
            out.push(Mention::File(rest.to_owned()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_and_symbol_mentions() {
        assert_eq!(
            parse_mentions(
                "Explain @file:src/main.rs and @symbol:resolve_chat_endpoint, plus @src/config.rs."
            ),
            vec![
                Mention::File("src/main.rs".into()),
                Mention::Symbol("resolve_chat_endpoint".into()),
                Mention::File("src/config.rs".into()),
            ]
        );
        assert!(parse_mentions("email user@example.com and @hello").is_empty());
    }
}
