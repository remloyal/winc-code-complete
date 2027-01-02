//! Approximate token cost estimation and context-window hints for chat models.

use std::collections::HashMap;
use std::path::Path;

use crate::autocomplete::generate::TokenUsage;

/// Prices in USD per 1 million tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPrice {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub cache_read_per_million: f64,
    pub cache_write_per_million: f64,
}

/// approximate list prices; override via pricing file
const fn price(
    input_per_million: f64,
    output_per_million: f64,
    cache_read_per_million: f64,
    cache_write_per_million: f64,
) -> ModelPrice {
    ModelPrice {
        input_per_million,
        output_per_million,
        cache_read_per_million,
        cache_write_per_million,
    }
}

/// approximate list prices; override via pricing file
const BUILTIN_PRICES: &[(&str, ModelPrice)] = &[
    // Anthropic (cache write is 1.25x input, cache read is 0.1x input)
    ("claude-opus-4", price(15.0, 75.0, 1.5, 18.75)),
    ("claude-sonnet-4", price(3.0, 15.0, 0.3, 3.75)),
    ("claude-3-7-sonnet", price(3.0, 15.0, 0.3, 3.75)),
    ("claude-3-5-sonnet", price(3.0, 15.0, 0.3, 3.75)),
    ("claude-3-5-haiku", price(0.8, 4.0, 0.08, 1.0)),
    // OpenAI
    ("gpt-4o-mini", price(0.15, 0.6, 0.075, 0.0)),
    ("gpt-4o", price(2.5, 10.0, 1.25, 0.0)),
    ("gpt-4.1", price(2.0, 8.0, 0.5, 0.0)),
    ("o3", price(2.0, 8.0, 0.5, 0.0)),
    ("o4-mini", price(1.1, 4.4, 0.275, 0.0)),
    // DeepSeek (cache miss is billed at input price)
    ("deepseek-reasoner", price(0.55, 2.19, 0.14, 0.55)),
    ("deepseek-chat", price(0.27, 1.1, 0.07, 0.27)),
    ("deepseek-flash", price(0.27, 1.1, 0.07, 0.27)),
    // Mistral
    ("codestral", price(0.2, 0.6, 0.02, 0.2)),
    // Google Gemini (approximate; caching varies by tier)
    ("gemini-2.5-pro", price(1.25, 10.0, 0.3125, 0.0)),
    ("gemini-2.5-flash", price(0.3, 2.5, 0.075, 0.0)),
    ("gemini-2.0-flash", price(0.1, 0.4, 0.025, 0.0)),
    ("gemini-1.5-pro", price(1.25, 5.0, 0.3125, 0.0)),
    ("gemini-1.5-flash", price(0.075, 0.3, 0.01875, 0.0)),
    // Qwen (approximate hosted prices; local Ollama models are effectively free)
    ("qwen2.5-coder", price(0.2, 0.8, 0.04, 0.2)),
    ("qwen-max", price(1.6, 6.4, 0.4, 1.6)),
    ("qwen-plus", price(0.4, 1.2, 0.1, 0.4)),
    ("qwen", price(0.4, 1.2, 0.1, 0.4)),
];

/// Looks up approximate list prices by case-insensitive substring match.
/// More specific model names are listed first so `gpt-4o-mini` wins over `gpt-4o`.
pub fn builtin_price(model: &str) -> Option<ModelPrice> {
    let needle = model.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    BUILTIN_PRICES
        .iter()
        .find(|(name, _)| needle.contains(name))
        .map(|(_, p)| p.clone())
}

