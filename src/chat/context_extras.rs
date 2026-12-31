//! Extra chat context sources: recent terminal output ring buffer and OS clipboard.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::process::Command;

const MAX_TERMINAL_ENTRIES: usize = 5;
const MAX_SINGLE_OUTPUT_CHARS: usize = 4000;
pub const MAX_CLIPBOARD_CHARS: usize = 20_000;

#[derive(Debug, Default, Clone)]
pub struct TerminalHistory {
    entries: VecDeque<(String, String)>,
}

impl TerminalHistory {
    pub fn push(&mut self, label: impl Into<String>, output: impl Into<String>) {
        let label = clip_chars(label.into().trim(), 120);
        let output = clip_chars(output.into().trim(), MAX_SINGLE_OUTPUT_CHARS);
        if output.is_empty() {
            return;
        }
        if self
            .entries
            .back()
            .is_some_and(|(last_label, last_output)| *last_label == label && *last_output == output)
        {
            return;
        }
        self.entries.push_back((label, output));
        while self.entries.len() > MAX_TERMINAL_ENTRIES {
            self.entries.pop_front();
        }
    }

    /// Replaces the latest output for `label` (used when polling a live Winc terminal).
    pub fn set_latest(&mut self, label: impl Into<String>, output: impl Into<String>) {
        let label = clip_chars(label.into().trim(), 120);
        let output = clip_chars(output.into().trim(), MAX_SINGLE_OUTPUT_CHARS);
        if output.is_empty() {
            return;
        }
        if let Some(entry) = self.entries.iter_mut().rev().find(|(l, _)| *l == label) {
            entry.1 = output;
            return;
        }
        self.push(label, output);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Most recent terminal outputs (newest last), truncated to `max_chars`.
    pub fn latest_text(&self, max_chars: usize) -> Option<String> {
        if self.entries.is_empty() || max_chars == 0 {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        let mut used = 0usize;
        for (label, output) in self.entries.iter().rev() {
            let block = if label.is_empty() {
                output.clone()
            } else {
                format!("// terminal: {label}\n{output}")
            };
            let block_chars = block.chars().count();
            if used + block_chars > max_chars {
                if parts.is_empty() {
                    parts.push(clip_chars(&block, max_chars));
                }
                break;
            }
            used += block_chars + 2;
            parts.push(block);
        }
        parts.reverse();
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    }
}

pub fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Reads plain text from the OS clipboard using the platform's standard tool.
pub fn read_clipboard_text() -> Result<String, String> {
    let output = clipboard_command()
        .output()
        .map_err(|e| format!("clipboard unavailable: {e}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "clipboard command failed".to_owned()
        } else {
            format!("clipboard command failed: {}", clip_chars(&detail, 200))
        });
    }
    let text = String::from_utf8_lossy(&output.stdout)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let text = text.trim_end_matches('\n');
    if text.trim().is_empty() {
        return Err("clipboard is empty".to_owned());
    }
    Ok(clip_chars(text, MAX_CLIPBOARD_CHARS))
}

#[cfg(target_os = "windows")]
fn clipboard_command() -> Command {
    let mut command = Command::new("powershell");
    command.args([
        "-NoProfile",
        "-Command",
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
    ]);
    command
}

#[cfg(target_os = "macos")]
fn clipboard_command() -> Command {
    let mut command = Command::new("pbpaste");
    command.arg("-Prefer");
    command.arg("txt");
    command
}

#[cfg(all(unix, not(target_os = "macos")))]
fn clipboard_command() -> Command {
    for (program, args) in [
        ("wl-paste", vec!["--no-newline"]),
        ("xclip", vec!["-selection", "clipboard", "-o"]),
        ("xsel", vec!["--clipboard", "--output"]),
    ] {
        let mut command = Command::new(program);
        command.args(args);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_history_formats_and_truncates() {
        let mut history = TerminalHistory::default();
        assert!(history.latest_text(100).is_none());
        for index in 0..7 {
            history.push(format!("cmd {index}"), format!("output {index}\nmore"));
        }
        let text = history.latest_text(10_000).unwrap();
        assert!(text.contains("// terminal: cmd 6"));
        assert!(text.contains("output 6"));
        assert!(!text.contains("cmd 0"));
        assert!(text.contains("cmd 2"));
        let short = history.latest_text(30).unwrap();
        assert!(short.chars().count() <= 32);
        assert!(short.contains("cmd 6"));
        history.clear();
        assert!(history.latest_text(100).is_none());
    }

    #[test]
    fn clips_text_at_character_boundaries() {
        assert_eq!(clip_chars("hello", 10), "hello");
        assert_eq!(clip_chars("中文测试", 3), "中文…");
    }
}
