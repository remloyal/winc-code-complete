use super::*;

use crate::chat::cost;
use crate::chat::panel_settings::{value_index, APPROVAL_VALUES};

use super::acp::{acp_modes_duplicate_config, acp_option_label, acp_option_popup_node, acp_session_popup_node};
use super::images::image_preview_node;
use super::settings::settings_labels::approval_labels;

fn mode_menu_node(
    current: crate::chat::WorkMode,
    acp_backend: bool,
    locale: UiLocale,
) -> Value {
    use crate::chat::WorkMode;
    let modes = [
        (
            WorkMode::Chat,
            "Chat",
            "Plain conversation without tools",
            "纯对话，不调用工具",
        ),
        (
            WorkMode::Agent,
            "Agent",
            "Can read/edit files, run commands and use MCP (with approvals)",
            "可读写文件、运行命令、使用 MCP（需审批）",
        ),
        (
            WorkMode::Plan,
            "Plan",
            "Read-only exploration and a plan for approval before editing",
            "只读探索并提交计划，批准后再执行",
        ),
        (
            WorkMode::Goal,
            "Goal",
            "Goal-driven agent workflow that continues autonomously",
            "围绕目标推进的自动续跑 Agent 模式",
        ),
    ];
    let mut buttons = Vec::new();
    for (mode, label, tip_en, tip_zh) in modes {
        if acp_backend && matches!(mode, WorkMode::Plan | WorkMode::Goal) {
            continue;
        }
        let tip = match locale {
            UiLocale::En => tip_en,
            UiLocale::Zh => tip_zh,
        };
        let is_current = mode == current;
        buttons.push(button(
            &format!("mode_set:{}", mode.as_str()),
            label,
            is_current,
            !is_current,
            true,
            tip,
        ));
    }
    json!({
        "type": "box",
        "id": "mode_menu",
        "style": "card",
        "gap": 4,
        "children": [
            muted_text(match locale {
                UiLocale::En => "Work mode",
                UiLocale::Zh => "工作模式",
            }),
            json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": buttons
            })
        ]
    })
}

