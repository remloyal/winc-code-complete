use serde_json::Value;

use super::{clip_preview, truncate_output};

pub fn shell_argv(command: &str) -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd".to_owned(), "/C".to_owned(), command.to_owned()]
    } else {
        vec!["sh".to_owned(), "-c".to_owned(), command.to_owned()]
    }
}

/// Argv for a background terminal command: the command stays a separate argv element.
pub fn background_argv(command: &str) -> Vec<String> {
    if cfg!(windows) {
        vec!["cmd.exe".to_owned(), "/C".to_owned(), command.to_owned()]
    } else {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".to_owned());
        vec![shell, "-lc".to_owned(), command.to_owned()]
    }
}

/// Background terminal title for `winc/openTerminal`.
pub fn background_terminal_title(command: &str) -> String {
    format!("Agent: {}", clip_preview(command, 60))
}

/// Clamps `read_terminal_output` limit: default 8000, range 100..=20000.
pub fn clamp_terminal_limit(limit: Option<u64>) -> u64 {
    limit.unwrap_or(8000).clamp(100, 20_000)
}

fn exit_status_code(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Object(map) => map.get("code").and_then(exit_status_code).or_else(|| {
            map.get("signal")
                .and_then(Value::as_str)
                .filter(|signal| !signal.is_empty())
                .map(|signal| format!("signal {signal}"))
        }),
        _ => None,
    }
}

/// Formats a `winc/terminalOutput` result for the model.
pub fn format_terminal_output(id: u64, result: &Value) -> String {
    let output = result.get("output").and_then(Value::as_str).unwrap_or("");
    let truncated = result
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let body = if output.trim().is_empty() {
        "(no output yet)".to_owned()
    } else {
        output.trim_end_matches(['\r', '\n']).to_owned()
    };
    let mut out = format!(
        "Terminal {id} output{}:\n{body}",
        if truncated { " (truncated)" } else { "" }
    );
    if let Some(code) = result.get("exitStatus").and_then(exit_status_code) {
        out.push_str(&format!("\nExit status: {code}"));
    }
    out
}

pub fn format_run_result(result: &Value) -> String {
    let code = result
        .get("code")
        .and_then(Value::as_i64)
        .map(|c| c.to_string())
        .unwrap_or_else(|| "null".to_owned());
    let timed_out = result
        .get("timedOut")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let stdout = result.get("stdout").and_then(Value::as_str).unwrap_or("");
    let stderr = result.get("stderr").and_then(Value::as_str).unwrap_or("");
    let mut out = format!(
        "exit code: {code}{}\n",
        if timed_out { " (timed out)" } else { "" }
    );
    if !stdout.trim().is_empty() {
        out.push_str("stdout:\n");
        out.push_str(stdout);
        out.push('\n');
    }
    if !stderr.trim().is_empty() {
        out.push_str("stderr:\n");
        out.push_str(stderr);
        out.push('\n');
    }
    truncate_output(&out, 8000)
}
