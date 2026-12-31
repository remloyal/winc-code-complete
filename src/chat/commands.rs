//! Slash command expansion: built-in commands plus workspace custom commands loaded from
//! `.winc-complete/commands/*.md`. A custom command file's name (without `.md`) is the
//! command name; optional frontmatter provides `description`, and the body may contain
//! `$ARGUMENTS` which is replaced with the text after the command (or arguments appended).

use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_COMMANDS: usize = 50;
const MAX_COMMAND_BYTES: u64 = 64 * 1024;
const MAX_TEMPLATE_CHARS: usize = 8000;
const BUILTIN_COMMANDS: &[&str] = &[
    "explain", "fix", "test", "doc", "docs", "refactor", "clear", "help",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    pub name: String,
    pub description: String,
    pub template: String,
}

/// Loads custom slash commands from `<workspace>/.winc-complete/commands/*.md`.
pub fn load_commands(workspace_root: Option<&Path>) -> Vec<CustomCommand> {
    let Some(root) = workspace_root else {
        return Vec::new();
    };
    let dir = root.join(".winc-complete").join("commands");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        })
        .collect();
    files.sort();

    let mut commands = Vec::new();
    for path in files {
        if commands.len() >= MAX_COMMANDS {
            break;
        }
        let Some(name) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.trim().to_ascii_lowercase())
            .filter(|name| valid_command_name(name) && !BUILTIN_COMMANDS.contains(&name.as_str()))
        else {
            continue;
        };
        let Some(raw) = read_command_file(&path) else {
            continue;
        };
        let (frontmatter, body) = split_frontmatter(&raw);
        let template = body.trim();
        if template.is_empty() {
            continue;
        }
        let template = clip_chars(template, MAX_TEMPLATE_CHARS);
        let description = frontmatter_field(frontmatter, "description").unwrap_or_default();
        commands.push(CustomCommand {
            name,
            description,
            template,
        });
    }
    commands
}

/// Expands a built-in or custom slash command. Unknown commands are returned unchanged.
pub fn expand_slash_command(input: &str, custom: &[CustomCommand]) -> String {
    let (cmd, rest) = match input.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim()),
        None => (input, ""),
    };
    let lower = cmd.to_ascii_lowercase();
    let instruction = match lower.as_str() {
        "/explain" => Some("Explain this code clearly and concisely. Point out key behavior and edge cases."),
        "/fix" => Some("Find and fix bugs in this code. Reply with the corrected code in a fenced code block and a one-line summary."),
        "/test" => Some("Write focused unit tests for this code. Put the tests in fenced code blocks and keep explanations brief."),
        "/doc" | "/docs" => Some("Add concise doc comments to this code. Return the updated code in a fenced code block."),
        "/refactor" => Some("Refactor this code for clarity without changing behavior. Return the code in a fenced code block."),
        _ => None,
    };
    if let Some(instruction) = instruction {
        return if rest.is_empty() {
            instruction.to_owned()
        } else {
            format!("{instruction}\n\n{rest}")
        };
    }

    let Some(custom) = custom
        .iter()
        .find(|command| lower == format!("/{}", command.name))
    else {
        return input.to_owned();
    };
    if custom.template.contains("$ARGUMENTS") {
        custom.template.replace("$ARGUMENTS", rest)
    } else if rest.is_empty() {
        custom.template.clone()
    } else {
        format!("{}\n\n{rest}", custom.template)
    }
}

fn valid_command_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn read_command_file(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_COMMAND_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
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

fn frontmatter_field(frontmatter: &str, key: &str) -> Option<String> {
    for line in frontmatter.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(key) {
            let value = v.trim().trim_matches(|c| c == '"' || c == '\'').trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
        }
    }
    None
}

