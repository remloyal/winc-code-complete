//! Line-level change hunks for Agent / ACP staged edits, used for per-hunk review
//! and undoing individual hunks before keeping or rejecting the whole file.

/// One contiguous changed block between the original (`before`) and staged (`after`) text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditHunk {
    /// 0-based start line in the original text.
    pub orig_start: usize,
    /// Number of original lines replaced or deleted (0 for pure insertions).
    pub orig_len: usize,
    /// 0-based start line in the staged text.
    pub new_start: usize,
    /// Replacement/inserted lines, including their original line endings.
    pub new_lines: Vec<String>,
    /// False after the user undoes this hunk.
    pub active: bool,
}

/// Maximum LCS table cells before falling back to a single hunk for the changed middle.
const MAX_LCS_CELLS: usize = 2_000_000;

/// Computes line hunks transforming `before` into `after`.
pub fn diff_hunks(before: &str, after: &str) -> Vec<EditHunk> {
    if before == after {
        return Vec::new();
    }
    let a: Vec<&str> = before.split_inclusive('\n').collect();
    let b: Vec<&str> = after.split_inclusive('\n').collect();
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < a.len() - prefix
        && suffix < b.len() - prefix
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];
    if a_mid.is_empty() && b_mid.is_empty() {
        return Vec::new();
    }
    let cells = (a_mid.len() + 1).saturating_mul(b_mid.len() + 1);
    if cells > MAX_LCS_CELLS {
        return vec![EditHunk {
            orig_start: prefix,
            orig_len: a_mid.len(),
            new_start: prefix,
            new_lines: b_mid.iter().map(|line| (*line).to_owned()).collect(),
            active: true,
        }];
    }
    let m = b_mid.len();
    let stride = m + 1;
    let mut dp = vec![0u32; cells];
    for i in (0..a_mid.len()).rev() {
        for j in (0..m).rev() {
            dp[i * stride + j] = if a_mid[i] == b_mid[j] {
                dp[(i + 1) * stride + j + 1] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + j + 1])
            };
        }
    }
    let mut hunks: Vec<EditHunk> = Vec::new();
    let mut current: Option<EditHunk> = None;
    let mut i = 0;
    let mut j = 0;
    while i < a_mid.len() || j < m {
        if i < a_mid.len() && j < m && a_mid[i] == b_mid[j] {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            i += 1;
            j += 1;
        } else if i < a_mid.len() && (j >= m || dp[(i + 1) * stride + j] >= dp[i * stride + j + 1])
        {
            let hunk = current.get_or_insert_with(|| EditHunk {
                orig_start: prefix + i,
                orig_len: 0,
                new_start: prefix + j,
                new_lines: Vec::new(),
                active: true,
            });
            hunk.orig_len += 1;
            i += 1;
        } else {
            let hunk = current.get_or_insert_with(|| EditHunk {
                orig_start: prefix + i,
                orig_len: 0,
                new_start: prefix + j,
                new_lines: Vec::new(),
                active: true,
            });
            hunk.new_lines.push(b_mid[j].to_owned());
            j += 1;
        }
    }
    if let Some(hunk) = current.take() {
        hunks.push(hunk);
    }
    hunks
}

/// Rebuilds the staged file content from `before` with only active hunks applied.
pub fn rebuild_content(before: &str, hunks: &[EditHunk]) -> String {
    let lines: Vec<&str> = before.split_inclusive('\n').collect();
    let mut out = String::new();
    let mut cursor = 0usize;
    for hunk in hunks.iter().filter(|hunk| hunk.active) {
        let start = hunk.orig_start.min(lines.len());
        if start < cursor {
            continue;
        }
        for line in &lines[cursor..start] {
            out.push_str(line);
        }
        for line in &hunk.new_lines {
            out.push_str(line);
        }
        cursor = (start + hunk.orig_len).min(lines.len());
    }
    for line in &lines[cursor..] {
        out.push_str(line);
    }
    out
}

