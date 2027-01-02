use serde_json::{json, Map};

use super::discovery::{
    authorization_server_metadata_candidates, resource_metadata_candidates,
    resource_metadata_from_header,
};
use super::pkce::{base64_standard, random_token};
use super::store::hash_hex;
use super::token::{form_encode, parse_token_response};
use super::{oauth_config_from_entry, percent_decode, pkce_challenge, McpOAuthConfig};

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

#[test]
fn store_has_and_clear_token_for_server() {
    let _guard = super::TOKEN_FILE_ENV_LOCK.blocking_lock();
    let path = std::env::temp_dir().join(format!(
        "winc_complete_oauth_store_test_{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let old = std::env::var_os("WINC_COMPLETE_MCP_TOKENS");
    std::env::set_var("WINC_COMPLETE_MCP_TOKENS", &path);

    assert!(!super::has_token("remote", "https://example.com/mcp"));
    super::store::save_token(
        "remote",
        "https://example.com/mcp",
        "client-1",
        &super::token::OAuthTokens {
            access_token: "tok".into(),
            refresh_token: None,
            token_type: "Bearer".into(),
            expires_at: None,
        },
    )
    .unwrap();
    assert!(super::has_token("remote", "https://example.com/mcp"));
    assert!(!super::has_token("other", "https://example.com/mcp"));
    assert!(!super::has_token("remote", "https://example.com/other"));

    super::clear_token("remote", "https://example.com/mcp").unwrap();
    assert!(!super::has_token("remote", "https://example.com/mcp"));
    assert!(super::clear_token("remote", "https://example.com/mcp").is_ok());

    match old {
        Some(value) => std::env::set_var("WINC_COMPLETE_MCP_TOKENS", value),
        None => std::env::remove_var("WINC_COMPLETE_MCP_TOKENS"),
    }
    let _ = std::fs::remove_file(&path);
}
