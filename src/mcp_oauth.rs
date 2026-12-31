//! OAuth 2.1 (PKCE) support for remote MCP servers: protected-resource and authorization-server
//! discovery, dynamic client registration, local loopback callback, token exchange/refresh and
//! token persistence.

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Map, Value};

const CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(10);

/// OAuth settings parsed from an MCP server entry (`"auth": "oauth"`, `"oauth": true` or
/// `"oauth": { ... }`).
#[derive(Clone, PartialEq, Eq, Default)]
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

#[derive(Clone)]
struct OAuthTokens {
    access_token: String,
    refresh_token: Option<String>,
    token_type: String,
    expires_at: Option<i64>,
}

impl OAuthTokens {
    fn authorization_value(&self) -> String {
        let kind = if self.token_type.trim().is_empty()
            || self.token_type.eq_ignore_ascii_case("bearer")
        {
            "Bearer"
        } else {
            self.token_type.trim()
        };
        format!("{kind} {}", self.access_token)
    }
}

#[derive(Default)]
struct OAuthState {
    tokens: Option<OAuthTokens>,
    client_id: Option<String>,
    client_secret: Option<String>,
    token_endpoint: Option<String>,
}

/// Per-server OAuth runtime state shared by the HTTP/SSE worker and its request paths.
pub struct OAuthSession {
    server_name: String,
    server_url: String,
    config: McpOAuthConfig,
    state: Mutex<OAuthState>,
    auth_lock: tokio::sync::Mutex<()>,
}

impl OAuthSession {
    pub fn new(server_name: &str, server_url: &str, config: &McpOAuthConfig) -> Arc<Self> {
        let mut state = OAuthState {
            client_id: config.client_id.clone(),
            client_secret: config.client_secret.clone(),
            ..Default::default()
        };
        if let Some(saved) = load_saved_token(server_url, server_name, config.client_id.as_deref())
        {
            if state.client_id.is_none() {
                state.client_id = saved.client_id;
            }
            state.tokens = Some(saved.tokens);
        }
        Arc::new(Self {
            server_name: server_name.to_owned(),
            server_url: server_url.to_owned(),
            config: config.clone(),
            state: Mutex::new(state),
            auth_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Current `Authorization` header value (`Bearer <access_token>`), if a token is cached.
    pub fn authorization_header(&self) -> Option<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tokens
            .as_ref()
            .map(OAuthTokens::authorization_value)
    }

    /// Handles a 401 response: refreshes an existing refresh token once, or runs the full
    /// discovery/registration/PKCE/authorization-code flow. Returns the new header value.
    pub async fn handle_unauthorized(
        &self,
        client: &reqwest::Client,
        www_authenticate: Option<&str>,
        failed_authorization: Option<&str>,
    ) -> Result<String, String> {
        let _guard = self.auth_lock.lock().await;
        if let Some(current) = self.authorization_header() {
            if Some(current.as_str()) != failed_authorization {
                return Ok(current);
            }
        }
        let (refresh_token, token_endpoint) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.tokens.as_ref().and_then(|t| t.refresh_token.clone()),
                self.config
                    .token_url
                    .clone()
                    .or_else(|| guard.token_endpoint.clone()),
            )
        };
        if let Some(refresh_token) = refresh_token {
            let endpoint = match token_endpoint {
                Some(endpoint) => Some(endpoint),
                None => match self.discover(client, www_authenticate).await {
                    Ok(discovery) => Some(discovery.token_endpoint),
                    Err(error) => {
                        crate::log_debug!(
                            "MCP OAuth discovery for refresh failed for `{}`: {}",
                            self.server_name,
                            error
                        );
                        None
                    }
                },
            };
            if let Some(endpoint) = endpoint {
                match self.refresh_tokens(client, &endpoint, &refresh_token).await {
                    Ok(header) => return Ok(header),
                    Err(error) => crate::log_debug!(
                        "MCP OAuth refresh failed for `{}`, starting authorization: {}",
                        self.server_name,
                        error
                    ),
                }
            }
        }
        self.authorize(client, www_authenticate).await
    }

