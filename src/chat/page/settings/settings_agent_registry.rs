use super::*;

use super::settings_labels::*;

fn readiness_label(readiness: &str, locale: UiLocale) -> &'static str {
    match (readiness, locale) {
        ("cached", UiLocale::En) => "Cached",
        ("cached", UiLocale::Zh) => "已缓存",
        ("on_path", UiLocale::En) => "OnPath",
        ("on_path", UiLocale::Zh) => "已在 PATH",
        ("downloads", UiLocale::En) => "Needs download",
        ("downloads", UiLocale::Zh) => "需下载",
        ("needs_node", UiLocale::En) => "Needs Node",
        ("needs_node", UiLocale::Zh) => "需要 Node",
        ("unsupported", UiLocale::En) => "Unsupported",
        ("unsupported", UiLocale::Zh) => "不支持",
        (_, UiLocale::En) => "Unsupported",
        (_, UiLocale::Zh) => "不支持",
    }
}

fn source_kind_label(kind: &str, locale: UiLocale) -> &'static str {
    match (kind, locale) {
        ("binary", UiLocale::En) => "Binary",
        ("binary", UiLocale::Zh) => "二进制",
        ("npm", UiLocale::En) => "npm",
        ("npm", UiLocale::Zh) => "npm",
        ("custom", UiLocale::En) => "Custom",
        ("custom", UiLocale::Zh) => "自定义",
        (_, UiLocale::En) => "Unknown",
        (_, UiLocale::Zh) => "未知",
    }
}

fn catalog_entry_name(opts: &ChatViewOptions, id: &str) -> String {
    opts.agent_catalog
        .iter()
        .find(|entry| entry.id == id)
        .map(|entry| entry.name.clone())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| id.to_owned())
}

