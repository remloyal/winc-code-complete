use std::time::Duration;

use serde_json::Value;

use crate::chat::panel_settings::ReasoningLevel;
use crate::config::{PluginConfig, Provider};

use super::stream::extract_error_message;
use super::types::{resolve_models_endpoint, ChatModelConfig};

/// One model returned by a provider's `/models` API, including the metadata that can be
/// backfilled into the service model list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub context_window: u64,
    pub max_output_tokens: u64,
    pub input_text: bool,
    pub input_image: bool,
    pub reasoning: bool,
    pub reasoning_levels: Vec<ReasoningLevel>,
    pub supported_parameters: Vec<String>,
}

impl Default for ModelInfo {
    fn default() -> Self {
        Self {
            id: String::new(),
            display_name: String::new(),
            context_window: 0,
            max_output_tokens: 0,
            input_text: true,
            input_image: false,
            reasoning: false,
            reasoning_levels: Vec::new(),
            supported_parameters: Vec::new(),
        }
    }
}

impl ModelInfo {
    pub fn from_id(id: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            display_name: id.clone(),
            id,
            ..Self::default()
        }
    }
}

fn first_text(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    })
}

fn positive_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| {
                let number = number.as_f64()?;
                (number.is_finite() && number > 0.0).then_some(number as u64)
            })
            .filter(|number| *number > 0),
        Value::String(text) => text.trim().parse::<u64>().ok().filter(|n| *n > 0),
        _ => None,
    }
}

fn first_token_limit(value: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .find_map(|key| positive_u64(value.get(*key)))
        .unwrap_or(0)
}

fn modality_strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .filter_map(Value::as_str)
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .collect()
}

fn model_modality_strings(item: &Value) -> Option<Vec<String>> {
    for pointer in ["/modalities/input", "/architecture/input_modalities"] {
        if let Some(values) = item.pointer(pointer).and_then(Value::as_array) {
            let list = modality_strings(values);
            if !list.is_empty() {
                return Some(list);
            }
        }
    }
    for key in ["input_modalities", "modalities"] {
        if let Some(values) = item.get(key).and_then(Value::as_array) {
            let list = modality_strings(values);
            if !list.is_empty() {
                return Some(list);
            }
        }
    }
    let modality = item
        .pointer("/architecture/modality")
        .and_then(Value::as_str)
        .or_else(|| item.get("modality").and_then(Value::as_str))?;
    let input = modality.split("->").next().unwrap_or(modality);
    let list: Vec<String> = input
        .split(['+', ',', '/', ' '])
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

fn model_modalities(item: &Value) -> (bool, bool) {
    if let Some(list) = model_modality_strings(item) {
        let has_text = list
            .iter()
            .any(|value| matches!(value.as_str(), "text" | "text/plain" | "input_text"));
        let has_image = list
            .iter()
            .any(|value| matches!(value.as_str(), "image" | "vision" | "image_url"));
        return (has_text, has_image);
    }
    let vision = item.get("vision").and_then(Value::as_bool).unwrap_or(false);
    (true, vision)
}

fn tag_strings(values: &[Value], nested: Option<&str>) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for value in values {
        let text = value.as_str().or_else(|| {
            nested
                .and_then(|key| value.get(key))
                .and_then(Value::as_str)
        });
        let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
            continue;
        };
        let tag = text.to_ascii_lowercase();
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    tags
}