/// Reads `<workspace>/.winc-complete/pricing.json`.
/// Accepts `{ "models": { "<name>": {...} } }` or a flat `{ "<name>": {...} }` object.
/// Missing fields default to 0, except cache prices derived from input.
/// Returns an empty map when the file is absent or invalid.
pub fn load_pricing_overrides(workspace_root: &Path) -> HashMap<String, ModelPrice> {
    let path = workspace_root.join(".winc-complete").join("pricing.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    let Some(obj) = value.as_object() else {
        return HashMap::new();
    };
    let models = obj.get("models").and_then(|v| v.as_object()).unwrap_or(obj);

    let mut out = HashMap::new();
    for (name, raw) in models {
        let Some(fields) = raw.as_object() else {
            continue;
        };
        let num = |key: &str| {
            fields
                .get(key)
                .and_then(|v| v.as_f64())
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        let input = num("input").unwrap_or(0.0);
        let output = num("output").unwrap_or(0.0);
        let cache_read = num("cache_read").unwrap_or(input * 0.1);
        let cache_write = num("cache_write").unwrap_or(input * 1.25);
        out.insert(
            name.clone(),
            ModelPrice {
                input_per_million: input,
                output_per_million: output,
                cache_read_per_million: cache_read,
                cache_write_per_million: cache_write,
            },
        );
    }
    out
}

/// Resolves a model's price: exact override, then substring override, then builtin.
pub fn price_for(model: &str, overrides: &HashMap<String, ModelPrice>) -> Option<ModelPrice> {
    let needle = model.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }

    if let Some((_, p)) = overrides
        .iter()
        .find(|(k, _)| k.trim().to_ascii_lowercase() == needle)
    {
        return Some(p.clone());
    }

    let mut best: Option<(usize, &ModelPrice)> = None;
    for (k, p) in overrides {
        let key = k.trim().to_ascii_lowercase();
        if !key.is_empty() && needle.contains(&key) && best.is_none_or(|(len, _)| key.len() > len) {
            best = Some((key.len(), p));
        }
    }
    if let Some((_, p)) = best {
        return Some(p.clone());
    }

    builtin_price(&needle)
}

/// Estimates USD cost for one usage record.
/// When `prompt_tokens` is non-zero it is treated as total input, with cache hits
/// billed at cache-read price, cache writes at cache-write price and the remainder
/// at input price (no double billing). Missing/zero cache prices fall back to input.
pub fn estimate_cost_usd(price: &ModelPrice, usage: &TokenUsage) -> f64 {
    let prompt = usage.prompt_tokens as f64;
    let cache_hit = usage.cache_hit_tokens as f64;
    let cache_miss = usage.cache_miss_tokens as f64;
    let cache_write = usage.cache_write_tokens as f64;
    let completion = usage.completion_tokens as f64;

    let cache_read_price = if price.cache_read_per_million > 0.0 {
        price.cache_read_per_million
    } else {
        price.input_per_million
    };
    let cache_write_price = if price.cache_write_per_million > 0.0 {
        price.cache_write_per_million
    } else {
        price.input_per_million
    };

    let input_cost = if prompt > 0.0 {
        let hit = cache_hit.min(prompt).max(0.0);
        let write = cache_write.min((prompt - hit).max(0.0)).max(0.0);
        let uncached = (prompt - hit - write).max(0.0);
        hit * cache_read_price + write * cache_write_price + uncached * price.input_per_million
    } else if cache_hit > 0.0 || cache_miss > 0.0 || cache_write > 0.0 {
        let write = cache_write.min(cache_miss.max(0.0)).max(0.0);
        let uncached_miss = (cache_miss - write).max(0.0);
        cache_hit * cache_read_price
            + write * cache_write_price
            + uncached_miss * price.input_per_million
    } else {
        0.0
    };
    let output_cost = completion * price.output_per_million;

    let total = (input_cost + output_cost) / 1_000_000.0;
    if total.is_finite() && total > 0.0 {
        total
    } else {
        0.0
    }
}

