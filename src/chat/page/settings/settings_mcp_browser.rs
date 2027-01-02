use super::*;
use super::settings_labels::text_input;
use crate::chat::mcp_browse::McpBrowserState;

const MAX_LIST_ROWS: usize = 40;
const MAX_TEMPLATE_ROWS: usize = 30;
const MAX_EXTRA_TOOLS: usize = 12;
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
        if state.resources.is_empty()
            && state.resource_templates.is_empty()
            && state.prompts.is_empty()
            && !state.loading
            && state.error.is_none()
        {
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

        let filtered_templates = state.filtered_templates();
        children.push(muted_text(&match locale {
            UiLocale::En => format!("Resource templates ({})", filtered_templates.len()),
            UiLocale::Zh => format!("资源模板（{}）", filtered_templates.len()),
        }));
        for (index, server, template) in filtered_templates.iter().take(MAX_TEMPLATE_ROWS) {
            let tooltip = format!("{} · {}", server, template.uri_template);
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    bold_text(&clip_chars(&template.name, 60)),
                    muted_text(&clip_chars(&tooltip, 120)),
                    json!({ "type": "box", "grow": true, "children": [] }),
                    button(
                        &format!("mcp_browse_template:{index}"),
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
        if filtered_templates.len() > MAX_TEMPLATE_ROWS {
            children.push(muted_text(&match locale {
                UiLocale::En => format!("+{} more templates", filtered_templates.len() - MAX_TEMPLATE_ROWS),
                UiLocale::Zh => format!("另有 {} 个模板未显示", filtered_templates.len() - MAX_TEMPLATE_ROWS),
            }));
        }

        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                text_input(
                    "mcp_prompt_arg:resource_uri",
                    &clip_chars(&state.uri_input, 240),
                    match locale {
                        UiLocale::En => "Resource URI or template",
                        UiLocale::Zh => "资源 URI 或模板",
                    },
                ),
                button(
                    "mcp_browse_read_uri",
                    match locale {
                        UiLocale::En => "Read",
                        UiLocale::Zh => "读取",
                    },
                    false,
                    true,
                    true,
                    match locale {
                        UiLocale::En => "Read the entered resource URI",
                        UiLocale::Zh => "读取输入的资源 URI",
                    },
                )
            ]
        }));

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

        if let Some(draft) = &state.prompt_draft {
            let mut form_children = vec![
                bold_text(&clip_chars(
                    &match locale {
                        UiLocale::En => format!("Prompt: {}/{}", draft.server, draft.prompt.name),
                        UiLocale::Zh => format!("提示词：{}/{}", draft.server, draft.prompt.name),
                    },
                    200,
                )),
            ];
            if !draft.prompt.description.trim().is_empty() {
                form_children.push(muted_text(&clip_chars(&draft.prompt.description, 400)));
            }
            if let Some(err) = &state.prompt_error {
                form_children.push(error_text(&clip_chars(err, 400)));
            }
            for (index, arg) in draft.args.iter().enumerate() {
                let placeholder = if arg.required {
                    format!("{}* — {}", arg.name, arg.description)
                } else {
                    format!("{} (optional) — {}", arg.name, arg.description)
                };
                form_children.push(text_input(
                    &format!("mcp_prompt_arg:{index}"),
                    &clip_chars(&arg.value, 240),
                    &clip_chars(placeholder.trim_end_matches(" — "), 160),
                ));
            }
            form_children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [button(
                    "mcp_browse_prompt_insert",
                    match locale {
                        UiLocale::En => "Insert command",
                        UiLocale::Zh => "插入命令",
                    },
                    true,
                    false,
                    true,
                    match locale {
                        UiLocale::En => "Insert the /mcp prompt command with these arguments",
                        UiLocale::Zh => "将带参数的 /mcp 提示词命令插入输入框",
                    },
                )]
            }));
            children.push(json!({
                "type": "box",
                "style": "card",
                "gap": 4,
                "children": form_children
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
            for image in &state.detail_images {
                detail_children.push(muted_text(&format!(
                    "[image] {}",
                    clip_chars(&image.name, 100)
                )));
                if super::super::image_previews() {
                    detail_children.push(crate::chat::page::images::image_preview_node(
                        image,
                        Some(160),
                        locale,
                    ));
                }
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
            attach["disabled"] =
                json!(text.trim().is_empty() && state.detail_images.is_empty());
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
#[allow(clippy::items_after_test_module)]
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
    #[test]
    fn renders_templates_uri_input_prompt_form_and_detail_images() {
        let mut state = McpBrowserState {
            open: true,
            uri_input: "mock://files/a.txt".into(),
            ..Default::default()
        };
        state.resource_templates.push((
            "mock".into(),
            crate::mcp::McpResourceTemplate {
                uri_template: "mock://files/{path}".into(),
                name: "Mock file".into(),
                description: "Read file".into(),
                mime_type: "text/plain".into(),
            },
        ));
        state.prompt_draft = Some(crate::chat::mcp_browse::McpPromptDraft {
            server: "mock".into(),
            prompt: McpPrompt {
                name: "greet".into(),
                description: "Greeting prompt".into(),
                arguments: vec![McpPromptArg {
                    name: "who".into(),
                    description: "Who to greet".into(),
                    required: true,
                }],
            },
            args: vec![crate::chat::mcp_browse::McpPromptArgDraft {
                name: "who".into(),
                description: "Who to greet".into(),
                required: true,
                value: String::new(),
            }],
        });
        state.prompt_error = Some("Missing required argument(s): who".into());
        state.detail_title = Some("mock · logo".into());
        state.detail_text = Some("image body".into());
        let image_path = std::env::temp_dir().join(format!(
            "winc_complete_mcp_ui_image_{}.png",
            std::process::id()
        ));
        std::fs::write(&image_path, b"\x89PNG\r\n\x1a\n").unwrap();
        state.detail_images.push(crate::chat::image::ImageAttachment {
            path: image_path.to_string_lossy().replace('\\', "/"),
            name: "logo.png".into(),
        });

        let view = mcp_browser_section(&state, UiLocale::En);
        assert_limits(&view);
        let text = view.to_string();
        assert!(text.contains("mcp_browse_template:0"), "{text}");
        assert!(text.contains("mock://files/{path}"), "{text}");
        assert!(text.contains("\"id\":\"mcp_prompt_arg:resource_uri\""), "{text}");
        assert!(text.contains("mcp_browse_read_uri"), "{text}");
        assert!(text.contains("Prompt: mock/greet"), "{text}");
        assert!(text.contains("\"id\":\"mcp_prompt_arg:0\""), "{text}");
        assert!(text.contains("mcp_browse_prompt_insert"), "{text}");
        assert!(text.contains("Missing required argument"));
        assert!(text.contains("[image] logo.png"), "{text}");
        let _ = std::fs::remove_file(&image_path);
    }

    #[test]
    fn renders_server_extras_oauth_status_and_tool_toggles() {
        let state = McpBrowserState::default();
        assert!(mcp_server_extras_section(&[], &state, UiLocale::En)["children"]
            .as_array()
            .unwrap()
            .is_empty());
        let servers = vec![McpServerView {
            name: "remote".into(),
            tools: 1,
            prompts: 0,
            transport: "http".into(),
            endpoint: "https://example.com/mcp".into(),
            enabled: true,
            status: "connected".into(),
            detail: String::new(),
            tool_names: vec![("echo".into(), true), ("add".into(), false)],
            oauth: true,
            authorized: true,
        }];
        let view = mcp_server_extras_section(&servers, &state, UiLocale::Zh);
        assert_limits(&view);
        let text = view.to_string();
        assert!(text.contains("MCP 服务器控制"), "{text}");
        assert!(text.contains("OAuth：已授权"), "{text}");
        assert!(text.contains("mcp_oauth_clear:0"), "{text}");
        assert!(text.contains("mcp_tool_toggle:0:0"), "{text}");
        assert!(text.contains("mcp_tool_toggle:0:1"), "{text}");
        assert!(text.contains("禁用"), "{text}");
        assert!(text.contains("启用"), "{text}");
        assert!(text.contains("mcp_oauth_reauth:0"), "{text}");
        assert!(text.contains("重新授权"), "{text}");
    }

    #[test]
    fn renders_oauth_reauthorize_pending_state() {
        let servers = vec![McpServerView {
            name: "remote".into(),
            tools: 0,
            prompts: 0,
            transport: "http".into(),
            endpoint: "https://example.com/mcp".into(),
            enabled: true,
            status: "connected".into(),
            detail: String::new(),
            tool_names: Vec::new(),
            oauth: true,
            authorized: true,
        }];
        let mut state = McpBrowserState::default();
        let view = mcp_server_extras_section(&servers, &state, UiLocale::En);
        assert_limits(&view);
        let text = view.to_string();
        assert!(text.contains("mcp_oauth_reauth:0"), "{text}");
        assert!(text.contains("Re-authorize"), "{text}");
        assert!(text.contains("mcp_oauth_clear:0"), "{text}");
        assert!(text.contains("OAuth: Authorized"), "{text}");
        assert!(!text.contains("Authorizing"), "{text}");
        let mut nodes = Vec::new();
        collect_nodes(&view, &mut nodes);
        let reauth = nodes
            .iter()
            .find(|node| node.get("id").and_then(Value::as_str) == Some("mcp_oauth_reauth:0"))
            .expect("reauth button");
        assert!(reauth.get("disabled").is_none(), "{reauth}");

        state.oauth_pending.push("remote".into());
        let pending = mcp_server_extras_section(&servers, &state, UiLocale::En);
        assert_limits(&pending);
        let text = pending.to_string();
        assert!(text.contains("Authorizing…"), "{text}");
        assert!(!text.contains("OAuth: Authorized"), "{text}");
        let mut nodes = Vec::new();
        collect_nodes(&pending, &mut nodes);
        let reauth = nodes
            .iter()
            .find(|node| node.get("id").and_then(Value::as_str) == Some("mcp_oauth_reauth:0"))
            .expect("reauth button");
        assert_eq!(reauth["disabled"], json!(true), "{reauth}");

        let zh = mcp_server_extras_section(&servers, &state, UiLocale::Zh);
        let text = zh.to_string();
        assert!(text.contains("正在授权…"), "{text}");
        assert!(text.contains("重新授权"), "{text}");
    }
}

/// Extra MCP server controls (per-tool toggles, OAuth status) rendered below the server list.
/// Tool indices match `McpServerView.tool_names` order (stable `mcp_all_tools` order per server).
pub(super) fn mcp_server_extras_section(
    servers: &[McpServerView],
    state: &McpBrowserState,
    locale: UiLocale,
) -> Value {
    if servers.is_empty() {
        return json!({
            "type": "box",
            "id": "mcp_server_extras",
            "children": []
        });
    }
    let mut children = vec![bold_text(match locale {
        UiLocale::En => "MCP server controls",
        UiLocale::Zh => "MCP 服务器控制",
    })];
    for (server_idx, server) in servers.iter().take(20).enumerate() {
        let mut header_children = vec![
            bold_text(&clip_chars(&server.name, 60)),
            muted_text(&clip_chars(
                &format!("{} · {} tool(s)", server.transport, server.tools),
                80,
            )),
        ];
        if server.oauth {
            let pending = state.is_oauth_pending(&server.name);
            header_children.push(muted_text(if pending {
                match locale {
                    UiLocale::En => "Authorizing…",
                    UiLocale::Zh => "正在授权…",
                }
            } else {
                match (server.authorized, locale) {
                    (true, UiLocale::En) => "OAuth: Authorized",
                    (true, UiLocale::Zh) => "OAuth：已授权",
                    (false, UiLocale::En) => "OAuth: Not authorized",
                    (false, UiLocale::Zh) => "OAuth：未授权",
                }
            }));
            header_children.push(json!({ "type": "box", "grow": true, "children": [] }));
            let mut reauth = button(
                &format!("mcp_oauth_reauth:{server_idx}"),
                match locale {
                    UiLocale::En => "Re-authorize",
                    UiLocale::Zh => "重新授权",
                },
                false,
                true,
                true,
                &clip_chars(
                    &match locale {
                        UiLocale::En => format!("Clear the cached token and sign in again for {}", server.name),
                        UiLocale::Zh => format!("清除令牌并重新授权 {}", server.name),
                    },
                    480,
                ),
            );
            if pending {
                reauth["disabled"] = json!(true);
            }
            header_children.push(reauth);
            header_children.push(button(
                &format!("mcp_oauth_clear:{server_idx}"),
                match locale {
                    UiLocale::En => "Clear auth",
                    UiLocale::Zh => "清除授权",
                },
                false,
                true,
                true,
                &clip_chars(
                    &match locale {
                        UiLocale::En => format!("Clear cached OAuth token for {}", server.name),
                        UiLocale::Zh => format!("清除 {} 的 OAuth 授权令牌", server.name),
                    },
                    480,
                ),
            ));
        }
        children.push(json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": header_children
        }));
        for (tool_idx, (tool_name, enabled)) in
            server.tool_names.iter().take(MAX_EXTRA_TOOLS).enumerate()
        {
            children.push(json!({
                "type": "box",
                "direction": "row",
                "gap": 4,
                "children": [
                    muted_text(&clip_chars(&format!("  {tool_name}"), 80)),
                    json!({ "type": "box", "grow": true, "children": [] }),
                    muted_text(if *enabled {
                        match locale {
                            UiLocale::En => "Enabled",
                            UiLocale::Zh => "已启用",
                        }
                    } else {
                        match locale {
                            UiLocale::En => "Disabled",
                            UiLocale::Zh => "已禁用",
                        }
                    }),
                    button(
                        &format!("mcp_tool_toggle:{server_idx}:{tool_idx}"),
                        if *enabled {
                            match locale {
                                UiLocale::En => "Disable",
                                UiLocale::Zh => "禁用",
                            }
                        } else {
                            match locale {
                                UiLocale::En => "Enable",
                                UiLocale::Zh => "启用",
                            }
                        },
                        false,
                        true,
                        true,
                        &clip_chars(
                            &format!("{} tool {} in {}", server.name, tool_name,
                                if *enabled {
                                    match locale {
                                        UiLocale::En => "disable",
                                        UiLocale::Zh => "禁用",
                                    }
                                } else {
                                    match locale {
                                        UiLocale::En => "enable",
                                        UiLocale::Zh => "启用",
                                    }
                                }),
                            480,
                        ),
                    )
                ]
            }));
        }
        if server.tool_names.len() > MAX_EXTRA_TOOLS {
            children.push(muted_text(&match locale {
                UiLocale::En => format!("+{} more tools", server.tool_names.len() - MAX_EXTRA_TOOLS),
                UiLocale::Zh => format!("另有 {} 个工具未显示", server.tool_names.len() - MAX_EXTRA_TOOLS),
            }));
        }
    }
    if servers.len() > 20 {
        children.push(muted_text(&match locale {
            UiLocale::En => format!("+{} more servers", servers.len() - 20),
            UiLocale::Zh => format!("另有 {} 个服务器未显示", servers.len() - 20),
        }));
    }
    json!({
        "type": "box",
        "id": "mcp_server_extras",
        "style": "card",
        "gap": 4,
        "children": children
    })
}