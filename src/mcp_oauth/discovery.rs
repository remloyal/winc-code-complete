use std::time::Duration;

use serde_json::{json, Value};

use super::config::McpOAuthConfig;
use super::util::{clip_text, HTTP_TIMEOUT};

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Discovery {
    pub(super) authorization_endpoint: String,
    pub(super) token_endpoint: String,
    pub(super) registration_endpoint: Option<String>,
    pub(super) scopes_supported: Vec<String>,
    pub(super) code_challenge_methods_supported: Option<Vec<String>>,
}

pub(super) struct RegisteredClient {
    pub(super) client_id: String,
    pub(super) client_secret: Option<String>,
}

async fn fetch_json(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let response = client
        .get(url)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(timeout)
        .send()
        .await
        .map_err(|error| format!("GET {url}: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| format!("GET {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("GET {url}: {status}"));
    }
    serde_json::from_str(&text).map_err(|error| format!("GET {url}: invalid JSON: {error}"))
}

pub(super) fn resource_metadata_candidates(base: &reqwest::Url) -> Vec<String> {
    let origin = base.origin().ascii_serialization();
    let mut out = vec![format!("{origin}/.well-known/oauth-protected-resource")];
    let path = base.path().trim_end_matches('/');
    if !path.is_empty() && path != "/" {
        out.push(format!(
            "{origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    out
}

pub(super) fn authorization_server_metadata_candidates(issuer: &str) -> Vec<String> {
    let trimmed = issuer.trim_end_matches('/');
    let Ok(url) = reqwest::Url::parse(issuer) else {
        return vec![format!("{trimmed}/.well-known/openid-configuration")];
    };
    let origin = url.origin().ascii_serialization();
    let path = url.path().trim_end_matches('/');
    let mut out = Vec::new();
    if path.is_empty() {
        out.push(format!("{origin}/.well-known/oauth-authorization-server"));
    } else {
        out.push(format!(
            "{origin}/.well-known/oauth-authorization-server{path}"
        ));
        out.push(format!("{origin}/.well-known/oauth-authorization-server"));
    }
    out.push(format!("{trimmed}/.well-known/openid-configuration"));
    out
}

pub(super) fn resource_metadata_from_header(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let needle = "resource_metadata";
    let mut search_from = 0;
    while let Some(relative) = lower[search_from..].find(needle) {
        let start = search_from + relative;
        let after_key = start + needle.len();
        let rest = header[after_key..].trim_start();
        if let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('"') {
                if let Some(end) = rest.find('"') {
                    let value = rest[..end].trim();
                    if !value.is_empty() {
                        return Some(value.to_owned());
                    }
                }
            } else {
                let end = rest
                    .find(|ch: char| ch.is_whitespace() || ch == ',')
                    .unwrap_or(rest.len());
                let value = rest[..end].trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
        search_from = after_key;
    }
    None
}

fn json_string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn json_string_array(value: &Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) async fn register_client(
    client: &reqwest::Client,
    endpoint: &str,
    redirect_uri: &str,
    has_secret: bool,
) -> Result<RegisteredClient, String> {
    let auth_method = if has_secret {
        "client_secret_basic"
    } else {
        "none"
    };
    let body = json!({
        "client_name": "winc-complete",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": auth_method,
    });
    let response = client
        .post(endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(HTTP_TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|error| format!("OAuth client registration request failed: {error}"))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "OAuth client registration failed ({status}): {}",
            clip_text(text.trim(), 300)
        ));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("OAuth client registration returned invalid JSON: {error}"))?;
    let client_id = value
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| "OAuth client registration response missing `client_id`".to_owned())?
        .to_owned();
    let client_secret = value
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|secret| !secret.is_empty())
        .map(str::to_owned);
    Ok(RegisteredClient {
        client_id,
        client_secret,
    })
}

pub(super) async fn discover(
    client: &reqwest::Client,
    server_name: &str,
    server_url: &str,
    config: &McpOAuthConfig,
    www_authenticate: Option<&str>,
) -> Result<Discovery, String> {
    let base = reqwest::Url::parse(server_url)
        .map_err(|error| format!("invalid MCP server URL for OAuth discovery: {error}"))?;
    let mut errors = Vec::new();

    let mut candidates = Vec::new();
    if let Some(metadata_url) = www_authenticate.and_then(resource_metadata_from_header) {
        let resolved = match reqwest::Url::parse(&metadata_url) {
            Ok(url) => url.to_string(),
            Err(_) => base
                .join(&metadata_url)
                .map(|url| url.to_string())
                .unwrap_or(metadata_url),
        };
        candidates.push(resolved);
    }
    for candidate in resource_metadata_candidates(&base) {
        if !candidates.iter().any(|existing| existing == &candidate) {
            candidates.push(candidate);
        }
    }
    let mut resource_meta: Option<Value> = None;
    for url in &candidates {
        match fetch_json(client, url, DISCOVERY_TIMEOUT).await {
            Ok(value) if value.is_object() => {
                resource_meta = Some(value);
                break;
            }
            Ok(_) => errors.push(format!("{url}: response is not a JSON object")),
            Err(error) => errors.push(error),
        }
    }

    let mut authorization_servers = Vec::new();
    let mut resource = None;
    if let Some(meta) = &resource_meta {
        resource = json_string(meta, "resource");
        match meta.get("authorization_servers") {
            Some(Value::Array(items)) => {
                for item in items {
                    if let Some(server) = item
                        .as_str()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                    {
                        authorization_servers.push(server.to_owned());
                    }
                }
            }
            Some(Value::String(server)) if !server.trim().is_empty() => {
                authorization_servers.push(server.trim().to_owned());
            }
            _ => {}
        }
    }
    if let Some(resource) = &resource {
        crate::log_debug!(
            "MCP OAuth protected resource for `{}`: {} (servers: {:?})",
            server_name,
            resource,
            authorization_servers
        );
    }

    let issuer = authorization_servers
        .first()
        .cloned()
        .or_else(|| Some(base.origin().ascii_serialization()));
    let mut as_meta: Option<Value> = None;
    if let Some(issuer) = &issuer {
        for url in authorization_server_metadata_candidates(issuer) {
            match fetch_json(client, &url, DISCOVERY_TIMEOUT).await {
                Ok(value) if value.is_object() => {
                    as_meta = Some(value);
                    break;
                }
                Ok(_) => errors.push(format!("{url}: response is not a JSON object")),
                Err(error) => errors.push(error),
            }
        }
    }

    let mut authorization_endpoint = config.authorization_url.clone();
    let mut token_endpoint = config.token_url.clone();
    let mut registration_endpoint = config.registration_url.clone();
    let mut scopes_supported = Vec::new();
    let mut code_challenge_methods_supported = None;
    if let Some(meta) = &as_meta {
        if authorization_endpoint.is_none() {
            authorization_endpoint = json_string(meta, "authorization_endpoint");
        }
        if token_endpoint.is_none() {
            token_endpoint = json_string(meta, "token_endpoint");
        }
        if registration_endpoint.is_none() {
            registration_endpoint = json_string(meta, "registration_endpoint");
        }
        scopes_supported = json_string_array(meta, "scopes_supported");
        if meta.get("code_challenge_methods_supported").is_some() {
            code_challenge_methods_supported =
                Some(json_string_array(meta, "code_challenge_methods_supported"));
        }
    }
    let Some(authorization_endpoint) = authorization_endpoint else {
        return Err(format!(
            "OAuth discovery failed: missing authorization_endpoint ({})",
            errors.join("; ")
        ));
    };
    let Some(token_endpoint) = token_endpoint else {
        return Err(format!(
            "OAuth discovery failed: missing token_endpoint ({})",
            errors.join("; ")
        ));
    };
    Ok(Discovery {
        authorization_endpoint,
        token_endpoint,
        registration_endpoint,
        scopes_supported,
        code_challenge_methods_supported,
    })
}
