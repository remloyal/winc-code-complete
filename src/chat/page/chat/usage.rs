use crate::autocomplete::generate::TokenUsage;
use crate::i18n::UiLocale;

/// Formats an elapsed duration for display (partial seconds round up to the next second).
pub(crate) fn format_duration_ms(ms: u64, locale: UiLocale) -> String {
    let secs = ms.div_ceil(1000).max(1);
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    match locale {
        UiLocale::En => {
            if hours > 0 {
                format!("{hours}h {minutes}m")
            } else if minutes > 0 {
                format!("{minutes}m {seconds}s")
            } else {
                format!("{seconds}s")
            }
        }
        UiLocale::Zh => {
            if hours > 0 {
                format!("{hours} 小时 {minutes} 分")
            } else if minutes > 0 {
                format!("{minutes} 分 {seconds} 秒")
            } else {
                format!("{seconds} 秒")
            }
        }
    }
}

pub(super) fn has_usage(usage: &TokenUsage) -> bool {
    usage.prompt_tokens
        + usage.completion_tokens
        + usage.cache_hit_tokens
        + usage.cache_miss_tokens
        + usage.cache_write_tokens
        > 0
}

/// Per-message token usage line shown under an assistant reply.
pub(super) fn usage_label(usage: &TokenUsage, locale: UiLocale) -> String {
    let base = match locale {
        UiLocale::En => format!(
            "Tokens: {} in / {} out",
            usage.prompt_tokens, usage.completion_tokens
        ),
        UiLocale::Zh => format!(
            "Token：输入 {} / 输出 {}",
            usage.prompt_tokens, usage.completion_tokens
        ),
    };
    let has_cache = usage.cache_hit_tokens
        + usage.cache_miss_tokens
        + usage.cache_write_tokens
        > 0;
    if !has_cache {
        return base;
    }
    match locale {
        UiLocale::En => {
            let mut line = format!(
                "{base} · cache {} hit / {} miss",
                usage.cache_hit_tokens, usage.cache_miss_tokens
            );
            if usage.cache_write_tokens > 0 {
                line.push_str(&format!(" / {} write", usage.cache_write_tokens));
            }
            line
        }
        UiLocale::Zh => {
            let mut line = format!(
                "{base} · 缓存命中 {} / 未命中 {}",
                usage.cache_hit_tokens, usage.cache_miss_tokens
            );
            if usage.cache_write_tokens > 0 {
                line.push_str(&format!(" / 写入 {}", usage.cache_write_tokens));
            }
            line
        }
    }
}
