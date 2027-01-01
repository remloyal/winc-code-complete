use serde::{Deserialize, Serialize};

use crate::chat::llm::ModelInfo;
use crate::config::{PluginConfig, Provider};

use super::model::ModelProfile;
use super::storage::SavedPanelSettings;

/// A provider service profile shown as a card in the Model & service settings tab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderProfile {
    pub id: String,
    pub name: String,
    /// One of `PROVIDER_VALUES` (`deepseek` / `codestral` / `ollama` / `custom` / `anthropic`).
    pub provider: String,
    pub base_url: String,
    /// Default chat model id (must match one of `models`).
    pub chat_model: String,
    /// Default inline-completion model id; empty means use `chat_model`.
    pub completion_model: String,
    pub models: Vec<ModelProfile>,
}

/// Applies the active profile's provider, base URL, models and context window to `config`.
pub fn apply_profile_to_config(profile: &ProviderProfile, config: &mut PluginConfig) {
    if !profile.provider.trim().is_empty() {
        config.provider = Provider::parse(&profile.provider);
    }
    config.base_url = normalize_url(&profile.base_url);
    let chat = profile.chat_model.trim().to_owned();
    config.chat_model = chat.clone();
    let completion = if profile.completion_model.trim().is_empty() {
        chat.clone()
    } else {
        profile.completion_model.trim().to_owned()
    };
    config.model_override = completion;
    if let Some(model) = profile
        .models
        .iter()
        .find(|model| !chat.is_empty() && model.id.trim() == chat)
    {
        if model.context_window > 0 {
            config.context_window = model.context_window;
        }
        config.max_output_tokens = model.max_output_tokens;
        config.input_text = model.input_text;
        config.input_image = model.input_image;
        config.supported_parameters = model.supported_parameters.clone();
        config.reasoning_effort = model.reasoning_selected.clone().filter(|effort| {
            model.reasoning
                && model
                    .reasoning_levels
                    .iter()
                    .any(|level| level.api_value == *effort)
        });
    }
}

/// Builds one provider profile from the effective config (used for migration and defaults).
pub fn default_provider_profiles(config: &PluginConfig) -> Vec<ProviderProfile> {
    let chat = crate::chat::llm::ChatModelConfig::resolve(config);
    let base_url = config.base_url.trim().trim_end_matches('/').to_owned();
    let chat_model = chat.model.clone();
    let completion_model = config
        .effective_model()
        .unwrap_or(chat_model.as_str())
        .to_owned();
    let mut models = vec![ModelProfile {
        id: chat_model.clone(),
        display_name: chat_model.clone(),
        context_window: config.context_window,
        max_output_tokens: config.max_output_tokens,
        input_text: config.input_text,
        input_image: config.input_image,
        reasoning: false,
        reasoning_levels: Vec::new(),
        reasoning_selected: None,
        supported_parameters: config.supported_parameters.clone(),
    }];
    if completion_model != chat_model && !completion_model.is_empty() {
        models.push(ModelProfile {
            id: completion_model.clone(),
            display_name: completion_model.clone(),
            context_window: 0,
            max_output_tokens: 0,
            input_text: true,
            input_image: false,
            reasoning: false,
            reasoning_levels: Vec::new(),
            reasoning_selected: None,
            supported_parameters: Vec::new(),
        });
    }
    let name = match config.provider {
        Provider::Custom => base_url
            .split("://")
            .nth(1)
            .and_then(|rest| rest.split('/').next())
            .filter(|host| !host.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| "Custom".to_owned()),
        Provider::DeepSeek => "DeepSeek".to_owned(),
        Provider::Codestral => "Codestral".to_owned(),
        Provider::Ollama => "Ollama".to_owned(),
        Provider::Anthropic => "Anthropic".to_owned(),
    };
    vec![ProviderProfile {
        id: "p1".to_owned(),
        name,
        provider: config.provider.as_str().to_owned(),
        base_url,
        chat_model,
        completion_model,
        models,
    }]
}

