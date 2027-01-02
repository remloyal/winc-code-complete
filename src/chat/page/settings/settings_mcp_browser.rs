use super::*;
use crate::chat::mcp_browse::McpBrowserState;

const MAX_LIST_ROWS: usize = 40;
const MAX_DETAIL_CHARS: usize = 12_000;
const DETAIL_CHUNK_CHARS: usize = 1_500;

pub(super) fn mcp_browser_section(state: &McpBrowserState, locale: UiLocale) -> Value {
    let title = match locale {
        UiLocale::En => "MCP resources & prompts",
        UiLocale::Zh => "MCP 资源与提示词",
    };
    let toggle_label = match (state.open, locale) {
        (true, UiLocale::En) => "Collapse",
        (false, UiLocale::En) => "Expand",
        (true, UiLocale::Zh) => "收起",
        (false, UiLocale::Zh) => "展开",
    };
    let mut refresh = button(
        "mcp_browse_refresh",
        match locale {
            UiLocale::En => "Refresh",
            UiLocale::Zh => "刷新",
        },
        false,
        true,
        true,
        match locale {
            UiLocale::En => "Fetch resources and prompts from connected MCP servers",
            UiLocale::Zh => "从已连接的 MCP 服务器获取资源与提示词",
        },
    );
    refresh["disabled"] = json!(state.loading);

    let mut children = vec![json!({
        "type": "box",
        "direction": "row",
        "gap": 6,
        "children": [
            bold_text(title),
            json!({ "type": "box", "grow": true, "children": [] }),
            button(
                "mcp_browse_toggle",
                toggle_label,
                false,
                true,
                true,
                match locale {
                    UiLocale::En => "Show or hide the MCP resource and prompt browser",
                    UiLocale::Zh => "展开或收起 MCP 资源与提示词浏览器",
                },
            ),
            refresh
        ]
    })];

    if state.open {
        if state.loading {
            children.push(muted_text(match locale {
                UiLocale::En => "Loading MCP resources and prompts…",
                UiLocale::Zh => "正在加载 MCP 资源与提示词…",
            }));
        }
        if let Some(err) = &state.error {
            children.push(error_text(&clip_chars(err, 1_800)));
        }
        if state.resources.is_empty() && state.prompts.is_empty() && !state.loading && state.error.is_none() {
            children.push(muted_text(match locale {
                UiLocale::En => "No resources or prompts from connected MCP servers yet.",
                UiLocale::Zh => "已连接的 MCP 服务器暂无可用的资源或提示词。",
            }));
        }

        let servers = state.server_names();
        if servers.len() > 1 || (servers.len() == 1 && state.server.is_some()) {
            let mut chips = Vec::new();
            let all_active = state.server.is_none();
            chips.push(button(
                "mcp_browse_server_all",
                match locale {
                    UiLocale::En => "All",
                    UiLocale::Zh => "全部",
                },
                all_active,
                !all_active,
                true,
                match locale {
                    UiLocale::En => "Show resources and prompts from all MCP servers",
                    UiLocale::Zh => "显示所有 MCP 服务器的资源与提示词",
                },
            ));
            for server in &servers {
                let id = format!("mcp_browse_server:{server}");
                if id.len() > 128 {
                    continue;
                }
                let active = state.server.as_deref() == Some(server.as_str());
                chips.push(button(
                    &id,
                    &clip_chars(server, 40),
                    active,
                    !active,
                    true,
                    &clip_chars(
                        &match locale {
                            UiLocale::En => format!("Filter by MCP server {server}"),
                            UiLocale::Zh => format!("按 MCP 服务器 {server} 筛选"),
                        },
                        480,
                    ),
                ));
            }
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": chips
            }));
        }

        let filtered_resources = state.filtered_resources();
        children.push(muted_text(&match locale {
            UiLocale::En => format!("Resources ({})", filtered_resources.len()),
            UiLocale::Zh => format!("资源（{}）", filtered_resources.len()),
        }));
        for (index, item) in filtered_resources.iter().take(MAX_LIST_ROWS) {
            let label = if item.name.trim().is_empty() {
                item.uri.clone()
            } else {
                item.name.clone()
            };
            let tooltip = if item.description.trim().is_empty() {
                format!("{} · {}", item.server, item.uri)
            } else {
                format!("{} · {}\n{}", item.server, item.uri, item.description)
            };
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    bold_text(&clip_chars(&label, 60)),
                    muted_text(&clip_chars(&format!("{} · {}", item.server, item.uri), 100)),
                    json!({ "type": "box", "grow": true, "children": [] }),
                    button(
                        &format!("mcp_browse_res:{index}"),
                        match locale {
                            UiLocale::En => "Read",
                            UiLocale::Zh => "读取",
                        },
                        false,
                        true,
                        true,
                        &clip_chars(&tooltip, 480),
                    )
                ]
            }));
        }
        if filtered_resources.len() > MAX_LIST_ROWS {
            children.push(muted_text(&match locale {
                UiLocale::En => format!("+{} more resources", filtered_resources.len() - MAX_LIST_ROWS),
                UiLocale::Zh => format!("另有 {} 个资源未显示", filtered_resources.len() - MAX_LIST_ROWS),
            }));
        }

        let filtered_prompts = state.filtered_prompts();
        children.push(muted_text(&match locale {
            UiLocale::En => format!("Prompts ({})", filtered_prompts.len()),
            UiLocale::Zh => format!("提示词（{}）", filtered_prompts.len()),
        }));
        for (index, server, prompt) in filtered_prompts.iter().take(MAX_LIST_ROWS) {
            let detail = format!("{} · {}", server, prompt.description);
            let tooltip = format!("/mcp:{}:{}\n{}", server, prompt.name, prompt.description);
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    bold_text(&clip_chars(&prompt.name, 60)),
                    muted_text(&clip_chars(&detail, 160)),
                    json!({ "type": "box", "grow": true, "children": [] }),
                    button(
                        &format!("mcp_browse_prompt:{index}"),
                        match locale {
                            UiLocale::En => "Use",
                            UiLocale::Zh => "使用",
                        },
                        false,
                        true,
                        true,
                        &clip_chars(&tooltip, 480),
                    )
                ]
            }));
        }
        if filtered_prompts.len() > MAX_LIST_ROWS {
            children.push(muted_text(&match locale {
                UiLocale::En => format!("+{} more prompts", filtered_prompts.len() - MAX_LIST_ROWS),
                UiLocale::Zh => format!("另有 {} 个提示词未显示", filtered_prompts.len() - MAX_LIST_ROWS),
            }));
        }

        if let Some(text) = &state.detail_text {
            let total_chars = text.chars().count();
            let clipped: String = text.chars().take(MAX_DETAIL_CHARS).collect();
            let mut detail_children = vec![
                bold_text(&clip_chars(
                    state.detail_title.as_deref().unwrap_or("MCP resource"),
                    200,
                )),
            ];
            for chunk in clipped
                .chars()
                .collect::<Vec<_>>()
                .chunks(DETAIL_CHUNK_CHARS)
            {
                let line: String = chunk.iter().collect();
                detail_children.push(json!({ "type": "text", "mono": true, "text": line }));
            }
            if total_chars > MAX_DETAIL_CHARS {
                detail_children.push(muted_text(match locale {
                    UiLocale::En => "[Preview truncated at 12,000 characters]",
                    UiLocale::Zh => "【预览已在 12,000 字符处截断】",
                }));
            }
            let mut attach = button(
                "mcp_browse_attach",
                match locale {
                    UiLocale::En => "Attach to chat",
                    UiLocale::Zh => "附加到对话",
                },
                true,
                false,
                true,
                match locale {
                    UiLocale::En => "Attach the previewed resource text as context for the next chat message",
                    UiLocale::Zh => "将当前预览的资源文本作为上下文附加到下一条对话消息",
                },
            );
            attach["disabled"] = json!(text.trim().is_empty());
            detail_children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [attach]
            }));
            children.push(json!({
                "type": "box",
                "style": "card",
                "gap": 4,
                "children": detail_children
            }));
        }
    }

    json!({
        "type": "box",
        "style": "card",
        "id": "mcp_browser_card",
        "gap": 6,
        "children": children
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{McpPrompt, McpPromptArg};

    fn collect_nodes<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
        out.push(node);
        if let Some(children) = node.get("children").and_then(Value::as_array) {
            for child in children {
                collect_nodes(child, out);
            }
        }
    }

    fn assert_limits(root: &Value) {
        let mut nodes = Vec::new();
        collect_nodes(root, &mut nodes);
        assert!(nodes.len() < 4096, "too many nodes: {}", nodes.len());
        for node in nodes {
            if let Some(id) = node.get("id").and_then(Value::as_str) {
                assert!(id.len() <= 128, "id too long: {id}");
            }
            if let Some(tip) = node.get("tooltip").and_then(Value::as_str) {
                assert!(tip.chars().count() <= 500, "tooltip too long");
            }
            if let Some(text) = node.get("text").and_then(Value::as_str) {
                assert!(text.chars().count() <= 2000, "text too long: {}", text.len());
            }
        }
    }

    #[test]
    fn renders_toggle_refresh_lists_and_filtered_original_indices() {
        let mut state = McpBrowserState {
            open: false,
            ..Default::default()
        };
        let closed = mcp_browser_section(&state, UiLocale::En);
        assert_limits(&closed);
        assert!(closed.to_string().contains("mcp_browse_toggle"));
        assert!(!closed.to_string().contains("mcp_browse_res:"));

        state.open = true;
        state.loading = true;
        state.error = Some("server-a: boom".into());
        for i in 0..45 {
            state.resources.push(crate::chat::mcp_browse::McpResourceItem {
                server: if i % 2 == 0 { "server-a".into() } else { "server-b".into() },
                uri: format!("mem://res/{i}"),
                name: format!("res-{i}"),
                description: format!("desc {i}"),
                mime_type: "text/plain".into(),
            });
        }
        state.prompts.push((
            "server-a".into(),
            McpPrompt {
                name: "greet".into(),
                description: "hello".into(),
                arguments: vec![McpPromptArg {
                    name: "who".into(),
                    description: String::new(),
                    required: true,
                }],
            },
        ));
        state.prompts.push((
            "server-b".into(),
            McpPrompt {
                name: "bye".into(),
                description: "bye".into(),
                arguments: Vec::new(),
            },
        ));

        state.server = Some("server-b".into());
        let view = mcp_browser_section(&state, UiLocale::En);
        assert_limits(&view);
        let text = view.to_string();
        assert!(text.contains("\"id\":\"mcp_browse_refresh\""), "{text}");
        assert!(view.to_string().contains("\"disabled\":true"));
        assert!(text.contains("server-a: boom"));
        // Server-b resources start at odd indices (1, 3, ...): filter must keep original indices.
        assert!(text.contains("mcp_browse_res:1"), "{text}");
        assert!(text.contains("mcp_browse_res:43"), "{text}");
        assert!(!text.contains("mcp_browse_res:0\""), "server-a row must be filtered out");
        // Prompt for server-b is at original prompt index 1.
        assert!(text.contains("mcp_browse_prompt:1"), "{text}");
        assert!(!text.contains("mcp_browse_prompt:0\""));
    }

    #[test]
    fn caps_list_rows_and_chunks_detail_text() {
        let mut state = McpBrowserState {
            open: true,
            ..Default::default()
        };
        for i in 0..50 {
            state.resources.push(crate::chat::mcp_browse::McpResourceItem {
                server: "s".into(),
                uri: format!("mem://{i}"),
                name: format!("r{i}"),
                description: String::new(),
                mime_type: String::new(),
            });
        }
        state.detail_title = Some("s · r0".into());
        state.detail_text = Some("a".repeat(13_000));
        state.detail_uri = Some("mem://0".into());
        let view = mcp_browser_section(&state, UiLocale::Zh);
        assert_limits(&view);
        let text = view.to_string();
        assert!(text.contains("mcp_browse_res:39"));
        assert!(!text.contains("mcp_browse_res:40\""));
        assert!(text.contains("+10 more") || text.contains("另有 10 个资源未显示"));
        assert!(text.contains("mcp_browse_attach"));
        assert!(text.contains("12,000"));
    }
}
