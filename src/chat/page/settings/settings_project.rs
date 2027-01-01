use super::*;

use super::settings_labels::*;

pub(super) fn build_rules_tab(draft: &SettingsDraft, locale: UiLocale) -> Vec<Value> {
    // 5. Rules
    let rules = vec![field_group(
        match locale {
            UiLocale::En => "Rules file (rulesFile)",
            UiLocale::Zh => "规则文件（rulesFile）",
        },
        text_input("set_rules_file", &draft.rules_file, "AGENTS.md"),
        Some(match locale {
            UiLocale::En => "Empty auto-loads AGENTS.md and .winc-complete/rules/*.md (frontmatter globs supported).",
            UiLocale::Zh => "留空自动读取 AGENTS.md 与 .winc-complete/rules/*.md（支持 frontmatter globs）。",
        }),
    )];
    rules
}

pub(super) fn build_logs_tab(opts: &ChatViewOptions, locale: UiLocale) -> Vec<Value> {
    // 6. Logs
    let log_path = opts.log_path.unwrap_or("").trim();
    let mut logs = vec![
        muted_text(match locale {
            UiLocale::En => {
                "All plugin logs (including DEBUG) are appended to the file below, including ACP launch commands, agent stderr and errors. The plugin does not log API keys; agent stderr is recorded as-is."
            }
            UiLocale::Zh => {
                "插件的全部日志（含 DEBUG，包含 ACP 启动命令、Agent stderr 与错误）都会追加写入下面的文件；插件不会主动记录 API Key，Agent stderr 会原样记录。"
            }
        }),
        json!({
            "type": "text",
            "mono": true,
            "text": if log_path.is_empty() { "(unknown)" } else { log_path }
        }),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button(
                    "logs_refresh",
                    match locale {
                        UiLocale::En => "Refresh logs",
                        UiLocale::Zh => "刷新日志",
                    },
                    false,
                    true,
                    true,
                    match locale {
                        UiLocale::En => "Reload the current log file",
                        UiLocale::Zh => "重新读取当前日志文件",
                    }
                ),
                button(
                    "logs_clear",
                    match locale {
                        UiLocale::En => "Clear log file",
                        UiLocale::Zh => "清空日志文件",
                    },
                    false,
                    true,
                    true,
                    match locale {
                        UiLocale::En => "Truncate the log file",
                        UiLocale::Zh => "清空日志文件内容",
                    }
                )
            ]
        }),
    ];
    let log_text = opts.log_text.unwrap_or("");
    if log_text.trim().is_empty() {
        logs.push(muted_text(match locale {
            UiLocale::En => "No log entries yet.",
            UiLocale::Zh => "暂无日志。",
        }));
    } else {
        logs.push(json!({
            "type": "box",
            "id": "logs_view",
            "gap": 2,
            "children": [json!({
                "type": "text",
                "mono": true,
                "text": log_text
            })]
        }));
    }
    logs
}
