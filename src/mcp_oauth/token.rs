use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::pkce::base64_standard;
use super::util::{clip_text, percent_encode, HTTP_TIMEOUT};

#[derive(Clone)]
pub(super) struct OAuthTokens {
    pub(super) access_token: String,
    pub(super) refresh_token: Option<String>,
    pub(super) token_type: String,
    pub(super) expires_at: Option<i64>,
}

impl OAuthTokens {
    pub(super) fn authorization_value(&self) -> String {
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

pub(super) async fn post_token_request(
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

pub(super) fn parse_token_response(text: &str) -> Result<OAuthTokens, String> {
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

pub(super) fn form_encode(pairs: &[(&str, &str)]) -> String {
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

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}
