use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// OAuth settings parsed from an MCP server entry (`"auth": "oauth"`, `"oauth": true` or
/// `"oauth": { ... }`).
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct McpOAuthConfig {
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub authorization_url: Option<String>,
    pub token_url: Option<String>,
    pub registration_url: Option<String>,
    pub scopes: Vec<String>,
    pub redirect_port: Option<u16>,
}

impl fmt::Debug for McpOAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpOAuthConfig")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("authorization_url", &self.authorization_url)
            .field("token_url", &self.token_url)
            .field("registration_url", &self.registration_url)
            .field("scopes", &self.scopes)
            .field("redirect_port", &self.redirect_port)
            .finish()
    }
}

/// Extracts OAuth settings from an MCP server config entry.
pub fn oauth_config_from_entry(entry: &Map<String, Value>) -> Option<McpOAuthConfig> {
    match entry.get("oauth") {
        Some(Value::Object(map)) => Some(parse_oauth_fields(map)),
        Some(Value::Bool(true)) => Some(McpOAuthConfig::default()),
        Some(Value::String(text)) if text.trim().eq_ignore_ascii_case("oauth") => {
            Some(McpOAuthConfig::default())
        }
        Some(_) => None,
        None => match entry.get("auth") {
            Some(Value::String(text)) if text.trim().eq_ignore_ascii_case("oauth") => {
                Some(McpOAuthConfig::default())
            }
            _ => None,
        },
    }
}

fn parse_oauth_fields(map: &Map<String, Value>) -> McpOAuthConfig {
    let text = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|key| map.get(*key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let scopes = match map.get("scopes") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|scope| !scope.is_empty())
            .map(str::to_owned)
            .collect(),
        Some(Value::String(text)) => text.split_whitespace().map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    let redirect_port = map
        .get("redirectPort")
        .or_else(|| map.get("redirect_port"))
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port > 0);
    McpOAuthConfig {
        client_id: text(&["clientId", "client_id"]),
        client_secret: text(&["clientSecret", "client_secret"]),
        authorization_url: text(&["authorizationUrl", "authorization_url"]),
        token_url: text(&["tokenUrl", "token_url"]),
        registration_url: text(&["registrationUrl", "registration_url"]),
        scopes,
        redirect_port,
    }
}
