use super::*;

mod acp;
mod local;

#[cfg(test)]
mod tests;

pub(in crate::chat::page) use acp::{acp_argument_choice_row, acp_command_detail};

/// Keeps command labels compact: Winc rejects strict winc/update nodes with a button
/// tooltip longer than 500 characters, which would otherwise drop the whole slash palette.
const ACP_COMMAND_DESCRIPTION_MAX_CHARS: usize = 180;
const ACP_COMMAND_DETAIL_MAX_CHARS: usize = 240;
const ACP_COMMAND_TOOLTIP_MAX_CHARS: usize = 480;

struct PaletteContext<'a, 'b> {
    session: &'a ChatSession,
    locale: UiLocale,
    acp_commands: &'a [crate::acp::AcpCommand],
    acp_names: &'a [String],
    builtins: &'a [(&'static str, &'static str)],
    prompt_commands: &'a [(String, &'b crate::mcp::McpPrompt)],
}

trait NamedCommand {
    fn command_name(&self) -> &str;
}

/// One node in the hierarchical slash-command tree. Colon-separated names (`morph:plan`) always
/// nest under their namespace, and hyphen-suffixed commands (`goal-contract`) nest under an
/// existing parent command (`goal`) so both styles expose a clickable next level.
struct CommandGroup<'a, T> {
    segment: String,
    prefix: String,
    command: Option<&'a T>,
    children: Vec<CommandGroup<'a, T>>,
    count: usize,
}

fn command_tree<'a, T: NamedCommand>(commands: &'a [T]) -> Vec<CommandGroup<'a, T>> {
    fn insert<'a, T>(
        nodes: &mut Vec<CommandGroup<'a, T>>,
        parent_prefix: &str,
        segments: &[&str],
        command: &'a T,
    ) {
        let Some((segment, rest)) = segments.split_first() else {
            return;
        };
        let segment = segment.trim();
        if segment.is_empty() {
            return;
        }
        let prefix = if parent_prefix.is_empty() {
            segment.to_owned()
        } else {
            format!("{parent_prefix}:{segment}")
        };
        let index = match nodes
            .iter()
            .position(|node| node.segment.eq_ignore_ascii_case(segment))
        {
            Some(index) => index,
            None => {
                nodes.push(CommandGroup {
                    segment: segment.to_owned(),
                    prefix,
                    command: None,
                    children: Vec::new(),
                    count: 0,
                });
                nodes.len() - 1
            }
        };
        if rest.is_empty() {
            nodes[index].command = Some(command);
        } else {
            let parent = nodes[index].prefix.clone();
            insert(&mut nodes[index].children, &parent, rest, command);
        }
    }
    fn merge_hyphen_children<T>(nodes: &mut Vec<CommandGroup<'_, T>>) {
        loop {
            let mut found = None;
            'outer: for (parent, parent_node) in nodes.iter().enumerate() {
                if parent_node.command.is_none() {
                    continue;
                }
                let parent_prefix = format!("{}-", parent_node.segment.to_ascii_lowercase());
                for (child, node) in nodes.iter().enumerate() {
                    if child == parent {
                        continue;
                    }
                    let lower = node.segment.to_ascii_lowercase();
                    if lower.starts_with(&parent_prefix) && lower.len() > parent_prefix.len() {
                        let rest = node.segment[parent_prefix.len()..].to_owned();
                        found = Some((parent, child, rest));
                        break 'outer;
                    }
                }
            }
            let Some((parent, child, rest)) = found else {
                break;
            };
            let mut moved = nodes.remove(child);
            let parent_index = if child < parent { parent - 1 } else { parent };
            moved.segment = rest;
            nodes[parent_index].children.push(moved);
        }
        for node in nodes.iter_mut() {
            merge_hyphen_children(&mut node.children);
        }
    }
    fn count<T>(node: &mut CommandGroup<'_, T>) -> usize {
        let mut total = usize::from(node.command.is_some());
        for child in &mut node.children {
            total += count(child);
        }
        node.count = total;
        total
    }
    let mut roots = Vec::new();
    for command in commands {
        let segments = command
            .command_name()
            .split(':')
            .map(str::trim)
            .filter(|segment| !segment.is_empty())
            .collect::<Vec<_>>();
        if !segments.is_empty() {
            insert(&mut roots, "", &segments, command);
        }
    }
    merge_hyphen_children(&mut roots);
    for root in &mut roots {
        count(root);
    }
    roots
}

