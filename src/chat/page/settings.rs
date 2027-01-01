use super::*;

mod settings_agent;
mod settings_agent_registry;
mod settings_completion;
pub(super) mod settings_labels;
mod settings_model;
mod settings_project;

use self::settings_agent::build_agent_tab;
use self::settings_completion::{build_completion_tab, build_embeddings_tab};
use self::settings_labels::{settings_section, settings_tab_titles};
use self::settings_model::build_model_tab;
use self::settings_project::{build_logs_tab, build_rules_tab};

pub(super) fn build_settings(opts: &ChatViewOptions, session: &ChatSession) -> Value {
    let locale = opts.locale;
    let Some(draft) = opts.settings_draft else {
        return json!({
            "type": "box",
            "gap": 6,
            "children": [muted_text("Settings unavailable")]
        });
    };
    let mut children = Vec::new();

    let status_on = match locale {
        UiLocale::En => "Using page settings (saved locally).",
        UiLocale::Zh => "正在使用页面设置（保存在本机）。",
    };
    let status_off = match locale {
        UiLocale::En => "Using default settings.",
        UiLocale::Zh => "正在使用默认设置。",
    };
    let save_label = match locale {
        UiLocale::En => "Save",
        UiLocale::Zh => "保存",
    };
    let reset_label = match locale {
        UiLocale::En => "Reset to defaults",
        UiLocale::Zh => "恢复默认",
    };
    let cancel_label = match locale {
        UiLocale::En => "Cancel",
        UiLocale::Zh => "取消",
    };
    let mut reset = button(
        "reset_settings",
        reset_label,
        false,
        true,
        false,
        reset_label,
    );
    reset["disabled"] = json!(!opts.has_overrides);
    let mut settings_header = vec![
        muted_text(if opts.has_overrides {
            status_on
        } else {
            status_off
        }),
        json!({
            "type": "box",
            "direction": "row",
            "gap": 4,
            "children": [
                button("save_settings", save_label, true, false, false, save_label),
                reset,
                button("settings_back", cancel_label, false, true, false, cancel_label)
            ]
        }),
    ];
    if let Some(err) = &session.last_error {
        settings_header.push(error_text(err));
    }
    if let Some(notice) = &session.notice {
        settings_header.push(notice_text(notice));
    }
    children.push(json!({
        "type": "box",
        "style": "surface",
        "gap": 4,
        "children": settings_header
    }));

    let tab_titles = settings_tab_titles(locale);
    let model = build_model_tab(opts, draft, locale);
    let fim = build_completion_tab(draft, locale);
    let embeddings = build_embeddings_tab(draft, locale);
    let agent = build_agent_tab(opts, draft, locale);
    let rules = build_rules_tab(draft, locale);
    let logs = build_logs_tab(opts, locale);

    let active_tab = opts.settings_tab.min(tab_titles.len() - 1);
    let mut tab_buttons = Vec::new();
    for (index, title) in tab_titles.iter().enumerate() {
        let active = index == active_tab;
        tab_buttons.push(button(
            &format!("settings_tab:{index}"),
            title,
            active,
            !active,
            true,
            title,
        ));
    }
    children.push(json!({
        "type": "box",
        "id": "settings_tabs",
        "direction": "row",
        "gap": 4,
        "children": tab_buttons
    }));
    let sections = [
        (tab_titles[0], model),
        (tab_titles[1], fim),
        (tab_titles[2], embeddings),
        (tab_titles[3], agent),
        (tab_titles[4], rules),
        (tab_titles[5], logs),
    ];
    let (title, body) = sections
        .into_iter()
        .nth(active_tab)
        .unwrap_or_else(|| (tab_titles[0], Vec::new()));
    children.push(settings_section(title, body));

    children.push(muted_text(match locale {
        UiLocale::En => "All non-secret settings are saved locally in panel-settings.json. API keys stay in the Winc credential store — set them in Winc → Settings → Plugins → Winc Complete.",
        UiLocale::Zh => "所有非密钥设置都保存在本机 panel-settings.json。API Key 仍保存在 Winc 凭据库——请在 Winc → 设置 → 插件 → Winc Complete 中填写。",
    }));

    json!({
        "type": "box",
        "id": "settings_form",
        "grow": true,
        "gap": 8,
        "children": children
    })
}