/// Loads a reusable prompt Markdown file for `@prompt:name` mentions.
/// Names without path separators resolve to `<workspace>/.winc-complete/prompts/<name>.md`
/// (or `<name>` if it already ends in `.md`); explicit paths are workspace-bounded.
pub fn load_prompt_file(workspace_root: Option<&Path>, name: &str) -> Result<String, String> {
    let Some(root) = workspace_root else {
        return Err("no workspace folder is open".to_owned());
    };
    let name = name.trim();
    if name.is_empty() {
        return Err("prompt name is empty".to_owned());
    }
    let root_canon = root.canonicalize().map_err(|e| e.to_string())?;
    let explicit = name.contains('/') || name.contains('\\');
    let candidates = if explicit {
        vec![root.join(name)]
    } else {
        let file = if name.ends_with(".md") {
            name.to_owned()
        } else {
            format!("{name}.md")
        };
        let mut list = vec![root.join(".winc-complete").join("prompts").join(file)];
        if name.ends_with(".md") {
            list.push(root.join(name));
        }
        list
    };
    let canonical = candidates
        .iter()
        .find_map(|candidate| candidate.canonicalize().ok())
        .ok_or_else(|| {
            if explicit {
                format!("prompt file `{name}` not found")
            } else {
                format!("prompt `{name}` not found in .winc-complete/prompts")
            }
        })?;
    if !canonical.starts_with(&root_canon) {
        return Err("prompt file is outside the workspace".to_owned());
    }
    let meta = fs::metadata(&canonical).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return Err("prompt file is too large or not a file".to_owned());
    }
    let text = fs::read_to_string(&canonical).map_err(|e| e.to_string())?;
    let text = text.trim();
    if text.is_empty() {
        return Err("prompt file is empty".to_owned());
    }
    Ok(clip_chars(text, MAX_TEMPLATE_CHARS))
}

fn clip_chars(text: &str, max_chars: usize) -> String {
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

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "winc_complete_commands_{name}_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".winc-complete/commands")).unwrap();
        root
    }

    #[test]
    fn loads_custom_commands_with_frontmatter_and_arguments() {
        let root = temp_root("load");
        fs::write(
            root.join(".winc-complete/commands/review.md"),
            "---\ndescription: Review a change\nalways: false\n---\nReview this code for $ARGUMENTS and list risks.",
        )
        .unwrap();
        fs::write(
            root.join(".winc-complete/commands/explain.md"),
            "Shadow builtin",
        )
        .unwrap();
        fs::write(root.join(".winc-complete/commands/empty.md"), "   ").unwrap();
        fs::write(root.join(".winc-complete/commands/notes.txt"), "ignored").unwrap();

        let commands = load_commands(Some(&root));
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].name, "review");
        assert_eq!(commands[0].description, "Review a change");
        assert_eq!(
            expand_slash_command("/review api errors", &commands),
            "Review this code for api errors and list risks."
        );
        assert_eq!(
            expand_slash_command("/REVIEW", &commands),
            "Review this code for  and list risks."
        );
        // Builtins still win even if a file shadows them.
        assert!(expand_slash_command("/explain", &commands).starts_with("Explain this code"));
        // Unknown commands stay unchanged.
        assert_eq!(
            expand_slash_command("/missing hi", &commands),
            "/missing hi"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn appends_arguments_when_template_has_no_placeholder() {
        let root = temp_root("append");
        fs::write(
            root.join(".winc-complete/commands/check.md"),
            "Check compile errors and report findings.",
        )
        .unwrap();
        let commands = load_commands(Some(&root));
        assert_eq!(
            expand_slash_command("/check", &commands),
            "Check compile errors and report findings."
        );
        assert_eq!(
            expand_slash_command("/check only lib", &commands),
            "Check compile errors and report findings.\n\nonly lib"
        );
        assert!(load_commands(None).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loads_prompt_files_by_name_and_path() {
        let root = temp_root("prompts");
        fs::create_dir_all(root.join(".winc-complete/prompts")).unwrap();
        fs::write(
            root.join(".winc-complete/prompts/review.md"),
            "Review this change carefully.",
        )
        .unwrap();
        fs::write(root.join("docs-style.md"), "Use short sentences.").unwrap();
        assert_eq!(
            load_prompt_file(Some(&root), "review").unwrap(),
            "Review this change carefully."
        );
        assert_eq!(
            load_prompt_file(Some(&root), "review.md").unwrap(),
            "Review this change carefully."
        );
        assert_eq!(
            load_prompt_file(Some(&root), "docs-style.md").unwrap(),
            "Use short sentences."
        );
        assert!(load_prompt_file(Some(&root), "missing").is_err());
        assert!(load_prompt_file(Some(&root), "../outside.md").is_err());
        assert!(load_prompt_file(None, "review").is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
