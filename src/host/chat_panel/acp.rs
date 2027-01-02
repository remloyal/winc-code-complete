use super::*;

const ACP_EXTENDED_TIMEOUT: Duration = Duration::from_secs(20);

fn acp_clip_notice(text: String) -> String {
    const MAX_NOTICE_CHARS: usize = 1200;
    if text.chars().count() <= MAX_NOTICE_CHARS {
        return text;
    }
    let mut out: String = text.chars().take(MAX_NOTICE_CHARS).collect();
    out.push('…');
    out
}

fn acp_pick_index(msg: &Value) -> Option<usize> {
    msg.pointer("/result/index")
        .and_then(Value::as_u64)
        .map(|index| index as usize)
}

fn acp_input_value(msg: &Value) -> Option<String> {
    if msg.get("error").is_some() {
        return None;
    }
    msg.get("result")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn acp_headers_json(headers: &[(String, String)]) -> Value {
    if headers.is_empty() {
        return Value::Null;
    }
    let mut map = serde_json::Map::new();
    for (key, value) in headers {
        map.insert(key.clone(), Value::String(value.clone()));
    }
    Value::Object(map)
}

mod auth;
mod extended;
mod menu;
mod providers;
mod sessions;