pub(super) fn build_bottom(session: &ChatSession, opts: &ChatViewOptions) -> Value {
    let locale = opts.locale;
    let mut children = Vec::new();
    let acp = if opts.work_mode.is_agent() { acp_view() } else { None };
    let mut acp_controls = Vec::new();

    if !session.attached.is_empty() || !session.attached_images.is_empty() {
        let mut chips = Vec::new();
        for (i, item) in session.attached.iter().enumerate() {
            chips.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": truncate_label(&item.label, 60) },
                    button(&format!("rmctx:{i}"), "×", false, true, true, match locale {
                        UiLocale::En => "Remove",
                        UiLocale::Zh => "移除",
                    })
                ]
            }));
        }
        for (i, image) in session.attached_images.iter().enumerate() {
            let label = if image.name.is_empty() {
                image.path.as_str()
            } else {
                image.name.as_str()
            };
            let mut chip_children = Vec::new();
            if image_previews() {
                chip_children.push(image_preview_node(image, Some(48), locale));
            }
            chip_children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    { "type": "text", "mono": true, "muted": true, "text": truncate_label(&format!("🖼 {label}"), 60) },
                    button(&format!("rmimg:{i}"), "×", false, true, true, match locale {
                        UiLocale::En => "Remove image",
                        UiLocale::Zh => "移除图片",
                    })
                ]
            }));
            chips.push(json!({
                "type": "box",
                "gap": 2,
                "children": chip_children
            }));
        }
        children.push(json!({ "type": "box", "gap": 2, "children": chips }));
    }

    if let Some(view) = &acp {
        let mut configs = view
            .config_options
            .iter()
            .filter(|option| {
                matches!(option.kind, crate::acp::ConfigOptionKind::Boolean)
                    || !option.options.is_empty()
            })
            .collect::<Vec<_>>();
        configs.sort_by_key(|option| match option.category.as_deref() {
            Some("model") => 0,
            Some("thought_level") => 1,
            Some("mode") => 2,
            _ => 3,
        });
        let duplicate_modes = view
            .modes
            .as_ref()
            .is_some_and(|modes| acp_modes_duplicate_config(modes, &configs));
        let mut controls: Vec<(u8, Value)> = Vec::new();
        if let Some(modes) = &view.modes {
            if !modes.available_modes.is_empty() && !duplicate_modes {
                let labels = modes
                    .available_modes
                    .iter()
                    .map(|mode| match locale {
                        UiLocale::En => format!("Mode: {}", mode.name),
                        UiLocale::Zh => format!("模式：{}", mode.name),
                    })
                    .collect::<Vec<_>>();
                let selected = modes
                    .available_modes
                    .iter()
                    .position(|mode| mode.id == modes.current_mode_id)
                    .unwrap_or(0);
                let mut select = select_control(
                    "acp_mode",
                    labels,
                    selected,
                    true,
                    match locale {
                        UiLocale::En => "ACP session mode",
                        UiLocale::Zh => "ACP 会话模式",
                    },
                );
                select["disabled"] = json!(session.streaming);
                controls.push((2, select));
            }
        }
        for option in configs.into_iter().take(4) {
            let sort_key = match option.category.as_deref() {
                Some("model") => 0,
                Some("thought_level") => 1,
                Some("mode") => 2,
                _ => 3,
            };
            let tooltip = if option.description.trim().is_empty() {
                option.name.clone()
            } else {
                option.description.clone()
            };
            if matches!(option.kind, crate::acp::ConfigOptionKind::Boolean) {
                let mut checkbox = json!({
                    "type": "checkbox",
                    "id": format!("acp_config:{}", option.id),
                    "label": option.name,
                    "value": option.boolean_value,
                    "tooltip": tooltip
                });
                checkbox["disabled"] = json!(session.streaming);
                controls.push((sort_key, checkbox));
                continue;
            }
            let labels = option
                .options
                .iter()
                .map(|item| acp_option_label(option, &item.name, locale))
                .collect::<Vec<_>>();
            let selected = option
                .options
                .iter()
                .position(|item| item.value == option.current_value)
                .unwrap_or(0);
            if option.options.len() > 12 {
                let current = option
                    .options
                    .get(selected)
                    .map(|item| item.name.as_str())
                    .unwrap_or(option.current_value.as_str());
                let picker_tip = match locale {
                    UiLocale::En => format!("{tooltip} ({} options)", option.options.len()),
                    UiLocale::Zh => format!("{tooltip}（{} 个选项）", option.options.len()),
                };
                let mut trigger = button(
                    &format!("acp_config_pick:{}", option.id),
                    &acp_option_label(option, current, locale),
                    false,
                    true,
                    true,
                    &picker_tip,
                );
                trigger["disabled"] = json!(session.streaming);
                controls.push((sort_key, trigger));
                continue;
            }
            let mut select = select_control(
                &format!("acp_config:{}", option.id),
                labels,
                selected,
                true,
                &tooltip,
            );
            select["disabled"] = json!(session.streaming);
            controls.push((sort_key, select));
        }
        controls.sort_by_key(|(sort_key, _)| *sort_key);
        controls.truncate(4);
        acp_controls = controls.into_iter().map(|(_, control)| control).collect();
    }
    if let Some(usage) = opts.acp_menu.and_then(|menu| menu.usage.as_ref()) {
        let mut parts = Vec::new();
        if usage.size > 0 {
            let percent = ((usage.used as u128 * 100 + (usage.size as u128) / 2)
                / usage.size as u128)
                .min(100);
            parts.push(match locale {
                UiLocale::En => format!(
                    "ACP usage: {} / {} tokens ({}%)",
                    usage.used, usage.size, percent
                ),
                UiLocale::Zh => format!(
                    "ACP 用量：{} / {} Token（{}%）",
                    usage.used, usage.size, percent
                ),
            });
        }
        if let Some(cost) = &usage.cost {
            if !cost.trim().is_empty() {
                parts.push(match locale {
                    UiLocale::En => format!("ACP cost: {cost}"),
                    UiLocale::Zh => format!("ACP 费用：{cost}"),
                });
            }
        }
        if !parts.is_empty() {
            children.push(muted_text(&parts.join(" · ")));
        }
    }

    children.push(slash_panel_node(session, locale));
    children.push(mention_panel_node(session, opts.workspace_root, locale));
    children.push(acp_command_bar(session, locale));
    if let Some(picker) = opts
        .acp_option_picker
        .filter(|_| !session.streaming)
    {
        children.push(acp_option_popup_node(picker, locale));
    }
    if let (Some(picker), Some(menu)) = (
        opts.acp_session_picker.filter(|_| !session.streaming),
        opts.acp_menu.filter(|menu| menu.enabled),
    ) {
        children.push(acp_session_popup_node(menu, picker, locale));
    }
    children.push(acp_queue_card(
        opts.acp_queue,
        session.streaming,
        locale,
    ));
    children.push(delegation_card(opts.delegated_acp, locale));
    children.push(agent_subagents::agent_subagent_card(
        opts.agent_subagent_tasks,
        locale,
    ));
    children.push(route_suggest_card(opts.pending_route, locale));

    children.push(input_node(session, locale));

    let mut actions = vec![
        icon_button(
            "attach",
            "winc:add",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Attach current editor selection (or file) as context",
                UiLocale::Zh => "将当前编辑器选区（无选区时为文件内容）作为上下文",
            },
        ),
        icon_button(
            "attach_open",
            "winc:file-code",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Attach all currently open editor files as context",
                UiLocale::Zh => "将当前打开的所有编辑器文件作为上下文",
            },
        ),
        icon_button(
            "attach_image",
            "winc:preview",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Attach an image (png/jpg/gif/webp) for the model",
                UiLocale::Zh => "附加图片（png/jpg/gif/webp）发送给模型",
            },
        ),
        icon_button(
            "open_terminal",
            "winc:terminal",
            "",
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Open a Winc terminal and include its output with @terminal",
                UiLocale::Zh => "打开 Winc 终端，其输出可通过 @terminal 引用",
            },
        ),
    ];
    let mode_name = match opts.work_mode {
        crate::chat::WorkMode::Chat => "Chat",
        crate::chat::WorkMode::Agent => "Agent",
        crate::chat::WorkMode::Plan => "Plan",
        crate::chat::WorkMode::Goal => "Goal",
    };
    let mode_label = match locale {
        UiLocale::En => format!("Mode: {mode_name}"),
        UiLocale::Zh => format!("模式：{mode_name}"),
    };
    let mode_tip = match locale {
        UiLocale::En => "Choose work mode: Chat, Agent, Plan or Goal · Chat: plain conversation without tools · Agent: can read/edit files, run commands and use MCP (with approvals) · Plan: read-only exploration and a plan for approval before editing · Goal: goal-driven agent workflow",
        UiLocale::Zh => "选择工作模式：Chat、Agent、Plan 或 Goal · Chat：纯对话，不调用工具 · Agent：可读写文件、运行命令、使用 MCP（需审批） · Plan：只读探索并提交计划，批准后再执行 · Goal：围绕目标推进的 Agent 模式",
    };
    let is_agent_mode = opts.work_mode.is_agent();
    let mut mode_button = button(
        "mode",
        &mode_label,
        false,
        true,
        true,
        mode_tip,
    );
    mode_button["disabled"] = json!(session.streaming || opts.pending_plan_review.is_some());
    actions.push(mode_button);
    let mut secondary_actions = Vec::new();
    let has_acp_controls = !acp_controls.is_empty();
    secondary_actions.append(&mut acp_controls);
    if !has_acp_controls {
        if !opts.quick_models.is_empty() {
            let mut options: Vec<Value> = opts
                .quick_models
                .iter()
                .map(|choice| {
                    json!({
                        "label": choice.label,
                        "group": choice.profile_name,
                        "note": choice.model_id
                    })
                })
                .collect();
            options.push(json!({
                "label": match locale {
                    UiLocale::En => "Manage models…",
                    UiLocale::Zh => "管理模型…",
                }
            }));
            let mut quick_select = json!({
                "type": "select",
                "id": "quick_model",
                "kind": "dropdown",
                "options": options,
                "value": opts.quick_model_index.min(opts.quick_models.len() - 1),
                "compact": true,
                "opens": "up",
                "tooltip": match locale {
                    UiLocale::En => "Quick switch model / manage models",
                    UiLocale::Zh => "快速切换模型 / 管理模型",
                }
            });
            quick_select["disabled"] = json!(session.streaming);
            secondary_actions.push(quick_select);
        }
        if !opts.reasoning_levels.is_empty() {
            let default_label = match locale {
                UiLocale::En => "Reasoning: default".to_owned(),
                UiLocale::Zh => "推理：默认".to_owned(),
            };
            let mut labels = vec![default_label];
            for level in opts.reasoning_levels {
                let tier = level.tier.trim();
                let tier = if tier.is_empty() {
                    level.api_value.trim()
                } else {
                    tier
                };
                let tier = if tier.is_empty() { "?" } else { tier };
                labels.push(match locale {
                    UiLocale::En => format!("Reasoning: {tier}"),
                    UiLocale::Zh => format!("推理：{tier}"),
                });
            }
            let selected = opts
                .reasoning_effort
                .and_then(|effort| {
                    opts.reasoning_levels
                        .iter()
                        .position(|level| level.api_value == effort)
                })
                .map(|index| index + 1)
                .unwrap_or(0);
            let mut reasoning_select = select_control(
                "reasoning_effort",
                labels,
                selected,
                true,
                match locale {
                    UiLocale::En => {
                        "Reasoning effort sent to the model API (default omits reasoning_effort)"
                    }
                    UiLocale::Zh => "发送给模型 API 的推理等级（默认不传 reasoning_effort）",
                },
            );
            reasoning_select["disabled"] = json!(session.streaming);
            secondary_actions.push(reasoning_select);
        }
    }
    if let Some(policy) = opts.approval_policy {
        let mut policy_select = select_control(
            "bar_policy",
            approval_labels(locale),
            value_index(APPROVAL_VALUES, policy),
            true,
            match locale {
                UiLocale::En => "Approval policy",
                UiLocale::Zh => "审批策略",
            },
        );
        policy_select["disabled"] = json!(session.streaming);
        secondary_actions.push(policy_select);
    }
    let has_user_turn = session
        .current()
        .messages
        .iter()
        .any(|m| m.role == "user");
    let last_is_plain_assistant = session
        .current()
        .messages
        .last()
        .is_some_and(|m| m.role == "assistant" && m.tool_calls.is_empty());
    let can_retry = !session.streaming
        && has_user_turn
        && (session.last_error.is_some() || last_is_plain_assistant);
    if can_retry {
        actions.push(button(
            "retry",
            match locale {
                UiLocale::En => "Regenerate",
                UiLocale::Zh => "重新生成",
            },
            false,
            true,
            true,
            match locale {
                UiLocale::En => "Regenerate the last reply",
                UiLocale::Zh => "重新生成上一条回复",
            },
        ));
    }
    actions.push(json!({ "type": "box", "grow": true, "children": [] }));
    if session.streaming {
        if is_agent_mode && acp.is_some() {
            actions.push(button(
                "send",
                match locale {
                    UiLocale::En => "Send",
                    UiLocale::Zh => "发送",
                },
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Queue follow-up message",
                    UiLocale::Zh => "排队发送后续消息",
                },
            ));
        }
        actions.push(button(
            "stop",
            match locale {
                UiLocale::En => "Stop",
                UiLocale::Zh => "停止",
            },
            true,
            false,
            true,
            match locale {
                UiLocale::En => "Stop generating",
                UiLocale::Zh => "停止生成",
            },
        ));
    } else {
        actions.push(button(
            "send",
            match locale {
                UiLocale::En => "Send",
                UiLocale::Zh => "发送",
            },
            true,
            false,
            true,
            match locale {
                UiLocale::En => "Send message",
                UiLocale::Zh => "发送消息",
            },
        ));
    }
    if opts.mode_menu_open && !session.streaming {
        children.push(mode_menu_node(opts.work_mode, opts.acp_backend, locale));
    }
    if !secondary_actions.is_empty() {
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": secondary_actions
        }));
    }
    children.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": actions
    }));

    if let Some(err) = &session.last_error {
        children.push(error_text(err));
    }
    if let Some(notice) = &session.notice {
        children.push(notice_text(notice));
    }
    if session.usage.prompt_tokens + session.usage.completion_tokens > 0 {
        let current = session.current();
        let model = opts
            .model_label
            .split_once('/')
            .map(|(_, m)| m)
            .unwrap_or(opts.model_label);
        let conversation_cost: f64 = current
            .messages
            .iter()
            .filter_map(|message| {
                let usage = message.usage.as_ref()?;
                let model = message.model.as_deref().unwrap_or(model);
                let price = cost::price_for(model, opts.pricing_overrides)?;
                Some(cost::estimate_cost_usd(&price, usage))
            })
            .sum();
        let mut label = match locale {
            UiLocale::En => format!(
                "Tokens: {} in / {} out",
                session.usage.prompt_tokens, session.usage.completion_tokens
            ),
            UiLocale::Zh => format!(
                "Token：输入 {} / 输出 {}",
                session.usage.prompt_tokens, session.usage.completion_tokens
            ),
        };
        if conversation_cost > 0.0 {
            label.push_str(&match locale {
                UiLocale::En => {
                    format!(" · est. cost {}", cost::format_cost_usd(conversation_cost))
                }
                UiLocale::Zh => format!(" · 估算费用 {}", cost::format_cost_usd(conversation_cost)),
            });
        }
        children.push(muted_text(&label));
    }
    let used_tokens = session
        .current()
        .messages
        .iter()
        .rev()
        .find_map(|message| message.usage.as_ref())
        .map(|usage| usage.prompt_tokens + usage.completion_tokens)
        .filter(|used| *used > 0)
        .unwrap_or_else(|| {
            session
                .current()
                .messages
                .iter()
                .map(|message| cost::estimate_tokens_text(&message.content))
                .sum()
        });
    if used_tokens > 0 {
        let current_model = opts
            .model_label
            .split_once('/')
            .map(|(_, m)| m)
            .unwrap_or(opts.model_label);
        let status = cost::context_usage(current_model, opts.context_window_override, used_tokens);
        children.push(muted_text(&cost::format_context_hint(
            &status,
            locale == UiLocale::Zh,
        )));
    }

    let mut bottom = json!({ "type": "box", "id": "composer_box", "gap": 4, "children": children });
    if image_previews() {
        bottom["drop"] = json!(true);
    }
    bottom
}

