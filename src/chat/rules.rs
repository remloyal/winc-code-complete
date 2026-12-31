//! Project rules (Continue-style rules files) injected into Chat and Agent system prompts.
//! Auto-detects `AGENTS.md`, `.winc-complete/rules.md`, and `.winc-complete/rules/*.md` when
//! no `rulesFile` setting is configured. Rule files may include frontmatter with `globs` to
//! apply only when the active editor file matches, and `always: true` to opt out of globbing.

use std::fs;
use std::path::{Path, PathBuf};

use globset::Glob;

pub const MAX_RULES_CHARS: usize = 6000;
const MAX_RULES_BYTES: u64 = 256 * 1024;
const AUTO_RULE_FILES: &[&str] = &["AGENTS.md", ".winc-complete/rules.md"];
const RULES_DIR: &str = ".winc-complete/rules";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedRules {
    /// Display name(s) of the file(s) the rules came from.
    pub source: String,
    pub text: String,
}

/// Loads rules from the configured `rulesFile` (workspace-relative or absolute) or, when
/// empty, auto-detects `AGENTS.md`, `.winc-complete/rules.md`, and `.winc-complete/rules/*.md`
/// in the workspace root. Glob-scoped rules are only included when `active_rel` (the active
/// editor file relative to the workspace root) matches one of their globs.
pub fn load_rules(
    workspace_root: Option<&Path>,
    configured: &str,
    active_rel: Option<&str>,
) -> Option<LoadedRules> {
    let configured = configured.trim();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    if !configured.is_empty() {
        let path = resolve_rule_path(workspace_root, configured)?;
        files.push((display_rule_path(workspace_root, &path), path));
    } else {
        let root = workspace_root?;
        for rel in AUTO_RULE_FILES {
            files.push(((*rel).to_owned(), root.join(rel)));
        }
        let dir = root.join(RULES_DIR);
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut extra: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                })
                .collect();
            extra.sort();
            for path in extra {
                files.push((display_rule_path(Some(root), &path), path));
            }
        }
    }

    let mut sections: Vec<(String, String)> = Vec::new();
    for (source, path) in files {
        if let Some(text) = read_rule_file(&path, active_rel) {
            sections.push((source, text));
        }
    }
    if sections.is_empty() {
        return None;
    }
    let source = sections
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let multiple = sections.len() > 1;
    let mut combined = String::new();
    for (name, text) in &sections {
        if !combined.is_empty() {
            combined.push_str("\n\n");
        }
        if multiple {
            combined.push_str("### ");
            combined.push_str(name);
            combined.push('\n');
        }
        combined.push_str(text);
    }
    if combined.chars().count() > MAX_RULES_CHARS {
        combined = combined.chars().take(MAX_RULES_CHARS).collect();
        combined.push_str("\n… (rules truncated)");
    }
    Some(LoadedRules {
        source,
        text: combined,
    })
}

/// Appends a project rules section to a system prompt when rules are present.
pub fn append_rules(system: String, rules: Option<&LoadedRules>) -> String {
    let Some(rules) = rules else {
        return system;
    };
    format!(
        "{system}\n\nProject rules (from {}). Follow these instructions for this workspace:\n{}",
        rules.source, rules.text
    )
}

fn resolve_rule_path(root: Option<&Path>, configured: &str) -> Option<PathBuf> {
    let path = Path::new(configured);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        root.map(|root| root.join(path))
    }
}

