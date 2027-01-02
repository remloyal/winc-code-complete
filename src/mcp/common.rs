use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

pub(super) const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const OAUTH_WAIT_GRACE: Duration = Duration::from_secs(185);
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const MAX_STDERR_TAIL: usize = 8 * 1024;

pub(super) type RawTool = (String, String, Value);

/// Per-connection flags and updated URIs set by server notifications for hot refresh polling.
#[derive(Clone, Default)]
pub(super) struct ChangeFlags {
    pub(super) tools: Arc<AtomicBool>,
    pub(super) resources: Arc<AtomicBool>,
    pub(super) updated: Arc<Mutex<Vec<String>>>,
}

impl ChangeFlags {
    pub(super) fn note(&self, method: &str, params: &Value) {
        match method {
            "notifications/tools/list_changed" => self.tools.store(true, Ordering::Release),
            "notifications/resources/list_changed" => {
                self.resources.store(true, Ordering::Release);
                // Resource changes affect the exposed synthetic tools too.
                self.tools.store(true, Ordering::Release);
            }
            "notifications/resources/updated" => {
                if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                    if !uri.is_empty() {
                        let mut guard = self.updated.lock().unwrap_or_else(|e| e.into_inner());
                        if !guard.iter().any(|existing| existing == uri) {
                            guard.push(uri.to_owned());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn take_tools(&self) -> bool {
        self.tools.swap(false, Ordering::AcqRel)
    }

    pub(super) fn take_resources(&self) -> bool {
        self.resources.swap(false, Ordering::AcqRel)
    }

    pub(super) fn take_updated(&self) -> Vec<String> {
        std::mem::take(&mut *self.updated.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Builds the JSON-RPC response to a server-initiated request.
pub(super) fn server_request_reply(method: &str, id: &Value) -> Value {
    match method {
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "roots/list" => json!({ "jsonrpc": "2.0", "id": id, "result": { "roots": [] } }),
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not supported: {method}") }
        }),
    }
}

pub(super) fn record_http_error(errors: &Mutex<String>, message: &str) {
    let mut tail = errors.lock().unwrap_or_else(|e| e.into_inner());
    if !tail.is_empty() {
        tail.push('\n');
    }
    tail.push_str(message);
    if tail.len() > MAX_STDERR_TAIL {
        let mut cut = tail.len() - MAX_STDERR_TAIL;
        while !tail.is_char_boundary(cut) {
            cut += 1;
        }
        tail.drain(..cut);
    }
}

pub(super) fn clip_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

pub(super) fn error_message(error: &Value) -> String {
    if let Some(message) = error.get("message").and_then(Value::as_str) {
        if let Some(code) = error.get("code").and_then(Value::as_i64) {
            return format!("MCP error {code}: {message}");
        }
        return message.to_owned();
    }
    error.to_string()
}
