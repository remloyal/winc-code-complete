use super::*;

use super::commands::{acp_argument_choice_row, acp_command_detail};

/// Action selected from the top-right `+` menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewMenuAction {
    NewChat,
    UseRigAgent,
    ChooseAcpAgent,
    NewAcpChat,
    RefreshAcpSessions,
    SearchAcpSessions,
    LoadAcpSession { id: String, cwd: String, load: bool },
    CloseAcpSession,
    DeleteAcpSession,
    ForkAcpSession,
    Authenticate,
    LoadMoreAcpSessions,
    AcpStatus,
    AcpLogout,
    AcpConfigureProvider,
    AcpDisableProvider,
    AcpSessionOptions,
    AcpToggleArchivedSessions,
    AcpArchiveSession,
}

fn acp_session_display_title(session: &AcpSessionView, locale: UiLocale) -> String {
    let base = session
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(session.id.as_str());
    if session.archived {
        format!(
            "{base}{}",
            match locale {
                UiLocale::En => " (archived)",
                UiLocale::Zh => "（已归档）",
            }
        )
    } else {
        base.to_owned()
    }
}

/// One rendered entry of the top-right `+` menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMenuItem {
    pub action: NewMenuAction,
    pub label: String,
    pub group: Option<String>,
    pub note: Option<String>,
}

