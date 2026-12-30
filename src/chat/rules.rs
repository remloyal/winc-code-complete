//! Project rules (Continue-style rules files) injected into Chat and Agent system prompts.
//! Auto-detects `AGENTS.md` / `.winc-complete/rules.md` at the workspace root when no
//! `rulesFile` setting is configured.

use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_RULES_CHARS: usize = 6000;
const MAX_RULES_BYTES: u64 = 256 * 1024;
const AUTO_RULE_FILES: &[&str] = &["AGENTS.md", ".winc-complete/rules.md"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedRules {
    /// Display name of the file the rules came from.
    pub source: String,
    pub text: String,
}

/// Loads rules from the configured `rulesFile` (workspace-relative or absolute) or, when
/// empty, auto-detects `AGENTS.md` then `.winc-complete/rules.md` in the workspace root.
pub fn load_rules(workspace_root: Option<&Path>, configured: &str) -> Option<LoadedRules> {
    let configured = configured.trim();
    if !configured.is_empty() {
        let path = resolve_rule_path(workspace_root, configured)?;
        let text = read_rules(&path)?;
        return Some(LoadedRules {
            source: display_rule_path(workspace_root, &path),
            text,
        });
    }
    let root = workspace_root?;
    for rel in AUTO_RULE_FILES {
        if let Some(text) = read_rules(&root.join(rel)) {
            return Some(LoadedRules {
                source: (*rel).to_owned(),
                text,
            });
        }
    }
    None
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

fn read_rules(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_RULES_BYTES {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= MAX_RULES_CHARS {
        return Some(trimmed.to_owned());
    }
    let mut out: String = trimmed.chars().take(MAX_RULES_CHARS).collect();
    out.push_str("\n… (rules truncated)");
    Some(out)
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
        assert!(load_rules(Some(&root), "").is_none());

        fs::write(root.join("AGENTS.md"), "  Prefer tabs.\n").unwrap();
        let rules = load_rules(Some(&root), "").unwrap();
        assert_eq!(rules.source, "AGENTS.md");
        assert_eq!(rules.text, "Prefer tabs.");

        // `.winc-complete/rules.md` is used when AGENTS.md is absent or empty.
        fs::write(root.join("AGENTS.md"), "   \n").unwrap();
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(root.join(".winc-complete/rules.md"), "Use snake_case.").unwrap();
        let rules = load_rules(Some(&root), "").unwrap();
        assert_eq!(rules.source, ".winc-complete/rules.md");
        assert_eq!(rules.text, "Use snake_case.");

        // An explicit rulesFile overrides auto-detection.
        fs::write(root.join("custom.md"), "Custom rule").unwrap();
        let rules = load_rules(Some(&root), "custom.md").unwrap();
        assert_eq!(rules.source, "custom.md");
        assert_eq!(rules.text, "Custom rule");
        assert!(load_rules(Some(&root), "missing.md").is_none());

        let system = append_rules("base prompt".to_owned(), Some(&rules));
        assert!(system.starts_with("base prompt\n\nProject rules (from custom.md)"));
        assert!(system.contains("Custom rule"));
        assert_eq!(append_rules("base".to_owned(), None), "base");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truncates_long_rules() {
        let root = temp_root("trunc");
        fs::write(root.join("AGENTS.md"), "x".repeat(MAX_RULES_CHARS + 50)).unwrap();
        let rules = load_rules(Some(&root), "").unwrap();
        assert!(rules.text.ends_with("(rules truncated)"));
        assert!(rules.text.chars().count() < MAX_RULES_CHARS + 40);
        let _ = fs::remove_dir_all(&root);
    }
}