    async fn refresh_tokens(
        &self,
        client: &reqwest::Client,
        endpoint: &str,
        refresh_token: &str,
    ) -> Result<String, String> {
        let (client_id, client_secret) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (guard.client_id.clone(), guard.client_secret.clone())
        };
        let client_id =
            client_id.ok_or_else(|| "OAuth token refresh requires a client_id".to_owned())?;
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id.as_str()),
        ];
        let tokens = post_token_request(
            client,
            endpoint,
            &form,
            Some(&client_id),
            client_secret.as_deref(),
        )
        .await?;
        Ok(self.store_issued_tokens(endpoint, &client_id, tokens))
    }

    async fn authorize(
        &self,
        client: &reqwest::Client,
        www_authenticate: Option<&str>,
    ) -> Result<String, String> {
        let discovery = self.discover(client, www_authenticate).await?;
        let listener = CallbackListener::bind(self.config.redirect_port)?;
        let redirect_uri = listener.redirect_uri();
        let (mut client_id, mut client_secret) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (guard.client_id.clone(), guard.client_secret.clone())
        };
        if client_id.is_none() {
            let Some(registration_endpoint) = discovery.registration_endpoint.as_deref() else {
                return Err(
                    "OAuth server requires authorization but no client_id or registration_endpoint is available"
                        .to_owned(),
                );
            };
            let registered = register_client(
                client,
                registration_endpoint,
                &redirect_uri,
                client_secret.is_some(),
            )
            .await?;
            client_id = Some(registered.client_id);
            if client_secret.is_none() {
                client_secret = registered.client_secret;
            }
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.client_id = client_id.clone();
            if guard.client_secret.is_none() {
                guard.client_secret = client_secret.clone();
            }
        }
        let client_id = client_id
            .ok_or_else(|| "OAuth client registration did not return a client_id".to_owned())?;
        if let Some(methods) = &discovery.code_challenge_methods_supported {
            if !methods
                .iter()
                .any(|method| method.eq_ignore_ascii_case("S256"))
            {
                return Err("OAuth server does not support PKCE S256".to_owned());
            }
        }
        let code_verifier = random_token(32);
        let code_challenge = pkce_challenge(&code_verifier);
        let state_param = random_token(24);
        let scopes = if self.config.scopes.is_empty() {
            &discovery.scopes_supported
        } else {
            &self.config.scopes
        };
        let mut auth_url = reqwest::Url::parse(&discovery.authorization_endpoint)
            .map_err(|error| format!("invalid OAuth authorization_endpoint: {error}"))?;
        {
            let mut query = auth_url.query_pairs_mut();
            query.append_pair("response_type", "code");
            query.append_pair("client_id", &client_id);
            query.append_pair("redirect_uri", &redirect_uri);
            query.append_pair("code_challenge", &code_challenge);
            query.append_pair("code_challenge_method", "S256");
            query.append_pair("state", &state_param);
            if !scopes.is_empty() {
                query.append_pair("scope", &scopes.join(" "));
            }
        }
        let auth_url = auth_url.to_string();
        crate::log_debug!(
            "MCP OAuth authorization URL for `{}`: {}",
            self.server_name,
            auth_url
        );
        write_auth_url_hook(&auth_url);
        let callback = listener.start(state_param)?;
        open_browser(&auth_url)?;
        let code = callback.wait(CALLBACK_TIMEOUT).await?;
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", code_verifier.as_str()),
        ];
        let tokens = post_token_request(
            client,
            &discovery.token_endpoint,
            &form,
            Some(&client_id),
            client_secret.as_deref(),
        )
        .await?;
        Ok(self.store_issued_tokens(&discovery.token_endpoint, &client_id, tokens))
    }

    async fn discover(
        &self,
        client: &reqwest::Client,
        www_authenticate: Option<&str>,
    ) -> Result<Discovery, String> {
        let base = reqwest::Url::parse(&self.server_url)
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
                self.server_name,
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

        let mut authorization_endpoint = self.config.authorization_url.clone();
        let mut token_endpoint = self.config.token_url.clone();
        let mut registration_endpoint = self.config.registration_url.clone();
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

    fn store_issued_tokens(
        &self,
        token_endpoint: &str,
        client_id: &str,
        mut tokens: OAuthTokens,
    ) -> String {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if tokens.refresh_token.is_none() {
            tokens.refresh_token = guard
                .tokens
                .as_ref()
                .and_then(|current| current.refresh_token.clone());
        }
        let header = tokens.authorization_value();
        guard.tokens = Some(tokens.clone());
        guard.client_id = Some(client_id.to_owned());
        guard.token_endpoint = Some(token_endpoint.to_owned());
        drop(guard);
        if let Err(error) = save_token(&self.server_name, &self.server_url, client_id, &tokens) {
            crate::log_debug!(
                "failed to persist MCP OAuth token for `{}`: {}",
                self.server_name,
                error
            );
        }
        header
    }
}