/// Builds the entries of the top-right `+` menu. The handler in the host rebuilds the same list
/// from current state and indexes into it by the `winc/change` option index.
pub fn new_menu_items(acp: Option<&AcpMenuView>, locale: UiLocale) -> Vec<NewMenuItem> {
    let new_chat = match locale {
        UiLocale::En => "New chat",
        UiLocale::Zh => "新建聊天",
    };
    let mut items = vec![NewMenuItem {
        action: NewMenuAction::NewChat,
        label: new_chat.to_owned(),
        group: None,
        note: None,
    }];
    let agent_group = match locale {
        UiLocale::En => "Agent backend",
        UiLocale::Zh => "Agent 后端",
    };
    let current_note = match locale {
        UiLocale::En => "current",
        UiLocale::Zh => "当前",
    };
    let default_agent_label = match locale {
        UiLocale::En => "Default Agent (rig-agent)",
        UiLocale::Zh => "默认 Agent（rig-agent）",
    };
    items.push(NewMenuItem {
        action: NewMenuAction::UseRigAgent,
        label: default_agent_label.to_owned(),
        group: Some(agent_group.to_owned()),
        note: (acp.is_some() && !acp.is_some_and(|view| view.enabled))
            .then(|| current_note.to_owned()),
    });
    items.push(NewMenuItem {
        action: NewMenuAction::ChooseAcpAgent,
        label: match locale {
            UiLocale::En => "Choose ACP agent…".to_owned(),
            UiLocale::Zh => "选择 ACP Agent…".to_owned(),
        },
        group: Some(agent_group.to_owned()),
        note: None,
    });
    let Some(view) = acp.filter(|view| view.enabled) else {
        return items;
    };
    let acp_group = match locale {
        UiLocale::En => "ACP",
        UiLocale::Zh => "ACP",
    };
    let sessions_group = match locale {
        UiLocale::En => "ACP sessions",
        UiLocale::Zh => "ACP 会话",
    };
    let new_acp = match locale {
        UiLocale::En => "New ACP conversation",
        UiLocale::Zh => "新建 ACP 对话",
    };
    items.push(NewMenuItem {
        action: NewMenuAction::NewAcpChat,
        label: new_acp.to_owned(),
        group: Some(acp_group.to_owned()),
        note: None,
    });
    if view.can_list {
        let refresh = match locale {
            UiLocale::En => "Refresh ACP sessions",
            UiLocale::Zh => "刷新 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::RefreshAcpSessions,
            label: refresh.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.can_list && view.can_archive {
        let label = if view.showing_archived {
            match locale {
                UiLocale::En => "Hide archived ACP sessions",
                UiLocale::Zh => "隐藏已归档 ACP 会话",
            }
        } else {
            match locale {
                UiLocale::En => "Show archived ACP sessions",
                UiLocale::Zh => "显示已归档 ACP 会话",
            }
        };
        items.push(NewMenuItem {
            action: NewMenuAction::AcpToggleArchivedSessions,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: view.showing_archived.then(|| current_note.to_owned()),
        });
    }
    if view.can_load || view.can_resume {
        if !view.sessions.is_empty() {
            let search = match locale {
                UiLocale::En => "Search ACP sessions…",
                UiLocale::Zh => "搜索 ACP 会话…",
            };
            items.push(NewMenuItem {
                action: NewMenuAction::SearchAcpSessions,
                label: search.to_owned(),
                group: Some(sessions_group.to_owned()),
                note: None,
            });
        }
        for session in view.sessions.iter().take(20) {
            let title = acp_session_display_title(session, locale);
            let note = session
                .updated
                .as_deref()
                .filter(|updated| !updated.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    let cwd = session.cwd.trim();
                    (!cwd.is_empty()).then(|| cwd.to_owned())
                });
            items.push(NewMenuItem {
                action: NewMenuAction::LoadAcpSession {
                    id: session.id.clone(),
                    cwd: session.cwd.clone(),
                    load: view.can_load && !view.can_resume,
                },
                label: title,
                group: Some(sessions_group.to_owned()),
                note,
            });
        }
        if view
            .sessions_next
            .as_deref()
            .is_some_and(|cursor| !cursor.trim().is_empty())
        {
            let label = match locale {
                UiLocale::En => "Load more ACP sessions",
                UiLocale::Zh => "加载更多 ACP 会话",
            };
            items.push(NewMenuItem {
                action: NewMenuAction::LoadMoreAcpSessions,
                label: label.to_owned(),
                group: Some(sessions_group.to_owned()),
                note: None,
            });
        }
    }
    if view.session_id.is_some() && view.can_close {
        let label = match locale {
            UiLocale::En => "Close current ACP session",
            UiLocale::Zh => "关闭当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::CloseAcpSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.session_id.is_some() && view.can_delete {
        let label = match locale {
            UiLocale::En => "Delete current ACP session",
            UiLocale::Zh => "删除当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::DeleteAcpSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.session_id.is_some() && view.can_fork {
        let label = match locale {
            UiLocale::En => "Fork current ACP session",
            UiLocale::Zh => "派生当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::ForkAcpSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.session_id.is_some() && view.can_archive {
        let label = match locale {
            UiLocale::En => "Archive current ACP session",
            UiLocale::Zh => "归档当前 ACP 会话",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::AcpArchiveSession,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if !view.auth_methods.is_empty() {
        let label = match locale {
            UiLocale::En => "Sign in to ACP agent…",
            UiLocale::Zh => "ACP 登录认证…",
        };
        items.push(NewMenuItem {
            action: NewMenuAction::Authenticate,
            label: label.to_owned(),
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.can_options {
        items.push(NewMenuItem {
            action: NewMenuAction::AcpSessionOptions,
            label: match locale {
                UiLocale::En => "ACP session options…".to_owned(),
                UiLocale::Zh => "ACP 会话选项…".to_owned(),
            },
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.can_auth_status || view.can_quota || view.can_providers {
        items.push(NewMenuItem {
            action: NewMenuAction::AcpStatus,
            label: match locale {
                UiLocale::En => "ACP status…".to_owned(),
                UiLocale::Zh => "ACP 状态…".to_owned(),
            },
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.can_logout {
        items.push(NewMenuItem {
            action: NewMenuAction::AcpLogout,
            label: match locale {
                UiLocale::En => "Sign out of ACP agent".to_owned(),
                UiLocale::Zh => "退出 ACP 登录".to_owned(),
            },
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    if view.can_providers {
        items.push(NewMenuItem {
            action: NewMenuAction::AcpConfigureProvider,
            label: match locale {
                UiLocale::En => "Configure ACP provider…".to_owned(),
                UiLocale::Zh => "配置 ACP Provider…".to_owned(),
            },
            group: Some(acp_group.to_owned()),
            note: None,
        });
        items.push(NewMenuItem {
            action: NewMenuAction::AcpDisableProvider,
            label: match locale {
                UiLocale::En => "Disable ACP provider…".to_owned(),
                UiLocale::Zh => "禁用 ACP Provider…".to_owned(),
            },
            group: Some(acp_group.to_owned()),
            note: None,
        });
    }
    items
}


/// Localized label for an ACP config option value, keeping the setting name recognizable
/// (e.g. `Model: …`, `思考：high`) instead of showing only a bare value name.
pub(super) fn acp_option_label(option: &crate::acp::ConfigOption, raw: &str, locale: UiLocale) -> String {
    let raw = raw.trim();
    if raw.is_empty() {
        return option.name.clone();
    }
    let id = option.id.to_ascii_lowercase();
    let category = option
        .category
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let name = option.name.trim().to_ascii_lowercase();
    let is_thought = category == "thought_level"
        || category == "thought"
        || id == "thought_level"
        || id == "thinking"
        || name == "thinking"
        || name == "thought level";
    if is_thought {
        let suffix = raw
            .split_once(':')
            .or_else(|| raw.split_once('：'))
            .and_then(|(left, right)| {
                let left = left.trim().to_ascii_lowercase();
                ((!name.is_empty() && left == name)
                    || left == "thinking"
                    || left == "thought"
                    || left == "thought level")
                    .then(|| right.trim())
            })
            .unwrap_or(raw);
        return match locale {
            UiLocale::En => format!("Thinking: {suffix}"),
            UiLocale::Zh => format!("思考：{suffix}"),
        };
    }
    let is_model = category == "model" || id == "model";
    if is_model {
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("model:") || lower.starts_with("model：") || raw.starts_with("模型：")
        {
            return raw.to_owned();
        }
        return match locale {
            UiLocale::En => format!("Model: {raw}"),
            UiLocale::Zh => format!("模型：{raw}"),
        };
    }
    if !name.is_empty() && !raw.to_ascii_lowercase().starts_with(&name) {
        return match locale {
            UiLocale::En => format!("{}: {raw}", option.name.trim()),
            UiLocale::Zh => format!("{}：{raw}", option.name.trim()),
        };
    }
    raw.to_owned()
}

/// True when the ACP session modes and a select config option describe the same choices
/// (for example pi-acp exposes thinking levels as both `modes` and `thought_level`).
pub(super) fn acp_modes_duplicate_config(
    modes: &crate::acp::SessionModes,
    configs: &[&crate::acp::ConfigOption],
) -> bool {
    let ids: Vec<&str> = modes
        .available_modes
        .iter()
        .map(|mode| mode.id.as_str())
        .collect();
    if ids.is_empty() {
        return false;
    }
    configs.iter().any(|option| {
        matches!(option.kind, crate::acp::ConfigOptionKind::Select)
            && option.options.len() == ids.len()
            && ids
                .iter()
                .all(|id| option.options.iter().any(|value| value.value == *id))
            && option.current_value == modes.current_mode_id
    })
}


/// Display name for one ACP preset, shared by the `+` menu and settings select.
pub fn acp_agent_label(preset: &str, locale: UiLocale) -> String {
    let normalized = crate::config::normalize_acp_agent_preset(preset);
    let name = match normalized.as_str() {
        "claude" => "Claude Code",
        "codex" => "Codex",
        "gemini" => "Gemini CLI",
        "copilot" => "GitHub Copilot",
        "cursor" => "Cursor",
        "opencode" => "OpenCode",
        "pi" => "pi",
        "cline" => "Cline",
        "qwen" => "Qwen Code",
        "kimi" => "Kimi Code",
        "goose" => "goose",
        "amp" => "Amp",
        "auggie" => "Auggie CLI",
        "kilo" => "Kilo",
        "antigravity" => "Google Antigravity",
        "mi" => "mi",
        "custom" => match locale {
            UiLocale::En => "Custom ACP",
            UiLocale::Zh => "自定义 ACP",
        },
        other if !other.is_empty() => other,
        _ => "ACP agent",
    };
    name.to_owned()
}


fn active_acp_command<'a>(
    draft: &str,
    commands: &'a [crate::acp::AcpCommand],
) -> Option<&'a crate::acp::AcpCommand> {
    let trimmed = draft.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    let name = trimmed
        .split_whitespace()
        .next()
        .and_then(|token| token.strip_prefix('/'))?;
    if name.is_empty() {
        return None;
    }
    commands
        .iter()
        .find(|command| command.name.eq_ignore_ascii_case(name))
}

/// Context bar shown while an ACP command that accepts arguments is in the composer.
pub fn acp_command_bar(session: &ChatSession, locale: UiLocale) -> Value {
    let empty = json!({
        "type": "box",
        "id": "acp_command_bar",
        "children": []
    });
    let draft = session.draft.trim_start();
    // Keep the bar hidden while the command token is still being chosen in the slash palette;
    // it appears once the command is inserted (with a trailing space) or arguments are typed.
    if !draft.starts_with('/') || !draft.contains(char::is_whitespace) {
        return empty;
    }
    let view = acp_view();
    let Some(command) = view
        .as_ref()
        .and_then(|view| active_acp_command(&session.draft, &view.commands))
    else {
        return empty;
    };
    let Some(hint) = &command.input_hint else {
        return empty;
    };
    let hint = if hint.trim().is_empty() {
        match locale {
            UiLocale::En => "arguments",
            UiLocale::Zh => "参数",
        }
    } else {
        hint.trim()
    };
    let detail = acp_command_detail(command, locale);
    let title = match locale {
        UiLocale::En => format!("/{} · {detail} · Input: {hint}", command.name),
        UiLocale::Zh => format!("/{} · {detail} · 输入：{hint}", command.name),
    };
    let cancel = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let mut rows = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            muted_text(&title),
            button("acp_cmd_cancel", cancel, false, true, true, cancel)
        ]
    })];
    if let Some(choice_row) = acp_argument_choice_row(command, &session.draft, locale) {
        rows.push(choice_row);
    }
    json!({
        "type": "box",
        "id": "acp_command_bar",
        "style": "surface",
        "gap": 4,
        "children": rows
    })
}

/// Filtered rows of the ACP session picker; refreshed through `winc/update` while typing.
pub fn acp_session_list_node(
    menu: &AcpMenuView,
    picker: &AcpSessionPickerState,
    locale: UiLocale,
) -> Value {
    let query = picker.query.trim().to_lowercase();
    let filtered: Vec<(usize, &AcpSessionView)> = menu
        .sessions
        .iter()
        .enumerate()
        .filter(|(_, session)| {
            if query.is_empty() {
                return true;
            }
            let title = session.title.as_deref().unwrap_or("");
            title.to_lowercase().contains(&query)
                || session.id.to_lowercase().contains(&query)
                || session.cwd.to_lowercase().contains(&query)
                || session
                    .updated
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&query)
        })
        .collect();
    let total = menu.sessions.len();
    let mut summary = match locale {
        UiLocale::En => format!("{total} sessions · Showing {}", filtered.len()),
        UiLocale::Zh => format!("共 {total} 个会话 · 显示 {} 个", filtered.len()),
    };
    let query_text = picker.query.trim();
    if !query_text.is_empty() {
        summary.push_str(&match locale {
            UiLocale::En => format!(" for \"{query_text}\""),
            UiLocale::Zh => format!("（搜索“{query_text}”）"),
        });
    }
    let mut children = vec![muted_text(&summary)];
    if filtered.is_empty() {
        let message = if query_text.is_empty() {
            match locale {
                UiLocale::En => "No ACP sessions loaded yet. Refresh to fetch sessions.".to_owned(),
                UiLocale::Zh => "尚未加载 ACP 会话，请点击刷新获取会话列表。".to_owned(),
            }
        } else {
            match locale {
                UiLocale::En => format!("No ACP sessions match \"{query_text}\"."),
                UiLocale::Zh => format!("没有匹配“{query_text}”的 ACP 会话。"),
            }
        };
        children.push(muted_text(&message));
    } else {
        for (index, session) in filtered {
            let title = acp_session_display_title(session, locale);
            let note = session
                .updated
                .as_deref()
                .map(str::trim)
                .filter(|updated| !updated.is_empty())
                .or_else(|| {
                    let cwd = session.cwd.trim();
                    (!cwd.is_empty()).then_some(cwd)
                })
                .unwrap_or("");
            let tooltip = if note.is_empty() {
                format!("{title} ({})", session.id)
            } else {
                format!("{title} ({}) — {note}", session.id)
            };
            let mut row = vec![button(
                &format!("acp_session_pick:{index}"),
                &truncate_label(&title, 80),
                false,
                true,
                true,
                &tooltip,
            )];
            if !note.is_empty() {
                row.push(muted_text(&truncate_label(note, 60)));
            }
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": row
            }));
        }
    }
    json!({
        "type": "box",
        "id": ACP_SESSION_LIST_ID,
        "gap": 2,
        "children": children
    })
}

/// Searchable card above the composer for loading/resuming an ACP `session/list` entry.
pub(super) fn acp_session_popup_node(
    menu: &AcpMenuView,
    picker: &AcpSessionPickerState,
    locale: UiLocale,
) -> Value {
    let title = match locale {
        UiLocale::En => "Open ACP session",
        UiLocale::Zh => "打开 ACP 会话",
    };
    let intro = match locale {
        UiLocale::En => "Search sessions reported by the ACP agent, then load or resume one.",
        UiLocale::Zh => "搜索 ACP Agent 返回的会话，然后加载或恢复。",
    };
    let search_placeholder = match locale {
        UiLocale::En => "Search sessions",
        UiLocale::Zh => "搜索会话",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let mut footer = Vec::new();
    if menu.can_list {
        let refresh = match locale {
            UiLocale::En => "Refresh",
            UiLocale::Zh => "刷新",
        };
        footer.push(button(
            "acp_session_refresh",
            refresh,
            false,
            true,
            true,
            refresh,
        ));
    }
    if menu
        .sessions_next
        .as_deref()
        .is_some_and(|cursor| !cursor.trim().is_empty())
    {
        let more = match locale {
            UiLocale::En => "Load more",
            UiLocale::Zh => "加载更多",
        };
        footer.push(button(
            "acp_session_more",
            more,
            false,
            true,
            true,
            more,
        ));
    }
    let mut children = vec![
        bold_text(title),
        muted_text(intro),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "input",
                    "id": ACP_SESSION_SEARCH_ID,
                    "value": picker.query,
                    "placeholder": search_placeholder
                },
                button("acp_session_cancel", cancel_label, false, true, false, cancel_label)
            ]
        }),
        json!({
            "type": "box",
            "id": "acp_session_list_scroll",
            "maxHeight": 280,
            "gap": 2,
            "children": [acp_session_list_node(menu, picker, locale)]
        }),
    ];
    if !footer.is_empty() {
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": footer
        }));
    }
    json!({
        "type": "box",
        "id": "acp_session_popup",
        "style": "card",
        "gap": 4,
        "children": children
    })
}

/// Filtered rows of the ACP option picker; refreshed through `winc/update` while typing.
pub fn acp_option_list_node(picker: &AcpOptionPickerState, locale: UiLocale) -> Value {
    let filtered = picker.filtered();
    let total = picker.option.options.len();
    let query = picker.query.trim();
    let mut summary = match locale {
        UiLocale::En => format!("{total} options · Showing {}", filtered.len()),
        UiLocale::Zh => format!("共 {total} 个选项 · 显示 {} 个", filtered.len()),
    };
    if !query.is_empty() {
        summary.push_str(&match locale {
            UiLocale::En => format!(" for \"{query}\""),
            UiLocale::Zh => format!("（搜索“{query}”）"),
        });
    }
    let mut children = vec![muted_text(&summary)];
    if filtered.is_empty() {
        children.push(muted_text(&match locale {
            UiLocale::En => format!("No options match \"{query}\"."),
            UiLocale::Zh => format!("没有匹配“{query}”的选项。"),
        }));
    } else {
        for (index, value) in filtered {
            let label = acp_option_label(&picker.option, &value.name, locale);
            let selected = value.value == picker.option.current_value;
            let tooltip = if value.description.trim().is_empty() {
                format!("{} ({})", value.name.trim(), value.value.trim())
            } else {
                format!(
                    "{} ({}) — {}",
                    value.name.trim(),
                    value.value.trim(),
                    value.description.trim()
                )
            };
            let mut row = vec![button(
                &format!("acp_option_pick:{index}"),
                &label,
                selected,
                !selected,
                true,
                &tooltip,
            )];
            if value.value != value.name && !value.value.trim().is_empty() {
                row.push(muted_text(&truncate_label(value.value.trim(), 60)));
            }
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 6,
                "children": row
            }));
        }
    }
    json!({
        "type": "box",
        "id": ACP_OPTION_LIST_ID,
        "gap": 2,
        "children": children
    })
}

