use super::*;

use crate::chat::panel_settings::{
    value_index, ACP_AGENT_VALUES, APPROVAL_VALUES, BACKEND_VALUES, ENGINE_VALUES,
};
use crate::chat::routing::join_roles;

use super::settings_labels::*;
use super::settings_agent_registry::build_agent_registry_section;

pub(super) fn build_agent_tab(opts: &ChatViewOptions, draft: &SettingsDraft, locale: UiLocale) -> Vec<Value> {
    // 4. Agent & context
    let mut agent = Vec::new();
    agent.push(field_group(
        match locale {
            UiLocale::En => "Agent backend",
            UiLocale::Zh => "Agent 后端",
        },
        select_control(
            "set_backend",
            backend_labels(locale),
            value_index(BACKEND_VALUES, &draft.agent_backend),
            false,
            match locale {
                UiLocale::En => "Built-in tool loop or external ACP agent",
                UiLocale::Zh => "内置工具循环或外部 ACP Agent",
            },
        ),
        None,
    ));
    agent.push(field_group(
        match locale {
            UiLocale::En => "Default agent engine",
            UiLocale::Zh => "默认 Agent 引擎",
        },
        select_control(
            "set_agent_engine",
            engine_labels(locale),
            value_index(ENGINE_VALUES, &draft.agent_engine),
            false,
            match locale {
                UiLocale::En => "rig-agent loop or the original built-in fallback loop (Chat and Built-in Agent)",
                UiLocale::Zh => "rig-agent 循环或原内置回退循环（用于 Chat 与内置 Agent）",
            },
        ),
        None,
    ));
    if draft.agent_backend == "acp" {
        let mut acp_labels = acp_agent_labels(locale);
        let mut acp_selected = value_index(ACP_AGENT_VALUES, &draft.acp_agent);
        let current_agent = draft.acp_agent.trim();
        if !current_agent.is_empty()
            && !ACP_AGENT_VALUES
                .iter()
                .any(|value| value.eq_ignore_ascii_case(current_agent))
        {
            acp_labels.push(match locale {
                UiLocale::En => format!("{} (custom)", clip_chars(current_agent, 60)),
                UiLocale::Zh => format!("{}（自定义）", clip_chars(current_agent, 60)),
            });
            acp_selected = acp_labels.len() - 1;
        }
        agent.push(field_group(
            match locale {
                UiLocale::En => "ACP agent",
                UiLocale::Zh => "ACP Agent",
            },
            select_control(
                "set_acp_agent",
                acp_labels,
                acp_selected,
                false,
                match locale {
                    UiLocale::En => "Preset ACP agent launched with npx",
                    UiLocale::Zh => "通过 npx 启动的 ACP 预设",
                },
            ),
            None,
        ));
        agent.push(field_group(
            match locale {
                UiLocale::En => "ACP command (used when Custom)",
                UiLocale::Zh => "ACP 命令（选择自定义时使用）",
            },
            text_input(
                "set_acp_command",
                &draft.acp_command,
                "npx -y @agentclientprotocol/claude-agent-acp",
            ),
            Some(match locale {
                UiLocale::En => "Required for Custom; presets ignore it.",
                UiLocale::Zh => "自定义时必填；预设会忽略此项。",
            }),
        ));
        agent.push(field_group(
            match locale {
                UiLocale::En => "ACP init command (optional)",
                UiLocale::Zh => "ACP 启动前命令（可选）",
            },
            text_input(
                "set_acp_init_command",
                &draft.acp_init_command,
                "fnm use 26",
            ),
            Some(match locale {
                UiLocale::En => {
                    "Runs in a shell before the agent starts (affects all presets). Supports `{command}`; e.g. `fnm use 26`, `source ~/.nvm/nvm.sh && nvm use 22`, or `set VAR=1`. Use && for multiple commands."
                }
                UiLocale::Zh => {
                    "启动 ACP 前在 Shell 中执行并沿用其环境（对所有预设生效），如 `fnm use 26`、`source ~/.nvm/nvm.sh && nvm use 22`、`set VAR=1`；`{command}` 表示 Agent 命令，多条用 && 连接。"
                }
            }),
        ));
        agent.push(build_acp_routing_section(draft, locale));
    }
    agent.push(build_agent_registry_section(opts, draft, locale));
    agent.push(field_group(
        match locale {
            UiLocale::En => "Approval policy",
            UiLocale::Zh => "审批策略",
        },
        select_control(
            "set_approval",
            approval_labels(locale),
            value_index(APPROVAL_VALUES, &draft.approval_policy),
            false,
            match locale {
                UiLocale::En => "Which agent tools run without approval",
                UiLocale::Zh => "哪些 Agent 工具无需审批即可执行",
            },
        ),
        None,
    ));
    agent.push(field_group(
        match locale {
            UiLocale::En => "Always-allow tools (all conversations)",
            UiLocale::Zh => "始终允许的工具（所有对话）",
        },
        text_input(
            "set_always_allow_tools",
            &draft.always_allow_tools,
            "run_command, fetch_url",
        ),
        Some(match locale {
            UiLocale::En => "Comma-separated tool names that run without approval everywhere (also updated by Always allow).",
            UiLocale::Zh => "以逗号分隔的工具名，在所有对话中无需审批即可运行（点击“总是允许”也会更新）。",
        }),
    ));
    agent.push(json!({
        "type": "checkbox",
        "id": "set_auto_context",
        "label": match locale {
            UiLocale::En => "Auto context (attach selection or current file on send)",
            UiLocale::Zh => "自动上下文（发送时附带选区或当前文件）",
        },
        "value": draft.auto_context,
        "tooltip": match locale {
            UiLocale::En => "Automatically attach the active editor selection or file when sending with no explicit context",
            UiLocale::Zh => "发送消息且未手动附加上下文时，自动附带当前编辑器选区或文件",
        }
    }));
    agent.push(json!({
        "type": "checkbox",
        "id": "set_auto_title",
        "label": match locale {
            UiLocale::En => "Auto-generate conversation titles with the chat model",
            UiLocale::Zh => "使用对话模型自动生成会话标题",
        },
        "value": draft.auto_title,
        "tooltip": match locale {
            UiLocale::En => "After the first assistant reply in a conversation, ask the chat model for a short title (uses a small extra request; manual renames are kept)",
            UiLocale::Zh => "对话首次回复后调用对话模型生成简短标题（会产生一次很小的额外请求；手动重命名不会被覆盖）",
        }
    }));
    agent.push(json!({
        "type": "checkbox",
        "id": "set_concise_chat",
        "label": match locale {
            UiLocale::En => "Concise chat (hide thoughts and tool calls in the transcript)",
            UiLocale::Zh => "简洁对话（隐藏思考过程与工具调用卡片）",
        },
        "value": draft.concise_chat,
        "tooltip": match locale {
            UiLocale::En => "Show only user messages, assistant replies and approval cards; thoughts, tool calls and tool results stay hidden",
            UiLocale::Zh => "只显示用户消息、助手回复和审批卡片；隐藏思考过程、工具调用与工具结果",
        }
    }));
    let mut mcp_rows = Vec::new();
    if opts.mcp_servers.is_empty() {
        mcp_rows.push(muted_text(match locale {
            UiLocale::En => {
                "No MCP servers configured. Add .winc-complete/mcp.json in the workspace."
            }
            UiLocale::Zh => "未配置 MCP 服务器。可在工作区创建 .winc-complete/mcp.json。",
        }));
    } else {
        for (index, server) in opts.mcp_servers.iter().enumerate() {
            let status = mcp_status_label(&server.status, locale);
            let counts = match locale {
                UiLocale::En => format!(
                    "{status} · {} tool(s) · {} prompt(s)",
                    server.tools, server.prompts
                ),
                UiLocale::Zh => format!(
                    "{status} · {} 个工具 · {} 个提示词",
                    server.tools, server.prompts
                ),
            };
            let checking = server.status == "checking";
            let check_label = match (checking, locale) {
                (true, UiLocale::En) => "Checking…",
                (true, UiLocale::Zh) => "检查中…",
                (false, UiLocale::En) => "Check",
                (false, UiLocale::Zh) => "检查",
            };
            let mut check = button(
                &format!("mcp_check:{index}"),
                check_label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Connect to this MCP server and list its tools",
                    UiLocale::Zh => "连接该 MCP 服务器并列出其工具",
                },
            );
            if checking {
                check["disabled"] = json!(true);
            }
            let detail_label = match (server.open, locale) {
                (true, UiLocale::En) => "Hide",
                (true, UiLocale::Zh) => "收起",
                (false, UiLocale::En) => "Details",
                (false, UiLocale::Zh) => "详情",
            };
            let header = vec![
                json!({
                    "type": "checkbox",
                    "id": format!("mcp_toggle:{index}"),
                    "value": server.enabled,
                    "tooltip": match locale {
                        UiLocale::En => "Enable this MCP server for the built-in agent and ACP sessions",
                        UiLocale::Zh => "为内置 Agent 与 ACP 会话启用该 MCP 服务器",
                    }
                }),
                json!({
                    "type": "text",
                    "spans": [{ "text": clip_chars(&server.name, 80), "bold": true }]
                }),
                muted_text(&counts),
                json!({ "type": "box", "grow": true, "children": [] }),
                check,
                button(
                    &format!("mcp_detail:{index}"),
                    detail_label,
                    false,
                    true,
                    true,
                    detail_label,
                ),
            ];
            mcp_rows.push(json!({
                "type": "box",
                "gap": 2,
                "children": [
                    json!({
                        "type": "box",
                        "direction": "row",
                        "gap": 4,
                        "children": header
                    }),
                    muted_text(&format!(
                        "{} · {}",
                        server.transport,
                        clip_chars(&server.endpoint, 140)
                    ))
                ]
            }));
            if server.open {
                let mut details = Vec::new();
                if server.builtin {
                    details.push(muted_text(match locale {
                        UiLocale::En => {
                            "Built-in read-only workspace server (forwarded to ACP agents as `winc`)."
                        }
                        UiLocale::Zh => {
                            "内置只读工作区服务器（以 `winc` 名称转发给 ACP Agent）。"
                        }
                    }));
                }
                if !server.detail.is_empty() {
                    if matches!(server.status.as_str(), "failed" | "check_failed") {
                        details.push(error_text(&clip_chars(&server.detail, 1000)));
                    } else {
                        details.push(muted_text(&clip_chars(&server.detail, 1000)));
                    }
                }
                if details.is_empty() {
                    details.push(muted_text(match locale {
                        UiLocale::En => "No details.",
                        UiLocale::Zh => "暂无详情。",
                    }));
                }
                mcp_rows.push(json!({
                    "type": "box",
                    "gap": 2,
                    "children": details
                }));
            }
        }
    }
    mcp_rows.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button(
                "mcp_refresh",
                match locale {
                    UiLocale::En => "Refresh MCP",
                    UiLocale::Zh => "刷新 MCP",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Reconnect workspace MCP servers and reload tools/prompts (editing mcp.json also auto-refreshes)",
                    UiLocale::Zh => "重新连接工作区 MCP 服务器并重新加载工具/提示词（修改 mcp.json 也会自动刷新）",
                },
            ),
            button(
                "mcp_check_all",
                match locale {
                    UiLocale::En => "Check all",
                    UiLocale::Zh => "检查全部",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Connect to every enabled MCP server and report its tools or error",
                    UiLocale::Zh => "逐个连接所有已启用的 MCP 服务器并报告工具或错误",
                },
            ),
            button(
                "mcp_edit_config",
                match locale {
                    UiLocale::En => "Edit mcp.json",
                    UiLocale::Zh => "编辑 mcp.json",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Open .winc-complete/mcp.json in Winc (creates it if missing)",
                    UiLocale::Zh => "在 Winc 中打开 .winc-complete/mcp.json（不存在时自动创建）",
                },
            )
        ]
    }));
    agent.push(field_group(
        match locale {
            UiLocale::En => "MCP servers",
            UiLocale::Zh => "MCP 服务器",
        },
        json!({
            "type": "box",
            "id": "mcp_servers",
            "gap": 4,
            "children": mcp_rows
        }),
        Some(match locale {
            UiLocale::En => {
                "The built-in `winc` server exposes read-only workspace tools to ACP agents. Workspace servers come from .winc-complete/mcp.json."
            }
            UiLocale::Zh => {
                "内置 `winc` 服务器为 ACP Agent 提供只读工作区工具；工作区服务器来自 .winc-complete/mcp.json。"
            }
        }),
    ));
    agent.push(field_group(
        match locale {
            UiLocale::En => "Context window override (tokens)",
            UiLocale::Zh => "上下文窗口覆盖（Token）",
        },
        text_input("set_context_window", &draft.context_window, "0"),
        Some(match locale {
            UiLocale::En => "0 uses the model-name heuristic; also trims old history to fit.",
            UiLocale::Zh => "0 表示按模型名启发式判断；同时用于裁剪过旧历史以适配预算。",
        }),
    ));
    agent
}