pub(super) fn build_agent_registry_section(
    opts: &ChatViewOptions,
    draft: &SettingsDraft,
    locale: UiLocale,
) -> Value {
    let mut body = Vec::new();
    let refresh_label = match locale {
        UiLocale::En => "Refresh agents",
        UiLocale::Zh => "刷新 Agent",
    };
    let refresh_tip = match locale {
        UiLocale::En => "Refresh the ACP agent registry from the network cache",
        UiLocale::Zh => "从网络刷新 ACP Agent 注册表并更新缓存",
    };
    let mut refresh = button(
        "acp_agents_refresh",
        refresh_label,
        false,
        true,
        false,
        refresh_tip,
    );
    if opts.agents_loading {
        refresh["disabled"] = json!(true);
    }
    body.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            refresh,
            json!({ "type": "box", "grow": true, "children": [] })
        ]
    }));
    if opts.agents_loading {
        body.push(muted_text(match locale {
            UiLocale::En => "Refreshing agent registry…",
            UiLocale::Zh => "正在刷新 Agent 列表…",
        }));
    }
    if let Some(error) = opts.agents_error {
        body.push(error_text(&clip_chars(error, 1000)));
    }
    if let Some(error) = opts.custom_agents_error {
        body.push(error_text(&clip_chars(error, 1000)));
    }
    if let Some(id) = opts.agents_installing {
        let name = catalog_entry_name(opts, id);
        let progress = opts.agents_install_progress.unwrap_or(match locale {
            UiLocale::En => "Installing…",
            UiLocale::Zh => "正在安装…",
        });
        let line = match locale {
            UiLocale::En => format!("Installing {name}: {progress}"),
            UiLocale::Zh => format!("正在安装 {name}：{progress}"),
        };
        body.push(notice_text(&clip_chars(&line, 500)));
    }

    let current = crate::config::normalize_acp_agent_preset(&draft.acp_agent);
    let use_label = match locale {
        UiLocale::En => "Use",
        UiLocale::Zh => "设为当前",
    };
    let use_tip = match locale {
        UiLocale::En => "Switch to this ACP agent and start a fresh Agent conversation",
        UiLocale::Zh => "切换到此 ACP Agent 并开始新的 Agent 对话",
    };
    let install_label = match locale {
        UiLocale::En => "Install",
        UiLocale::Zh => "安装",
    };
    let update_label = match locale {
        UiLocale::En => "Update",
        UiLocale::Zh => "更新",
    };
    let install_tip = match locale {
        UiLocale::En => "Review the source and command, then confirm installation",
        UiLocale::Zh => "先查看来源和命令，再确认安装",
    };
    let confirm_label = match locale {
        UiLocale::En => "Confirm install",
        UiLocale::Zh => "确认安装",
    };
    let confirm_tip = match locale {
        UiLocale::En => "Download and install this ACP agent",
        UiLocale::Zh => "下载并安装此 ACP Agent",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let edit_label = match locale {
        UiLocale::En => "Edit",
        UiLocale::Zh => "编辑",
    };
    let edit_tip = match locale {
        UiLocale::En => "Edit this custom agent",
        UiLocale::Zh => "编辑此自定义 Agent",
    };
    let delete_label = match locale {
        UiLocale::En => "Delete",
        UiLocale::Zh => "删除",
    };
    let delete_tip = match locale {
        UiLocale::En => "Delete this custom agent",
        UiLocale::Zh => "删除此自定义 Agent",
    };

    if opts.agent_catalog.is_empty() {
        body.push(muted_text(match locale {
            UiLocale::En => {
                "No registry or custom agents available. Refresh the registry or add a custom agent."
            }
            UiLocale::Zh => "没有可用的 Registry 或自定义 Agent。请刷新列表或添加自定义 Agent。",
        }));
    } else {
        for (index, entry) in opts.agent_catalog.iter().enumerate() {
            let is_current = !current.is_empty()
                && (current.eq_ignore_ascii_case(&entry.id)
                    || draft.acp_agent.trim().eq_ignore_ascii_case(&entry.id));
            let is_installing = opts.agents_installing == Some(entry.id.as_str());
            let pending_confirm = opts.agents_install_confirm == Some(entry.id.as_str());
            let mut header = vec![json!({
                "type": "text",
                "spans": [{ "text": clip_chars(&entry.name, 80), "bold": true }]
            })];
            if !entry.version.trim().is_empty() {
                header.push(muted_text(&format!(
                    "v{}",
                    clip_chars(entry.version.trim(), 40)
                )));
            }
            header.push(muted_text(readiness_label(&entry.readiness, locale)));
            if is_current {
                header.push(json!({
                    "type": "text",
                    "spans": [{
                        "text": match locale {
                            UiLocale::En => "current",
                            UiLocale::Zh => "当前",
                        },
                        "bold": true
                    }]
                }));
            }
            header.push(json!({ "type": "box", "grow": true, "children": [] }));
            let mut use_button = button(
                &format!("acp_agent_use:{index}"),
                use_label,
                is_current,
                !is_current,
                true,
                use_tip,
            );
            if is_current || is_installing {
                use_button["disabled"] = json!(true);
            }
            header.push(use_button);
            if entry.custom {
                header.push(button(
                    &format!("acp_custom_edit:{index}"),
                    edit_label,
                    false,
                    true,
                    true,
                    edit_tip,
                ));
                header.push(button(
                    &format!("acp_custom_delete:{index}"),
                    delete_label,
                    false,
                    true,
                    true,
                    delete_tip,
                ));
            } else {
                let label = if matches!(entry.readiness.as_str(), "cached" | "on_path") {
                    update_label
                } else {
                    install_label
                };
                let mut install = button(
                    &format!("acp_agent_install:{index}"),
                    label,
                    false,
                    true,
                    true,
                    install_tip,
                );
                if is_installing || opts.agents_loading {
                    install["disabled"] = json!(true);
                }
                header.push(install);
            }
            let mut row = vec![json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": header
            })];
            let mut source_bits = vec![source_kind_label(&entry.source_kind, locale).to_owned()];
            if !entry.source_detail.trim().is_empty() {
                source_bits.push(clip_chars(entry.source_detail.trim(), 120));
            }
            row.push(muted_text(&source_bits.join(" · ")));
            if !entry.description.trim().is_empty() {
                row.push(muted_text(&clip_chars(entry.description.trim(), 160)));
            }
            if pending_confirm {
                let source_line = match locale {
                    UiLocale::En => format!("Source: {}", entry.source_detail),
                    UiLocale::Zh => format!("来源：{}", entry.source_detail),
                };
                let command_line = match locale {
                    UiLocale::En => format!("Command: {}", entry.command),
                    UiLocale::Zh => format!("命令：{}", entry.command),
                };
                row.push(json!({
                    "type": "box",
                    "style": "surface",
                    "gap": 2,
                    "children": [
                        muted_text(match locale {
                            UiLocale::En => "Confirm installation",
                            UiLocale::Zh => "确认安装",
                        }),
                        muted_text(&clip_chars(&source_line, 300)),
                        muted_text(&clip_chars(&command_line, 300)),
                        json!({
                            "type": "box",
                            "direction": "row",
                            "gap": 4,
                            "children": [
                                button(
                                    &format!("acp_agent_confirm_install:{index}"),
                                    confirm_label,
                                    true,
                                    false,
                                    true,
                                    confirm_tip,
                                ),
                                button(
                                    "acp_agent_cancel_install",
                                    cancel_label,
                                    false,
                                    true,
                                    true,
                                    cancel_label,
                                )
                            ]
                        })
                    ]
                }));
            }
            body.push(json!({ "type": "box", "gap": 2, "children": row }));
        }
    }

    if let Some(form) = opts.custom_agent_draft {
        let title = match &form.editing_id {
            Some(id) => match locale {
                UiLocale::En => format!("Edit custom agent ({})", clip_chars(id, 60)),
                UiLocale::Zh => format!("编辑自定义 Agent（{}）", clip_chars(id, 60)),
            },
            None => match locale {
                UiLocale::En => "Add custom agent".to_owned(),
                UiLocale::Zh => "添加自定义 Agent".to_owned(),
            },
        };
        let save_label = match locale {
            UiLocale::En => "Save",
            UiLocale::Zh => "保存",
        };
        let save_tip = match locale {
            UiLocale::En => "Save this custom ACP agent",
            UiLocale::Zh => "保存此自定义 ACP Agent",
        };
        let name_group = field_group(
            match locale {
                UiLocale::En => "Name",
                UiLocale::Zh => "名称",
            },
            text_input("acp_custom_name", &form.name, "Demo Agent"),
            None,
        );
        let command_group = field_group(
            match locale {
                UiLocale::En => "Command",
                UiLocale::Zh => "命令",
            },
            text_input("acp_custom_command", &form.command, "path/to/agent"),
            None,
        );
        let args_group = field_group(
            match locale {
                UiLocale::En => "Arguments (one per line)",
                UiLocale::Zh => "参数（每行一个）",
            },
            json!({
                "type": "input",
                "id": "acp_custom_args",
                "value": form.args,
                "placeholder": "--acp",
                "multiline": true
            }),
            None,
        );
        body.push(json!({
            "type": "box",
            "id": "acp_custom_form",
            "style": "surface",
            "gap": 4,
            "children": [
                bold_text(&title),
                name_group,
                command_group,
                args_group,
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        button("acp_custom_save", save_label, true, false, false, save_tip),
                        button(
                            "acp_custom_cancel",
                            cancel_label,
                            false,
                            true,
                            false,
                            cancel_label
                        )
                    ]
                })
            ]
        }));
    } else {
        let add_label = match locale {
            UiLocale::En => "Add custom agent",
            UiLocale::Zh => "添加自定义 Agent",
        };
        let add_tip = match locale {
            UiLocale::En => "Add a custom ACP agent command",
            UiLocale::Zh => "添加自定义 ACP Agent 命令",
        };
        body.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button("acp_custom_new", add_label, false, true, false, add_tip)
            ]
        }));
    }

    field_group(
        match locale {
            UiLocale::En => "ACP agents / Agent registry",
            UiLocale::Zh => "ACP agents / Agent 注册表",
        },
        json!({
            "type": "box",
            "id": "acp_agent_registry",
            "gap": 4,
            "children": body
        }),
        Some(match locale {
            UiLocale::En => {
                "Registry agents install on demand; built-in presets remain available above. The ACP init command also wraps prepared agent launches."
            }
            UiLocale::Zh => {
                "Registry Agent 按需安装；上方内置预设仍可使用。ACP 启动前命令也会包裹已准备的 Agent 启动命令。"
            }
        }),
    )
}