enum PaletteView<'a, T> {
    Level {
        nodes: &'a [CommandGroup<'a, T>],
        prefix: String,
        filter: Option<String>,
        command: Option<&'a T>,
    },
    SingleCommand(&'a T),
}

fn find_command_group<'a, T>(
    nodes: &'a [CommandGroup<'a, T>],
    prefix: &str,
) -> Option<&'a CommandGroup<'a, T>> {
    for node in nodes {
        if node.prefix.eq_ignore_ascii_case(prefix) {
            return Some(node);
        }
        if let Some(found) = find_command_group(&node.children, prefix) {
            return Some(found);
        }
    }
    None
}

fn find_command_parent<'a, T>(
    nodes: &'a [CommandGroup<'a, T>],
    raw_lower: &str,
) -> Option<(&'a CommandGroup<'a, T>, String)> {
    fn visit<'a, T>(
        nodes: &'a [CommandGroup<'a, T>],
        raw_lower: &str,
        best: &mut Option<(&'a CommandGroup<'a, T>, String)>,
    ) {
        for node in nodes {
            if node.children.is_empty() {
                continue;
            }
            let prefix_lower = node.prefix.to_ascii_lowercase();
            for separator in [':', '-'] {
                let needle = format!("{prefix_lower}{separator}");
                if let Some(rest) = raw_lower.strip_prefix(&needle) {
                    let longer = best.as_ref().is_none_or(|(existing, _)| {
                        existing.prefix.chars().count() < node.prefix.chars().count()
                    });
                    if longer {
                        *best = Some((node, rest.to_owned()));
                    }
                }
            }
            visit(&node.children, raw_lower, best);
        }
    }
    let mut best = None;
    visit(nodes, raw_lower, &mut best);
    best
}

