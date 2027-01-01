use serde_json::Value;

use super::{provider::Provider, types::PluginConfig};

/// Secret setting keys declared as `secret` in plugin.json; a role config `apiKey` must name one.
pub const ALLOWED_SECRET_KEYS: &[&str] = &[
    "deepseekApiKey",
    "codestralApiKey",
    "customApiKey",
    "anthropicApiKey",
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleModel {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub template: Option<String>,
    pub api_key: Option<String>,
}

/// Reads the first model entry with `role_name` (`"autocomplete"`, `"chat"`, ...) from a
/// Continue-style JSON config `{ "models": [ { "roles": [...], ... } ] }`.
pub fn load_role(path: &str, role_name: &str) -> Result<Option<RoleModel>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let Some(models) = value.get("models").and_then(Value::as_array) else {
        return Ok(None);
    };
    for model in models {
        let matches_role = match model.get("roles") {
            Some(Value::Array(roles)) => roles.iter().any(|r| r.as_str() == Some(role_name)),
            Some(Value::String(role)) => role == role_name,
            _ => false,
        };
        if !matches_role {
            continue;
        }
        let field = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| model.get(*k).and_then(Value::as_str))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        return Ok(Some(RoleModel {
            provider: field(&["provider"]),
            model: field(&["model"]),
            base_url: field(&["baseUrl", "base_url", "apiBase", "api_base"]),
            template: field(&["template"]),
            api_key: field(&["apiKey", "api_key"]),
        }));
    }
    Ok(None)
}

pub fn load_autocomplete_role(path: &str) -> Result<Option<RoleModel>, String> {
    load_role(path, "autocomplete")
}

/// Applies the `autocomplete` role model (when a config file is configured) on top of settings.
/// Returns the secret setting key to read via `winc/getSecret` for the effective provider.
pub fn apply_autocomplete_role(cfg: &mut PluginConfig) -> Option<String> {
    let mut api_key_setting = cfg.provider.api_key_secret_key().map(str::to_owned);
    let path = cfg.config_file.trim();
    if path.is_empty() {
        return api_key_setting;
    }
    match load_autocomplete_role(path) {
        Ok(Some(role)) => {
            if let Some(provider) = &role.provider {
                cfg.provider = Provider::parse(provider);
            }
            if let Some(model) = &role.model {
                cfg.model_override = model.clone();
            }
            if let Some(base_url) = &role.base_url {
                cfg.base_url = base_url.trim().trim_end_matches('/').to_owned();
            }
            if let Some(template) = &role.template {
                cfg.template = template.to_ascii_lowercase();
            }
            let explicit = role
                .api_key
                .filter(|k| ALLOWED_SECRET_KEYS.contains(&k.as_str()));
            api_key_setting =
                explicit.or_else(|| cfg.provider.api_key_secret_key().map(str::to_owned));
        }
        Ok(None) => {}
        Err(error) => crate::log_warn!("config file {}: {}", path, error),
    }
    api_key_setting
}