fn display_rule_path(root: Option<&Path>, path: &Path) -> String {
    root.and_then(|root| path.strip_prefix(root).ok())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn read_rule_file(path: &Path, active_rel: Option<&str>) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_RULES_BYTES {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    let (frontmatter, body) = split_frontmatter(&raw);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !frontmatter.is_empty() && !rule_applies(frontmatter, active_rel) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn rule_applies(frontmatter: &str, active_rel: Option<&str>) -> bool {
    if frontmatter_flag(frontmatter, &["always", "alwaysApply"]) {
        return true;
    }
    let globs = frontmatter_globs(frontmatter);
    if globs.is_empty() {
        return true;
    }
    let Some(active) = active_rel.map(|path| path.replace('\\', "/")) else {
        return false;
    };
    globs.iter().any(|pattern| glob_matches(pattern, &active))
}

fn glob_matches(pattern: &str, rel: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches("./").replace('\\', "/");
    if pattern.is_empty() {
        return false;
    }
    let Ok(glob) = Glob::new(&pattern) else {
        return false;
    };
    let matcher = glob.compile_matcher();
    if matcher.is_match(rel) {
        return true;
    }
    // Bare patterns such as `*.rs` also match the file name at any depth.
    !pattern.contains('/')
        && rel
            .rsplit('/')
            .next()
            .is_some_and(|name| matcher.is_match(name))
}

fn split_frontmatter(text: &str) -> (&str, &str) {
    let normalized = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(after_open) = normalized
        .strip_prefix("---\n")
        .or_else(|| normalized.strip_prefix("---\r\n"))
    {
        let mut offset = 0;
        for line in after_open.split_inclusive('\n') {
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed == "---" {
                let frontmatter = &after_open[..offset];
                let body = &after_open[offset + line.len()..];
                return (frontmatter, body);
            }
            offset += line.len();
        }
    }
    ("", normalized)
}

fn frontmatter_flag(frontmatter: &str, keys: &[&str]) -> bool {
    for line in frontmatter.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if keys.iter().any(|k| key.trim().eq_ignore_ascii_case(k)) {
            let value = value
                .trim()
                .trim_matches(|c| c == '"' || c == '\'')
                .to_ascii_lowercase();
            return matches!(value.as_str(), "true" | "yes" | "1");
        }
    }
    false
}

fn frontmatter_globs(frontmatter: &str) -> Vec<String> {
    let lines: Vec<&str> = frontmatter.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some((key, value)) = line.split_once(':') {
            if !key.trim().eq_ignore_ascii_case("globs") {
                i += 1;
                continue;
            }
            let value = value.trim();
            if value.starts_with('[') {
                let mut joined = value.to_owned();
                while !joined.contains(']') && i + 1 < lines.len() {
                    i += 1;
                    joined.push(' ');
                    joined.push_str(lines[i].trim());
                }
                return parse_glob_list(&joined);
            }
            if !value.is_empty() {
                return parse_glob_list(value);
            }
            // YAML-style list on following lines: `- pattern`.
            let mut out = Vec::new();
            while i + 1 < lines.len() {
                let next = lines[i + 1].trim();
                let Some(item) = next.strip_prefix('-') else {
                    break;
                };
                let item = trim_glob_token(item);
                if !item.is_empty() {
                    out.push(item);
                }
                i += 1;
            }
            return out;
        }
        i += 1;
    }
    Vec::new()
}

fn parse_glob_list(value: &str) -> Vec<String> {
    let value = value.trim().trim_start_matches('[').trim_end_matches(']');
    value
        .split(',')
        .map(trim_glob_token)
        .filter(|item| !item.is_empty())
        .collect()
}