/// Composer input node. It also declares the keys Winc forwards while the slash palette shows
/// actionable entries, so Up/Down/Tab/Enter/Escape can drive selection without sending.
pub fn input_node(session: &ChatSession, locale: UiLocale) -> Value {
    let acp = acp_view();
    let acp_command_count = acp.as_ref().map(|view| view.commands.len()).unwrap_or(0);
    let placeholder = if session.streaming && acp.is_some() {
        match locale {
            UiLocale::En => {
                "Queue a follow-up… (Enter to queue, Shift+Enter newline)".to_owned()
            }
            UiLocale::Zh => "输入后续消息…（Enter 排队，Shift+Enter 换行）".to_owned(),
        }
    } else if acp_command_count > 0 {
        match locale {
            UiLocale::En => format!(
                "Describe what to build… (Enter to send, Shift+Enter newline; type / for {acp_command_count} ACP commands)"
            ),
            UiLocale::Zh => format!(
                "描述要构建的内容…（Enter 发送，Shift+Enter 换行；输入 / 查看 {acp_command_count} 个 ACP 命令）"
            ),
        }
    } else {
        match locale {
            UiLocale::En => {
                "Describe what to build… (Enter to send, Shift+Enter newline; / for commands, @ for context)"
                    .to_owned()
            }
            UiLocale::Zh => {
                "描述要构建的内容…（Enter 发送，Shift+Enter 换行；/ 查看命令，@ 添加上下文）"
                    .to_owned()
            }
        }
    };
    let mut input_node = json!({
        "type": "input",
        "id": INPUT_ID,
        "multiline": true,
        "minLines": 5,
        "submit": "enter",
        "placeholder": placeholder,
        "value": session.draft
    });
    if image_previews() {
        input_node["images"] = json!(true);
    }
    if super::commands::slash_keys_active(session, locale) {
        input_node["keys"] = json!(["up", "down", "tab", "enter", "escape"]);
    }
    input_node
}

