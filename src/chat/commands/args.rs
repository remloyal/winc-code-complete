use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use super::load::load_commands;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgumentKind {
    Options,
    Path,
    Text,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandArgument {
    pub name: String,
    pub options: Vec<String>,
    pub kind: ArgumentKind,
}

impl CommandArgument {
    pub(super) fn text(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            options: Vec::new(),
            kind: ArgumentKind::Text,
        }
    }

    pub(super) fn path(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            options: Vec::new(),
            kind: ArgumentKind::Path,
        }
    }

    pub(super) fn options(name: impl Into<String>, options: Vec<String>) -> Self {
        Self {
            name: name.into(),
            options,
            kind: ArgumentKind::Options,
        }
    }
}

#[derive(Default)]
struct CommandCache {
    workspace_root: Option<PathBuf>,
    hints: Vec<(String, String)>,
    arguments: Vec<(String, Vec<CommandArgument>)>,
}

thread_local! {
    // Cache populated by `load_commands` so slash palette rendering (which only receives
    // `ChatSession`) can look up custom command hints/argument schemas and workspace root.
    static COMMAND_CACHE: RefCell<CommandCache> = RefCell::new(CommandCache::default());
}

pub(super) fn remember_commands(
    workspace_root: PathBuf,
    hints: Vec<(String, String)>,
    arguments: Vec<(String, Vec<CommandArgument>)>,
) {
    COMMAND_CACHE.with(|slot| {
        let mut cache = slot.borrow_mut();
        cache.workspace_root = Some(workspace_root);
        cache.hints = hints;
        cache.arguments = arguments;
    });
}

pub(super) fn clear_command_cache() {
    COMMAND_CACHE.with(|slot| *slot.borrow_mut() = CommandCache::default());
}

/// Looks up a cached custom command `argument-hint` (populated by `load_commands`).
pub fn custom_command_argument_hint(name: &str) -> Option<String> {
    COMMAND_CACHE.with(|slot| {
        slot.borrow()
            .hints
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, hint)| hint.clone())
    })
}

/// Workspace root remembered by the most recent `load_commands` call on this thread.
pub fn cached_workspace_root() -> Option<PathBuf> {
    COMMAND_CACHE.with(|slot| slot.borrow().workspace_root.clone())
}

fn cached_command_arguments(name: &str) -> Option<Vec<CommandArgument>> {
    COMMAND_CACHE.with(|slot| {
        slot.borrow()
            .arguments
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, arguments)| arguments.clone())
    })
}

/// Built-in local slash command names shown in the composer palette.
pub const LOCAL_BUILTIN_COMMAND_NAMES: &[&str] = &[
    "explain", "fix", "test", "doc", "refactor", "export", "compact", "plan", "goal", "clear",
    "help",
];

/// Concise argument hint for built-in local slash commands that accept arguments.
pub fn local_builtin_argument_hint(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "export" => Some("md|html"),
        "explain" | "fix" | "test" | "doc" | "docs" | "refactor" => Some("<text>"),
        _ => None,
    }
}

/// Parses selectable argument values from an enumerated hint such as `on|off|toggle` or
/// `(no args to show) all | one-at-a-time` (same convention as ACP `input.hint`). Free-form
/// hints return an empty vec.
pub fn argument_hint_choices(hint: &str) -> Vec<String> {
    let hint = hint.trim();
    if !hint.contains('|') {
        return Vec::new();
    }
    let mut choices = Vec::new();
    for part in hint.split('|') {
        let mut text = part.trim();
        while let Some(rest) = text.strip_prefix('(') {
            let Some(close) = rest.find(')') else {
                break;
            };
            text = rest[close + 1..].trim();
        }
        let text = text.trim_matches(|c: char| matches!(c, '`' | '"' | '\''));
        if text.is_empty() || text.chars().count() > 40 || text.chars().any(char::is_whitespace) {
            return Vec::new();
        }
        choices.push(text.to_owned());
    }
    if (2..=8).contains(&choices.len()) {
        choices
    } else {
        Vec::new()
    }
}