fn trim_glob_token(token: &str) -> String {
    token
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("winc_complete_rules_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn auto_detects_agents_md_and_custom_file() {
        let root = temp_root("auto");
        assert!(load_rules(Some(&root), "", None).is_none());

        fs::write(root.join("AGENTS.md"), "  Prefer tabs.\n").unwrap();
        let rules = load_rules(Some(&root), "", None).unwrap();
        assert_eq!(rules.source, "AGENTS.md");
        assert_eq!(rules.text, "Prefer tabs.");

        // `.winc-complete/rules.md` is used when AGENTS.md is absent or empty.
        fs::write(root.join("AGENTS.md"), "   \n").unwrap();
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(root.join(".winc-complete/rules.md"), "Use snake_case.").unwrap();
        let rules = load_rules(Some(&root), "", None).unwrap();
        assert_eq!(rules.source, ".winc-complete/rules.md");
        assert_eq!(rules.text, "Use snake_case.");

        // An explicit rulesFile overrides auto-detection.
        fs::write(root.join("custom.md"), "Custom rule").unwrap();
        let rules = load_rules(Some(&root), "custom.md", None).unwrap();
        assert_eq!(rules.source, "custom.md");
        assert_eq!(rules.text, "Custom rule");
        assert!(load_rules(Some(&root), "missing.md", None).is_none());

        let system = append_rules("base prompt".to_owned(), Some(&rules));
        assert!(system.starts_with("base prompt\n\nProject rules (from custom.md)"));
        assert!(system.contains("Custom rule"));
        assert_eq!(append_rules("base".to_owned(), None), "base");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn glob_scoped_rules_filter_by_active_file() {
        let root = temp_root("globs");
        fs::create_dir_all(root.join(".winc-complete/rules")).unwrap();
        fs::write(
            root.join(".winc-complete/rules/rust.md"),
            "---\nglobs: [\"src/**/*.rs\", \"tests/**\"]\n---\nRust rule only.",
        )
        .unwrap();
        fs::write(
            root.join(".winc-complete/rules/web.md"),
            "---\nglobs:\n  - \"*.ts\"\n  - \"web/**\"\n---\nWeb rule only.",
        )
        .unwrap();
        fs::write(root.join(".winc-complete/rules/global.md"), "Global rule.").unwrap();

        let rust = load_rules(Some(&root), "", Some("src/main.rs")).unwrap();
        assert!(rust.text.contains("Rust rule only."), "{}", rust.text);
        assert!(rust.text.contains("Global rule."), "{}", rust.text);
        assert!(!rust.text.contains("Web rule only."), "{}", rust.text);
        assert!(rust.source.contains("rust.md"), "{}", rust.source);
        assert!(!rust.source.contains("web.md"), "{}", rust.source);

        let web = load_rules(Some(&root), "", Some("web/app.ts")).unwrap();
        assert!(web.text.contains("Web rule only."), "{}", web.text);
        assert!(!web.text.contains("Rust rule only."), "{}", web.text);

        // Without an active file only unscoped rules apply.
        let none = load_rules(Some(&root), "", None).unwrap();
        assert!(none.text.contains("Global rule."), "{}", none.text);
        assert!(!none.text.contains("Rust rule only."), "{}", none.text);
        assert!(!none.text.contains("Web rule only."), "{}", none.text);

        // `always: true` opts out of glob filtering.
        fs::write(
            root.join(".winc-complete/rules/always.md"),
            "---\nglobs: [\"docs/**\"]\nalways: true\n---\nAlways rule.",
        )
        .unwrap();
        let rust = load_rules(Some(&root), "", Some("src/main.rs")).unwrap();
        assert!(rust.text.contains("Always rule."), "{}", rust.text);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn explicit_rules_file_respects_globs() {
        let root = temp_root("explicit");
        fs::write(
            root.join("scoped.md"),
            "---\nglobs: \"*.py\"\n---\nPython rule.",
        )
        .unwrap();
        assert!(load_rules(Some(&root), "scoped.md", Some("src/app.rs")).is_none());
        let rules = load_rules(Some(&root), "scoped.md", Some("src/app.py")).unwrap();
        assert_eq!(rules.text, "Python rule.");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truncates_long_rules() {
        let root = temp_root("trunc");
        fs::write(root.join("AGENTS.md"), "x".repeat(MAX_RULES_CHARS + 50)).unwrap();
        let rules = load_rules(Some(&root), "", None).unwrap();
        assert!(rules.text.ends_with("(rules truncated)"));
        assert!(rules.text.chars().count() < MAX_RULES_CHARS + 40);
        let _ = fs::remove_dir_all(&root);
    }
}
