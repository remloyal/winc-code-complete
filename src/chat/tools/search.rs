use std::fs;
use std::path::{Path, PathBuf};

use globset::Glob;
use ignore::WalkBuilder;
use serde_json::Value;

use crate::privacy::SensitiveMatcher;

use super::files::{blocked, display_rel, resolve_path};
use super::{str_arg, truncate_output, MAX_TOOL_RESULT_CHARS};

/// Formats LSP `textDocument/diagnostic` results as readable `path:line:col: message` lines.
pub fn format_lsp_diagnostics(display_path: &str, result: &Value) -> String {
    let items = result
        .get("items")
        .and_then(Value::as_array)
        .or_else(|| result.as_array());
    let Some(items) = items else {
        return "No diagnostics available.".to_owned();
    };
    if items.is_empty() {
        return "No diagnostics (0 errors/warnings).".to_owned();
    }
    let mut out = Vec::new();
    for item in items.iter().take(100) {
        let line = item
            .pointer("/range/start/line")
            .and_then(Value::as_u64)
            .map(|n| n + 1)
            .unwrap_or(1);
        let col = item
            .pointer("/range/start/character")
            .and_then(Value::as_u64)
            .map(|n| n + 1)
            .unwrap_or(1);
        let severity = match item.get("severity").and_then(Value::as_u64) {
            Some(1) => "error",
            Some(2) => "warning",
            Some(3) => "info",
            _ => "hint",
        };
        let message = item.get("message").and_then(Value::as_str).unwrap_or("");
        let source = item.get("source").and_then(Value::as_str).unwrap_or("");
        out.push(format!(
            "{display_path}:{line}:{col}: [{severity}] {message}{}",
            if source.is_empty() {
                String::new()
            } else {
                format!(" ({source})")
            }
        ));
    }
    truncate_output(&out.join("\n"), MAX_TOOL_RESULT_CHARS)
}

/// Formats `winc/getSymbols` results as `line:col kind name [container]`.
pub fn format_lsp_symbols(result: &Value) -> String {
    let Some(items) = result.get("symbols").and_then(Value::as_array) else {
        return "No symbols available.".to_owned();
    };
    if items.is_empty() {
        return "No symbols found.".to_owned();
    }
    let mut out = Vec::new();
    for item in items.iter().take(200) {
        let line = item.get("line").and_then(Value::as_u64).unwrap_or(0);
        let col = item.get("column").and_then(Value::as_u64).unwrap_or(0);
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("symbol");
        let name = item.get("name").and_then(Value::as_str).unwrap_or("");
        let container = item.get("container").and_then(Value::as_str).unwrap_or("");
        out.push(format!(
            "{line}:{col} {kind} {name}{}",
            if container.is_empty() {
                String::new()
            } else {
                format!(" [{container}]")
            }
        ));
    }
    truncate_output(&out.join("\n"), MAX_TOOL_RESULT_CHARS)
}

pub(super) fn grep_search(
    args: &Value,
    root: &Path,
    root_canon: &Path,
    sensitive: &SensitiveMatcher,
) -> Result<String, String> {
    let pattern = str_arg(args, "pattern");
    if pattern.is_empty() {
        return Err("pattern is required".to_owned());
    }
    let case_sensitive = args
        .get("case_sensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let needle = if case_sensitive {
        pattern.clone()
    } else {
        pattern.to_lowercase()
    };
    let input = str_arg(args, "path");
    let target = if input.trim().is_empty() {
        root_canon.to_path_buf()
    } else {
        resolve_path(root, &input)?
    };
    let files: Vec<PathBuf> = if target.is_file() {
        vec![target]
    } else {
        WalkBuilder::new(&target)
            .hidden(true)
            .git_ignore(true)
            .max_depth(Some(16))
            .build()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
            .map(|e| e.into_path())
            .collect()
    };
    let mut matches: Vec<String> = Vec::new();
    for file in files {
        if matches.len() >= 60 {
            break;
        }
        if blocked(root, root_canon, &file, sensitive) {
            continue;
        }
        let Ok(meta) = fs::metadata(&file) else {
            continue;
        };
        if meta.len() > 512 * 1024 {
            continue;
        }
        let Ok(text) = fs::read_to_string(&file) else {
            continue;
        };
        let rel = display_rel(root, &file);
        for (idx, line) in text.lines().enumerate() {
            let hit = if case_sensitive {
                line.contains(&needle)
            } else {
                line.to_lowercase().contains(&needle)
            };
            if hit {
                let trimmed: String = line.trim().chars().take(200).collect();
                matches.push(format!("{rel}:{}: {trimmed}", idx + 1));
                if matches.len() >= 60 {
                    break;
                }
            }
        }
    }
    if matches.is_empty() {
        Ok(format!("No matches for {:?}", pattern))
    } else {
        Ok(truncate_output(&matches.join("\n"), MAX_TOOL_RESULT_CHARS))
    }
}

pub(super) fn file_glob(
    args: &Value,
    root: &Path,
    root_canon: &Path,
    sensitive: &SensitiveMatcher,
) -> Result<String, String> {
    let pattern = str_arg(args, "pattern");
    if pattern.is_empty() {
        return Err("pattern is required".to_owned());
    }
    let glob = Glob::new(&pattern).map_err(|e| format!("invalid glob: {e}"))?;
    let matcher = glob.compile_matcher();
    let input = str_arg(args, "path");
    let base = if input.trim().is_empty() {
        root_canon.to_path_buf()
    } else {
        resolve_path(root, &input)?
    };
    let mut found: Vec<String> = Vec::new();
    for entry in WalkBuilder::new(&base)
        .hidden(true)
        .git_ignore(true)
        .max_depth(Some(16))
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
    {
        let path = entry.into_path();
        if blocked(root, root_canon, &path, sensitive) {
            continue;
        }
        let rel_root = path
            .strip_prefix(root_canon)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let rel_base = path
            .strip_prefix(&base)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if matcher.is_match(&rel_root) || matcher.is_match(&rel_base) {
            found.push(rel_root);
            if found.len() >= 100 {
                break;
            }
        }
    }
    found.sort();
    Ok(if found.is_empty() {
        format!("No files match {:?}", pattern)
    } else {
        found.join("\n")
    })
}
