//! Formatting provider (`main.formatting` / `winc/format`): runs a language-appropriate
//! external formatter over document text and returns minimal Winc edits.
#![allow(dead_code)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const FORMAT_TIMEOUT: Duration = Duration::from_secs(10);

/// Formats `text` using an external formatter for `language`. Returns `Ok(None)` when no
/// formatter is available/configured for the language.
pub fn format_text(
    language: &str,
    text: &str,
    file_path: Option<&Path>,
    workspace: &Path,
) -> Result<Option<String>, String> {
    if let Ok(override_cmd) = std::env::var("WINC_COMPLETE_FORMATTER") {
        let trimmed = override_cmd.trim();
        if !trimmed.is_empty() {
            return run_shell_formatter(trimmed, text, workspace).map(Some);
        }
    }
    let lang = language.trim().to_ascii_lowercase();
    let candidates: Vec<(String, Vec<String>)> = match lang.as_str() {
        "rust" => vec![("rustfmt".into(), vec!["--emit".into(), "stdout".into()])],
        "python" | "py" => vec![
            ("ruff".into(), vec!["format".into(), "-".into()]),
            ("black".into(), vec!["-q".into(), "-".into()]),
        ],
        "go" => vec![("gofmt".into(), vec![])],
        "javascript" | "typescript" | "javascriptreact" | "typescriptreact" | "json" | "css"
        | "scss" | "less" | "html" | "markdown" | "md" | "yaml" | "yml" | "vue" => {
            let mut args = vec!["--stdin-filepath".to_owned()];
            let name = file_path
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            args.push(name.to_owned());
            vec![("prettier".into(), args)]
        }
        "c" | "cpp" | "c++" | "csharp" => {
            let name = file_path
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("file");
            vec![(
                "clang-format".into(),
                vec![format!("--assume-filename={name}")],
            )]
        }
        _ => Vec::new(),
    };
    for (program, args) in candidates {
        match run_formatter(&program, &args, text, workspace) {
            Ok(Some(formatted)) => return Ok(Some(formatted)),
            Ok(None) => continue, // not found / no change
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

fn run_shell_formatter(command: &str, text: &str, workspace: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new("cmd");
        cmd.arg("/C");
        cmd.raw_arg(command);
        run_command_with_input(cmd, text, workspace)?
            .ok_or_else(|| "formatter produced no output".to_owned())
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command]);
        run_command_with_input(cmd, text, workspace)?
            .ok_or_else(|| "formatter produced no output".to_owned())
    }
}

fn run_formatter(
    program: &str,
    args: &[String],
    text: &str,
    workspace: &Path,
) -> Result<Option<String>, String> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    run_command_with_input(cmd, text, workspace)
}

/// Runs `cmd` with `text` on stdin; returns `Ok(None)` when the executable is missing.
fn run_command_with_input(
    mut cmd: Command,
    text: &str,
    workspace: &Path,
) -> Result<Option<String>, String> {
    cmd.current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("failed to start formatter: {err}")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let input = text.to_owned();
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() > FORMAT_TIMEOUT {
                    let _ = child.kill();
                    return Err("formatter timed out".to_owned());
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => return Err(format!("formatter wait failed: {err}")),
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("formatter output failed: {err}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "formatter failed".to_owned()
        } else {
            format!("formatter failed: {}", clip(&detail, 300))
        });
    }
    let formatted = String::from_utf8_lossy(&output.stdout).to_string();
    if formatted.trim().is_empty() && !text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(formatted))
}

/// Builds the `winc/format` reply with a whole-document replacement edit when the formatted
/// text differs from the current document text.
pub fn format_reply(
    params: &Value,
    document_text: &str,
    workspace: &Path,
) -> Result<Value, String> {
    let language = params.get("language").and_then(Value::as_str).unwrap_or("");
    let formatted = match format_text(language, document_text, None, workspace)? {
        Some(text) => text,
        None => return Ok(json!({ "edits": [] })),
    };
    if formatted == document_text {
        return Ok(json!({ "edits": [] }));
    }
    Ok(json!({
        "edits": [whole_document_edit(document_text, &formatted)]
    }))
}

pub fn whole_document_edit(original: &str, formatted: &str) -> Value {
    let (end_line, end_column) = end_position(original);
    json!({
        "start": { "line": 1, "column": 1 },
        "end": { "line": end_line, "column": end_column },
        "text": formatted
    })
}

/// 1-based position just after the last character of `text` (Winc line/column are 1-based).
fn end_position(text: &str) -> (usize, usize) {
    let lines: Vec<&str> = text.split('\n').collect();
    let line = lines.len().max(1);
    let column = lines
        .last()
        .map(|line| line.chars().count() + 1)
        .unwrap_or(1);
    (line, column)
}

fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_whole_document_edit_boundaries() {
        let edit = whole_document_edit("a\nb", "x\ny\n");
        assert_eq!(edit["start"], json!({ "line": 1, "column": 1 }));
        assert_eq!(edit["end"], json!({ "line": 2, "column": 2 }));
        assert_eq!(edit["text"], "x\ny\n");
        let edit = whole_document_edit("a\n", "b\n");
        assert_eq!(edit["end"], json!({ "line": 2, "column": 1 }));
        let edit = whole_document_edit("", "a\n");
        assert_eq!(edit["end"], json!({ "line": 1, "column": 1 }));
    }

    #[test]
    fn runs_configured_formatter_and_builds_reply() {
        let workspace = std::env::temp_dir();
        let command = if cfg!(windows) {
            let script = workspace.join(format!("winc_complete_fmt_{}.ps1", std::process::id()));
            std::fs::write(
                &script,
                "$t=[Console]::In.ReadToEnd()\n[Console]::Out.Write($t.Replace('foo','bar'))\n",
            )
            .unwrap();
            format!(
                "powershell -NoProfile -ExecutionPolicy Bypass -File \"{}\"",
                script.display()
            )
        } else {
            "sed 's/foo/bar/g'".to_owned()
        };
        std::env::set_var("WINC_COMPLETE_FORMATTER", &command);
        let reply =
            format_reply(&json!({ "language": "rust" }), "fn foo() {}\n", &workspace).unwrap();
        let edits = reply["edits"].as_array().unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0]["text"], "fn bar() {}\n");
        std::env::remove_var("WINC_COMPLETE_FORMATTER");
        if cfg!(windows) {
            let script = workspace.join(format!("winc_complete_fmt_{}.ps1", std::process::id()));
            let _ = std::fs::remove_file(script);
        }
        let reply =
            format_reply(&json!({ "language": "rust" }), "fn foo() {}\n", &workspace).unwrap();
        assert!(reply["edits"].is_array());
    }
}