/// Formats a USD cost: tiny values as `< $0.0001`, otherwise 4 decimals
/// (6 decimals below $0.001 to keep meaningful digits).
pub fn format_cost_usd(cost: f64) -> String {
    let cost = if cost.is_finite() && cost > 0.0 {
        cost
    } else {
        0.0
    };
    if cost < 0.0001 {
        "< $0.0001".to_owned()
    } else if cost < 0.001 {
        format!("${cost:.6}")
    } else {
        format!("${cost:.4}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextStatus {
    pub used_tokens: u64,
    pub window_tokens: u64,
    pub percent: u8,
    pub remaining_tokens: u64,
}

/// Maps a model name (case-insensitive substring) to an approximate context window.
pub fn context_window_for(model: &str) -> u64 {
    let m = model.trim().to_ascii_lowercase();
    if m.contains("claude") {
        200_000
    } else if m.contains("gemini") {
        1_000_000
    } else if m.contains("codestral") || m.contains("qwen") {
        32_768
    } else if m.contains("llama") {
        8_192
    } else if m.contains("deepseek") {
        64_000
    } else if m.contains("gpt-3.5") {
        16_384
    } else {
        128_000
    }
}

/// Context window for a model: explicit `override_tokens` when positive, otherwise
/// inferred from the model name.
pub fn context_window_for_model(model: &str, override_tokens: u64) -> u64 {
    if override_tokens > 0 {
        override_tokens
    } else {
        context_window_for(model)
    }
}

/// Computes context usage for a model with an optional explicit window override.
pub fn context_usage(model: &str, override_tokens: u64, used_tokens: u64) -> ContextStatus {
    let window_tokens = context_window_for_model(model, override_tokens);
    let percent = if window_tokens == 0 {
        0
    } else {
        let rounded =
            (used_tokens as u128 * 100 + (window_tokens as u128) / 2) / window_tokens as u128;
        rounded.min(100) as u8
    };
    ContextStatus {
        used_tokens,
        window_tokens,
        percent,
        remaining_tokens: window_tokens.saturating_sub(used_tokens),
    }
}

/// Computes context usage; percent is rounded and clamped to 0..=100.
#[allow(dead_code)]
pub fn context_status(model: &str, used_tokens: u64) -> ContextStatus {
    context_usage(model, 0, used_tokens)
}

/// Rough token estimate for text: ~4 ASCII chars per token and ~1.5 non-ASCII
/// (e.g. CJK) chars per token. This is only an approximation, not a tokenizer.
pub fn estimate_tokens_text(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }
    let weight: f64 = text
        .chars()
        .map(|c| if c.is_ascii() { 1.0 } else { 2.7 })
        .sum();
    (weight / 4.0).ceil() as u64
}

fn format_token_count(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        let s = format!("{:.1}", tokens as f64 / 1_000_000.0);
        format!("{}M", s.trim_end_matches(".0"))
    } else if tokens >= 1_000 {
        let s = format!("{:.1}", tokens as f64 / 1_000.0);
        format!("{}k", s.trim_end_matches(".0"))
    } else {
        tokens.to_string()
    }
}

