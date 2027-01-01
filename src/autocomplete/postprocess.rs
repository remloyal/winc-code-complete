//! Completion postprocessing: cleanup of provider artifacts, suffix-overlap trimming,
//! delimiter balancing, single-line enforcement, and Winc ghost-text limits.

use crate::rpc::Position;

const FIM_TOKENS: &[&str] = &[
    "<|endoftext|>",
    "<|begin_of_text|>",
    "<|fim_begin|>",
    "<|fim_end|>",
    "<|fim_hole|>",
    "<|fim_prefix|>",
    "<|fim_suffix|>",
    "<|fim_middle|>",
    "<|fim_pad|>",
    "<|repo_name|>",
    "<|file_sep|>",
    "<|file_separator|>",
    "<|im_start|>",
    "<|im_end|>",
    "<|eot_id|>",
    "<|end_of_text|>",
    "<|end_of_turn|>",
    "<end_of_turn>",
    "<eos>",
    "<EOT>",
    "<PRE>",
    "<SUF>",
    "<MID>",
    "<[fim-prefix]>",
    "<[fim-suffix]>",
    "<[fim-middle]>",
    "<[fim_prefix]>",
    "<[fim_suffix]>",
    "<[fim_middle]>",
    "<[end▁of▁sentence]>",
    "<[PAD▁TOKEN]>",
    "<[SEP▁TOKEN]>",
    "<[begin▁of▁sentence]>",
    "<fim_prefix>",
    "<fim_suffix>",
    "<fim_middle>",
    "<fim-prefix>",
    "<fim-suffix>",
    "<fim-middle>",
    "<file_sep>",
    "<｜fim▁begin｜>",
    "<｜fim▁hole｜>",
    "<｜fim▁end｜>",
    "<｜end▁of▁sentence｜>",
    "[PREFIX]",
    "[SUFFIX]",
    "</fim_middle>",
    "</COMPLETION>",
    "<COMPLETION>",
    "{{FILL_HERE}}",
];

