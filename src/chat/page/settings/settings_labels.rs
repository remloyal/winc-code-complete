use super::*;

use crate::chat::panel_settings::ACP_AGENT_VALUES;

pub(super) fn mcp_status_label(status: &str, locale: UiLocale) -> &'static str {
    match (status, locale) {
        ("connected", UiLocale::En) => "Connected",
        ("connected", UiLocale::Zh) => "已连接",
        ("failed", UiLocale::En) => "Failed",
        ("failed", UiLocale::Zh) => "连接失败",
        ("disabled", UiLocale::En) => "Disabled",
        ("disabled", UiLocale::Zh) => "已禁用",
        ("checking", UiLocale::En) => "Checking…",
        ("checking", UiLocale::Zh) => "检查中…",
        ("ok", UiLocale::En) => "Check passed",
        ("ok", UiLocale::Zh) => "检查通过",
        ("check_failed", UiLocale::En) => "Check failed",
        ("check_failed", UiLocale::Zh) => "检查失败",
        (_, UiLocale::En) => "Not connected",
        (_, UiLocale::Zh) => "未连接",
    }
}

pub(super) fn provider_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &[
            "DeepSeek",
            "Codestral",
            "Ollama (local)",
            "Custom (OpenAI-compatible)",
            "Anthropic (Claude)",
        ],
        UiLocale::Zh => &[
            "DeepSeek",
            "Codestral",
            "Ollama（本地）",
            "自定义（OpenAI 兼容）",
            "Anthropic（Claude）",
        ],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

pub(in crate::chat::page) fn approval_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Ask every time", "Auto edits", "Auto all"],
        UiLocale::Zh => &["每次询问", "自动编辑", "全部允许"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn backend_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Built-in Agent", "External ACP agent"],
        UiLocale::Zh => &["内置 Agent", "外部 ACP agent"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn engine_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Built-in loop (fallback)", "rig-agent"],
        UiLocale::Zh => &["内置循环（回退）", "rig-agent"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn acp_agent_labels(locale: UiLocale) -> Vec<String> {
    ACP_AGENT_VALUES
        .iter()
        .map(|preset| acp_agent_label(preset, locale))
        .collect()
}


pub(super) fn template_labels(locale: UiLocale) -> Vec<String> {
    let auto = match locale {
        UiLocale::En => "Auto (match model name)",
        UiLocale::Zh => "自动（按模型名匹配）",
    };
    let mut labels = vec![auto.to_owned()];
    labels.extend(TEMPLATE_VALUES.iter().skip(1).map(|s| (*s).to_owned()));
    labels
}

pub(super) fn context_size_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Compact", "Balanced", "Large"],
        UiLocale::Zh => &["精简", "均衡", "大"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn multiline_labels(locale: UiLocale) -> Vec<String> {
    let labels: &[&str] = match locale {
        UiLocale::En => &["Auto", "Always", "Never"],
        UiLocale::Zh => &["自动", "始终", "从不"],
    };
    labels.iter().map(|s| (*s).to_owned()).collect()
}

pub(super) fn field_group(label: &str, control: Value, hint: Option<&str>) -> Value {
    let mut children = vec![muted_text(label), control];
    if let Some(hint) = hint {
        children.push(muted_text(hint));
    }
    json!({ "type": "box", "gap": 2, "children": children })
}

pub(super) fn settings_section(title: &str, body: Vec<Value>) -> Value {
    let mut children = vec![bold_text(title)];
    children.extend(body);
    json!({
        "type": "box",
        "style": "surface",
        "gap": 8,
        "children": children
    })
}

pub(super) fn settings_tab_titles(locale: UiLocale) -> [&'static str; 6] {
    match locale {
        UiLocale::En => [
            "Model & service",
            "Inline completion",
            "Embeddings",
            "Agent & context",
            "Project rules",
            "Logs",
        ],
        UiLocale::Zh => [
            "模型与服务",
            "行内补全",
            "嵌入检索",
            "Agent 与上下文",
            "项目规则",
            "日志",
        ],
    }
}

pub(super) fn text_input(id: &str, value: &str, placeholder: &str) -> Value {
    json!({
        "type": "input",
        "id": id,
        "value": value,
        "placeholder": placeholder
    })
}

