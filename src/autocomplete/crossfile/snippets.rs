use ropey::Rope;

pub(super) fn rope_prefix_chars(rope: &Rope, max_chars: usize) -> String {
    let end = rope.len_chars().min(max_chars);
    rope.slice(0..end).to_string()
}

pub(super) fn extract_lines_around(
    rope: &Rope,
    line_1based: usize,
    radius: usize,
) -> Option<String> {
    let line_idx = line_1based.checked_sub(1)?;
    let len_lines = rope.len_lines();
    if line_idx >= len_lines {
        return None;
    }
    let start = line_idx.saturating_sub(radius);
    let end = (line_idx + radius + 1).min(len_lines);
    if start >= end {
        return None;
    }
    let start_char = rope.line_to_char(start);
    let end_char = if end >= len_lines {
        rope.len_chars()
    } else {
        rope.line_to_char(end)
    };
    if start_char >= end_char {
        return None;
    }
    let text = rope.slice(start_char..end_char).to_string();
    let text = text.trim_end().to_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

pub(super) fn truncate_lines_to_chars(content: &str, max_chars: usize) -> String {
    if content.chars().count() <= max_chars {
        return content.to_owned();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for line in content.lines() {
        let len = line.chars().count() + 1;
        if used + len > max_chars {
            break;
        }
        out.push_str(line);
        out.push('\n');
        used += len;
    }
    if out.is_empty() {
        return content.chars().take(max_chars).collect();
    }
    out.trim_end_matches('\n').to_owned()
}
