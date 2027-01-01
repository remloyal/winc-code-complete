use std::collections::HashSet;

pub const MAX_PATCH_FILES: usize = 20;
pub const MAX_PATCH_BYTES: usize = 512 * 1024;

/// Extracts the first file path from a `*** Begin Patch` block, for approval summaries.
pub fn parse_patch_path(patch: &str) -> Option<String> {
    for line in patch.lines() {
        if let Some((_, path)) = parse_patch_file_header(line.trim()) {
            if !path.is_empty() {
                return Some(path.to_owned());
            }
        }
    }
    None
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PatchHunk {
    pub old: Vec<String>,
    pub new: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchAction {
    Update {
        path: String,
        hunks: Vec<PatchHunk>,
    },
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Move {
        path: String,
        to: String,
        hunks: Vec<PatchHunk>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatchSectionKind {
    Update,
    Add,
    Delete,
}

fn parse_patch_file_header(trimmed: &str) -> Option<(PatchSectionKind, &str)> {
    let (kind, rest) = if let Some(rest) = trimmed.strip_prefix("*** Update File:") {
        (PatchSectionKind::Update, rest)
    } else if let Some(rest) = trimmed.strip_prefix("*** Add File:") {
        (PatchSectionKind::Add, rest)
    } else {
        let rest = trimmed.strip_prefix("*** Delete File:")?;
        (PatchSectionKind::Delete, rest)
    };
    Some((kind, rest.trim()))
}

/// Parses one or more file sections from a `*** Begin Patch` block, keeping section order.
/// The key of each entry is the section's source path.
pub fn parse_apply_patch_files(patch: &str) -> Result<Vec<(String, PatchAction)>, String> {
    if patch.len() > MAX_PATCH_BYTES {
        return Err(format!(
            "patch is too large (max {} KB)",
            MAX_PATCH_BYTES / 1024
        ));
    }
    let lines: Vec<&str> = patch.lines().collect();
    let begin = lines
        .iter()
        .position(|l| l.trim() == "*** Begin Patch")
        .ok_or_else(|| "patch must start with *** Begin Patch".to_owned())?;
    let end = lines
        .iter()
        .position(|l| l.trim() == "*** End Patch")
        .ok_or_else(|| "patch must end with *** End Patch".to_owned())?;
    if end <= begin {
        return Err("empty patch".to_owned());
    }
    let body = &lines[begin + 1..end];
    if body.iter().all(|l| l.trim().is_empty()) {
        return Err("empty patch".to_owned());
    }

    let mut sections: Vec<(PatchSectionKind, String, usize, usize)> = Vec::new();
    let mut open: Option<(PatchSectionKind, String, usize)> = None;
    for (idx, line) in body.iter().enumerate() {
        if let Some((kind, path)) = parse_patch_file_header(line.trim()) {
            if let Some((prev_kind, prev_path, prev_start)) = open.take() {
                sections.push((prev_kind, prev_path, prev_start, idx));
            }
            open = Some((kind, path.to_owned(), idx + 1));
        }
    }
    if let Some((kind, path, start)) = open {
        sections.push((kind, path, start, body.len()));
    }
    if sections.is_empty() {
        return Err("missing *** Update File:, *** Add File:, or *** Delete File:".to_owned());
    }
    if sections.len() > MAX_PATCH_FILES {
        return Err(format!("patch has too many files (max {MAX_PATCH_FILES})"));
    }

    let mut seen_paths: HashSet<String> = HashSet::new();
    for (_, path, _, _) in &sections {
        if path.is_empty() {
            return Err("patch file path is required".to_owned());
        }
        if !seen_paths.insert(path.clone()) {
            return Err(format!("duplicate file path in patch: {path}"));
        }
    }

    let mut out = Vec::with_capacity(sections.len());
    for (kind, path, start, end) in sections {
        let content = &body[start..end];
        let action = match kind {
            PatchSectionKind::Update => parse_update_section(&path, content)?,
            PatchSectionKind::Add => parse_add_section(&path, content)?,
            PatchSectionKind::Delete => parse_delete_section(&path, content)?,
        };
        if let PatchAction::Move { to, .. } = &action {
            if to == &path {
                return Err("*** Move to: must differ from the source path".to_owned());
            }
            if !seen_paths.insert(to.clone()) {
                return Err(format!("duplicate file path in patch: {to}"));
            }
        }
        out.push((path, action));
    }
    Ok(out)
}

fn parse_add_section(path: &str, lines: &[&str]) -> Result<PatchAction, String> {
    let mut added = Vec::new();
    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if trimmed.trim().starts_with("*** Move to:") {
            return Err("*** Move to: is only supported after *** Update File:".to_owned());
        }
        if let Some(rest) = trimmed.strip_prefix('+') {
            added.push(rest.to_owned());
        } else if trimmed.trim().is_empty() || trimmed.starts_with("***") {
            continue;
        } else {
            return Err("*** Add File: lines must start with '+'".to_owned());
        }
    }
    if added.is_empty() {
        return Err("*** Add File: has no content".to_owned());
    }
    let mut content = added.join("\n");
    content.push('\n');
    Ok(PatchAction::Add {
        path: path.to_owned(),
        content,
    })
}

fn parse_delete_section(path: &str, lines: &[&str]) -> Result<PatchAction, String> {
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("*** Move to:") {
            return Err("*** Move to: is only supported after *** Update File:".to_owned());
        }
        return Err("*** Delete File: does not accept content lines".to_owned());
    }
    Ok(PatchAction::Delete {
        path: path.to_owned(),
    })
}

fn parse_update_section(path: &str, lines: &[&str]) -> Result<PatchAction, String> {
    let mut to: Option<String> = None;
    let mut hunks: Vec<PatchHunk> = Vec::new();
    let mut current = PatchHunk::default();
    let mut has_content = false;
    for line in lines {
        let trimmed = line.trim_end_matches('\r');
        if let Some(rest) = trimmed.trim().strip_prefix("*** Move to:") {
            if to.is_some() {
                return Err("duplicate *** Move to: line".to_owned());
            }
            if has_content {
                return Err("*** Move to: must appear before patch hunks".to_owned());
            }
            let dest = rest.trim();
            if dest.is_empty() {
                return Err("patch move target path is required".to_owned());
            }
            to = Some(dest.to_owned());
            continue;
        }
        if trimmed.starts_with("@@") {
            has_content = true;
            if !current.old.is_empty() || !current.new.is_empty() {
                hunks.push(std::mem::take(&mut current));
            }
            continue;
        }
        if trimmed.starts_with("***") {
            continue;
        }
        has_content = true;
        if let Some(rest) = trimmed.strip_prefix('-') {
            current.old.push(rest.to_owned());
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            current.new.push(rest.to_owned());
        } else if let Some(rest) = trimmed.strip_prefix(' ') {
            current.old.push(rest.to_owned());
            current.new.push(rest.to_owned());
        } else if trimmed.is_empty() {
            current.old.push(String::new());
            current.new.push(String::new());
        } else {
            return Err("patch lines must start with ' ', '-', '+', or '@@'".to_owned());
        }
    }
    if !current.old.is_empty() || !current.new.is_empty() {
        hunks.push(current);
    }
    if let Some(to) = to {
        return Ok(PatchAction::Move {
            path: path.to_owned(),
            to,
            hunks,
        });
    }
    if hunks.is_empty() {
        return Err("patch has no hunks".to_owned());
    }
    Ok(PatchAction::Update {
        path: path.to_owned(),
        hunks,
    })
}

/// Parses a single-file `*** Begin Patch` block (Aider/Continue patch format).
pub fn parse_apply_patch(patch: &str) -> Result<(String, PatchAction), String> {
    let mut files = parse_apply_patch_files(patch)?;
    if files.len() > 1 {
        return Err("only one file per patch is supported".to_owned());
    }
    files.pop().ok_or_else(|| "empty patch".to_owned())
}

/// Short approval summary for an `apply_patch` call.
pub fn patch_summary(patch: &str) -> String {
    match parse_apply_patch_files(patch) {
        Ok(files) if files.len() == 1 => format!("patch {}", files[0].0),
        Ok(files) => {
            let shown: Vec<&str> = files
                .iter()
                .take(2)
                .map(|(path, _)| path.as_str())
                .collect();
            let more = if files.len() > shown.len() {
                ", ..."
            } else {
                ""
            };
            format!("{} files: {}{}", files.len(), shown.join(", "), more)
        }
        Err(_) => match parse_patch_path(patch) {
            Some(path) => format!("patch {path}"),
            None => "apply patch".to_owned(),
        },
    }
}

/// Applies parsed `PatchAction::Update` hunks to `current`, requiring each old block to be unique.
pub fn apply_patch_hunks(current: &str, hunks: &[PatchHunk]) -> Result<String, String> {
    let crlf = current.contains("\r\n");
    let lf = current.replace("\r\n", "\n");
    let trailing_newline = lf.ends_with('\n');
    let mut lines: Vec<String> = lf.lines().map(str::to_owned).collect();
    for hunk in hunks {
        if hunk.old.is_empty() {
            return Err("each patch hunk needs context or removed lines".to_owned());
        }
        let mut matches = Vec::new();
        if lines.len() >= hunk.old.len() {
            for at in 0..=lines.len() - hunk.old.len() {
                if lines[at..at + hunk.old.len()] == hunk.old[..] {
                    matches.push(at);
                }
            }
        }
        if matches.len() != 1 {
            return Err(format!(
                "patch context matches {} places; provide more context (expected 1)",
                matches.len()
            ));
        }
        let at = matches[0];
        lines.splice(at..at + hunk.old.len(), hunk.new.iter().cloned());
    }
    let mut out = lines.join("\n");
    if trailing_newline {
        out.push('\n');
    }
    if crlf {
        out = out.replace('\n', "\r\n");
    }
    Ok(out)
}