struct Discovery {
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    scopes_supported: Vec<String>,
    code_challenge_methods_supported: Option<Vec<String>>,
}

struct RegisteredClient {
    client_id: String,
    client_secret: Option<String>,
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

fn resource_metadata_candidates(base: &reqwest::Url) -> Vec<String> {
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

fn authorization_server_metadata_candidates(issuer: &str) -> Vec<String> {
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

fn resource_metadata_from_header(header: &str) -> Option<String> {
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

async fn register_client(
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

async fn post_token_request(
    client: &reqwest::Client,
    endpoint: &str,
    form: &[(&str, &str)],
    client_id: Option<&str>,
    client_secret: Option<&str>,
) -> Result<OAuthTokens, String> {
    let body = form_encode(form);
    let mut builder = client
        .post(endpoint)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .timeout(HTTP_TIMEOUT)
        .body(body);
    if let Some(secret) = client_secret.filter(|secret| !secret.is_empty()) {
        let credentials = format!("{}:{secret}", client_id.unwrap_or(""));
        builder = builder.header(
            reqwest::header::AUTHORIZATION,
            format!("Basic {}", base64_standard(credentials.as_bytes())),
        );
    }
    let response = builder
        .send()
        .await
        .map_err(|error| format!("OAuth token request failed: {error}"))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!(
            "OAuth token request failed ({status}): {}",
            token_error_detail(&text)
        ));
    }
    parse_token_response(&text)
}

fn token_error_detail(text: &str) -> String {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        let error = value.get("error").and_then(Value::as_str).unwrap_or("");
        let description = value
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or("");
        let combined = match (error.is_empty(), description.is_empty()) {
            (false, false) => format!("{error}: {description}"),
            (false, true) => error.to_owned(),
            (true, false) => description.to_owned(),
            (true, true) => String::new(),
        };
        if !combined.is_empty() {
            return clip_text(&combined, 300);
        }
    }
    clip_text(text.trim(), 300)
}

fn parse_token_response(text: &str) -> Result<OAuthTokens, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("OAuth token response is not valid JSON: {error}"))?;
    let access_token = value
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| "OAuth token response is missing `access_token`".to_owned())?;
    if access_token.bytes().any(is_header_control) {
        return Err("OAuth token response contains an invalid access_token".to_owned());
    }
    let token_type = value
        .get("token_type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Bearer");
    if token_type.bytes().any(is_header_control) {
        return Err("OAuth token response contains an invalid token_type".to_owned());
    }
    let token_type = if token_type.eq_ignore_ascii_case("bearer") {
        "Bearer".to_owned()
    } else {
        token_type.to_owned()
    };
    let refresh_token = value
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    if refresh_token
        .as_deref()
        .is_some_and(|token| token.bytes().any(is_header_control))
    {
        return Err("OAuth token response contains an invalid refresh_token".to_owned());
    }
    let expires_in = value.get("expires_in").and_then(|value| {
        value.as_i64().or_else(|| {
            value
                .as_str()
                .and_then(|text| text.trim().parse::<i64>().ok())
        })
    });
    let expires_at = expires_in.map(|seconds| now_unix().saturating_add(seconds.max(0)));
    Ok(OAuthTokens {
        access_token: access_token.to_owned(),
        refresh_token,
        token_type,
        expires_at,
    })
}

fn is_header_control(byte: u8) -> bool {
    byte < 0x20 || byte == 0x7f
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (index, (key, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode(key));
        out.push('=');
        out.push_str(&percent_encode(value));
    }
    out
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for &byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    out
}

pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = hex_value(bytes[index + 1]);
                let low = hex_value(bytes[index + 2]);
                match (high, low) {
                    (Some(high), Some(low)) => {
                        out.push(high * 16 + low);
                        index += 3;
                    }
                    _ => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn clip_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn base64_encode(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index + 3 <= bytes.len() {
        let n = ((bytes[index] as u32) << 16)
            | ((bytes[index + 1] as u32) << 8)
            | bytes[index + 2] as u32;
        out.push(alphabet[((n >> 18) & 63) as usize] as char);
        out.push(alphabet[((n >> 12) & 63) as usize] as char);
        out.push(alphabet[((n >> 6) & 63) as usize] as char);
        out.push(alphabet[(n & 63) as usize] as char);
        index += 3;
    }
    let remainder = bytes.len() - index;
    if remainder == 1 {
        let n = (bytes[index] as u32) << 16;
        out.push(alphabet[((n >> 18) & 63) as usize] as char);
        out.push(alphabet[((n >> 12) & 63) as usize] as char);
        if pad {
            out.push_str("==");
        }
    } else if remainder == 2 {
        let n = ((bytes[index] as u32) << 16) | ((bytes[index + 1] as u32) << 8);
        out.push(alphabet[((n >> 18) & 63) as usize] as char);
        out.push(alphabet[((n >> 12) & 63) as usize] as char);
        out.push(alphabet[((n >> 6) & 63) as usize] as char);
        if pad {
            out.push('=');
        }
    }
    out
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    base64_encode(bytes, ALPHABET, false)
}

fn base64_standard(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    base64_encode(bytes, ALPHABET, true)
}

static RANDOM_COUNTER: AtomicU64 = AtomicU64::new(0);

fn random_token(byte_len: usize) -> String {
    base64url(&random_bytes(byte_len))
}

fn random_bytes(byte_len: usize) -> Vec<u8> {
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let mut seed = Vec::new();
    seed.extend_from_slice(&time.as_secs().to_le_bytes());
    seed.extend_from_slice(&time.subsec_nanos().to_le_bytes());
    seed.extend_from_slice(&std::process::id().to_le_bytes());
    let counter = RANDOM_COUNTER.fetch_add(1, Ordering::Relaxed);
    seed.extend_from_slice(&counter.to_le_bytes());
    let stack_marker = &seed as *const _ as usize;
    seed.extend_from_slice(&stack_marker.to_le_bytes());
    let mut out = Vec::with_capacity(byte_len);
    let mut block = sha256(&seed);
    while out.len() < byte_len {
        let remaining = byte_len - out.len();
        let take = remaining.min(block.len());
        out.extend_from_slice(&block[..take]);
        if out.len() < byte_len {
            seed.extend_from_slice(&block);
            block = sha256(&seed);
        }
    }
    out
}

pub(crate) fn pkce_challenge(verifier: &str) -> String {
    base64url(&sha256(verifier.as_bytes()))
}

pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut words = [0u32; 64];
        for (index, word) in words.iter_mut().take(16).enumerate() {
            let offset = index * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for index in 16..64 {
            let s0 = words[index - 15].rotate_right(7)
                ^ words[index - 15].rotate_right(18)
                ^ (words[index - 15] >> 3);
            let s1 = words[index - 2].rotate_right(17)
                ^ words[index - 2].rotate_right(19)
                ^ (words[index - 2] >> 10);
            words[index] = words[index - 16]
                .wrapping_add(s0)
                .wrapping_add(words[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(words[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = [0u8; 32];
    for (index, word) in state.iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

struct CallbackListener {
    listener: TcpListener,
    port: u16,
}

impl CallbackListener {
    fn bind(port: Option<u16>) -> Result<Self, String> {
        let listener =
            TcpListener::bind(("127.0.0.1", port.unwrap_or(0))).map_err(|error| match port {
                Some(port) => format!("failed to bind OAuth callback port {port}: {error}"),
                None => format!("failed to bind OAuth callback listener: {error}"),
            })?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("OAuth callback listener address: {error}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("OAuth callback listener setup: {error}"))?;
        Ok(Self { listener, port })
    }

    fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}/callback", self.port)
    }

    fn start(self, expected_state: String) -> Result<CallbackWaiter, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        thread::Builder::new()
            .name("mcp-oauth-callback".to_owned())
            .spawn(move || {
                let result = run_callback_server(&self.listener, &expected_state, &thread_stop);
                let _ = tx.send(result);
            })
            .map_err(|error| format!("failed to start OAuth callback server: {error}"))?;
        Ok(CallbackWaiter { rx, stop })
    }
}

struct CallbackWaiter {
    rx: tokio::sync::oneshot::Receiver<Result<String, String>>,
    stop: Arc<AtomicBool>,
}

impl CallbackWaiter {
    async fn wait(mut self, timeout: Duration) -> Result<String, String> {
        match tokio::time::timeout(timeout, &mut self.rx).await {
            Ok(Ok(Ok(code))) => Ok(code),
            Ok(Ok(Err(error))) => Err(error),
            Ok(Err(_)) => Err("OAuth callback server stopped unexpectedly".to_owned()),
            Err(_) => Err(format!(
                "OAuth authorization timed out after {}s",
                timeout.as_secs()
            )),
        }
    }
}

impl Drop for CallbackWaiter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn run_callback_server(
    listener: &TcpListener,
    expected_state: &str,
    stop: &AtomicBool,
) -> Result<String, String> {
    let deadline = Instant::now() + CALLBACK_TIMEOUT + Duration::from_secs(5);
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("OAuth callback cancelled".to_owned());
        }
        if Instant::now() >= deadline {
            return Err("OAuth callback timed out".to_owned());
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let Some(target) = read_callback_target(&mut stream) else {
                    let _ = write_callback_response(&mut stream, 400, "Bad Request", "Bad request");
                    continue;
                };
                let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
                if path != "/callback" {
                    let _ = write_callback_response(&mut stream, 404, "Not Found", "Not found");
                    continue;
                }
                let params = parse_query(query);
                if let Some(error) = params.get("error") {
                    let description = params
                        .get("error_description")
                        .map(String::as_str)
                        .unwrap_or("");
                    let message = if description.is_empty() {
                        format!("OAuth authorization error: {error}")
                    } else {
                        format!("OAuth authorization error: {error} ({description})")
                    };
                    let _ = write_callback_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        &format!("Authorization failed: {message}"),
                    );
                    return Err(message);
                }
                let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
                    let _ = write_callback_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        "Authorization failed: missing code",
                    );
                    return Err("OAuth callback missing `code`".to_owned());
                };
                match params.get("state") {
                    Some(state) if state == expected_state => {}
                    _ => {
                        let _ = write_callback_response(
                            &mut stream,
                            400,
                            "Bad Request",
                            "Authorization failed: invalid state",
                        );
                        return Err("OAuth callback state mismatch".to_owned());
                    }
                }
                let _ = write_callback_response(
                    &mut stream,
                    200,
                    "OK",
                    "Authorization complete. You can close this window.",
                );
                return Ok(code.clone());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(format!("OAuth callback listener failed: {error}")),
        }
    }
}

