use super::*;

fn builtin_command_descriptions(locale: UiLocale) -> Vec<(&'static str, &'static str)> {
    match locale {
        UiLocale::En => vec![
            ("explain", "Explain attached code"),
            ("fix", "Fix bugs in attached code"),
            ("test", "Write unit tests for attached code"),
            ("doc", "Add doc comments"),
            ("refactor", "Refactor attached code"),
            (
                "export",
                "Export current conversation: /export md or /export html",
            ),
            ("compact", "Summarize older messages locally"),
            ("clear", "Clear the current conversation"),
            ("help", "Show commands and mention syntax"),
        ],
        UiLocale::Zh => vec![
            ("explain", "解释附加的代码"),
            ("fix", "修复附加代码中的问题"),
            ("test", "为附加代码编写单元测试"),
            ("doc", "补充文档注释"),
            ("refactor", "重构附加代码"),
            ("export", "导出当前对话：/export md 或 /export html"),
            ("compact", "本地压缩较早对话为摘要"),
            ("clear", "清空当前对话"),
            ("help", "显示可用命令与引用语法"),
        ],
    }
}

/// Keeps command labels compact: Winc rejects strict `winc/update` nodes with a button
/// tooltip longer than 500 characters, which would otherwise drop the whole slash palette.
const ACP_COMMAND_DESCRIPTION_MAX_CHARS: usize = 180;
const ACP_COMMAND_DETAIL_MAX_CHARS: usize = 240;
const ACP_COMMAND_TOOLTIP_MAX_CHARS: usize = 480;

pub(super) fn acp_command_detail(command: &crate::acp::AcpCommand, locale: UiLocale) -> String {
    let description = if command.description.trim().is_empty() {
        match locale {
            UiLocale::En => "ACP command".to_owned(),
            UiLocale::Zh => "ACP 命令".to_owned(),
        }
    } else {
        command.description.trim().to_owned()
    };
    // Clip the description before appending the argument hint so long agent descriptions cannot
    // push the hint out or make the strict winc/update node fail Winc's tooltip limit.
    let mut detail = clip_chars(&description, ACP_COMMAND_DESCRIPTION_MAX_CHARS);
    if let Some(hint) = &command.input_hint {
        let hint = hint.trim();
        if hint.is_empty() {
            detail.push_str(match locale {
                UiLocale::En => " · takes arguments",
                UiLocale::Zh => " · 可带参数",
            });
        } else {
            detail.push_str(&match locale {
                UiLocale::En => format!(" · args: {hint}"),
                UiLocale::Zh => format!(" · 参数：{hint}"),
            });
        }
    }
    clip_chars(&detail, ACP_COMMAND_DETAIL_MAX_CHARS)
}

fn acp_command_row(command: &crate::acp::AcpCommand, locale: UiLocale) -> Value {
    let detail = acp_command_detail(command, locale);
    let tooltip = clip_chars(
        &format!("/{} — {detail}", command.name),
        ACP_COMMAND_TOOLTIP_MAX_CHARS,
    );
    json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            button(
                &format!("insertcmd:{}", command.name),
                &format!("/{}", command.name),
                false,
                true,
                true,
                &tooltip
            ),
            muted_text(&detail)
        ]
    })
}

/// One node in the hierarchical slash-command tree. Colon-separated names (`morph:plan`) always
/// nest under their namespace, and hyphen-suffixed commands (`goal-contract`) nest under an
/// existing parent command (`goal`) so both styles expose a clickable next level.
struct AcpCommandGroup<'a> {
    segment: String,
    prefix: String,
    command: Option<&'a crate::acp::AcpCommand>,
    children: Vec<AcpCommandGroup<'a>>,
    count: usize,
}

