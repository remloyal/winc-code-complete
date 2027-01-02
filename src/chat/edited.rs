//! Reviewable agent file changes (`EditedFile`) tracked by the diff review card.

use super::hunks;

/// How a reviewed file entry was produced by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditedFileKind {
    Modified,
    Added,
    Deleted,
    Moved {
        from_abs: String,
        from_display: String,
        from_before: String,
    },
}

/// A workspace file modified by the agent in the current session (awaiting keep/reject).
#[derive(Debug, Clone)]
pub struct EditedFile {
    /// Local path passed to `winc/writeFile` (forward slashes).
    pub abs: String,
    /// Workspace-relative display path.
    pub display: String,
    /// Original file text (None for newly created files).
    pub before: Option<String>,
    /// Staged text sent to `winc/writeFile` (empty for deleted files).
    pub after: String,
    pub kind: EditedFileKind,
    /// Line hunks between `before` and `after` for per-hunk undo.
    pub hunks: Vec<hunks::EditHunk>,
}

impl EditedFile {
    pub fn new(abs: String, display: String, before: Option<String>, after: String) -> Self {
        let kind = if before.is_some() {
            EditedFileKind::Modified
        } else {
            EditedFileKind::Added
        };
        let mut file = Self::with_kind(abs, display, before, after, kind);
        file.refresh_hunks();
        file
    }

    pub fn deleted(abs: String, display: String, before: String) -> Self {
        Self::with_kind(
            abs,
            display,
            Some(before.clone()),
            String::new(),
            EditedFileKind::Deleted,
        )
        .with_diff_base(before)
    }

    pub fn moved(
        from_abs: String,
        from_display: String,
        from_before: String,
        to_abs: String,
        to_display: String,
        to_before: Option<String>,
        after: String,
    ) -> Self {
        Self::with_kind(
            to_abs,
            to_display,
            to_before,
            after,
            EditedFileKind::Moved {
                from_abs,
                from_display,
                from_before: from_before.clone(),
            },
        )
        .with_diff_base(from_before)
    }

    fn with_kind(
        abs: String,
        display: String,
        before: Option<String>,
        after: String,
        kind: EditedFileKind,
    ) -> Self {
        Self {
            abs,
            display,
            before,
            after,
            kind,
            hunks: Vec::new(),
        }
    }

    fn with_diff_base(mut self, base: String) -> Self {
        self.hunks = hunks::diff_hunks(&base, &self.after);
        self
    }

    /// Recomputes hunks after `before`/`after` changed.
    pub fn refresh_hunks(&mut self) {
        let base = match &self.kind {
            EditedFileKind::Moved { from_before, .. } => from_before.as_str(),
            _ => self.before.as_deref().unwrap_or(""),
        };
        self.hunks = hunks::diff_hunks(base, &self.after);
    }
}