fn read_callback_target(stream: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buffer.len() > 16 * 1024 {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
            Err(_) => return None,
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let first_line = text.lines().next()?.trim();
    let mut parts = first_line.split_whitespace();
    if !parts.next()?.eq_ignore_ascii_case("GET") {
        return None;
    }
    let target = parts.next()?;
    Some(target.to_owned())
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        params
            .entry(percent_decode(key))
            .or_insert_with(|| percent_decode(value));
    }
    params
}

fn write_callback_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    message: &str,
) -> std::io::Result<()> {
    let escaped = html_escape(message);
    let title = if status == 200 {
        "Authorization complete"
    } else {
        "Authorization failed"
    };
    let body = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title></head><body><p>{escaped}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

fn open_browser(url: &str) -> Result<(), String> {
    if std::env::var("WINC_COMPLETE_MCP_OAUTH_NO_BROWSER")
        .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("cmd");
        command.args(["/C", "start", "", url]);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = {
        let mut command = Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("failed to launch browser for OAuth authorization: {error}"))
}

fn write_auth_url_hook(url: &str) {
    if let Some(path) = std::env::var_os("WINC_COMPLETE_MCP_OAUTH_AUTH_URL_FILE") {
        if !path.is_empty() {
            let _ = fs::write(path, url);
        }
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

struct SavedToken {
    client_id: Option<String>,
    tokens: OAuthTokens,
}

fn token_file_path() -> PathBuf {
    if let Some(path) = std::env::var_os("WINC_COMPLETE_MCP_TOKENS") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    if cfg!(windows) {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            if !appdata.is_empty() {
                return PathBuf::from(appdata)
                    .join("winc-complete")
                    .join("mcp-tokens.json");
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home)
                .join(".config")
                .join("winc-complete")
                .join("mcp-tokens.json");
        }
    }
    std::env::temp_dir()
        .join("winc-complete")
        .join("mcp-tokens.json")
}

fn token_entry_key(server_url: &str, server_name: &str, client_id: &str) -> String {
    hash_hex(&format!("{server_url}\n{server_name}\n{client_id}"))
}

fn hash_hex(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = sha256(input.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn token_file_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_token_store() -> Map<String, Value> {
    let Ok(text) = fs::read_to_string(token_file_path()) else {
        return Map::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Map::new();
    };
    value
        .get("tokens")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn load_saved_token(
    server_url: &str,
    server_name: &str,
    configured_client_id: Option<&str>,
) -> Option<SavedToken> {
    let _lock = token_file_lock();
    let store = read_token_store();
    let mut entry = configured_client_id
        .and_then(|client_id| store.get(&token_entry_key(server_url, server_name, client_id)));
    if entry.is_none() && configured_client_id.is_none() {
        entry = store.values().find(|value| {
            value.get("url").and_then(Value::as_str) == Some(server_url)
                && value.get("server").and_then(Value::as_str) == Some(server_name)
        });
    }
    let entry = entry?;
    let access_token = entry
        .get("access_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())?
        .to_owned();
    let refresh_token = entry
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    let expires_at = entry.get("expires_at").and_then(Value::as_i64);
    let client_id = entry
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    Some(SavedToken {
        client_id,
        tokens: OAuthTokens {
            access_token,
            refresh_token,
            token_type: "Bearer".to_owned(),
            expires_at,
        },
    })
}

fn save_token(
    server_name: &str,
    server_url: &str,
    client_id: &str,
    tokens: &OAuthTokens,
) -> Result<(), String> {
    let _lock = token_file_lock();
    let path = token_file_path();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("create {}: {error}", parent.display()))?;
        }
    }
    let mut store = read_token_store();
    let mut entry = Map::new();
    entry.insert("server".to_owned(), Value::String(server_name.to_owned()));
    entry.insert("url".to_owned(), Value::String(server_url.to_owned()));
    entry.insert("client_id".to_owned(), Value::String(client_id.to_owned()));
    entry.insert(
        "access_token".to_owned(),
        Value::String(tokens.access_token.clone()),
    );
    if let Some(refresh_token) = &tokens.refresh_token {
        entry.insert(
            "refresh_token".to_owned(),
            Value::String(refresh_token.clone()),
        );
    }
    if let Some(expires_at) = tokens.expires_at {
        entry.insert("expires_at".to_owned(), json!(expires_at));
    }
    store.insert(
        token_entry_key(server_url, server_name, client_id),
        Value::Object(entry),
    );
    let root = json!({ "version": 1, "tokens": Value::Object(store) });
    let text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    fs::write(&path, text).map_err(|error| format!("write {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_and_base64_match_reference_vectors() {
        assert_eq!(
            hash_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hash_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let verifier = "dBjftJeZ4CVP-mB92K9dM9YcOcwK5C8vJcmz5hXpZ4o7";
        assert_eq!(
            pkce_challenge(verifier),
            "wH5PeHkU8vafkEXKBESZON7adfQyRyWqJQclVN8UL6E"
        );
        assert_eq!(base64_standard(b"user:pass"), "dXNlcjpwYXNz");
        assert_eq!(base64_standard(b"ab"), "YWI=");
        assert_eq!(base64_standard(b"a"), "YQ==");
    }

    #[test]
    fn random_tokens_are_url_safe_and_long_enough() {
        let verifier = random_token(32);
        assert_eq!(verifier.len(), 43);
        assert!(verifier
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_')));
        let state = random_token(24);
        assert_eq!(state.len(), 32);
        assert_ne!(verifier, random_token(32));
    }

    #[test]
    fn parses_oauth_config_entry() {
        let mut entry = Map::new();
        assert!(oauth_config_from_entry(&entry).is_none());
        entry.insert("auth".to_owned(), json!("oauth"));
        assert_eq!(
            oauth_config_from_entry(&entry),
            Some(McpOAuthConfig::default())
        );
        entry.insert("oauth".to_owned(), json!(true));
        assert_eq!(
            oauth_config_from_entry(&entry),
            Some(McpOAuthConfig::default())
        );
        entry.insert(
            "oauth".to_owned(),
            json!({
                "clientId": "cid",
                "clientSecret": "csecret",
                "authorizationUrl": "https://auth.example/authorize",
                "tokenUrl": "https://auth.example/token",
                "registrationUrl": "https://auth.example/register",
                "scopes": "read write",
                "redirectPort": 4567
            }),
        );
        let config = oauth_config_from_entry(&entry).unwrap();
        assert_eq!(config.client_id.as_deref(), Some("cid"));
        assert_eq!(config.client_secret.as_deref(), Some("csecret"));
        assert_eq!(
            config.authorization_url.as_deref(),
            Some("https://auth.example/authorize")
        );
        assert_eq!(
            config.token_url.as_deref(),
            Some("https://auth.example/token")
        );
        assert_eq!(
            config.registration_url.as_deref(),
            Some("https://auth.example/register")
        );
        assert_eq!(config.scopes, vec!["read".to_owned(), "write".to_owned()]);
        assert_eq!(config.redirect_port, Some(4567));
        assert!(!format!("{config:?}").contains("csecret"));
    }

    #[test]
    fn discovers_metadata_urls_and_parses_header() {
        let base = reqwest::Url::parse("http://127.0.0.1:9000/mcp/v1").unwrap();
        assert_eq!(
            resource_metadata_candidates(&base),
            vec![
                "http://127.0.0.1:9000/.well-known/oauth-protected-resource".to_owned(),
                "http://127.0.0.1:9000/.well-known/oauth-protected-resource/mcp/v1".to_owned()
            ]
        );
        let header = r#"Bearer error="invalid_token", resource_metadata="https://auth.example/.well-known/oauth-protected-resource""#;
        assert_eq!(
            resource_metadata_from_header(header).as_deref(),
            Some("https://auth.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(resource_metadata_from_header("Bearer realm=foo"), None);
        assert_eq!(
            authorization_server_metadata_candidates("https://auth.example"),
            vec![
                "https://auth.example/.well-known/oauth-authorization-server".to_owned(),
                "https://auth.example/.well-known/openid-configuration".to_owned()
            ]
        );
    }

    #[test]
    fn encodes_forms_and_parses_token_responses() {
        let encoded = form_encode(&[
            ("grant_type", "authorization_code"),
            ("redirect_uri", "http://127.0.0.1:8080/callback"),
            ("code", "a+b/c="),
        ]);
        assert_eq!(
            encoded,
            "grant_type=authorization_code&redirect_uri=http%3A%2F%2F127.0.0.1%3A8080%2Fcallback&code=a%2Bb%2Fc%3D"
        );
        assert_eq!(percent_decode("a%2Bb%2Fc%3D"), "a+b/c=");
        assert_eq!(percent_decode("a+b"), "a b");

        let tokens = parse_token_response(
            r#"{"access_token":"tok","token_type":"bearer","expires_in":60,"refresh_token":"ref"}"#,
        )
        .unwrap();
        assert_eq!(tokens.authorization_value(), "Bearer tok");
        assert_eq!(tokens.refresh_token.as_deref(), Some("ref"));
        assert!(tokens.expires_at.is_some());
        assert!(parse_token_response(r#"{"token_type":"Bearer"}"#).is_err());
        assert!(parse_token_response("not json").is_err());
    }
}
