use super::*;
use crate::chat::EditedFileKind;
use std::path::{Component, Path, PathBuf};

pub(super) fn strip_verbatim_prefix(text: &str) -> String {
    if let Some(rest) = text.strip_prefix(r"\\?\").or_else(|| text.strip_prefix("//?/")) {
        if let Some(unc) = rest.strip_prefix(r"UNC\").or_else(|| rest.strip_prefix("UNC/")) {
            return format!(r"\\{unc}");
        }
        return rest.to_owned();
    }
    text.to_owned()
}

/// Pure path guard for local review Undo writes/removals: absolute path inside canonical
/// workspace root, no `.git` component, and no symlinks/reparse points below the root.
pub(super) fn checked_review_target(root: &Path, abs: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(strip_verbatim_prefix(abs));
    if !path.is_absolute() {
        return Err(format!("path is not absolute: {abs}"));
    }
    let root_canon = root
        .canonicalize()
        .map_err(|err| format!("workspace root unavailable: {err}"))?;
    let root_clean = PathBuf::from(strip_verbatim_prefix(&root_canon.to_string_lossy()));
    if !path.starts_with(&root_clean) || path == root_clean {
        return Err("path is outside the workspace".to_owned());
    }
    let rel = path
        .strip_prefix(&root_clean)
        .map_err(|_| "path is outside the workspace".to_owned())?;
    let components: Vec<Component<'_>> = rel.components().collect();
    let mut current = root_clean;
    for (idx, comp) in components.iter().enumerate() {
        let Component::Normal(name) = comp else {
            return Err("path contains invalid components".to_owned());
        };
        if name.to_string_lossy().eq_ignore_ascii_case(".git") {
            return Err("refusing to modify .git paths".to_owned());
        }
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "refusing to use symlink path: {}",
                        current.display()
                    ));
                }
                if idx + 1 < components.len() || meta.is_dir() {
                    let canon = current
                        .canonicalize()
                        .map_err(|err| format!("cannot resolve path: {err}"))?;
                    if !canon.starts_with(&root_canon) {
                        return Err("path resolves outside the workspace".to_owned());
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("cannot inspect path: {err}")),
        }
    }
    Ok(path)
}

pub(super) fn restore_review_file(root: &Path, abs: &str, content: &str) -> Result<(), String> {
    let path = checked_review_target(root, abs)?;
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.is_dir() {
            return Err(format!("{} is a directory", path.display()));
        }
    }
    let parent = path
        .parent()
        .ok_or_else(|| "path has no parent directory".to_owned())?;
    std::fs::create_dir_all(parent).map_err(|err| format!("cannot create parent dir: {err}"))?;
    std::fs::write(&path, content).map_err(|err| format!("cannot restore file: {err}"))
}

pub(super) fn remove_review_file(root: &Path, abs: &str, expected: Option<&str>) -> Result<(), String> {
    let path = checked_review_target(root, abs)?;
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("cannot inspect file: {err}")),
    };
    if meta.is_dir() || !meta.is_file() || meta.file_type().is_symlink() {
        return Err("refusing to remove a directory, symlink or non-regular file".to_owned());
    }
    if let Some(expected) = expected {
        let current = std::fs::read_to_string(&path)
            .map_err(|err| format!("cannot verify file before removing: {err}"))?;
        if current != expected {
            return Err("file content changed since review; refusing to remove".to_owned());
        }
    }
    std::fs::remove_file(&path).map_err(|err| format!("cannot remove file: {err}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReviewFsOp {
    Restore { abs: String, text: String },
    Remove { abs: String, expected: Option<String> },
}

impl ReviewFsOp {
    pub(super) fn target(&self) -> &str {
        match self {
            ReviewFsOp::Restore { abs, .. } | ReviewFsOp::Remove { abs, .. } => abs,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct ReviewPlan {
    /// Paths for `winc/keepChanges` (kept targets when `keep == true`; restored files whose
    /// stale Winc baselines should be dropped when `keep == false`).
    pub keep_paths: Vec<String>,
    /// Paths for `winc/rejectChanges` (`Modified`/`Added` entries only).
    pub reject_paths: Vec<String>,
    /// Local filesystem restores/removals (Undo only).
    pub fs_ops: Vec<ReviewFsOp>,
}

fn push_unique(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|item| item == value) {
        list.push(value.to_owned());
    }
}

pub(super) fn review_keep_reject_plan(files: &[EditedFile], keep: bool) -> ReviewPlan {
    let mut plan = ReviewPlan::default();
    for file in files {
        match &file.kind {
            EditedFileKind::Modified | EditedFileKind::Added => {
                if keep {
                    push_unique(&mut plan.keep_paths, &file.abs);
                } else {
                    push_unique(&mut plan.reject_paths, &file.abs);
                }
            }
            EditedFileKind::Deleted => {
                if keep {
                    continue;
                }
                plan.fs_ops.push(ReviewFsOp::Restore {
                    abs: file.abs.clone(),
                    text: file.before.clone().unwrap_or_default(),
                });
                push_unique(&mut plan.keep_paths, &file.abs);
            }
            EditedFileKind::Moved {
                from_abs,
                from_before,
                ..
            } => {
                if keep {
                    push_unique(&mut plan.keep_paths, &file.abs);
                    continue;
                }
                plan.fs_ops.push(ReviewFsOp::Restore {
                    abs: from_abs.clone(),
                    text: from_before.clone(),
                });
                push_unique(&mut plan.keep_paths, from_abs);
                match &file.before {
                    Some(dest_before) => {
                        plan.fs_ops.push(ReviewFsOp::Restore {
                            abs: file.abs.clone(),
                            text: dest_before.clone(),
                        });
                        push_unique(&mut plan.keep_paths, &file.abs);
                    }
                    None => {
                        plan.fs_ops.push(ReviewFsOp::Remove {
                            abs: file.abs.clone(),
                            expected: Some(file.after.clone()),
                        });
                    }
                }
            }
        }
    }
    plan
}