pub fn normalize_lf(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            chars.next_if_eq(&'\n');
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

pub fn advance_position(pos: Position, inserted_lf: &str) -> Position {
    let mut line = pos.line;
    let mut column = pos.column;
    for ch in inserted_lf.chars() {
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    Position { line, column }
}

/// Cleans raw FIM output before pushing to `winc/setGhostText`.
pub fn clean_completion(
    raw: &str,
    suffix: &str,
    single_line: bool,
    max_bytes: usize,
    max_lines: usize,
) -> Option<String> {
    if raw.is_empty() {
        return None;
    }

    let mut text = normalize_lf(raw);

    // Strip a leaked `<COMPLETION>` opener from hole-filler prompts.
    if let Some(idx) = text.find("<COMPLETION>") {
        if text[..idx].trim().is_empty() {
            text = text[idx + "<COMPLETION>".len()..].to_owned();
        }
    }

    // Truncate at any leaked FIM sentinel/template token.
    let mut cut = text.len();
    for token in FIM_TOKENS {
        if let Some(idx) = text.find(token) {
            cut = cut.min(idx);
        }
    }
    text.truncate(cut);

    text = strip_code_fences(&text);

    if single_line {
        if let Some(nl) = text.find('\n') {
            text.truncate(nl);
        }
    }

    let closer_on_line = suffix_leading_closer(suffix).is_some();

    // Stop runaway repetitive lines (3+ identical consecutive non-empty lines).
    text = truncate_line_repetitions(&text);

    // Never cross past an auto-paired closing delimiter right after the cursor.
    text = truncate_at_suffix_closer(&text, suffix);

    // Trim overlap against suffix start (same-line closers and duplicated next line).
    text = trim_suffix_overlap(&text, suffix);

    if text.contains('\n') {
        text = trim_trailing_blank_lines(&text, closer_on_line);
    }

    text = clamp_ghost_limits(&text, max_bytes, max_lines);

    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Final cleanup before the completed suggestion is published.
pub fn clean_final_completion(
    raw: &str,
    suffix: &str,
    single_line: bool,
    max_bytes: usize,
    max_lines: usize,
) -> Option<String> {
    let cleaned = clean_completion(raw, suffix, single_line, max_bytes, max_lines)?;
    if single_line || !cleaned.contains('\n') {
        return Some(cleaned);
    }
    let truncated = truncate_incomplete_tail(&cleaned, suffix);
    if truncated.trim().is_empty() {
        None
    } else {
        Some(truncated)
    }
}

/// Drops trailing lines that end mid-expression (operator, opening delimiter or a lone
/// keyword) from a multi-line completion.
pub fn truncate_incomplete_tail(text: &str, _suffix: &str) -> String {
    let mut out = text.to_owned();
    loop {
        if !out.contains('\n') {
            break;
        }
        let Some((head, last)) = out.rsplit_once('\n') else {
            break;
        };
        if !last_line_incomplete(last) {
            break;
        }
        out = head.to_owned();
    }
    if !out.contains('\n') && last_line_incomplete(&out) {
        out.clear();
    }
    out
}

fn last_line_incomplete(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.ends_with([
        '+', '-', '*', '/', '%', '=', ',', '.', '(', '[', '{', '&', '|', '<', '>',
    ]) {
        return true;
    }
    if matches!(
        trimmed,
        "return"
            | "if"
            | "else"
            | "for"
            | "while"
            | "match"
            | "and"
            | "or"
            | "not"
            | "in"
            | "is"
            | "fn"
            | "def"
            | "let"
            | "const"
            | "var"
    ) {
        return true;
    }
    let mut depth = 0i32;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if in_double || in_single {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if (in_double && ch == '"') || (in_single && ch == '\'') {
                in_double = false;
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => in_double = true,
            '\'' => in_single = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
    }
    depth > 0
}

fn strip_code_fences(text: &str) -> String {
    if !text.contains("```") {
        return text.to_owned();
    }
    text.split('\n')
        .filter(|line| !is_code_fence_line(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A markdown fence line is ``` or ```lang with no code on it; inline backticks stay intact.
fn is_code_fence_line(line: &str) -> bool {
    let trimmed = line.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return false;
    };
    if rest.contains('`') {
        return false;
    }
    let tag = rest.trim();
    tag.is_empty()
        || tag.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '#' | '.' | ' ' | '\t')
        })
}

fn trim_trailing_blank_lines(text: &str, keep_newline: bool) -> String {
    let had_trailing_newline = text.ends_with('\n');
    let mut lines: Vec<&str> = text.split('\n').collect();
    while lines.len() > 1 && lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let mut out = lines.join("\n");
    if keep_newline {
        let leading_blank = out.trim_start_matches([' ', '\t']).starts_with('\n');
        let last_non_empty = !out.rsplit('\n').next().unwrap_or("").trim().is_empty();
        if (had_trailing_newline || leading_blank) && last_non_empty {
            out.push('\n');
        }
    }
    out
}

fn truncate_line_repetitions(text: &str) -> String {
    let text = truncate_same_line_runs(text);
    truncate_repeated_blocks(&text)
}

fn truncate_same_line_runs(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() < 4 {
        return text.to_owned();
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut repeat_count = 0usize;
    let mut prev: Option<&str> = None;

    for line in lines {
        let trimmed = line.trim();
        if !trimmed.is_empty() && prev == Some(trimmed) {
            repeat_count += 1;
            if repeat_count >= 3 {
                break;
            }
        } else {
            repeat_count = 0;
            prev = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            };
        }
        out.push(line);
    }

    out.join("\n")
}

fn truncate_repeated_blocks(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let trimmed: Vec<&str> = lines.iter().map(|line| line.trim()).collect();
    let non_empty: Vec<usize> = (0..end).filter(|&i| !trimmed[i].is_empty()).collect();
    let max_block = (non_empty.len() / 4).min(12);

    for block_len in 1..=max_block {
        let pattern_start = non_empty.len() - block_len;
        let pattern: Vec<&str> = non_empty[pattern_start..]
            .iter()
            .map(|&i| trimmed[i])
            .collect();
        let mut start = pattern_start;
        while start >= block_len {
            let candidate = start - block_len;
            let matches = (0..block_len).all(|i| trimmed[non_empty[candidate + i]] == pattern[i]);
            if matches {
                start = candidate;
            } else {
                break;
            }
        }
        let copies = (non_empty.len() - start) / block_len;
        if copies > 3 {
            let keep_end = start + 3 * block_len - 1;
            let last_line = non_empty[keep_end];
            return lines[..=last_line].join("\n");
        }
    }
    text.to_owned()
}

fn suffix_leading_closer(suffix: &str) -> Option<char> {
    suffix
        .split(['\r', '\n'])
        .next()
        .unwrap_or("")
        .trim_start()
        .chars()
        .next()
        .filter(|c| matches!(c, ')' | ']' | '}'))
}

fn truncate_at_suffix_closer(completion: &str, suffix: &str) -> String {
    let Some(close) = suffix_leading_closer(suffix) else {
        return completion.to_owned();
    };
    let open = match close {
        ')' => '(',
        ']' => '[',
        '}' => '{',
        _ => unreachable!(),
    };
    let mut depth = 0usize;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in completion.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if ch == '"' {
            in_double = true;
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            if depth == 0 {
                let head = &completion[..idx];
                return if head.trim().is_empty() {
                    String::new()
                } else {
                    head.to_owned()
                };
            }
            depth -= 1;
        }
    }
    completion.to_owned()
}

fn trim_suffix_overlap(completion: &str, suffix: &str) -> String {
    if completion.is_empty() || suffix.is_empty() {
        return completion.to_owned();
    }
    let suffix_lf = normalize_lf(suffix);
    let suffix_first_line = suffix_lf.split('\n').next().unwrap_or("");

    let max_check = completion.len().min(suffix_lf.len()).min(128);
    let mut best_overlap = 0usize;
    for len in (1..=max_check).rev() {
        let cut = completion.len() - len;
        if completion.is_char_boundary(cut)
            && suffix_lf.is_char_boundary(len)
            && completion[cut..] == suffix_lf[..len]
            && trim_preserves_delimiter_balance(completion, cut)
        {
            best_overlap = len;
            break;
        }
    }
    let mut trimmed = if best_overlap > 0 {
        completion[..completion.len() - best_overlap].to_owned()
    } else {
        completion.to_owned()
    };

    if best_overlap == 0 && !trimmed.contains('\n') {
        let suffix_trimmed = suffix_first_line.trim_start();
        if !suffix_trimmed.is_empty() && suffix_trimmed.len() < suffix_first_line.len() {
            let max_c = trimmed.len().min(suffix_trimmed.len()).min(64);
            for len in (1..=max_c).rev() {
                let cut = trimmed.len() - len;
                if trimmed.is_char_boundary(cut)
                    && suffix_trimmed.is_char_boundary(len)
                    && trimmed[cut..] == suffix_trimmed[..len]
                    && trim_preserves_delimiter_balance(&trimmed, cut)
                {
                    trimmed.truncate(cut);
                    break;
                }
            }
        }
    }

    if trimmed.contains('\n') {
        let first_non_empty_suffix = suffix_lf.lines().find(|l| !l.trim().is_empty());
        if let Some(next_line) = first_non_empty_suffix {
            if let Some((head, last)) = trimmed.rsplit_once('\n') {
                if !last.trim().is_empty()
                    && last.trim() == next_line.trim()
                    && trim_preserves_delimiter_balance(&trimmed, head.len())
                {
                    trimmed = head.to_owned();
                }
            }
        }
    }

    trimmed
}

fn trim_preserves_delimiter_balance(full: &str, cut: usize) -> bool {
    let remaining = &full[..cut];
    for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
        if unmatched_opens(remaining, open, close) > unmatched_opens(full, open, close) {
            return false;
        }
    }
    for quote in ['"', '`'] {
        let full_count = count_unescaped(full, quote);
        if full_count > 0
            && full_count.is_multiple_of(2)
            && !count_unescaped(remaining, quote).is_multiple_of(2)
        {
            return false;
        }
    }
    true
}

fn unmatched_opens(s: &str, open: char, close: char) -> usize {
    let mut depth = 0usize;
    let mut in_double = false;
    let mut escaped = false;
    for ch in s.chars() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if ch == '"' {
            in_double = true;
            continue;
        }
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.saturating_sub(1);
        }
    }
    depth
}