/// Formats a one-line context usage hint, e.g.
/// `Context: 12.3k / 128k tokens (10%)`.
pub fn format_context_hint(status: &ContextStatus, locale_zh: bool) -> String {
    let used = format_token_count(status.used_tokens);
    let window = format_token_count(status.window_tokens);
    if locale_zh {
        format!("上下文：{used} / {window} tokens（{}%）", status.percent)
    } else {
        format!("Context: {used} / {window} tokens ({}%)", status.percent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_root(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("winc_complete_cost_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn builtin_price_matches_specific_first_case_insensitive() {
        let sonnet4 = builtin_price("claude-sonnet-4-20250514").unwrap();
        assert_eq!(sonnet4.input_per_million, 3.0);
        assert_eq!(sonnet4.output_per_million, 15.0);
        assert_eq!(sonnet4.cache_read_per_million, 0.3);

        let haiku = builtin_price("CLAUDE-3-5-HAIKU").unwrap();
        assert_eq!(haiku.input_per_million, 0.8);

        let mini = builtin_price("gpt-4o-mini").unwrap();
        assert_eq!(mini.input_per_million, 0.15);
        let gpt4o = builtin_price("gpt-4o").unwrap();
        assert_eq!(gpt4o.input_per_million, 2.5);

        let ds = builtin_price("deepseek-chat").unwrap();
        assert_eq!(ds.output_per_million, 1.1);
        assert_eq!(
            builtin_price("codestral-latest").unwrap().input_per_million,
            0.2
        );

        assert!(builtin_price("unknown-model").is_none());
        assert!(builtin_price("").is_none());
    }

    #[test]
    fn pricing_overrides_load_and_match() {
        let root = temp_root("overrides");
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(
            root.join(".winc-complete/pricing.json"),
            r#"{
                "models": {
                    "My-Model": {"input": 1.0, "output": 2.0, "cache_read": 0.1, "cache_write": 1.25},
                    "partial-model": {"input": 4.0},
                    "gpt-4o": {"input": 9.0, "output": 18.0}
                }
            }"#,
        )
        .unwrap();

        let overrides = load_pricing_overrides(&root);
        assert_eq!(overrides.len(), 3);

        let my = overrides.get("My-Model").unwrap();
        assert_eq!(my.input_per_million, 1.0);
        assert_eq!(my.output_per_million, 2.0);
        assert_eq!(my.cache_read_per_million, 0.1);
        assert_eq!(my.cache_write_per_million, 1.25);

        // Missing cache prices derive from input.
        let partial = overrides.get("partial-model").unwrap();
        assert_eq!(partial.output_per_million, 0.0);
        assert!((partial.cache_read_per_million - 0.4).abs() < 1e-9);
        assert!((partial.cache_write_per_million - 5.0).abs() < 1e-9);

        // Exact override wins over builtin, case-insensitive.
        let exact = price_for("my-model", &overrides).unwrap();
        assert_eq!(exact.input_per_million, 1.0);
        assert_eq!(price_for("MY-MODEL", &overrides).unwrap(), exact);

        // Substring override wins over builtin for a longer model id.
        let gpt = price_for("openai/gpt-4o-2024-11-20", &overrides).unwrap();
        assert_eq!(gpt.input_per_million, 9.0);

        // Builtin fallback when no override matches.
        let builtin = price_for("claude-3-5-sonnet-20241022", &overrides).unwrap();
        assert_eq!(builtin.input_per_million, 3.0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pricing_overrides_direct_format_and_failures() {
        let root = temp_root("direct");
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(
            root.join(".winc-complete/pricing.json"),
            r#"{"direct-model": {"input": 2.0, "output": 3.0}}"#,
        )
        .unwrap();
        let overrides = load_pricing_overrides(&root);
        assert_eq!(
            overrides.get("direct-model").unwrap().output_per_million,
            3.0
        );

        // Malformed JSON yields an empty map.
        fs::write(root.join(".winc-complete/pricing.json"), "{ not json").unwrap();
        assert!(load_pricing_overrides(&root).is_empty());

        // Missing file yields an empty map.
        let missing = temp_root("missing");
        assert!(load_pricing_overrides(&missing).is_empty());

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&missing);
    }

    #[test]
    fn cost_does_not_double_bill_cache() {
        let p = price(3.0, 15.0, 0.3, 3.75);
        let usage = TokenUsage {
            cache_write_tokens: 0,
            prompt_tokens: 1_000_000,
            completion_tokens: 500_000,
            cache_hit_tokens: 200_000,
            cache_miss_tokens: 800_000,
        };
        // 0.2M cache read * 0.3 + 0.8M input * 3 + 0.5M output * 15
        let expected = 0.06 + 2.4 + 7.5;
        assert!((estimate_cost_usd(&p, &usage) - expected).abs() < 1e-9);

        // With prompt_tokens == 0, cache buckets are billed directly.
        let cache_only = TokenUsage {
            cache_write_tokens: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_hit_tokens: 100_000,
            cache_miss_tokens: 200_000,
        };
        let expected = 0.1 * 0.3 + 0.2 * 3.0;
        assert!((estimate_cost_usd(&p, &cache_only) - expected).abs() < 1e-9);

        let empty = TokenUsage::default();
        assert_eq!(estimate_cost_usd(&p, &empty), 0.0);
    }

    #[test]
    fn bills_cache_writes_and_falls_back_to_input_price() {
        let p = price(3.0, 15.0, 0.3, 3.75);
        let usage = TokenUsage {
            cache_write_tokens: 100_000,
            prompt_tokens: 1_000_000,
            completion_tokens: 500_000,
            cache_hit_tokens: 200_000,
            cache_miss_tokens: 800_000,
        };
        // 0.2M cache read * 0.3 + 0.1M cache write * 3.75 + 0.7M input * 3 + 0.5M output * 15
        let expected = 0.06 + 0.375 + 2.1 + 7.5;
        assert!((estimate_cost_usd(&p, &usage) - expected).abs() < 1e-9);

        // Write tokens clamp to the remaining prompt tokens (input never negative).
        let clamped = TokenUsage {
            cache_write_tokens: 2_000_000,
            prompt_tokens: 500_000,
            completion_tokens: 0,
            cache_hit_tokens: 100_000,
            cache_miss_tokens: 0,
        };
        let expected = 0.1 * 0.3 + 0.4 * 3.75;
        assert!((estimate_cost_usd(&p, &clamped) - expected).abs() < 1e-9);

        // Zero/absent cache prices fall back to the input price.
        let no_cache_prices = price(2.0, 8.0, 0.0, 0.0);
        let usage = TokenUsage {
            cache_write_tokens: 100_000,
            prompt_tokens: 500_000,
            completion_tokens: 0,
            cache_hit_tokens: 200_000,
            cache_miss_tokens: 300_000,
        };
        let expected = 0.5 * 2.0;
        assert!((estimate_cost_usd(&no_cache_prices, &usage) - expected).abs() < 1e-9);

        // Without prompt_tokens, write tokens are carved out of cache_miss.
        let write_only = TokenUsage {
            cache_write_tokens: 50_000,
            prompt_tokens: 0,
            completion_tokens: 0,
            cache_hit_tokens: 20_000,
            cache_miss_tokens: 100_000,
        };
        let expected = 0.02 * 0.3 + 0.05 * 3.75 + 0.05 * 3.0;
        assert!((estimate_cost_usd(&p, &write_only) - expected).abs() < 1e-9);
    }

    #[test]
    fn pricing_override_applies_to_cache_write_bills() {
        let root = temp_root("cache_write_override");
        fs::create_dir_all(root.join(".winc-complete")).unwrap();
        fs::write(
            root.join(".winc-complete/pricing.json"),
            r#"{"models": {"claude-x": {"input": 2.0, "output": 4.0, "cache_read": 0.2, "cache_write": 5.0}}}"#,
        )
        .unwrap();
        let overrides = load_pricing_overrides(&root);
        let p = price_for("claude-x", &overrides).unwrap();
        assert_eq!(p.cache_write_per_million, 5.0);
        let usage = TokenUsage {
            cache_write_tokens: 200_000,
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            cache_hit_tokens: 300_000,
            cache_miss_tokens: 700_000,
        };
        // 0.3M cache read * 0.2 + 0.2M cache write * 5 + 0.5M input * 2
        let expected = 0.06 + 1.0 + 1.0;
        assert!((estimate_cost_usd(&p, &usage) - expected).abs() < 1e-9);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn format_cost_thresholds() {
        assert_eq!(format_cost_usd(0.0), "< $0.0001");
        assert_eq!(format_cost_usd(0.00005), "< $0.0001");
        assert_eq!(format_cost_usd(0.000123), "$0.000123");
        assert_eq!(format_cost_usd(0.0012), "$0.0012");
        assert_eq!(format_cost_usd(1.23456), "$1.2346");
        assert_eq!(format_cost_usd(-1.0), "< $0.0001");
    }

    #[test]
    fn context_windows_and_clamp() {
        assert_eq!(context_window_for("claude-sonnet-4"), 200_000);
        assert_eq!(context_window_for("gpt-4o-mini"), 128_000);
        assert_eq!(context_window_for("gpt-4.1"), 128_000);
        assert_eq!(context_window_for("o3-mini"), 128_000);
        assert_eq!(context_window_for("gpt-3.5-turbo"), 16_384);
        assert_eq!(context_window_for("deepseek-chat"), 64_000);
        assert_eq!(context_window_for("qwen2.5-coder:7b"), 32_768);
        assert_eq!(context_window_for("llama-3.1-8b"), 8_192);
        assert_eq!(context_window_for("codestral-latest"), 32_768);
        assert_eq!(context_window_for("gemini-2.5-pro"), 1_000_000);
        assert_eq!(context_window_for("mystery-model"), 128_000);

        let ok = context_status("gpt-4o", 12_300);
        assert_eq!(ok.window_tokens, 128_000);
        assert_eq!(ok.percent, 10);
        assert_eq!(ok.remaining_tokens, 115_700);

        let full = context_status("claude-sonnet-4", 250_000);
        assert_eq!(full.percent, 100);
        assert_eq!(full.remaining_tokens, 0);

        let zero = context_status("claude-sonnet-4", 0);
        assert_eq!(zero.percent, 0);
        assert_eq!(zero.remaining_tokens, 200_000);
    }

    #[test]
    fn context_override_and_usage_helper() {
        assert_eq!(context_window_for_model("claude-sonnet-4", 0), 200_000);
        assert_eq!(context_window_for_model("claude-sonnet-4", 32_768), 32_768);
        assert_eq!(context_window_for_model("mystery", 4096), 4096);

        let status = context_usage("gpt-4o", 32_000, 16_000);
        assert_eq!(status.window_tokens, 32_000);
        assert_eq!(status.used_tokens, 16_000);
        assert_eq!(status.percent, 50);
        assert_eq!(status.remaining_tokens, 16_000);

        let capped = context_usage("gpt-4o", 10_000, 25_000);
        assert_eq!(capped.percent, 100);
        assert_eq!(capped.remaining_tokens, 0);

        // No override falls back to the model heuristic.
        let heuristic = context_usage("claude-sonnet-4", 0, 50_000);
        assert_eq!(heuristic.window_tokens, 200_000);
        assert_eq!(heuristic.percent, 25);
    }

    #[test]
    fn token_estimate_ascii_and_cjk() {
        assert_eq!(estimate_tokens_text(""), 0);
        assert_eq!(estimate_tokens_text("hello world"), 3); // 11 chars / 4 -> ceil 3
        assert_eq!(estimate_tokens_text(&"a".repeat(1000)), 250);
        assert_eq!(estimate_tokens_text("你好世界"), 3); // 4 * 2.7 / 4 = 2.7 -> ceil 3
        let mixed = "hello 你好";
        assert_eq!(estimate_tokens_text(mixed), 3); // (6 + 2 * 2.7) / 4 = 2.85 -> ceil 3
    }

    #[test]
    fn context_hint_locales() {
        let status = ContextStatus {
            used_tokens: 12_300,
            window_tokens: 128_000,
            percent: 10,
            remaining_tokens: 115_700,
        };
        assert_eq!(
            format_context_hint(&status, false),
            "Context: 12.3k / 128k tokens (10%)"
        );
        assert_eq!(
            format_context_hint(&status, true),
            "上下文：12.3k / 128k tokens（10%）"
        );
    }
}
