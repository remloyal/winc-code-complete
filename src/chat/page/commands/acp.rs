use super::*;

impl NamedCommand for crate::acp::AcpCommand {
    fn command_name(&self) -> &str {
        &self.name
    }
}

type AcpCommandGroup<'a> = CommandGroup<'a, crate::acp::AcpCommand>;
pub(in crate::chat::page) fn acp_command_detail(
    command: &crate::acp::AcpCommand,
    locale: UiLocale,
) -> String {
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

pub(in crate::chat::page) fn acp_argument_choice_row(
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
        UiLocale::En if group.command.is_some() => {
            format!("main command + {sub_count} subcommands · open next level")
        }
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

pub(super) fn acp_commands_scroll(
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

pub(super) fn acp_palette_children(
    children: &mut Vec<Value>,
    draft: &str,
    ctx: &PaletteContext<'_, '_>,
) {
    let session = ctx.session;
    let locale = ctx.locale;
    let acp_commands = ctx.acp_commands;
    let acp_names = ctx.acp_names;
    let builtins = ctx.builtins;
    let prompt_commands = ctx.prompt_commands;
    let query_lower = draft.to_ascii_lowercase();
    let query = query_lower.as_str();
    let raw_query = query.strip_prefix('/').unwrap_or("");
    let acp_roots = command_tree(acp_commands);
    let acp_has_matches = match resolve_palette_view(&acp_roots, raw_query) {
        PaletteView::SingleCommand(command) => {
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
        PaletteView::Level {
            nodes,
            prefix,
            filter,
            command,
        } => {
            let lower_filter = filter.as_deref().map(str::to_ascii_lowercase);
            let matched = nodes
                .iter()
                .filter(|node| {
                    lower_filter
                        .as_ref()
                        .is_none_or(|filter| node.segment.to_ascii_lowercase().starts_with(filter))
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
                    if let Some(choice_row) = acp_argument_choice_row(command, draft, locale) {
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
        if !full.starts_with(query) {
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
    for (full, prompt) in prompt_commands {
        if !full.to_ascii_lowercase().starts_with(query) {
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
    for (name, description) in builtins {
        let full = format!("/{name}");
        if !full.starts_with(query) {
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