/// Converts a legacy `argument-hint` string into a single-argument schema.
/// Enumerations (`a|b`) become options; `<path>`/`<file>`/`path`/`file` become path args;
/// everything else (including `<text>` and arbitrary `<target>` hints) is a text arg.
pub fn command_arguments_from_hint(hint: &str) -> Vec<CommandArgument> {
    let hint = hint.trim();
    if hint.is_empty() {
        return Vec::new();
    }
    let choices = argument_hint_choices(hint);
    if !choices.is_empty() {
        return vec![CommandArgument::options("choice", choices)];
    }
    let normalized = hint
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`'))
        .trim();
    let lower = normalized.to_ascii_lowercase();
    let bare = lower
        .trim_matches(|c: char| matches!(c, '<' | '>' | '[' | ']'))
        .trim();
    if bare == "path"
        || bare == "file"
        || lower.starts_with("<path")
        || lower.starts_with("<file")
        || lower.starts_with("path ")
        || lower.starts_with("file ")
    {
        vec![CommandArgument::path("path")]
    } else {
        vec![CommandArgument::text("text")]
    }
}

/// Human-readable hint summary for a parsed argument schema.
pub fn arguments_hint_text(args: &[CommandArgument]) -> String {
    args.iter()
        .map(|arg| match arg.kind {
            ArgumentKind::Options => format!("{}={}", arg.name, arg.options.join("|")),
            ArgumentKind::Path => {
                if arg.name.eq_ignore_ascii_case("path") || arg.name.eq_ignore_ascii_case("file") {
                    arg.name.clone()
                } else {
                    format!("{}=<path>", arg.name)
                }
            }
            ArgumentKind::Text => arg.name.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Argument schema for a built-in or custom local slash command.
pub fn local_command_arguments(command: &str, root: Option<&Path>) -> Vec<CommandArgument> {
    if let Some(hint) = local_builtin_argument_hint(command) {
        return command_arguments_from_hint(hint);
    }
    if let Some(arguments) = cached_command_arguments(command) {
        return arguments;
    }
    if let Some(root) = root {
        let needs_refresh = COMMAND_CACHE.with(|slot| {
            let cache = slot.borrow();
            cache.workspace_root.as_deref() != Some(root)
        });
        if needs_refresh {
            let _ = load_commands(Some(root));
            if let Some(arguments) = cached_command_arguments(command) {
                return arguments;
            }
        }
    }
    Vec::new()
}

/// Candidate values for `arg_index` of local command `cmd`:
/// options for `Options` args, workspace files filtered by `current_token` for `Path` args,
/// and nothing for `Text` args.
pub fn local_argument_candidates(
    cmd: &str,
    arg_index: usize,
    current_token: &str,
    root: Option<&Path>,
) -> Vec<String> {
    let effective_root: Option<PathBuf> =
        root.map(Path::to_path_buf).or_else(cached_workspace_root);
    let args = local_command_arguments(cmd, effective_root.as_deref());
    let Some(arg) = args.get(arg_index) else {
        return Vec::new();
    };
    match arg.kind {
        ArgumentKind::Options => arg.options.clone(),
        ArgumentKind::Path => effective_root
            .as_deref()
            .map(|root| workspace_argument_candidates(root, current_token.trim(), 20))
            .unwrap_or_default(),
        ArgumentKind::Text => Vec::new(),
    }
}

const MAX_CANDIDATE_FILES: usize = 5000;
const CANDIDATE_SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "dist",
    "build",
    "out",
    "vendor",
    "__pycache__",
    ".winc-complete",
];

/// Walks workspace files (bounded, skipping ignored/hidden dirs and sensitive files) and
/// returns relative forward-slash paths containing `query` case-insensitively, sorted.
pub fn workspace_argument_candidates(root: &Path, query: &str, limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let Ok(root) = root.canonicalize() else {
        return Vec::new();
    };
    let mut matcher = crate::privacy::SensitiveMatcher::new();
    matcher.set_workspace_root(Some(root.clone()));
    let mut files: Vec<String> = Vec::new();
    let mut stack = vec![root.clone()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        if visited >= MAX_CANDIDATE_FILES {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for path in children {
            if visited >= MAX_CANDIDATE_FILES {
                break;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                let lower = name.to_ascii_lowercase();
                if CANDIDATE_SKIP_DIRS
                    .iter()
                    .any(|skip| lower == skip.to_ascii_lowercase())
                {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            visited += 1;
            if matcher.is_sensitive(Some(&path), name) {
                continue;
            }
            let Ok(relative) = path.strip_prefix(&root) else {
                continue;
            };
            files.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    files.sort_by(|a, b| {
        a.to_ascii_lowercase()
            .cmp(&b.to_ascii_lowercase())
            .then_with(|| a.cmp(b))
    });
    let query_lower = query.trim().to_ascii_lowercase();
    files.retain(|path| query_lower.is_empty() || path.to_ascii_lowercase().contains(&query_lower));
    files.truncate(limit);
    files
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArgumentToken {
    pub text: String,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArgumentState {
    pub index: usize,
    pub token: String,
    pub start: usize,
    pub end: usize,
    pub last_token: Option<LocalArgumentToken>,
}

/// Parses argument tokens after `/cmd` in `draft`, returning the argument currently being
/// edited and its byte span (offsets are valid for the `draft` string passed in).
pub fn current_local_argument_state(draft: &str, cmd: &str) -> Option<LocalArgumentState> {
    let trimmed_start = draft.trim_start();
    let base = draft.len() - trimmed_start.len();
    let after_slash = trimmed_start.strip_prefix('/')?;
    let cmd_len = after_slash.find(char::is_whitespace)?;
    if !after_slash[..cmd_len].eq_ignore_ascii_case(cmd) {
        return None;
    }
    let mut pos = base + 1 + cmd_len;
    let mut tokens: Vec<LocalArgumentToken> = Vec::new();
    while pos < draft.len() {
        while pos < draft.len() {
            let ch = draft[pos..].chars().next()?;
            if !ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        if pos >= draft.len() {
            break;
        }
        let start = pos;
        while pos < draft.len() {
            let ch = draft[pos..].chars().next()?;
            if ch.is_whitespace() {
                break;
            }
            pos += ch.len_utf8();
        }
        tokens.push(LocalArgumentToken {
            text: draft[start..pos].to_owned(),
            start,
            end: pos,
        });
    }
    let ends_ws = draft[base..]
        .chars()
        .last()
        .is_some_and(char::is_whitespace);
    let last_token = tokens.last().cloned();
    if ends_ws {
        Some(LocalArgumentState {
            index: tokens.len(),
            token: String::new(),
            start: draft.len(),
            end: draft.len(),
            last_token,
        })
    } else {
        let current = tokens.last()?.clone();
        Some(LocalArgumentState {
            index: tokens.len() - 1,
            token: current.text.clone(),
            start: current.start,
            end: current.end,
            last_token,
        })
    }
}

/// Like `current_local_argument_state`, but when the draft has moved past the last declared
/// argument (e.g. `/export html `), clamps to the last argument and its last token so the
/// option stays highlighted and a click replaces that token.
pub fn clamped_local_argument_state(
    draft: &str,
    cmd: &str,
    arg_count: usize,
) -> Option<LocalArgumentState> {
    if arg_count == 0 {
        return None;
    }
    let mut state = current_local_argument_state(draft, cmd)?;
    if state.index >= arg_count {
        state.index = arg_count - 1;
        if let Some(last) = state.last_token.take() {
            state.token = last.text;
            state.start = last.start;
            state.end = last.end;
        } else {
            state.token.clear();
            state.start = draft.len();
            state.end = draft.len();
        }
    }
    Some(state)
}

/// Replaces the token span represented by `state` with `choice` plus a trailing space.
pub fn replace_local_argument_choice(
    draft: &str,
    state: &LocalArgumentState,
    choice: &str,
) -> String {
    let start = state.start.min(draft.len());
    let end = state.end.min(draft.len()).max(start);
    let rest = &draft[end..];
    let mut out = String::with_capacity(draft.len() + choice.len() + 1);
    out.push_str(&draft[..start]);
    out.push_str(choice);
    if !rest.chars().next().is_some_and(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str(rest);
    out
}