fn resolve_palette_view<'a, T: NamedCommand>(
    roots: &'a [CommandGroup<'a, T>],
    raw: &str,
) -> PaletteView<'a, T> {
    let raw_lower = raw.to_ascii_lowercase();
    let ends_colon = raw.ends_with(':');
    let trimmed = raw.trim_end_matches(':');
    if trimmed.is_empty() {
        return PaletteView::Level {
            nodes: roots,
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    if let Some(node) = find_command_group(roots, trimmed) {
        if !node.children.is_empty() {
            if ends_colon || node.command.is_none() {
                return PaletteView::Level {
                    nodes: &node.children,
                    prefix: node.prefix.clone(),
                    filter: None,
                    command: None,
                };
            }
            return PaletteView::Level {
                nodes: &node.children,
                prefix: node.prefix.clone(),
                filter: None,
                command: node.command,
            };
        }
        if let Some(command) = node.command {
            return PaletteView::SingleCommand(command);
        }
        return PaletteView::Level {
            nodes: &roots[..0],
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    if let Some((node, rest)) = find_command_parent(roots, &raw_lower) {
        return PaletteView::Level {
            nodes: &node.children,
            prefix: node.prefix.clone(),
            filter: (!rest.is_empty()).then_some(rest),
            command: None,
        };
    }
    if ends_colon {
        return PaletteView::Level {
            nodes: &roots[..0],
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    PaletteView::Level {
        nodes: roots,
        prefix: String::new(),
        filter: Some(raw_lower),
        command: None,
    }
}

fn append_help_children(
    children: &mut Vec<Value>,
    session: &ChatSession,
    locale: UiLocale,
    acp_commands: &[crate::acp::AcpCommand],
    acp_names: &[String],
    builtins: &[(&'static str, &'static str)],
    prompt_commands: &[(String, &crate::mcp::McpPrompt)],
) {
    let close_label = match locale {
        UiLocale::En => "Close",
        UiLocale::Zh => "关闭",
    };
    children.push(bold_text(match locale {
        UiLocale::En => "Slash commands",
        UiLocale::Zh => "斜杠命令",
    }));
    if !acp_commands.is_empty() {
        children.push(bold_text(&match locale {
            UiLocale::En => format!("ACP commands ({})", acp_commands.len()),
            UiLocale::Zh => format!("ACP 命令（{}）", acp_commands.len()),
        }));
        let refs = acp_commands.iter().collect::<Vec<_>>();
        children.push(acp::acp_commands_scroll(&refs, locale, 320));
    }
    for (name, description) in builtins {
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 6,
            "children": [
                button(
                    &format!("insertcmd:{name}"),
                    &format!("/{name}"),
                    false,
                    true,
                    true,
                    description
                ),
                muted_text(description)
            ]
        }));
    }
    for (name, description) in &session.custom_command_entries {
        if acp_names
            .iter()
            .any(|acp| acp == &name.to_ascii_lowercase())
        {
            continue;
        }
        let hint_suffix = local::local_command_hint(name)
            .map(|hint| match locale {
                UiLocale::En => format!(" · args: {hint}"),
                UiLocale::Zh => format!(" · 参数：{hint}"),
            })
            .unwrap_or_default();
        let label = if description.trim().is_empty() {
            format!("/{name}{hint_suffix}")
        } else {
            format!("/{name} — {}{hint_suffix}", clip_chars(description, 60))
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 6,
            "children": [
                button(
                    &format!("insertcmd:{name}"),
                    &format!("/{name}"),
                    false,
                    true,
                    true,
                    &label
                ),
                muted_text(&label)
            ]
        }));
    }
    if !prompt_commands.is_empty() {
        children.push(bold_text(match locale {
            UiLocale::En => "MCP prompts",
            UiLocale::Zh => "MCP 提示词",
        }));
        for (command, prompt) in prompt_commands.iter().take(12) {
            let description = if prompt.description.trim().is_empty() {
                "MCP prompt"
            } else {
                prompt.description.trim()
            };
            let label = format!("{command} — {}", clip_chars(description, 60));
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{}", command.trim_start_matches('/')),
                        command,
                        false,
                        true,
                        true,
                        &label
                    ),
                    muted_text(&label)
                ]
            }));
        }
    }
    children.push(muted_text(match locale {
            UiLocale::En => {
                "Mentions: @file:path[:start-end], @symbol:name, @image:path, @prompt:name, @codebase, @terminal, @clipboard. Type / to filter commands."
            }
            UiLocale::Zh => {
                "引用：@file:路径[:起-止]、@symbol:名称、@image:路径、@prompt:名称、@codebase、@terminal、@clipboard。输入 / 可筛选命令。"
            }
        }));
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [button("help_close", close_label, false, true, true, close_label)]
    }));
}

/// Command palette / `/help` card shown above the composer. The node always exists (with id
/// `slash_panel`) so `winc/update` can refresh it on each input event.
pub fn slash_panel_node(session: &ChatSession, locale: UiLocale) -> Value {
    let empty = json!({
        "type": "box",
        "id": "slash_panel",
        "children": []
    });
    if session.streaming {
        return empty;
    }
    let draft = session.draft.trim_start();
    let show_help = session.show_help && draft.is_empty();
    if !show_help && draft.starts_with('/') && draft.contains(char::is_whitespace) {
        if session.slash_closed {
            return empty;
        }
        return local::local_argument_bar(draft, locale).unwrap_or(empty);
    }
    let command_fragment = draft.starts_with('/') && !draft.contains(char::is_whitespace);
    if !show_help && (!command_fragment || session.slash_closed) {
        return empty;
    }
    let mut children = Vec::new();
    let acp_commands = acp_view().map(|view| view.commands).unwrap_or_default();
    let acp_names: Vec<String> = acp_commands
        .iter()
        .map(|command| command.name.to_ascii_lowercase())
        .collect();
    let builtins: Vec<(&'static str, &'static str)> = local::builtin_command_descriptions(locale)
        .into_iter()
        .filter(|(name, _)| {
            !acp_names
                .iter()
                .any(|acp| acp == &name.to_ascii_lowercase())
        })
        .collect();
    let mcp_prompts = mcp_prompt_entries();
    let prompt_commands: Vec<(String, &crate::mcp::McpPrompt)> = mcp_prompts
        .iter()
        .filter_map(|(server, prompt)| {
            crate::chat::mcp_prompt_command(server, &prompt.name).map(|command| (command, prompt))
        })
        .collect();
    if show_help {
        append_help_children(
            &mut children,
            session,
            locale,
            &acp_commands,
            &acp_names,
            &builtins,
            &prompt_commands,
        );
    } else {
        let query = draft.to_ascii_lowercase();
        let raw_query = query.strip_prefix('/').unwrap_or("");
        if acp_commands.is_empty() {
            local::local_palette_children(
                &mut children,
                session,
                &query,
                raw_query,
                &builtins,
                &prompt_commands,
                locale,
            );
        } else {
            let ctx = PaletteContext {
                session,
                locale,
                acp_commands: &acp_commands,
                acp_names: &acp_names,
                builtins: &builtins,
                prompt_commands: &prompt_commands,
            };
            acp::acp_palette_children(&mut children, draft, &ctx);
        }
    }
    let mut node = json!({
        "type": "box",
        "id": "slash_panel",
        "style": "card",
        "gap": 2,
        "children": children
    });
    if !show_help {
        mark_selected_button(&mut node, session.slash_selected);
    }
    node
}
fn collect_button_ids(node: &Value, ids: &mut Vec<String>) {
    let Some(object) = node.as_object() else {
        return;
    };
    if object.get("type").and_then(Value::as_str) == Some("button") {
        if let Some(id) = object.get("id").and_then(Value::as_str) {
            ids.push(id.to_owned());
        }
    }
    if let Some(Value::Array(children)) = object.get("children") {
        for child in children {
            collect_button_ids(child, ids);
        }
    }
}

