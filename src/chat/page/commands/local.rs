use super::*;

pub(super) fn builtin_command_descriptions(locale: UiLocale) -> Vec<(&'static str, &'static str)> {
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
            (
                "plan",
                "Enter plan mode (read-only planning); /plan off exits",
            ),
            (
                "goal",
                "Set, inspect, pause, resume or clear the persistent goal",
            ),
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
            ("plan", "进入 Plan 模式（只读规划）；/plan off 退出"),
            ("goal", "设置、查看、暂停、继续或清除持久目标"),
            ("clear", "清空当前对话"),
            ("help", "显示可用命令与引用语法"),
        ],
    }
}

/// One local (built-in or custom) slash command shown in the non-ACP palette.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalSlashItem {
    name: String,
    description: String,
    hint: Option<String>,
    is_custom: bool,
}

impl NamedCommand for LocalSlashItem {
    fn command_name(&self) -> &str {
        &self.name
    }
}

pub(super) fn local_command_hint(name: &str) -> Option<String> {
    crate::chat::commands::local_builtin_argument_hint(name)
        .map(str::to_owned)
        .or_else(|| crate::chat::commands::custom_command_argument_hint(name))
}

fn local_command_detail(item: &LocalSlashItem, locale: UiLocale) -> String {
    let base = if item.description.trim().is_empty() {
        match (item.is_custom, locale) {
            (true, UiLocale::En) => "Custom command",
            (true, UiLocale::Zh) => "自定义命令",
            (false, UiLocale::En) => "Command",
            (false, UiLocale::Zh) => "命令",
        }
    } else {
        item.description.trim()
    };
    let mut detail = clip_chars(base, ACP_COMMAND_DESCRIPTION_MAX_CHARS);
    if let Some(hint) = item
        .hint
        .as_deref()
        .map(str::trim)
        .filter(|hint| !hint.is_empty())
    {
        detail.push_str(&match locale {
            UiLocale::En => format!(" · args: {hint}"),
            UiLocale::Zh => format!(" · 参数：{hint}"),
        });
    }
    clip_chars(&detail, ACP_COMMAND_DETAIL_MAX_CHARS)
}

fn local_command_row(item: &LocalSlashItem, locale: UiLocale) -> Value {
    let detail = local_command_detail(item, locale);
    let tooltip = clip_chars(
        &format!("/{} — {detail}", item.name),
        ACP_COMMAND_TOOLTIP_MAX_CHARS,
    );
    json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            button(
                &format!("insertcmd:{}", item.name),
                &format!("/{}", item.name),
                false,
                true,
                true,
                &tooltip
            ),
            muted_text(&detail)
        ]
    })
}