fn build_acp_routing_section(draft: &SettingsDraft, locale: UiLocale) -> Value {
    let mut body = Vec::new();
    let mode_values = ["manual", "suggest", "auto"];
    let mode_labels = match locale {
        UiLocale::En => vec!["Manual".to_owned(), "Suggest".to_owned(), "Auto".to_owned()],
        UiLocale::Zh => vec!["手动".to_owned(), "建议".to_owned(), "自动".to_owned()],
    };
    body.push(field_group(
        match locale {
            UiLocale::En => "Routing mode",
            UiLocale::Zh => "路由模式",
        },
        select_control(
            "set_routing_mode",
            mode_labels,
            value_index(&mode_values, draft.routing.mode.as_str()),
            false,
            match locale {
                UiLocale::En => "Manual uses only the selected ACP agent; Suggest proposes agents; Auto delegates to enabled agents",
                UiLocale::Zh => "手动仅使用所选 ACP Agent；建议由模型推荐 Agent；自动委派给已启用的 Agent",
            },
        ),
        None,
    ));
    let mut decision_labels = vec![
        match locale {
            UiLocale::En => "Off (no model decision)".to_owned(),
            UiLocale::Zh => "关闭（不调用模型决策）".to_owned(),
        },
        match locale {
            UiLocale::En => "Active main model".to_owned(),
            UiLocale::Zh => "当前主模型".to_owned(),
        },
    ];
    for profile in &draft.profiles {
        let name = profile.name.trim();
        decision_labels.push(if name.is_empty() {
            profile.id.clone()
        } else {
            name.to_owned()
        });
    }
    let decision = draft
        .routing
        .decision_model
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let decision_selected = if decision.is_empty() {
        0
    } else if decision.eq_ignore_ascii_case("active") {
        1
    } else if let Some(index) = draft
        .profiles
        .iter()
        .position(|profile| profile.id == decision)
    {
        index + 2
    } else {
        decision_labels.push(match locale {
            UiLocale::En => format!("{} (custom)", clip_chars(decision, 60)),
            UiLocale::Zh => format!("{}（自定义）", clip_chars(decision, 60)),
        });
        decision_labels.len() - 1
    };
    body.push(field_group(
        match locale {
            UiLocale::En => "Decision model",
            UiLocale::Zh => "决策模型",
        },
        select_control(
            "set_routing_model",
            decision_labels,
            decision_selected,
            false,
            match locale {
                UiLocale::En => "Model used to choose or suggest ACP agents",
                UiLocale::Zh => "用于选择或建议 ACP Agent 的模型",
            },
        ),
        None,
    ));

    if draft.routing.agents.is_empty() {
        body.push(muted_text(match locale {
            UiLocale::En => "No routing agents configured yet.",
            UiLocale::Zh => "尚未配置路由 Agent。",
        }));
    }
    let preset_labels = acp_agent_labels(locale);
    for (index, agent) in draft.routing.agents.iter().enumerate() {
        let mut preset_options = preset_labels.clone();
        let mut preset_selected = value_index(ACP_AGENT_VALUES, &agent.preset);
        let preset = agent.preset.trim();
        if !preset.is_empty()
            && !ACP_AGENT_VALUES
                .iter()
                .any(|value| value.eq_ignore_ascii_case(preset))
        {
            preset_options.push(match locale {
                UiLocale::En => format!("{} (custom)", clip_chars(preset, 60)),
                UiLocale::Zh => format!("{}（自定义）", clip_chars(preset, 60)),
            });
            preset_selected = preset_options.len() - 1;
        }
        let default_label = match locale {
            UiLocale::En => "Default",
            UiLocale::Zh => "默认",
        };
        let enabled_label = match locale {
            UiLocale::En => "Enabled",
            UiLocale::Zh => "启用",
        };
        let remove_label = match locale {
            UiLocale::En => "Remove",
            UiLocale::Zh => "移除",
        };
        body.push(json!({
            "type": "box",
            "style": "surface",
            "gap": 2,
            "children": [
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        select_control(
                            &format!("routing_agent_preset:{index}"),
                            preset_options,
                            preset_selected,
                            false,
                            match locale {
                                UiLocale::En => "ACP agent preset for this route",
                                UiLocale::Zh => "此路由使用的 ACP Agent 预设",
                            },
                        ),
                        json!({
                            "type": "checkbox",
                            "id": format!("routing_agent_default:{index}"),
                            "value": agent.is_default,
                            "label": default_label,
                            "tooltip": match locale {
                                UiLocale::En => "Try this agent first; only one default is kept",
                                UiLocale::Zh => "优先尝试此 Agent；仅保留一个默认项",
                            }
                        }),
                        json!({
                            "type": "checkbox",
                            "id": format!("routing_agent_enabled:{index}"),
                            "value": agent.enabled,
                            "label": enabled_label,
                            "tooltip": match locale {
                                UiLocale::En => "Include this agent in delegation and suggestions",
                                UiLocale::Zh => "在委派与建议中使用此 Agent",
                            }
                        }),
                        json!({ "type": "box", "grow": true, "children": [] }),
                        button(
                            &format!("routing_agent_remove:{index}"),
                            remove_label,
                            false,
                            true,
                            true,
                            match locale {
                                UiLocale::En => "Remove this ACP routing agent",
                                UiLocale::Zh => "移除此 ACP 路由 Agent",
                            },
                        )
                    ]
                }),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        text_input(
                            &format!("routing_agent_label:{index}"),
                            agent.label.as_deref().unwrap_or(""),
                            match locale {
                                UiLocale::En => "Label (optional)",
                                UiLocale::Zh => "显示名称（可选）",
                            },
                        ),
                        text_input(
                            &format!("routing_agent_roles:{index}"),
                            &join_roles(&agent.roles),
                            match locale {
                                UiLocale::En => "Roles, e.g. coding, review, research",
                                UiLocale::Zh => "角色，如 coding, review, research",
                            },
                        )
                    ]
                }),
                json!({
                    "type": "box",
                    "direction": "row",
                    "gap": 4,
                    "children": [
                        text_input(
                            &format!("routing_agent_command:{index}"),
                            agent.command.as_deref().unwrap_or(""),
                            match locale {
                                UiLocale::En => "Command override (optional)",
                                UiLocale::Zh => "命令覆盖（可选）",
                            },
                        ),
                        text_input(
                            &format!("routing_agent_init:{index}"),
                            agent.init_command.as_deref().unwrap_or(""),
                            match locale {
                                UiLocale::En => "Init command (optional)",
                                UiLocale::Zh => "启动前命令（可选）",
                            },
                        )
                    ]
                })
            ]
        }));
    }
    body.push(muted_text(match locale {
        UiLocale::En => "Roles are comma-separated tags such as coding, review, research. Delegation and suggestions only use enabled agents; the default agent is tried first, falling back to the first enabled agent.",
        UiLocale::Zh => "角色为逗号分隔的标签，如 coding、review、research。委派与建议只使用已启用的 Agent；优先使用默认 Agent，否则回退到第一个已启用的 Agent。",
    }));
    body.push(json!({
        "type": "box",
        "direction": "row",
        "gap": 4,
        "children": [
            button(
                "routing_agent_add",
                match locale {
                    UiLocale::En => "Add ACP agent",
                    UiLocale::Zh => "添加 ACP Agent",
                },
                false,
                true,
                false,
                match locale {
                    UiLocale::En => "Add an ACP agent route",
                    UiLocale::Zh => "添加一个 ACP Agent 路由",
                },
            )
        ]
    }));
    field_group(
        match locale {
            UiLocale::En => "ACP routing",
            UiLocale::Zh => "ACP 路由",
        },
        json!({
            "type": "box",
            "id": "acp_routing",
            "gap": 4,
            "children": body
        }),
        Some(match locale {
            UiLocale::En => "Route tasks across enabled ACP agents; suggestions and delegation respect these settings.",
            UiLocale::Zh => "在已启用的 ACP Agent 之间路由任务；建议与委派遵循这些设置。",
        }),
    )
}