/// Compact unified-diff-like label for a hunk row (`@@ -a,b +c,d @@ +preview`).
pub fn hunk_label(hunk: &EditHunk) -> String {
    let old_start = if hunk.orig_len == 0 {
        hunk.orig_start
    } else {
        hunk.orig_start + 1
    };
    let new_len = hunk.new_lines.len();
    let new_start = if new_len == 0 {
        hunk.new_start
    } else {
        hunk.new_start + 1
    };
    let mut label = format!(
        "@@ -{old_start},{} +{new_start},{new_len} @@",
        hunk.orig_len
    );
    if let Some(first) = hunk.new_lines.first() {
        let text = first.trim_end_matches(['\r', '\n']).trim();
        if !text.is_empty() {
            label.push_str(" +");
            label.push_str(text);
        }
    } else if hunk.orig_len > 0 {
        label.push_str(&format!(" -{} lines", hunk.orig_len));
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_multiple_hunks_and_rebuilds_active_subset() {
        let before = "a\nb\nc\nd\ne\n";
        let after = "a\nB\nc\nd\ne2\n";
        let hunks = diff_hunks(before, after);
        assert_eq!(hunks.len(), 2, "{hunks:#?}");
        assert_eq!((hunks[0].orig_start, hunks[0].orig_len), (1, 1));
        assert_eq!(hunks[0].new_lines, vec!["B\n".to_owned()]);
        assert_eq!((hunks[1].orig_start, hunks[1].orig_len), (4, 1));
        assert_eq!(hunks[1].new_lines, vec!["e2\n".to_owned()]);
        assert_eq!(rebuild_content(before, &hunks), after);

        let mut undone_first = hunks.clone();
        undone_first[0].active = false;
        assert_eq!(rebuild_content(before, &undone_first), "a\nb\nc\nd\ne2\n");
        let mut all_undone = hunks.clone();
        for hunk in &mut all_undone {
            hunk.active = false;
        }
        assert_eq!(rebuild_content(before, &all_undone), before);
        assert!(hunk_label(&hunks[0]).contains("@@ -2,1 +2,1 @@"));
        assert!(hunk_label(&hunks[0]).contains("+B"));
    }

    #[test]
    fn handles_insertions_deletions_and_new_files() {
        let inserted = diff_hunks("a\nb\nc\n", "a\nx\ny\nb\nc\n");
        assert_eq!(inserted.len(), 1);
        assert_eq!((inserted[0].orig_start, inserted[0].orig_len), (1, 0));
        assert_eq!(
            inserted[0].new_lines,
            vec!["x\n".to_owned(), "y\n".to_owned()]
        );
        assert_eq!(rebuild_content("a\nb\nc\n", &inserted), "a\nx\ny\nb\nc\n");

        let deleted = diff_hunks("a\nb\nc\n", "a\nc\n");
        assert_eq!(deleted.len(), 1);
        assert_eq!((deleted[0].orig_start, deleted[0].orig_len), (1, 1));
        assert!(deleted[0].new_lines.is_empty());
        assert_eq!(rebuild_content("a\nb\nc\n", &deleted), "a\nc\n");
        assert!(hunk_label(&deleted[0]).contains("-1 lines"));

        let created = diff_hunks("", "one\ntwo\n");
        assert_eq!(created.len(), 1);
        assert_eq!((created[0].orig_start, created[0].orig_len), (0, 0));
        assert_eq!(rebuild_content("", &created), "one\ntwo\n");
        let mut undone = created.clone();
        undone[0].active = false;
        assert_eq!(rebuild_content("", &undone), "");
        assert!(diff_hunks("same\n", "same\n").is_empty());
    }

    #[test]
    fn keeps_line_endings_and_preserves_missing_final_newline() {
        let before = "a\r\nb\r\n";
        let after = "a\r\nb";
        let hunks = diff_hunks(before, after);
        assert_eq!(rebuild_content(before, &hunks), after);
        let mut undone = hunks.clone();
        for hunk in &mut undone {
            hunk.active = false;
        }
        assert_eq!(rebuild_content(before, &undone), before);
    }
}
