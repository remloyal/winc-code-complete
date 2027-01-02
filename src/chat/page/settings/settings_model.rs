use super::*;

use crate::chat::panel_settings::{value_index, PROVIDER_VALUES};

use super::super::models::build_model_picker_popup;
use super::settings_labels::*;

pub(super) fn build_model_tab(opts: &ChatViewOptions, draft: &SettingsDraft, locale: UiLocale) -> Vec<Value> {
    let mut model = Vec::new();
    let active_label = match locale {
        UiLocale::En => "Active",
        UiLocale::Zh => "当前",
    };
    let use_label = match locale {
        UiLocale::En => "Use",
        UiLocale::Zh => "设为当前",
    };
    let use_tip = match locale {
        UiLocale::En => "Use this provider and its chat model for Chat, Agent and FIM",
        UiLocale::Zh => "Chat、Agent 与 FIM 使用此服务及其对话模型",
    };
    let delete_label = match locale {
        UiLocale::En => "Delete",
        UiLocale::Zh => "删除",
    };
    let add_profile_label = match locale {
        UiLocale::En => "Add provider",
        UiLocale::Zh => "添加模型服务",
    };
    let add_model_label = match locale {
        UiLocale::En => "Add model",
        UiLocale::Zh => "添加模型",
    };
    let fetch_models_label = match locale {
        UiLocale::En => "Fetch available models",
        UiLocale::Zh => "获取可用模型",
    };
    let models_label = match locale {
        UiLocale::En => "Models",
        UiLocale::Zh => "模型",
    };
    let chat_model_label = match locale {
        UiLocale::En => "Chat model",
        UiLocale::Zh => "对话模型",
    };
    let completion_model_label = match locale {
        UiLocale::En => "Completion model (FIM)",
        UiLocale::Zh => "补全模型（FIM）",
    };
    let same_as_chat = match locale {
        UiLocale::En => "Same as chat model",
        UiLocale::Zh => "跟随对话模型",
    };
    let model_id_placeholder = match locale {
        UiLocale::En => "model id (e.g. group/deepseek-flash)",
        UiLocale::Zh => "模型 ID（如 group/deepseek-flash）",
    };
    let model_name_placeholder = match locale {
        UiLocale::En => "Display name (optional)",
        UiLocale::Zh => "显示名称（可选）",
    };
    let context_placeholder = match locale {
        UiLocale::En => "Context window (tokens, 0=auto)",
        UiLocale::Zh => "上下文窗口（Token，0=自动）",
    };
    let max_output_placeholder = match locale {
        UiLocale::En => "Max output tokens (0=default)",
        UiLocale::Zh => "最大输出 Token（0=默认）",
    };
    let input_type_label = match locale {
        UiLocale::En => "Input types",
        UiLocale::Zh => "输入类型",
    };
    let text_label = match locale {
        UiLocale::En => "Text",
        UiLocale::Zh => "文本",
    };
    let image_label = match locale {
        UiLocale::En => "Image",
        UiLocale::Zh => "图片",
    };
    let reasoning_label = match locale {
        UiLocale::En => "Reasoning levels",
        UiLocale::Zh => "推理等级",
    };
    let reasoning_tip = match locale {
        UiLocale::En => "Enable reasoning and configure selectable effort tiers",
        UiLocale::Zh => "开启并配置可选的推理档位",
    };
    let tier_placeholder = match locale {
        UiLocale::En => "Tier",
        UiLocale::Zh => "档位",
    };
    let api_value_placeholder = match locale {
        UiLocale::En => "API value",
        UiLocale::Zh => "API 参数值",
    };
    let add_level_label = match locale {
        UiLocale::En => "+ Add level",
        UiLocale::Zh => "+ 添加档位",
    };
    let params_placeholder = match locale {
        UiLocale::En => "Supported parameters (e.g. tools, reasoning)",
        UiLocale::Zh => "支持的参数（如 tools, reasoning）",
    };
    let api_key_hint = match locale {
        UiLocale::En => {
            "API key: set in Winc → Settings → Plugins → Winc Complete (credential store)."
        }
        UiLocale::Zh => "API Key：在 Winc → 设置 → 插件 → Winc Complete 的凭据库中填写。",
    };

    for (p_index, profile) in draft.profiles.iter().enumerate() {
        let active = profile.id == draft.active_profile;
        let mut card = Vec::new();
        let mut header = vec![text_input(
            &format!("prof:{p_index}:name"),
            &profile.name,
            match locale {
                UiLocale::En => "Service name",
                UiLocale::Zh => "服务名称",
            },
        )];
        if active {
            header.push(json!({
                "type": "text",
                "spans": [{ "text": active_label, "bold": true }]
            }));
        } else {
            header.push(button(
                &format!("prof_activate:{p_index}"),
                use_label,
                false,
                true,
                true,
                use_tip,
            ));
        }
        if draft.profiles.len() > 1 {
            header.push(button(
                &format!("prof_del:{p_index}"),
                delete_label,
                false,
                true,
                true,
                delete_label,
            ));
        }
        card.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": header
        }));
        card.push(field_group(
            match locale {
                UiLocale::En => "Provider type",
                UiLocale::Zh => "服务类型",
            },
            select_control(
                &format!("prof:{p_index}:provider"),
                provider_labels(locale),
                value_index(PROVIDER_VALUES, &profile.provider),
                false,
                match locale {
                    UiLocale::En => "Provider protocol used by this service",
                    UiLocale::Zh => "该服务使用的提供方协议",
                },
            ),
            None,
        ));
        let base_placeholder = match profile.provider.as_str() {
            "ollama" => "http://localhost:11434",
            "custom" => "http://localhost:8080/v1",
            "anthropic" => "https://api.anthropic.com",
            "codestral" => "https://api.codestral.com",
            _ => "https://api.deepseek.com",
        };
        card.push(field_group(
            match locale {
                UiLocale::En => "API base URL",
                UiLocale::Zh => "API 地址（Base URL）",
            },
            text_input(
                &format!("prof:{p_index}:base_url"),
                &profile.base_url,
                base_placeholder,
            ),
            None,
        ));

        let model_ids: Vec<String> = profile
            .models
            .iter()
            .map(|model| {
                if !model.id.trim().is_empty() {
                    model.id.trim().to_owned()
                } else if !model.display_name.trim().is_empty() {
                    model.display_name.trim().to_owned()
                } else {
                    match locale {
                        UiLocale::En => "(unnamed)".to_owned(),
                        UiLocale::Zh => "（未命名）".to_owned(),
                    }
                }
            })
            .collect();
        if model_ids.is_empty() {
            card.push(muted_text(match locale {
                UiLocale::En => "No models yet — add one or fetch available models.",
                UiLocale::Zh => "尚无模型——请添加模型或点击“获取可用模型”。",
            }));
        } else {
            let mut chat_selected = profile
                .models
                .iter()
                .position(|model| model.id.trim() == profile.chat_model.trim())
                .unwrap_or(0);
            if profile.chat_model.trim().is_empty() {
                chat_selected = 0;
            }
            card.push(field_group(
                chat_model_label,
                select_control(
                    &format!("prof:{p_index}:chat"),
                    model_ids.clone(),
                    chat_selected,
                    false,
                    chat_model_label,
                ),
                None,
            ));
            let mut completion_options = vec![same_as_chat.to_owned()];
            completion_options.extend(model_ids.iter().cloned());
            let completion_selected = if profile.completion_model.trim().is_empty() {
                0
            } else {
                profile
                    .models
                    .iter()
                    .position(|model| model.id.trim() == profile.completion_model.trim())
                    .map(|idx| idx + 1)
                    .unwrap_or(0)
            };
            card.push(field_group(
                completion_model_label,
                select_control(
                    &format!("prof:{p_index}:completion"),
                    completion_options,
                    completion_selected,
                    false,
                    completion_model_label,
                ),
                None,
            ));
        }

        if !profile.models.is_empty() {
            card.push(muted_text(models_label));
        }
        for (m_index, model) in profile.models.iter().enumerate() {
            let row_children = vec![
                text_input(
                    &format!("model:{p_index}:{m_index}:id"),
                    &model.id,
                    model_id_placeholder,
                ),
                text_input(
                    &format!("model:{p_index}:{m_index}:name"),
                    &model.display_name,
                    model_name_placeholder,
                ),
                button(
                    &format!("model_del:{p_index}:{m_index}"),
                    delete_label,
                    false,
                    true,
                    true,
                    delete_label,
                ),
            ];
            let mut model_children = vec![
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": row_children
                }),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        text_input(
                            &format!("model:{p_index}:{m_index}:ctx"),
                            &model.context_window.to_string(),
                            context_placeholder,
                        ),
                        text_input(
                            &format!("model:{p_index}:{m_index}:max"),
                            &model.max_output_tokens.to_string(),
                            max_output_placeholder,
                        )
                    ]
                }),
                muted_text(input_type_label),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        {
                            "type": "checkbox",
                            "id": format!("model:{p_index}:{m_index}:text"),
                            "label": text_label,
                            "value": model.input_text,
                            "tooltip": text_label
                        },
                        {
                            "type": "checkbox",
                            "id": format!("model:{p_index}:{m_index}:image"),
                            "label": image_label,
                            "value": model.input_image,
                            "tooltip": image_label
                        }
                    ]
                }),
                json!({
                    "type": "checkbox",
                    "id": format!("model:{p_index}:{m_index}:reasoning_on"),
                    "label": reasoning_label,
                    "value": model.reasoning,
                    "toggle": true,
                    "tooltip": reasoning_tip
                }),
            ];
            if model.reasoning {
                let tier_options =
                    crate::chat::panel_settings::reasoning_tier_options(&model.reasoning_levels);
                for (level_index, level) in model.reasoning_levels.iter().enumerate() {
                    let selected = tier_options
                        .iter()
                        .position(|option| option.eq_ignore_ascii_case(level.tier.trim()))
                        .unwrap_or(0);
                    model_children.push(json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": [
                            select_control(
                                &format!("model:{p_index}:{m_index}:level:{level_index}"),
                                tier_options.clone(),
                                selected,
                                false,
                                tier_placeholder,
                            ),
                            text_input(
                                &format!("model:{p_index}:{m_index}:api:{level_index}"),
                                &level.api_value,
                                api_value_placeholder,
                            ),
                            icon_button(
                                &format!("reasoning_del:{p_index}:{m_index}:{level_index}"),
                                "winc:delete",
                                "",
                                false,
                                true,
                                true,
                                delete_label,
                            )
                        ]
                    }));
                }
                model_children.push(button(
                    &format!("reasoning_add:{p_index}:{m_index}"),
                    add_level_label,
                    false,
                    true,
                    true,
                    add_level_label,
                ));
            }
            model_children.push(text_input(
                &format!("model:{p_index}:{m_index}:params"),
                &crate::chat::panel_settings::format_tag_list(&model.supported_parameters),
                params_placeholder,
            ));
            card.push(json!({
                "type": "box",
                "style": "card",
                "gap": 4,
                "children": model_children
            }));
        }
        if let Some(picker) = opts
            .model_picker
            .filter(|picker| picker.profile_id == profile.id)
        {
            card.push(build_model_picker_popup(picker, locale));
        }
        card.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button(
                    &format!("fetch_models:{p_index}"),
                    fetch_models_label,
                    false,
                    true,
                    true,
                    fetch_models_label,
                ),
                button(
                    &format!("model_add:{p_index}"),
                    add_model_label,
                    false,
                    true,
                    true,
                    add_model_label,
                )
            ]
        }));
        card.push(muted_text(api_key_hint));
        model.push(json!({
            "type": "box",
            "style": "card",
            "gap": 6,
            "children": card
        }));
    }
    model.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [button(
            "prof_add",
            add_profile_label,
            false,
            true,
            true,
            add_profile_label,
        )]
    }));
    let caching_tip = match locale {
        UiLocale::En => {
            "Adds Anthropic cache_control breakpoints on the system prompt and last message so repeated prefixes are cached. Turn on for Anthropic Claude; other providers handle caching automatically."
        }
        UiLocale::Zh => {
            "在系统提示词与最后一条消息上添加 Anthropic cache_control 缓存断点，使重复前缀命中缓存。适用于 Anthropic Claude；其他提供方自动管理缓存。"
        }
    };
    model.push(field_group(
        match locale {
            UiLocale::En => "Prompt caching (Anthropic)",
            UiLocale::Zh => "提示词缓存（Anthropic）",
        },
        button(
            "prompt_caching_toggle",
            match (draft.prompt_caching, locale) {
                (true, UiLocale::En) => "Enabled",
                (false, UiLocale::En) => "Disabled",
                (true, UiLocale::Zh) => "已启用",
                (false, UiLocale::Zh) => "已禁用",
            },
            draft.prompt_caching,
            !draft.prompt_caching,
            false,
            caching_tip,
        ),
        Some(caching_tip),
    ));
    let cache_key_placeholder = match locale {
        UiLocale::En => "OpenAI-compatible prompt_cache_key (optional)",
        UiLocale::Zh => "OpenAI 兼容 prompt_cache_key（可选）",
    };
    let cache_key_hint = match locale {
        UiLocale::En => {
            "Optional opt-in prompt_cache_key sent to DeepSeek and Custom (OpenAI-compatible) providers so cached prefixes stay stable. Leave empty to omit the field."
        }
        UiLocale::Zh => {
            "可选的 prompt_cache_key，发送给 DeepSeek 与自定义（OpenAI 兼容）提供方以稳定复用缓存前缀；留空则不发送。"
        }
    };
    model.push(field_group(
        match locale {
            UiLocale::En => "Prompt cache key",
            UiLocale::Zh => "提示词缓存键",
        },
        text_input(
            "set_prompt_cache_key",
            &draft.prompt_cache_key,
            cache_key_placeholder,
        ),
        Some(cache_key_hint),
    ));
    let retention_options: Vec<String> = match locale {
        UiLocale::En => vec!["Provider default", "In-memory", "24h"],
        UiLocale::Zh => vec!["提供方默认", "内存", "24 小时"],
    }
    .into_iter()
    .map(str::to_owned)
    .collect();
    let retention_tip = match locale {
        UiLocale::En => {
            "Prompt cache retention sent as prompt_cache_retention when the provider supports it (OpenAI-compatible). Provider default omits the field."
        }
        UiLocale::Zh => {
            "受支持时作为 prompt_cache_retention 发送的提示词缓存保留策略；选择“提供方默认”时不下发该字段。"
        }
    };
    let retention_hint = match locale {
        UiLocale::En => "Only sent when supported/configured, e.g. OpenAI prompt_cache_retention.",
        UiLocale::Zh => "仅在提供方支持时发送，例如 OpenAI 的 prompt_cache_retention。",
    };
    model.push(field_group(
        match locale {
            UiLocale::En => "Prompt cache retention",
            UiLocale::Zh => "提示词缓存保留",
        },
        select_control(
            "set_prompt_cache_retention",
            retention_options,
            value_index(&["", "in_memory", "24h"], &draft.prompt_cache_retention),
            false,
            retention_tip,
        ),
        Some(retention_hint),
    ));
    model.push(field_group(
        match locale {
            UiLocale::En => "Config file (configFile)",
            UiLocale::Zh => "配置文件（configFile）",
        },
        text_input(
            "set_config_file",
            &draft.config_file,
            ".winc-complete/config.json",
        ),
        Some(match locale {
            UiLocale::En => "Optional Continue-style models/roles JSON config.",
            UiLocale::Zh => "可选的 Continue 风格 models/roles JSON 配置。",
        }),
    ));

    let test_label = match locale {
        UiLocale::En => "Test connection",
        UiLocale::Zh => "测试连接",
    };
    let testing = matches!(opts.connection_test, Some(ConnectionTest::Pending));
    let mut test_button = button(
        "test_connection",
        test_label,
        false,
        false,
        false,
        match locale {
            UiLocale::En => {
                "Send a minimal chat request using the values above (including unsaved edits)"
            }
            UiLocale::Zh => "使用上方当前填写的配置（含未保存修改）发送一次最小请求测试连通性",
        },
    );
    test_button["disabled"] = json!(testing);
    let mut test_children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [test_button]
    })];
    match opts.connection_test {
        Some(ConnectionTest::Pending) => test_children.push(muted_text(match locale {
            UiLocale::En => "Testing connection…",
            UiLocale::Zh => "正在测试连接…",
        })),
        Some(ConnectionTest::Success(detail)) => {
            let text = match locale {
                UiLocale::En => format!("Connection OK: {detail}"),
                UiLocale::Zh => format!("连接成功：{detail}"),
            };
            test_children.push(json!({
                "type": "text",
                "tone": "success",
                "text": text
            }));
        }
        Some(ConnectionTest::Error(err)) => {
            let text = match locale {
                UiLocale::En => format!("Connection failed: {err}"),
                UiLocale::Zh => format!("连接失败：{err}"),
            };
            test_children.push(error_text(&text));
        }
        None => {}
    }
    model.push(json!({ "type": "box", "gap": 4, "children": test_children }));

    let key_status = match (opts.api_key_present, locale) {
        (true, UiLocale::En) => "API key for the current provider: configured",
        (false, UiLocale::En) => "API key for the current provider: missing",
        (true, UiLocale::Zh) => "当前提供方 API Key：已配置",
        (false, UiLocale::Zh) => "当前提供方 API Key：未配置",
    };
    let key_label = match locale {
        UiLocale::En => "How to set API keys",
        UiLocale::Zh => "如何设置 API Key",
    };
    model.push(json!({
        "type": "box",
        "gap": 4,
        "children": [
            muted_text(key_status),
            button("api_key_help", key_label, false, true, true, key_label)
        ]
    }));
    model
}