fn acp_command_tree<'a>(commands: &'a [crate::acp::AcpCommand]) -> Vec<AcpCommandGroup<'a>> {
    fn insert<'a>(
        nodes: &mut Vec<AcpCommandGroup<'a>>,
        parent_prefix: &str,
        segments: &[&str],
        command: &'a crate::acp::AcpCommand,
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
                nodes.push(AcpCommandGroup {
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
    fn merge_hyphen_children<'a>(nodes: &mut Vec<AcpCommandGroup<'a>>) {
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
    fn count(node: &mut AcpCommandGroup<'_>) -> usize {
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
            .name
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

enum AcpPaletteView<'a> {
    Level {
        nodes: &'a [AcpCommandGroup<'a>],
        prefix: String,
        filter: Option<String>,
        command: Option<&'a crate::acp::AcpCommand>,
    },
    SingleCommand(&'a crate::acp::AcpCommand),
}

fn find_acp_group<'a>(
    nodes: &'a [AcpCommandGroup<'a>],
    prefix: &str,
) -> Option<&'a AcpCommandGroup<'a>> {
    for node in nodes {
        if node.prefix.eq_ignore_ascii_case(prefix) {
            return Some(node);
        }
        if let Some(found) = find_acp_group(&node.children, prefix) {
            return Some(found);
        }
    }
    None
}