/// Searchable card shown above the composer for an ACP select option with many choices.
pub(super) fn acp_option_popup_node(picker: &AcpOptionPickerState, locale: UiLocale) -> Value {
    let name = if picker.option.name.trim().is_empty() {
        picker.option.id.trim()
    } else {
        picker.option.name.trim()
    };
    let title = match locale {
        UiLocale::En => format!("Select {name}"),
        UiLocale::Zh => format!("选择{name}"),
    };
    let intro = if !picker.option.description.trim().is_empty() {
        picker.option.description.trim().to_owned()
    } else {
        match locale {
            UiLocale::En => {
                "Choose a value; it is sent to the ACP agent via session/set_config_option."
                    .to_owned()
            }
            UiLocale::Zh => {
                "选择一个值，会通过 session/set_config_option 发送给 ACP Agent。".to_owned()
            }
        }
    };
    let search_placeholder = match locale {
        UiLocale::En => "Search options",
        UiLocale::Zh => "搜索选项",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let children = vec![
        bold_text(&title),
        muted_text(&intro),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                {
                    "type": "input",
                    "id": ACP_OPTION_SEARCH_ID,
                    "value": picker.query,
                    "placeholder": search_placeholder
                },
                button("acp_option_cancel", cancel_label, false, true, false, cancel_label)
            ]
        }),
        json!({
            "type": "box",
            "id": "acp_option_list_scroll",
            "maxHeight": 280,
            "gap": 2,
            "children": [acp_option_list_node(picker, locale)]
        }),
    ];
    json!({
        "type": "box",
        "id": "acp_option_popup",
        "style": "card",
        "gap": 4,
        "children": children
    })
}