fn local_group_row(group: &CommandGroup<'_, LocalSlashItem>, locale: UiLocale) -> Value {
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
    let action_id = format!("slash_group:{}", group.prefix);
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

fn local_palette_rows(nodes: &[&CommandGroup<'_, LocalSlashItem>], locale: UiLocale) -> Vec<Value> {
    let mut rows = Vec::new();
    for node in nodes {
        if !node.children.is_empty() {
            rows.push(local_group_row(node, locale));
        } else if let Some(item) = node.command {
            rows.push(local_command_row(item, locale));
        }
    }
    rows
}

fn local_palette_scroll(rows: Vec<Value>, max_height: u32) -> Value {
    json!({
        "type": "box",
        "id": "slash_panel_local",
        "maxHeight": max_height,
        "gap": 2,
        "children": rows
    })
}

/// Argument hint bar for local commands with `argument-hint` (custom) or built-in hints.
/// Shown after `/cmd ` is inserted; options and workspace path candidates render clickable
/// `slash_arg:` buttons for the current argument.
pub(super) fn local_argument_bar(draft: &str, locale: UiLocale) -> Option<Value> {
    let name = draft.split_whitespace().next()?.strip_prefix('/')?;
    if name.is_empty() {
        return None;
    }
    if acp_view().is_some_and(|view| {
        view.commands
            .iter()
            .any(|command| command.name.eq_ignore_ascii_case(name))
    }) {
        return None;
    }
    let root = crate::chat::commands::cached_workspace_root();
    let args = crate::chat::commands::local_command_arguments(name, root.as_deref());
    let hint = local_command_hint(name).or_else(|| {
        (!args.is_empty()).then(|| crate::chat::commands::arguments_hint_text(&args))
    })?;
    let hint = hint.trim();
    let hint_display = if hint.is_empty() {
        match locale {
            UiLocale::En => "arguments",
            UiLocale::Zh => "参数",
        }
    } else {
        hint
    };
    let title = match locale {
        UiLocale::En => format!("/{name} · Input: {hint_display}"),
        UiLocale::Zh => format!("/{name} · 输入：{hint_display}"),
    };
    let close_tip = match locale {
        UiLocale::En => "Hide argument hints",
        UiLocale::Zh => "隐藏参数提示",
    };
    let mut rows = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            muted_text(&clip_chars(&title, 240)),
            button("slash_arg_dismiss", "×", false, true, true, close_tip)
        ]
    })];
    if let Some(state) =
        crate::chat::commands::clamped_local_argument_state(draft, name, args.len())
    {
        if let Some(arg) = args.get(state.index) {
            rows.push(muted_text(&format!("args: {}", arg.name)));
            let candidates = crate::chat::commands::local_argument_candidates(
                name,
                state.index,
                &state.token,
                root.as_deref(),
            );
            match arg.kind {
                crate::chat::commands::ArgumentKind::Options => {
                    let mut children = vec![muted_text(match locale {
                        UiLocale::En => "Options:",
                        UiLocale::Zh => "选项：",
                    })];
                    for (index, choice) in candidates.iter().enumerate() {
                        let action_id = format!("slash_arg:{name}:{index}");
                        if action_id.chars().count() > 120 {
                            continue;
                        }
                        let selected = state.token.eq_ignore_ascii_case(choice);
                        children.push(button(
                            &action_id,
                            choice,
                            selected,
                            true,
                            true,
                            &format!("/{name} {choice}"),
                        ));
                    }
                    rows.push(json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": children
                    }));
                }
                crate::chat::commands::ArgumentKind::Path => {
                    if !candidates.is_empty() {
                        let mut children = vec![muted_text(match locale {
                            UiLocale::En => "Files:",
                            UiLocale::Zh => "文件：",
                        })];
                        for (index, path) in candidates.iter().take(12).enumerate() {
                            let action_id = format!("slash_arg:{name}:{index}");
                            if action_id.chars().count() > 120 {
                                continue;
                            }
                            let selected = state.token.eq_ignore_ascii_case(path);
                            children.push(button(
                                &action_id,
                                &clip_chars(path, 60),
                                selected,
                                true,
                                true,
                                &format!("/{name} {path}"),
                            ));
                        }
                        rows.push(json!({
                            "type": "box",
                            "direction": "row",
                            "gap": 4,
                            "children": children
                        }));
                    }
                }
                crate::chat::commands::ArgumentKind::Text => {}
            }
        }
    }
    Some(json!({
        "type": "box",
        "id": "slash_panel",
        "style": "card",
        "gap": 4,
        "children": rows
    }))
}

pub(super) fn local_palette_children(
    children: &mut Vec<Value>,
    session: &ChatSession,
    query: &str,
    raw_query: &str,
    builtins: &[(&'static str, &'static str)],
    prompt_commands: &[(String, &crate::mcp::McpPrompt)],
    locale: UiLocale,
) {
    // Local (non-ACP) mode: group built-ins and custom commands with the same
    // colon-namespace / hyphen-family rules as ACP commands.
    let mut items: Vec<LocalSlashItem> = Vec::new();
    for (name, description) in builtins {
        items.push(LocalSlashItem {
            name: (*name).to_owned(),
            description: (*description).to_owned(),
            hint: local_command_hint(name),
            is_custom: false,
        });
    }
    for (name, description) in &session.custom_command_entries {
        if items
            .iter()
            .any(|item| item.name.eq_ignore_ascii_case(name))
        {
            continue;
        }
        items.push(LocalSlashItem {
            name: name.clone(),
            description: description.clone(),
            hint: local_command_hint(name),
            is_custom: true,
        });
    }
    let local_roots = command_tree(&items);
    let local_has_matches = match resolve_palette_view(&local_roots, raw_query) {
        PaletteView::SingleCommand(item) => {
            children.push(muted_text(&match locale {
                UiLocale::En => "Commands (1)".to_owned(),
                UiLocale::Zh => "命令（1）".to_owned(),
            }));
            let rows = vec![local_command_row(item, locale)];
            children.push(local_palette_scroll(rows, 300));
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
                        UiLocale::En => format!("Commands ({total})"),
                        UiLocale::Zh => format!("命令（{total}）"),
                    }
                } else {
                    match locale {
                        UiLocale::En => format!("Subcommands · /{prefix} ({total})"),
                        UiLocale::Zh => format!("下一级命令 · /{prefix}（{total}）"),
                    }
                };
                children.push(muted_text(&header));
                let mut rows = Vec::new();
                if let Some(item) = command {
                    rows.push(local_command_row(item, locale));
                }
                rows.extend(local_palette_rows(&matched, locale));
                children.push(local_palette_scroll(rows, 300));
            }
            total > 0
        }
    };
    let mut shown = 0usize;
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
    if shown == 0 && !local_has_matches {
        children.push(muted_text(match locale {
            UiLocale::En => "No matching commands",
            UiLocale::Zh => "没有匹配的命令",
        }));
    }
}