fn count_unescaped(s: &str, target: char) -> usize {
    let mut count = 0usize;
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == target {
            count += 1;
        }
    }
    count
}

fn clamp_ghost_limits(text: &str, max_bytes: usize, max_lines: usize) -> String {
    let max_lines = max_lines.max(1);
    let mut out = String::with_capacity(text.len().min(max_bytes));
    let mut line_count = 1usize;

    for ch in text.chars() {
        if ch == '\n' {
            if line_count >= max_lines {
                break;
            }
            line_count += 1;
        }
        if out.len() + ch.len_utf8() > max_bytes {
            break;
        }
        out.push(ch);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_single_line_and_clamps_limits() {
        let out = clean_completion("    return x\n    more()", "", true, 16384, 64).unwrap();
        assert_eq!(out, "    return x");

        let out = clean_completion("a\nb\nc\nd\ne", "", false, 16384, 3).unwrap();
        assert_eq!(out, "a\nb\nc");
        let out = clean_completion("abcdef", "", false, 4, 64).unwrap();
        assert_eq!(out, "abcd");
    }

    #[test]
    fn strips_fences_and_tokens() {
        let out = clean_completion("```python\nprint(1)\n```", "", false, 16384, 64).unwrap();
        assert_eq!(out, "print(1)");
        let out = clean_completion("foo()<|fim_middle|>bar", "", false, 16384, 64).unwrap();
        assert_eq!(out, "foo()");
        let out =
            clean_completion("<COMPLETION>return 1</COMPLETION>", "", false, 16384, 64).unwrap();
        assert_eq!(out, "return 1");
        assert!(clean_completion("   \n ", "", false, 16384, 64).is_none());
    }

    #[test]
    fn trims_suffix_overlap_without_unbalancing() {
        let out = clean_completion("foo())\n", ")\n", false, 16384, 64).unwrap();
        assert_eq!(out, "foo()");
        let out = clean_completion("call(foo())", ")", false, 16384, 64).unwrap();
        assert_eq!(out, "call(foo())");
    }

    #[test]
    fn drops_incomplete_trailing_lines() {
        let out = clean_final_completion("let x = 1;\nlet y =", "", false, 16384, 64).unwrap();
        assert_eq!(out, "let x = 1;");
        let out = clean_final_completion(
            "def f():\n    if x:\n        return a +",
            "",
            false,
            16384,
            64,
        )
        .unwrap();
        assert_eq!(out, "def f():\n    if x:");
        let out = clean_final_completion("foo(\n    bar(", "", false, 16384, 64);
        assert!(out.is_none());
    }

    #[test]
    fn stops_before_suffix_closer_and_repetitions() {
        let out = clean_completion("if x:\n    pass\n}\n", "}\n", false, 16384, 64).unwrap();
        assert_eq!(out, "if x:\n    pass\n");
        let out = clean_completion("a\nb\nb\nb\nb\n", "", false, 16384, 64).unwrap();
        assert_eq!(out, "a\nb\nb\nb");
    }

    #[test]
    fn truncates_fim_sentinels_even_at_start() {
        let tokens = [
            "<|fim_prefix|>",
            "<|fim_suffix|>",
            "<|fim_middle|>",
            "<|endoftext|>",
            "<｜fim▁begin｜>",
            "<｜fim▁hole｜>",
            "<｜fim▁end｜>",
            "[SUFFIX]",
            "[PREFIX]",
            "<PRE>",
            "<SUF>",
            "<MID>",
            "<[fim-prefix]>",
            "<|fim_end|>",
            "</fim_middle>",
            "{{FILL_HERE}}",
            "</COMPLETION>",
        ];
        for token in tokens {
            let raw = format!("let x = 1;{token}let y = 2;");
            assert_eq!(
                clean_completion(&raw, "", false, 16384, 64).as_deref(),
                Some("let x = 1;")
            );
            let raw = format!("{token}let y = 2;");
            assert!(clean_completion(&raw, "", false, 16384, 64).is_none());
        }
    }

    #[test]
    fn strips_fence_lines_without_touching_inline_backticks() {
        let out = clean_completion("let s = `hello`;", "", false, 16384, 64).unwrap();
        assert_eq!(out, "let s = `hello`;");
        let out = clean_completion(
            "```rust\nfn f() {\n    println!(\"hi\");\n}\n```",
            "",
            false,
            16384,
            64,
        )
        .unwrap();
        assert_eq!(out, "fn f() {\n    println!(\"hi\");\n}");
        let out =
            clean_completion("```\nlet a = 1;\n```\nlet b = 2;", "", false, 16384, 64).unwrap();
        assert_eq!(out, "let a = 1;\nlet b = 2;");
        assert!(clean_completion("```python", "", false, 16384, 64).is_none());
    }

    #[test]
    fn normalizes_crlf_and_trims_trailing_blank_lines() {
        let out = clean_completion("line1\r\nline2\r\n\r\n", "", false, 16384, 64).unwrap();
        assert_eq!(out, "line1\nline2");
        let out = clean_completion("return 1\r\nmore()", "", true, 16384, 64).unwrap();
        assert_eq!(out, "return 1");
        let out = clean_completion("foo()\n   \n\t\n", "", false, 16384, 64).unwrap();
        assert_eq!(out, "foo()");
        let out = clean_completion("foo()\n\n    bar()\n\n", "", false, 16384, 64).unwrap();
        assert_eq!(out, "foo()\n\n    bar()");
        let out = clean_completion("if x:\n    pass\n   \n", "}\n", false, 16384, 64).unwrap();
        assert_eq!(out, "if x:\n    pass\n");
    }

    #[test]
    fn truncates_repeated_line_blocks_but_keeps_normal_code() {
        let out = clean_completion("a\nb\na\nb\na\nb\na\nb", "", false, 16384, 64).unwrap();
        assert_eq!(out, "a\nb\na\nb\na\nb");
        let paragraph = "x()\n\ny()\n\nx()\n\ny()\n\nx()\n\ny()\n\nx()\n\ny()";
        let out = clean_completion(paragraph, "", false, 16384, 64).unwrap();
        assert_eq!(out, "x()\n\ny()\n\nx()\n\ny()\n\nx()\n\ny()");
        let code = "if a {\n    x += 1;\n}\nif b {\n    x += 1;\n}";
        assert_eq!(
            clean_completion(code, "", false, 16384, 64).as_deref(),
            Some(code)
        );
    }

    #[test]
    fn filters_run_before_incomplete_tail_balancing() {
        let out = clean_final_completion(
            "```python\ndef f():\n    return a +\n```",
            "",
            false,
            16384,
            64,
        )
        .unwrap();
        assert_eq!(out, "def f():");
        let out =
            clean_final_completion("```json\n{\"a\": 1}<|fim_end|>\n```", "", false, 16384, 64)
                .unwrap();
        assert_eq!(out, "{\"a\": 1}");
        let out =
            clean_final_completion("let s = \"foo(bar\";\nlet y =", "", false, 16384, 64).unwrap();
        assert_eq!(out, "let s = \"foo(bar\";");
    }
}
