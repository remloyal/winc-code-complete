use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{json, Map, Value};

use super::sha256;
use super::token::OAuthTokens;

/// Serializes tests that override `WINC_COMPLETE_MCP_TOKENS`.
#[cfg(test)]
pub(crate) static TOKEN_FILE_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) struct SavedToken {
    pub(super) client_id: Option<String>,
    pub(super) tokens: OAuthTokens,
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

pub(super) fn hash_hex(input: &str) -> String {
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

/// True when a non-empty cached access token exists for this server and URL.
pub(crate) fn has_token(server_name: &str, server_url: &str) -> bool {
    let _lock = token_file_lock();
    read_token_store()
        .values()
        .any(|entry| {
            entry.get("server").and_then(Value::as_str) == Some(server_name)
                && entry.get("url").and_then(Value::as_str) == Some(server_url)
                && entry
                    .get("access_token")
                    .and_then(Value::as_str)
                    .is_some_and(|token| !token.trim().is_empty())
        })
}

/// Removes all cached token entries for this server and URL.
pub(crate) fn clear_token(server_name: &str, server_url: &str) -> Result<(), String> {
    let _lock = token_file_lock();
    let path = token_file_path();
    if !path.exists() {
        return Ok(());
    }
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(mut root) = serde_json::from_str::<Value>(&text) else {
        return Ok(());
    };
    let Some(store) = root
        .get_mut("tokens")
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    let before = store.len();
    store.retain(|_, entry| {
        !(entry.get("server").and_then(Value::as_str) == Some(server_name)
            && entry.get("url").and_then(Value::as_str) == Some(server_url))
    });
    if store.len() == before {
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&root).map_err(|error| error.to_string())?;
    fs::write(&path, text).map_err(|error| format!("write {}: {error}", path.display()))
}

pub(super) fn load_saved_token(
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

pub(super) fn save_token(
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
