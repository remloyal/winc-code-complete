use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::host::documents::DocumentStore;
use crate::privacy::SensitiveMatcher;

use super::{str_arg, truncate_output, MAX_TOOL_RESULT_CHARS};

/// Resolves `input` inside `root`, canonicalizing existing paths (or the nearest existing
/// ancestor for new files) so `..` escapes and symlinks outside the workspace are rejected.
pub fn resolve_path(root: &Path, input: &str) -> Result<PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("path is required".to_owned());
    }
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("workspace root unavailable: {e}"))?;
    let candidate = Path::new(input);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root_canon.join(candidate)
    };
    let resolved = if joined.exists() {
        joined
            .canonicalize()
            .map_err(|e| format!("invalid path: {e}"))?
    } else {
        let parent = joined.parent().ok_or_else(|| "invalid path".to_owned())?;
        let mut existing = parent.to_path_buf();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while !existing.exists() {
            let Some(name) = existing.file_name().map(|n| n.to_os_string()) else {
                return Err("invalid path".to_owned());
            };
            tail.push(name);
            let Some(next) = existing.parent().map(Path::to_path_buf) else {
                return Err("invalid path".to_owned());
            };
            existing = next;
        }
        let base = existing
            .canonicalize()
            .map_err(|e| format!("invalid path: {e}"))?;
        let mut result = base;
        for part in tail.into_iter().rev() {
            result.push(part);
        }
        if let Some(name) = joined.file_name() {
            if result.file_name() != Some(name) {
                result.push(name);
            }
        }
        result
    };
    if !resolved.starts_with(&root_canon) {
        return Err("path is outside the workspace".to_owned());
    }
    Ok(resolved)
}

/// Display path relative to the workspace root with forward slashes.
pub fn display_rel(root: &Path, resolved: &Path) -> String {
    let root_canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    resolved
        .strip_prefix(&root_canon)
        .unwrap_or(resolved)
        .to_string_lossy()
        .replace('\\', "/")
}

pub(super) fn blocked(
    root: &Path,
    root_canon: &Path,
    resolved: &Path,
    sensitive: &SensitiveMatcher,
) -> bool {
    let rel = resolved.strip_prefix(root_canon).unwrap_or(resolved);
    let check = root.join(rel);
    let name = check.file_name().and_then(|n| n.to_str()).unwrap_or("");
    sensitive.is_sensitive(Some(&check), name)
}

/// Reads a file's current text: prefers an open editor buffer (including unsaved edits).
pub fn read_file_text(
    _root: &Path,
    resolved: &Path,
    docs: &DocumentStore,
) -> Result<String, String> {
    if let Some(doc) = docs.iter().find(|(_, d)| {
        d.path
            .as_ref()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p == resolved)
    }) {
        return Ok(doc.1.rope.to_string());
    }
    let meta = fs::metadata(resolved).map_err(|e| format!("cannot read file: {e}"))?;
    if !meta.is_file() {
        return Err("not a file".to_owned());
    }
    if meta.len() > 2 * 1024 * 1024 {
        return Err("file is larger than 2 MiB".to_owned());
    }
    fs::read_to_string(resolved).map_err(|e| format!("cannot read file as UTF-8 text: {e}"))
}

pub fn execute_read_tool(
    name: &str,
    args: &Value,
    root: &Path,
    docs: &DocumentStore,
    sensitive: &SensitiveMatcher,
) -> Result<String, String> {
    let root_canon = root
        .canonicalize()
        .map_err(|e| format!("workspace root unavailable: {e}"))?;
    match name {
        "read_file" => {
            let resolved = resolve_path(root, &str_arg(args, "path"))?;
            if blocked(root, &root_canon, &resolved, sensitive) {
                return Err("blocked by privacy policy".to_owned());
            }
            let text = read_file_text(root, &resolved, docs)?;
            let total = text.lines().count().max(1);
            let start = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|n| n.max(1) as usize)
                .unwrap_or(1);
            let end = args
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or_else(|| (start + 399).min(total));
            let end = end.min(total).max(start);
            let mut out = String::new();
            for (idx, line) in text.lines().enumerate() {
                let n = idx + 1;
                if n < start {
                    continue;
                }
                if n > end {
                    break;
                }
                out.push_str(&format!("{n}: {line}\n"));
            }
            if end < total {
                out.push_str(&format!(
                    "... ({} more lines; total {total})\n",
                    total - end
                ));
            }
            Ok(truncate_output(&out, MAX_TOOL_RESULT_CHARS))
        }
        "list_dir" => {
            let input = str_arg(args, "path");
            let dir = if input.trim().is_empty() {
                root_canon.clone()
            } else {
                resolve_path(root, &input)?
            };
            if blocked(root, &root_canon, &dir, sensitive) {
                return Err("blocked by privacy policy".to_owned());
            }
            if !dir.is_dir() {
                return Err("not a directory".to_owned());
            }
            let mut entries: Vec<(bool, String)> = Vec::new();
            for entry in fs::read_dir(&dir).map_err(|e| format!("cannot list directory: {e}"))? {
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if blocked(root, &root_canon, &path, sensitive) {
                    continue;
                }
                let is_dir = path.is_dir();
                entries.push((is_dir, if is_dir { format!("{name}/") } else { name }));
            }
            entries.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            entries.truncate(200);
            let out: Vec<String> = entries.into_iter().map(|(_, n)| n).collect();
            Ok(if out.is_empty() {
                "(empty directory)".to_owned()
            } else {
                out.join("\n")
            })
        }
        "grep_search" => super::search::grep_search(args, root, &root_canon, sensitive),
        "file_glob" => super::search::file_glob(args, root, &root_canon, sensitive),
        other => Err(format!("unknown tool: {other}")),
    }
}

/// Applies a find-and-replace edit to `current`. Handles CRLF files by matching in LF form
/// and converting back.
pub fn apply_edit_text(
    current: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    if old.is_empty() {
        return Err("old_string must not be empty".to_owned());
    }
    match apply_edit_exact(current, old, new, replace_all) {
        Ok(edited) => Ok(edited),
        Err(err) => {
            if current.contains("\r\n") {
                let lf = current.replace("\r\n", "\n");
                let old_lf = old.replace("\r\n", "\n");
                let new_lf = new.replace("\r\n", "\n");
                if let Ok(edited_lf) = apply_edit_exact(&lf, &old_lf, &new_lf, replace_all) {
                    return Ok(edited_lf.replace('\n', "\r\n"));
                }
            }
            Err(err)
        }
    }
}

fn apply_edit_exact(
    current: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    let count = current.match_indices(old).count();
    if count == 0 {
        return Err("old_string was not found in the file".to_owned());
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_string appears {count} times; provide more context to make it unique or set replace_all=true"
        ));
    }
    Ok(if replace_all {
        current.replace(old, new)
    } else {
        current.replacen(old, new, 1)
    })
}