fn mark_selected_button(node: &mut Value, selected: usize) {
    fn visit(node: &mut Value, selected: usize, index: &mut usize) {
        let Some(object) = node.as_object_mut() else {
            return;
        };
        let is_button = object.get("type").and_then(Value::as_str) == Some("button");
        if is_button {
            if *index == selected {
                object.insert("primary".to_owned(), Value::Bool(true));
                object.insert("subtle".to_owned(), Value::Bool(false));
            }
            *index += 1;
        }
        if let Some(Value::Array(children)) = object.get_mut("children") {
            for child in children {
                visit(child, selected, index);
            }
        }
    }
    let mut index = 0;
    visit(node, selected, &mut index);
}

/// Actionable button ids of the current slash palette in render order (keyboard targets).
pub fn slash_button_ids(session: &ChatSession, locale: UiLocale) -> Vec<String> {
    let node = slash_panel_node(session, locale);
    let mut ids = Vec::new();
    collect_button_ids(&node, &mut ids);
    ids.retain(|id| id != "help_close");
    ids
}

/// Whether the composer input should declare up/down/tab/enter/escape for the palette.
pub fn slash_keys_active(session: &ChatSession, locale: UiLocale) -> bool {
    if session.streaming || session.show_help || session.slash_closed {
        return false;
    }
    let draft = session.draft.trim_start();
    if !(draft.starts_with('/') && !draft.contains(char::is_whitespace)) {
        return false;
    }
    !slash_button_ids(session, locale).is_empty()
}

/// `@` mention suggestion palette shown above the composer while typing a mention token.
pub fn mention_panel_node(
    session: &ChatSession,
    workspace_root: Option<&std::path::Path>,
    locale: UiLocale,
) -> Value {
    let empty = json!({
        "type": "box",
        "id": "mention_panel",
        "children": []
    });
    if session.streaming {
        return empty;
    }
    let cursor = session.draft.chars().count();
    let Some((_, _, suggestions)) =
        crate::chat::mentions::mention_suggestions(workspace_root, &session.draft, cursor)
    else {
        return empty;
    };
    if suggestions.is_empty() {
        return empty;
    }
    let mut children = Vec::new();
    for (index, suggestion) in suggestions.iter().take(8).enumerate() {
        let detail = suggestion.detail.trim();
        let detail = if detail.is_empty() {
            match locale {
                UiLocale::En => "Insert mention",
                UiLocale::Zh => "插入引用",
            }
        } else {
            detail
        };
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 6,
            "children": [
                button(
                    &format!("mention:{index}"),
                    &suggestion.label,
                    false,
                    true,
                    true,
                    detail
                ),
                muted_text(detail)
            ]
        }));
    }
    json!({
        "type": "box",
        "id": "mention_panel",
        "style": "card",
        "gap": 2,
        "children": children
    })
}
