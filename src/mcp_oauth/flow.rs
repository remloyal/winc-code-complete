use std::sync::{Arc, Mutex};

use super::callback::{open_browser, write_auth_url_hook, CallbackListener, CALLBACK_TIMEOUT};
use super::config::McpOAuthConfig;
use super::discovery::{discover as discover_oauth, register_client, Discovery};
use super::pkce::random_token;
use super::pkce_challenge;
use super::store::{load_saved_token, save_token};
use super::token::{post_token_request, OAuthTokens};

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
        discover_oauth(
            client,
            &self.server_name,
            &self.server_url,
            &self.config,
            www_authenticate,
        )
        .await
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