fn parse_model_list(value: &Value, provider: Provider) -> Result<Vec<ModelInfo>, String> {
    let items = if provider == Provider::Ollama {
        value.get("models").and_then(Value::as_array)
    } else {
        value.get("data").and_then(Value::as_array)
    };
    let items = items.ok_or_else(|| "response did not contain a model list".to_owned())?;
    let mut models: Vec<ModelInfo> = Vec::new();
    for item in items {
        let name = if provider == Provider::Ollama {
            item.get("name").and_then(Value::as_str)
        } else {
            item.get("id").and_then(Value::as_str)
        };
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            continue;
        };
        if models.iter().any(|existing| existing.id == name) {
            continue;
        }
        let display_name =
            first_text(item, &["display_name", "name"]).unwrap_or_else(|| name.to_owned());
        let context_window = first_token_limit(
            item,
            &[
                "context_window",
                "context_length",
                "max_input_tokens",
                "context_size",
            ],
        );
        let context_window = if context_window > 0 {
            context_window
        } else {
            item.get("top_provider")
                .map(|top| first_token_limit(top, &["context_length", "max_input_tokens"]))
                .unwrap_or(0)
        };
        let max_output_tokens = first_token_limit(
            item,
            &["max_output_tokens", "max_completion_tokens", "max_tokens"],
        );
        let max_output_tokens = if max_output_tokens > 0 {
            max_output_tokens
        } else {
            item.get("top_provider")
                .map(|top| first_token_limit(top, &["max_completion_tokens", "max_output_tokens"]))
                .unwrap_or(0)
        };
        let (input_text, input_image) = model_modalities(item);
        let mut level_tags: Vec<String> = item
            .get("reasoning_levels")
            .and_then(Value::as_array)
            .map(|values| tag_strings(values, Some("effort")))
            .unwrap_or_default();
        if let Some(values) = item
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
        {
            for level in tag_strings(values, Some("effort")) {
                if !level_tags.contains(&level) {
                    level_tags.push(level);
                }
            }
        }
        let reasoning_levels: Vec<ReasoningLevel> = level_tags
            .into_iter()
            .map(ReasoningLevel::from_tier)
            .collect();
        let reasoning = item
            .get("reasoning")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || !reasoning_levels.is_empty();
        let supported_parameters = item
            .get("supported_parameters")
            .and_then(Value::as_array)
            .map(|values| tag_strings(values, None))
            .unwrap_or_default();
        let mut info = ModelInfo::from_id(name);
        info.display_name = display_name;
        info.context_window = context_window;
        info.max_output_tokens = max_output_tokens;
        info.input_text = input_text;
        info.input_image = input_image;
        info.reasoning = reasoning;
        info.reasoning_levels = reasoning_levels;
        info.supported_parameters = supported_parameters;
        models.push(info);
    }
    Ok(models)
}

/// Lists models offered by the configured chat provider.
pub async fn list_models(cfg: &PluginConfig, key: Option<&str>) -> Result<Vec<ModelInfo>, String> {
    let chat = ChatModelConfig::resolve(cfg);
    let provider = chat.provider;
    let base = chat.base_url.trim();
    if base.is_empty() {
        return Err("base URL is empty".to_owned());
    }
    if provider == Provider::Custom && !base.contains("://") {
        return Err("invalid base URL (include http:// or https://)".to_owned());
    }
    let endpoint = resolve_models_endpoint(provider, base);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(10))
        .user_agent(concat!("winc-complete/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("could not create HTTP client: {e}"))?;
    let mut builder = http.get(&endpoint);
    match provider {
        Provider::Anthropic => {
            if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
                builder = builder.header("x-api-key", key);
            }
            builder = builder.header("anthropic-version", "2023-06-01");
        }
        Provider::Ollama => {}
        _ => {
            if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
                builder = builder.bearer_auth(key);
            }
        }
    }
    let response = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            "request timed out after 10s".to_owned()
        } else if e.is_connect() {
            format!("connection failed: {e}")
        } else {
            e.to_string()
        }
    })?;
    let status = response.status();
    if !status.is_success() {
        let code = status.as_u16();
        let text = response.text().await.unwrap_or_default();
        let msg = extract_error_message(&text);
        let msg = if msg.trim().is_empty() {
            status
                .canonical_reason()
                .unwrap_or("request failed")
                .to_owned()
        } else {
            msg
        };
        return Err(match code {
            401 | 403 => format!("HTTP {code}: {msg} (check API key)"),
            404 => format!("HTTP 404: {msg} (check base URL)"),
            429 => format!("HTTP 429: {msg} (rate limit or quota)"),
            _ => format!("HTTP {code}: {msg}"),
        });
    }
    let text = response.text().await.map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(&text).map_err(|_| {
        let snippet: String = text.chars().take(120).collect();
        format!("invalid JSON response: {snippet}")
    })?;
    let models = parse_model_list(&value, provider)?;
    if models.is_empty() {
        return Err("provider returned no models".to_owned());
    }
    Ok(models)
}