fn find_acp_parent<'a>(
    nodes: &'a [AcpCommandGroup<'a>],
    raw_lower: &str,
) -> Option<(&'a AcpCommandGroup<'a>, String)> {
    fn visit<'a>(
        nodes: &'a [AcpCommandGroup<'a>],
        raw_lower: &str,
        best: &mut Option<(&'a AcpCommandGroup<'a>, String)>,
    ) {
        for node in nodes {
            if node.children.is_empty() {
                continue;
            }
            let prefix_lower = node.prefix.to_ascii_lowercase();
            for separator in [':', '-'] {
                let needle = format!("{prefix_lower}{separator}");
                if let Some(rest) = raw_lower.strip_prefix(&needle) {
                    let longer = best
                        .as_ref()
                        .is_none_or(|(existing, _)| {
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

fn resolve_acp_palette_view<'a>(
    roots: &'a [AcpCommandGroup<'a>],
    raw: &str,
) -> AcpPaletteView<'a> {
    let raw_lower = raw.to_ascii_lowercase();
    let ends_colon = raw.ends_with(':');
    let trimmed = raw.trim_end_matches(':');
    if trimmed.is_empty() {
        return AcpPaletteView::Level {
            nodes: roots,
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    if let Some(node) = find_acp_group(roots, trimmed) {
        if !node.children.is_empty() {
            if ends_colon || node.command.is_none() {
                return AcpPaletteView::Level {
                    nodes: &node.children,
                    prefix: node.prefix.clone(),
                    filter: None,
                    command: None,
                };
            }
            return AcpPaletteView::Level {
                nodes: &node.children,
                prefix: node.prefix.clone(),
                filter: None,
                command: node.command,
            };
        }
        if let Some(command) = node.command {
            return AcpPaletteView::SingleCommand(command);
        }
        return AcpPaletteView::Level {
            nodes: &roots[..0],
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    if let Some((node, rest)) = find_acp_parent(roots, &raw_lower) {
        return AcpPaletteView::Level {
            nodes: &node.children,
            prefix: node.prefix.clone(),
            filter: (!rest.is_empty()).then_some(rest),
            command: None,
        };
    }
    if ends_colon {
        return AcpPaletteView::Level {
            nodes: &roots[..0],
            prefix: String::new(),
            filter: None,
            command: None,
        };
    }
    AcpPaletteView::Level {
        nodes: roots,
        prefix: String::new(),
        filter: Some(raw_lower),
        command: None,
    }
}

pub(super) fn acp_argument_choice_row(
    command: &crate::acp::AcpCommand,
    draft: &str,
    locale: UiLocale,
) -> Option<Value> {
    let choices = crate::acp::command_argument_choices(command);
    if choices.is_empty() {
        return None;
    }
    let current = draft.split_whitespace().nth(1);
    let mut children = vec![muted_text(match locale {
        UiLocale::En => "Next options:",
        UiLocale::Zh => "下一级选项：",
    })];
    for (index, choice) in choices.iter().enumerate() {
        let selected = current.is_some_and(|value| value.eq_ignore_ascii_case(choice));
        children.push(button(
            &format!("acp_arg:{index}"),
            choice,
            selected,
            true,
            true,
            &format!("/{} {}", command.name, choice),
        ));
    }
    Some(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": children
    }))
}

fn acp_group_row(group: &AcpCommandGroup<'_>, locale: UiLocale) -> Value {
    let sub_count: usize = group.children.iter().map(|child| child.count).sum();
    let detail = match locale {
        UiLocale::En if group.command.is_some() => format!(
            "main command + {sub_count} subcommands · open next level"
        ),
        UiLocale::En => format!("{} commands · open next level", group.count),
        UiLocale::Zh if group.command.is_some() => {
            format!("主命令 + {sub_count} 个下一级 · 展开")
        }
        UiLocale::Zh => format!("下一级 · {} 个命令", group.count),
    };
    let action_id = format!("acp_cmd_group:{}", group.prefix);
    if action_id.chars().count() > 120 {
        return json!({
            "type": "box",
            "direction": "row",
            "gap": 6,
            "children": [muted_text(&format!("/{} — {detail}", group.prefix))]
        });
    }
    let tooltip = clip_chars(
        &match locale {
            UiLocale::En => format!(
                "/{} — open next-level commands ({})",
                group.prefix, group.count
            ),
            UiLocale::Zh => format!("/{} — 展开下一级命令（{}）", group.prefix, group.count),
        },
        ACP_COMMAND_TOOLTIP_MAX_CHARS,
    );
    json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            button(
                &action_id,
                &format!("/{}", group.prefix),
                false,
                true,
                true,
                &tooltip
            ),
            muted_text(&detail)
        ]
    })
}

fn acp_palette_rows(nodes: &[&AcpCommandGroup<'_>], locale: UiLocale) -> Vec<Value> {
    let mut rows = Vec::new();
    for node in nodes {
        if !node.children.is_empty() {
            rows.push(acp_group_row(node, locale));
        } else if let Some(command) = node.command {
            rows.push(acp_command_row(command, locale));
        }
    }
    rows
}

fn acp_palette_scroll(rows: Vec<Value>, max_height: u32) -> Value {
    json!({
        "type": "box",
        "id": "slash_panel_acp",
        "maxHeight": max_height,
        "gap": 2,
        "children": rows
    })
}

fn acp_commands_scroll(
    commands: &[&crate::acp::AcpCommand],
    locale: UiLocale,
    max_height: u32,
) -> Value {
    let mut rows = Vec::new();
    for command in commands.iter().take(200) {
        rows.push(acp_command_row(command, locale));
    }
    if commands.len() > 200 {
        rows.push(muted_text(&match locale {
            UiLocale::En => format!(
                "… {} more commands (keep typing to filter)",
                commands.len() - 200
            ),
            UiLocale::Zh => format!("… 另有 {} 个命令（继续输入可筛选）", commands.len() - 200),
        }));
    }
    json!({
        "type": "box",
        "id": "slash_panel_acp",
        "maxHeight": max_height,
        "gap": 2,
        "children": rows
    })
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
    let builtins: Vec<(&'static str, &'static str)> = builtin_command_descriptions(locale)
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
    let close_label = match locale {
        UiLocale::En => "Close",
        UiLocale::Zh => "关闭",
    };
    if show_help {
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
            children.push(acp_commands_scroll(&refs, locale, 320));
        }
        for (name, description) in &builtins {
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
            let label = if description.trim().is_empty() {
                format!("/{name}")
            } else {
                format!("/{name} — {}", clip_chars(description, 60))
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
    } else {
        let query = draft.to_ascii_lowercase();
        let acp_roots = acp_command_tree(&acp_commands);
        let raw_query = query.strip_prefix('/').unwrap_or("");
        let acp_has_matches = match resolve_acp_palette_view(&acp_roots, raw_query) {
            AcpPaletteView::SingleCommand(command) => {
                children.push(muted_text(&match locale {
                    UiLocale::En => "ACP commands (1)".to_owned(),
                    UiLocale::Zh => "ACP 命令（1）".to_owned(),
                }));
                let mut rows = vec![acp_command_row(command, locale)];
                if let Some(choice_row) = acp_argument_choice_row(command, draft, locale) {
                    rows.push(choice_row);
                }
                children.push(acp_palette_scroll(rows, 300));
                true
            }
            AcpPaletteView::Level {
                nodes,
                prefix,
                filter,
                command,
            } => {
                let lower_filter = filter.as_deref().map(str::to_ascii_lowercase);
                let matched = nodes
                    .iter()
                    .filter(|node| {
                        lower_filter.as_ref().is_none_or(|filter| {
                            node.segment.to_ascii_lowercase().starts_with(filter)
                        })
                    })
                    .collect::<Vec<_>>();
                let total: usize = matched.iter().map(|node| node.count).sum::<usize>()
                    + usize::from(command.is_some());
                if total > 0 {
                    let header = if prefix.is_empty() {
                        match locale {
                            UiLocale::En => format!("ACP commands ({total})"),
                            UiLocale::Zh => format!("ACP 命令（{total}）"),
                        }
                    } else {
                        match locale {
                            UiLocale::En => format!("Subcommands · /{prefix} ({total})"),
                            UiLocale::Zh => format!("下一级命令 · /{prefix}（{total}）"),
                        }
                    };
                    children.push(muted_text(&header));
                    let mut rows = Vec::new();
                    if let Some(command) = command {
                        rows.push(acp_command_row(command, locale));
                        if let Some(choice_row) =
                            acp_argument_choice_row(command, draft, locale)
                        {
                            rows.push(choice_row);
                        }
                    }
                    rows.extend(acp_palette_rows(&matched, locale));
                    children.push(acp_palette_scroll(rows, 300));
                }
                total > 0
            }
        };
        let mut shown = 0usize;
        for (name, description) in &session.custom_command_entries {
            if acp_names
                .iter()
                .any(|acp| acp == &name.to_ascii_lowercase())
            {
                continue;
            }
            let full = format!("/{name}");
            if !full.starts_with(&query) {
                continue;
            }
            if shown >= 12 {
                break;
            }
            shown += 1;
            let description = if description.trim().is_empty() {
                match locale {
                    UiLocale::En => "Custom command",
                    UiLocale::Zh => "自定义命令",
                }
            } else {
                description.as_str()
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{name}"),
                        &full,
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        for (full, prompt) in &prompt_commands {
            if !full.to_ascii_lowercase().starts_with(&query) {
                continue;
            }
            if shown >= 12 {
                break;
            }
            shown += 1;
            let description = if prompt.description.trim().is_empty() {
                "MCP prompt"
            } else {
                prompt.description.trim()
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{}", full.trim_start_matches('/')),
                        full,
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        for (name, description) in &builtins {
            let full = format!("/{name}");
            if !full.starts_with(&query) {
                continue;
            }
            if shown >= 12 {
                break;
            }
            shown += 1;
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": [
                    button(
                        &format!("insertcmd:{name}"),
                        &full,
                        false,
                        true,
                        true,
                        description
                    ),
                    muted_text(description)
                ]
            }));
        }
        if shown == 0 && !acp_has_matches {
            children.push(muted_text(match locale {
                UiLocale::En => "No matching commands",
                UiLocale::Zh => "没有匹配的命令",
            }));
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

