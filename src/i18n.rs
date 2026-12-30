//! Minimal runtime strings for status bar labels and notices (zh-CN / en-US).

use crate::config::ConfigIssue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLocale {
    En,
    Zh,
}

impl UiLocale {
    pub fn from_tag(tag: &str) -> Self {
        if tag.trim().to_ascii_lowercase().starts_with("zh") {
            Self::Zh
        } else {
            Self::En
        }
    }

    pub fn no_key(self) -> &'static str {
        match self {
            Self::En => "No Key",
            Self::Zh => "缺少密钥",
        }
    }

    pub fn no_url(self) -> &'static str {
        match self {
            Self::En => "No URL",
            Self::Zh => "缺少地址",
        }
    }

    pub fn no_model(self) -> &'static str {
        match self {
            Self::En => "No Model",
            Self::Zh => "缺少模型",
        }
    }

    pub fn paused(self) -> &'static str {
        match self {
            Self::En => "Paused",
            Self::Zh => "已暂停",
        }
    }

    pub fn upgrade_winc(self) -> &'static str {
        match self {
            Self::En => "Upgrade Winc",
            Self::Zh => "请升级 Winc",
        }
    }

    pub fn notice_protected_file(self) -> &'static str {
        match self {
            Self::En => "Winc Complete: this file is protected and is not sent to the model",
            Self::Zh => "Winc Complete：该文件受保护，不会发送给模型",
        }
    }

    pub fn notice_upgrade(self) -> &'static str {
        match self {
            Self::En => "Winc Complete needs a newer Winc with inline ghost-text support",
            Self::Zh => "Winc Complete 需要支持行内补全的新版 Winc",
        }
    }

    pub fn notice_missing_key(self, provider: &str) -> String {
        match self {
            Self::En => format!(
                "Winc Complete: add the {provider} API key in Settings → Plugins → Winc Complete"
            ),
            Self::Zh => {
                format!("Winc Complete：请在 设置 → 插件 → Winc Complete 中填写 {provider} API Key")
            }
        }
    }

    pub fn notice_config_issue(self, issue: ConfigIssue, provider: &str) -> String {
        let what = match issue {
            ConfigIssue::MissingBaseUrl => match self {
                Self::En => "Base URL",
                Self::Zh => "Base URL",
            },
            ConfigIssue::MissingModel => match self {
                Self::En => "Model",
                Self::Zh => "模型",
            },
            ConfigIssue::MissingApiKey => match self {
                Self::En => "API Key",
                Self::Zh => "API Key",
            },
        };
        match self {
            Self::En => format!(
                "Winc Complete: set {what} for {provider} in Settings → Plugins → Winc Complete"
            ),
            Self::Zh => format!(
                "Winc Complete：请在 设置 → 插件 → Winc Complete 中设置 {provider} 的 {what}"
            ),
        }
    }
}
