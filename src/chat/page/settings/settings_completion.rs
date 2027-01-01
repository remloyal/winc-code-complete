use super::*;

use crate::chat::panel_settings::value_index;

use super::settings_labels::*;

pub(super) fn build_completion_tab(draft: &SettingsDraft, locale: UiLocale) -> Vec<Value> {
    // 2. Inline completion (FIM)
    let mut fim = Vec::new();
    fim.push(field_group(
        match locale {
            UiLocale::En => "FIM template",
            UiLocale::Zh => "FIM 模板",
        },
        select_control(
            "set_template",
            template_labels(locale),
            value_index(TEMPLATE_VALUES, &draft.template),
            false,
            match locale {
                UiLocale::En => "Prompt template for custom FIM endpoints",
                UiLocale::Zh => "自定义 FIM 端点的提示模板",
            },
        ),
        None,
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Context size",
            UiLocale::Zh => "上下文大小",
        },
        select_control(
            "set_context_size",
            context_size_labels(locale),
            value_index(CONTEXT_SIZE_VALUES, &draft.context_size),
            false,
            match locale {
                UiLocale::En => "Inline completion context budget",
                UiLocale::Zh => "行内补全上下文预算",
            },
        ),
        None,
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Multiline completions",
            UiLocale::Zh => "多行补全",
        },
        select_control(
            "set_multiline",
            multiline_labels(locale),
            value_index(MULTILINE_VALUES, &draft.multiline),
            false,
            match locale {
                UiLocale::En => "Whether inline completions may span lines",
                UiLocale::Zh => "行内补全是否允许跨行",
            },
        ),
        None,
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Debounce (ms)",
            UiLocale::Zh => "防抖（毫秒）",
        },
        text_input("set_debounce_ms", &draft.debounce_ms, "250"),
        Some(match locale {
            UiLocale::En => "50–3000 ms between a keystroke and an auto completion request.",
            UiLocale::Zh => "按键后到自动补全请求的延迟（50–3000 毫秒）。",
        }),
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Completion candidates (1–4)",
            UiLocale::Zh => "补全候选数（1–4）",
        },
        text_input("set_candidates", &draft.candidates, "1"),
        Some(match locale {
            UiLocale::En => "Cycle multiple candidates with Alt+] / Alt+[.",
            UiLocale::Zh => "可用 Alt+] / Alt+[ 在多个候选间切换。",
        }),
    ));
    fim.push(field_group(
        match locale {
            UiLocale::En => "Disabled languages",
            UiLocale::Zh => "禁用语言",
        },
        text_input(
            "set_disabled_languages",
            &draft.disabled_languages,
            "markdown,plaintext",
        ),
        Some(match locale {
            UiLocale::En => {
                "Comma-separated language ids with automatic inline completion disabled."
            }
            UiLocale::Zh => "以逗号分隔的语言 id，这些语言禁用自动行内补全。",
        }),
    ));
    fim.push(json!({
        "type": "checkbox",
        "id": "set_terminal_context",
        "label": match locale {
            UiLocale::En => "Terminal context (include recent command output in FIM)",
            UiLocale::Zh => "终端上下文（把最近命令输出加入 FIM）",
        },
        "value": draft.terminal_context,
        "tooltip": match locale {
            UiLocale::En => "Append recent approved run_command output to inline completion context",
            UiLocale::Zh => "把最近一次已批准 run_command 的输出附加到行内补全上下文",
        }
    }));
    fim.push(json!({
        "type": "checkbox",
        "id": "set_clipboard_context",
        "label": match locale {
            UiLocale::En => "Clipboard context (include clipboard text in FIM)",
            UiLocale::Zh => "剪贴板上下文（把剪贴板文本加入 FIM）",
        },
        "value": draft.clipboard_context,
        "tooltip": match locale {
            UiLocale::En => "Disabled by default because the clipboard may contain sensitive text",
            UiLocale::Zh => "默认关闭，因为剪贴板可能含敏感内容",
        }
    }));
    fim
}

pub(super) fn build_embeddings_tab(draft: &SettingsDraft, locale: UiLocale) -> Vec<Value> {
    // 3. Embeddings & semantic search
    let embeddings = vec![
        field_group(
            match locale {
                UiLocale::En => "Embedding model (embeddingModel)",
                UiLocale::Zh => "嵌入模型（embeddingModel）",
            },
            text_input(
                "set_embedding_model",
                &draft.embedding_model,
                "text-embedding-3-small / nomic-embed-text",
            ),
            Some(match locale {
                UiLocale::En => {
                    "Empty disables @codebase semantic search and semantic FIM context."
                }
                UiLocale::Zh => "留空关闭 @codebase 语义检索与 FIM 语义上下文。",
            }),
        ),
        field_group(
            match locale {
                UiLocale::En => "Embedding base URL (embeddingBaseUrl)",
                UiLocale::Zh => "嵌入端点 Base URL（embeddingBaseUrl）",
            },
            text_input(
                "set_embedding_base_url",
                &draft.embedding_base_url,
                "https://api.example.com/v1",
            ),
            None,
        ),
    ];
    embeddings
}