/// Follow-up messages queued while an ACP turn is running.
pub fn acp_queue_card(queue: &[AcpQueuedMessage], streaming: bool, locale: UiLocale) -> Value {
    let empty = json!({
        "type": "box",
        "id": "acp_queue_card",
        "children": []
    });
    if queue.is_empty() {
        return empty;
    }
    let mut rows = vec![muted_text(&match locale {
        UiLocale::En => format!("Queued messages ({})", queue.len()),
        UiLocale::Zh => format!("排队消息（{}）", queue.len()),
    })];
    for item in queue {
        let status = if item.paused {
            match locale {
                UiLocale::En => "Not sent",
                UiLocale::Zh => "未发送",
            }
        } else {
            match locale {
                UiLocale::En => "Queued",
                UiLocale::Zh => "排队中",
            }
        };
        let text = if !item.text.trim().is_empty() {
            clip_chars(item.text.trim(), 120)
        } else {
            let mut parts = Vec::new();
            if !item.images.is_empty() {
                parts.push(match locale {
                    UiLocale::En => format!("{} image(s)", item.images.len()),
                    UiLocale::Zh => format!("{} 张图片", item.images.len()),
                });
            }
            if !item.context.is_empty() {
                parts.push(match locale {
                    UiLocale::En => format!("{} context item(s)", item.context.len()),
                    UiLocale::Zh => format!("{} 个上下文", item.context.len()),
                });
            }
            if parts.is_empty() {
                match locale {
                    UiLocale::En => "(empty)".to_owned(),
                    UiLocale::Zh => "（空）".to_owned(),
                }
            } else {
                parts.join(", ")
            }
        };
        let mut buttons = Vec::new();
        if item.paused || !streaming {
            let label = match locale {
                UiLocale::En => "Send now",
                UiLocale::Zh => "立即发送",
            };
            buttons.push(button(
                &format!("acp_queue_send:{}", item.id),
                label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Send this queued message now",
                    UiLocale::Zh => "立即发送这条排队消息",
                },
            ));
        } else {
            let label = match locale {
                UiLocale::En => "Stop and send",
                UiLocale::Zh => "停止并发送",
            };
            buttons.push(button(
                &format!("acp_queue_stop_send:{}", item.id),
                label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Stop the current reply and send this message",
                    UiLocale::Zh => "停止当前回复并发送这条消息",
                },
            ));
        }
        let remove = match locale {
            UiLocale::En => "Remove",
            UiLocale::Zh => "移除",
        };
        buttons.push(button(
            &format!("acp_queue_remove:{}", item.id),
            remove,
            false,
            true,
            true,
            remove,
        ));
        rows.push(json!({
            "type": "box",
            "gap": 2,
            "children": [
                muted_text(&format!("{status} · {text}")),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": buttons
                })
            ]
        }));
    }
    json!({
        "type": "box",
        "id": "acp_queue_card",
        "style": "surface",
        "gap": 4,
        "children": rows
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_menu_prefers_resume_over_load() {
        let mut view = AcpMenuView {
            enabled: true,
            can_load: true,
            can_resume: true,
            sessions: vec![AcpSessionView {
                id: "s1".into(),
                title: Some("One".into()),
                updated: None,
                cwd: "/w".into(),
                archived: false,
            }],
            auth_methods: vec![super::super::AcpAuthMethodView {
                id: "oauth".into(),
                name: "OAuth".into(),
                description: String::new(),
            }],
            ..Default::default()
        };
        let items = new_menu_items(Some(&view), UiLocale::En);
        assert!(items.iter().any(|item| item.action == NewMenuAction::Authenticate));
        assert!(items.iter().any(|item| {
            matches!(
                &item.action,
                NewMenuAction::LoadAcpSession { load, .. } if !*load
            )
        }));

        view.can_resume = false;
        let items = new_menu_items(Some(&view), UiLocale::En);
        assert!(items.iter().any(|item| {
            matches!(
                &item.action,
                NewMenuAction::LoadAcpSession { load, .. } if *load
            )
        }));

        view.can_load = false;
        let items = new_menu_items(Some(&view), UiLocale::En);
        assert!(!items
            .iter()
            .any(|item| matches!(&item.action, NewMenuAction::LoadAcpSession { .. })));
    }
}
