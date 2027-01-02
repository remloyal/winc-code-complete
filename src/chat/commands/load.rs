use std::fs;
use std::path::{Path, PathBuf};

use super::args::{
    clear_command_cache, command_arguments_from_hint, remember_commands, CommandArgument,
};

pub const MAX_COMMANDS: usize = 50;
const MAX_COMMAND_BYTES: u64 = 64 * 1024;
const MAX_TEMPLATE_CHARS: usize = 8000;
const MAX_HINT_CHARS: usize = 120;
const BUILTIN_COMMANDS: &[&str] = &[
    "explain", "fix", "test", "doc", "docs", "refactor", "clear", "help",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    pub name: String,
    pub description: String,
    pub template: String,
    pub argument_hint: Option<String>,
    pub arguments: Vec<CommandArgument>,
}

fn collect_command_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 || out.len() >= 500 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if out.len() >= 500 {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_command_files(&path, depth + 1, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
}

fn command_name_for_path(dir: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(dir).ok()?;
    let stem_path = rel.with_extension("");
    let mut segments: Vec<String> = Vec::new();
    for comp in stem_path.components() {
        let std::path::Component::Normal(os) = comp else {
            return None;
        };
        let part = os.to_str()?.trim().to_ascii_lowercase();
        // Allow explicit `:` namespaces inside a file stem on platforms that permit `:`.
        for seg in part.split(':') {
            if !seg.is_empty() {
                segments.push(seg.to_owned());
            }
        }
    }
    let name = segments.join(":");
    if valid_command_name(&name) && !BUILTIN_COMMANDS.contains(&name.as_str()) {
        Some(name)
    } else {
        None
    }
}

/// Loads custom slash commands from `<workspace>/.winc-complete/commands/**/*.md` (up to 3 levels).
pub fn load_commands(workspace_root: Option<&Path>) -> Vec<CustomCommand> {
    let Some(root) = workspace_root else {
        clear_command_cache();
        return Vec::new();
    };
    let dir = root.join(".winc-complete").join("commands");
    let mut files = Vec::new();
    collect_command_files(&dir, 1, &mut files);
    files.sort();

    let mut commands = Vec::new();
    for path in files {
        if commands.len() >= MAX_COMMANDS {
            break;
        }
        let Some(name) = command_name_for_path(&dir, &path) else {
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
        let argument_hint = frontmatter_field(frontmatter, "argument-hint")
            .or_else(|| frontmatter_field(frontmatter, "argumentHint"))
            .map(|hint| clip_chars(&hint, MAX_HINT_CHARS));
        let arguments = match frontmatter_arguments(frontmatter) {
            Some(arguments) if !arguments.is_empty() => arguments,
            _ => argument_hint
                .as_deref()
                .map(command_arguments_from_hint)
                .unwrap_or_default(),
        };
        commands.push(CustomCommand {
            name,
            description,
            template,
            argument_hint,
            arguments,
        });
    }
    let hints: Vec<(String, String)> = commands
        .iter()
        .filter_map(|c| {
            c.argument_hint
                .as_ref()
                .map(|hint| (c.name.clone(), hint.clone()))
        })
        .collect();
    let arguments: Vec<(String, Vec<CommandArgument>)> = commands
        .iter()
        .map(|c| (c.name.clone(), c.arguments.clone()))
        .collect();
    remember_commands(root.to_path_buf(), hints, arguments);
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

pub(super) fn valid_command_name(name: &str) -> bool {
    name.chars().count() <= 80
        && !name.is_empty()
        && name.split(':').all(|segment| {
            !segment.is_empty()
                && segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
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

fn trim_argument_item(text: &str) -> &str {
    text.trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`'))
        .trim()
}

fn split_argument_items(value: &str) -> Vec<String> {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    inner
        .split(',')
        .filter_map(|part| {
            let item = trim_argument_item(part);
            (!item.is_empty()).then(|| item.to_owned())
        })
        .collect()
}

/// Parses one argument schema item: `name`, `name=opt1|opt2`, `name=<path>`, or
/// `name: file` (YAML mapping form). Quotes/angle/brackets are trimmed.
fn parse_command_argument(raw: &str) -> Option<CommandArgument> {
    let item = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '[' | ']'))
        .trim();
    if item.is_empty() {
        return None;
    }
    let (name_part, spec_part) = if let Some((name, value)) = item.split_once('=') {
        (name.trim(), Some(value.trim()))
    } else if let Some((name, value)) = item.split_once(':') {
        if name.trim().is_empty() || value.trim().is_empty() {
            (item, None)
        } else {
            (name.trim(), Some(value.trim()))
        }
    } else {
        (item, None)
    };
    let name = trim_argument_item(name_part);
    if name.is_empty() || name.chars().any(char::is_whitespace) {
        return None;
    }
    let Some(spec) = spec_part
        .map(trim_argument_item)
        .filter(|spec| !spec.is_empty())
    else {
        return Some(
            if name.eq_ignore_ascii_case("path") || name.eq_ignore_ascii_case("file") {
                CommandArgument::path(name)
            } else {
                CommandArgument::text(name)
            },
        );
    };
    if spec.contains('|') {
        let options: Vec<String> = spec
            .split('|')
            .filter_map(|part| {
                let option = part
                    .trim()
                    .trim_matches(|c: char| matches!(c, '<' | '>' | '[' | ']' | '"' | '\'' | '`'))
                    .trim();
                (!option.is_empty()).then(|| option.to_owned())
            })
            .collect();
        if !options.is_empty() {
            return Some(CommandArgument::options(name, options));
        }
    }
    let bare = spec
        .trim_matches(|c: char| matches!(c, '<' | '>' | '[' | ']' | '"' | '\'' | '`'))
        .trim();
    if bare.eq_ignore_ascii_case("path") || bare.eq_ignore_ascii_case("file") {
        Some(CommandArgument::path(name))
    } else {
        Some(CommandArgument::text(name))
    }
}

/// Reads `arguments` / `argumentSchema` frontmatter: inline comma-separated items or a YAML
/// list with `- item` lines.
fn frontmatter_arguments(frontmatter: &str) -> Option<Vec<CommandArgument>> {
    let lines: Vec<&str> = frontmatter.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if !(key.eq_ignore_ascii_case("arguments")
            || key.eq_ignore_ascii_case("argumentSchema")
            || key.eq_ignore_ascii_case("argument-schema")
            || key.eq_ignore_ascii_case("argument_schema"))
        {
            continue;
        }
        let value = value.trim();
        let items: Vec<String> = if !value.is_empty() {
            split_argument_items(value)
        } else {
            let mut items = Vec::new();
            for next in lines.iter().skip(idx + 1) {
                let trimmed = next.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some(item) = trimmed.strip_prefix('-') {
                    let item = item.trim();
                    if !item.is_empty() {
                        items.push(item.to_owned());
                    }
                } else {
                    break;
                }
            }
            items
        };
        let parsed: Vec<CommandArgument> = items
            .iter()
            .filter_map(|item| parse_command_argument(item))
            .collect();
        if !parsed.is_empty() {
            return Some(parsed);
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