/// Returns the active profile's model matching the effective chat model (falling back to the
/// profile's first model). Used by the composer reasoning-level selector and request wiring.
pub fn active_model_profile(
    config: &PluginConfig,
    saved: Option<&SavedPanelSettings>,
) -> Option<ModelProfile> {
    let profiles = match saved.and_then(|saved| saved.provider_profiles.as_ref()) {
        Some(profiles) if !profiles.is_empty() => profiles.clone(),
        _ => default_provider_profiles(config),
    };
    let profile = saved
        .and_then(|saved| saved.active_profile.as_deref())
        .and_then(|id| profiles.iter().find(|profile| profile.id == id))
        .or_else(|| profiles.first())?;
    let chat = crate::chat::llm::ChatModelConfig::resolve(config);
    let model_id = chat.model.trim();
    profile
        .models
        .iter()
        .find(|model| !model_id.is_empty() && model.id.trim() == model_id)
        .cloned()
        .or_else(|| profile.models.first().cloned())
}

/// One selectable model in the composer quick-switch dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickModelChoice {
    pub profile_id: String,
    pub profile_name: String,
    pub model_id: String,
    pub label: String,
}

/// Flattened provider-profile models in profile/model order for the composer quick switch.
pub fn quick_model_choices(profiles: &[ProviderProfile]) -> Vec<QuickModelChoice> {
    let mut choices = Vec::new();
    for profile in profiles {
        for model in &profile.models {
            let model_id = model.id.trim();
            if model_id.is_empty() {
                continue;
            }
            let display = model.display_name.trim();
            let label = if !display.is_empty() && display != model_id {
                format!("{display} · {model_id}")
            } else {
                model_id.to_owned()
            };
            choices.push(QuickModelChoice {
                profile_id: profile.id.clone(),
                profile_name: profile.name.clone(),
                model_id: model_id.to_owned(),
                label,
            });
        }
    }
    choices
}

/// Replaces a profile's model list with the picked provider models, backfilling metadata from
/// `/models` while keeping older values when the provider omits fields and preserving custom
/// display names or image flags the user already set.
pub fn merge_picked_models(existing: &[ModelProfile], picked: &[ModelInfo]) -> Vec<ModelProfile> {
    let mut models = Vec::with_capacity(picked.len());
    for info in picked {
        let id = info.id.trim();
        if id.is_empty() {
            continue;
        }
        let old = existing.iter().find(|model| model.id.trim() == id);
        let old_name = old.map(|model| model.display_name.trim()).unwrap_or("");
        let api_name = info.display_name.trim();
        let display_name = if !old_name.is_empty() && old_name != id {
            old_name.to_owned()
        } else if !api_name.is_empty() {
            api_name.to_owned()
        } else if !old_name.is_empty() {
            old_name.to_owned()
        } else {
            id.to_owned()
        };
        let context_window = if info.context_window > 0 {
            info.context_window
        } else {
            old.map(|model| model.context_window).unwrap_or(0)
        };
        let max_output_tokens = if info.max_output_tokens > 0 {
            info.max_output_tokens
        } else {
            old.map(|model| model.max_output_tokens).unwrap_or(0)
        };
        let input_text = info.input_text && old.map(|model| model.input_text).unwrap_or(true);
        let input_image = info.input_image || old.map(|model| model.input_image).unwrap_or(false);
        let reasoning_levels = if info.reasoning_levels.is_empty() {
            old.map(|model| model.reasoning_levels.clone())
                .unwrap_or_default()
        } else {
            info.reasoning_levels.clone()
        };
        let reasoning = info.reasoning
            || !reasoning_levels.is_empty()
            || old.map(|model| model.reasoning).unwrap_or(false);
        let reasoning_selected = old
            .and_then(|model| model.reasoning_selected.clone())
            .filter(|effort| {
                reasoning
                    && reasoning_levels
                        .iter()
                        .any(|level| level.api_value == *effort)
            });
        let supported_parameters = if info.supported_parameters.is_empty() {
            old.map(|model| model.supported_parameters.clone())
                .unwrap_or_default()
        } else {
            info.supported_parameters.clone()
        };
        models.push(ModelProfile {
            id: id.to_owned(),
            display_name,
            context_window,
            max_output_tokens,
            input_text,
            input_image,
            reasoning,
            reasoning_levels,
            reasoning_selected,
            supported_parameters,
        });
    }
    models
}

pub(super) fn normalize_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_owned()
}
