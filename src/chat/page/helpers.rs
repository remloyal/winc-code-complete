use super::*;

fn clip(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

pub(super) fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub(super) fn button(
    id: &str,
    label: &str,
    primary: bool,
    subtle: bool,
    compact: bool,
    tooltip: &str,
) -> Value {
    json!({
        "type": "button",
        "id": id,
        "text": label,
        "primary": primary,
        "subtle": subtle,
        "compact": compact,
        "tooltip": tooltip
    })
}

pub(super) fn icon_button(
    id: &str,
    icon: &str,
    label: &str,
    primary: bool,
    subtle: bool,
    compact: bool,
    tooltip: &str,
) -> Value {
    let mut value = button(id, label, primary, subtle, compact, tooltip);
    value["icon"] = json!(icon);
    value
}

pub(super) fn select_control(
    id: &str,
    options: Vec<String>,
    selected: usize,
    opens_up: bool,
    tooltip: &str,
) -> Value {
    json!({
        "type": "select",
        "id": id,
        "kind": "dropdown",
        "options": options,
        "value": selected,
        "compact": true,
        "opens": if opens_up { "up" } else { "down" },
        "tooltip": tooltip
    })
}

pub(super) fn muted_text(text: &str) -> Value {
    json!({ "type": "text", "muted": true, "text": text })
}

pub(super) fn error_text(text: &str) -> Value {
    if text.contains('\n') {
        json!({ "type": "text", "tone": "error", "mono": true, "text": text })
    } else {
        json!({ "type": "text", "tone": "error", "text": text })
    }
}

pub(super) fn notice_text(text: &str) -> Value {
    if text.contains('\n') {
        json!({ "type": "text", "muted": true, "mono": true, "text": text })
    } else {
        muted_text(text)
    }
}

pub(super) fn bold_text(text: &str) -> Value {
    json!({ "type": "text", "spans": [{ "text": text, "bold": true }] })
}

pub(super) fn markdown(id: &str, source: &str) -> Value {
    json!({
        "type": "markdown",
        "id": id,
        "source": clip(source, MAX_MARKDOWN_BYTES)
    })
}


pub(super) fn truncate_label(text: &str, max_chars: usize) -> String {
    let single_line = text.replace(['\r', '\n'], " ");
    if single_line.chars().count() <= max_chars {
        return single_line;
    }
    let mut out: String = single_line
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

