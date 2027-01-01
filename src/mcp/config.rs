use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::mcp_oauth::{oauth_config_from_entry, McpOAuthConfig};

/// Transport used to reach an MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpTransport {
    /// Spawn a local server process and speak JSON-RPC over stdio.
    #[default]
    Stdio,
    /// Streamable HTTP (POST JSON-RPC to the configured URL).
    Http,
    /// Legacy HTTP+SSE (GET an SSE stream, POST requests to the advertised endpoint).
    Sse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// HTTP/SSE endpoint; when set, `command`/`args`/`env` are unused.
    pub url: Option<String>,
    pub headers: Vec<(String, String)>,
    /// Selected transport; parsed from `type`/`transport` in config JSON (`"sse"` selects
    /// legacy HTTP+SSE, `"http"` or a bare `url` selects Streamable HTTP).
    pub transport: McpTransport,
    /// Optional OAuth 2.1 settings for HTTP/SSE servers (`auth`/`oauth` in config JSON).
    pub oauth: Option<McpOAuthConfig>,
}

impl McpServerConfig {
    /// True when a URL transport (Streamable HTTP or legacy SSE) is configured.
    pub fn is_http(&self) -> bool {
        self.url.is_some()
    }

    /// True when the legacy HTTP+SSE transport is configured.
    pub fn is_sse(&self) -> bool {
        self.transport == McpTransport::Sse && self.url.is_some()
    }

    pub fn endpoint_label(&self) -> &str {
        self.url.as_deref().unwrap_or(&self.command)
    }
}

/// User-level MCP config path (`%APPDATA%/winc-complete/mcp.json` or
/// `$XDG_CONFIG_HOME|~/.config/winc-complete/mcp.json`).
pub fn user_config_path() -> Option<PathBuf> {
    if let Some(custom) =
        std::env::var_os("WINC_COMPLETE_MCP_USER_CONFIG").filter(|value| !value.is_empty())
    {
        return Some(PathBuf::from(custom));
    }
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(|base| PathBuf::from(base).join("winc-complete").join("mcp.json"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|value| !value.is_empty())
                    .map(|home| PathBuf::from(home).join(".config"))
            })
            .map(|base| base.join("winc-complete").join("mcp.json"))
    }
}

/// Loads MCP server configs from the user config plus `<workspace>/.winc-complete/mcp.json`
/// (falling back to `<workspace>/.mcp.json`); workspace entries override same-named user entries.
pub fn load_configs(workspace_root: &Path) -> Result<Vec<McpServerConfig>, String> {
    let user = user_config_path();
    load_configs_from(workspace_root, user.as_deref())
}

pub fn load_configs_from(
    workspace_root: &Path,
    user_path: Option<&Path>,
) -> Result<Vec<McpServerConfig>, String> {
    let mut configs = Vec::new();
    if let Some(path) = user_path.filter(|path| path.is_file()) {
        match parse_config_file(path) {
            Ok(user_configs) => configs.extend(user_configs),
            Err(err) => crate::log_warn!("mcp user config ignored: {}", err),
        }
    }
    let preferred = workspace_root.join(".winc-complete").join("mcp.json");
    let fallback = workspace_root.join(".mcp.json");
    let workspace = if preferred.is_file() {
        Some(preferred)
    } else if fallback.is_file() {
        Some(fallback)
    } else {
        None
    };
    if let Some(path) = workspace {
        let workspace_configs = parse_config_file(&path)?;
        let names: Vec<String> = workspace_configs
            .iter()
            .map(|config| config.name.clone())
            .collect();
        configs.retain(|config| !names.iter().any(|name| name == &config.name));
        configs.extend(workspace_configs);
    }
    Ok(configs)
}

/// Expands `${NAME}`, `${NAME:-fallback}` and `${file:path}` references in `text`.
fn resolve_references(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        let Some(end) = rest[at..].find('}').map(|end| at + end) else {
            break;
        };
        out.push_str(&rest[..at]);
        let name = &rest[at + 2..end];
        let value = if let Some(path) = name.strip_prefix("file:") {
            let expanded = if let Some(rest) = path.strip_prefix("~/") {
                home_dir()
                    .map(|home| home.join(rest))
                    .unwrap_or_else(|| PathBuf::from(path))
            } else {
                PathBuf::from(path)
            };
            fs::read_to_string(expanded)
                .ok()
                .map(|content| content.trim().to_owned())
        } else {
            let (name, fallback) = match name.split_once(":-") {
                Some((name, fallback)) => (name, Some(fallback.to_owned())),
                None => (name, None),
            };
            lookup(name).filter(|value| !value.is_empty()).or(fallback)
        };
        out.push_str(
            &value.ok_or_else(|| format!("missing value for ${{{name}}}"))?,
        );
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
}

fn resolve_config_references(config: &mut McpServerConfig) -> Result<(), String> {
    let lookup = |name: &str| std::env::var(name).ok();
    if let Some(url) = &config.url {
        let resolved = resolve_references(url, &lookup)?;
        config.url = Some(resolved);
    }
    if !config.command.is_empty() {
        config.command = resolve_references(&config.command, &lookup)?;
    }
    for arg in &mut config.args {
        *arg = resolve_references(arg, &lookup)?;
    }
    for (_, value) in &mut config.env {
        *value = resolve_references(value, &lookup)?;
    }
    for (_, value) in &mut config.headers {
        *value = resolve_references(value, &lookup)?;
    }
    Ok(())
}

pub fn parse_config_file(path: &Path) -> Result<Vec<McpServerConfig>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    let servers = value
        .get("mcpServers")
        .or_else(|| value.get("servers"))
        .and_then(Value::as_object)
        .ok_or_else(|| "missing `mcpServers` object".to_owned())?;
    let mut out = Vec::new();
    for (name, entry) in servers {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let kind = obj
            .get("type")
            .and_then(Value::as_str)
            .or_else(|| obj.get("transport").and_then(Value::as_str))
            .unwrap_or("")
            .to_ascii_lowercase();
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .map(str::to_owned);
        let url = obj
            .get("url")
            .or_else(|| obj.get("serverUrl"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_owned);
        let headers = obj
            .get("headers")
            .and_then(Value::as_object)
            .map(|map| {
                let mut headers: Vec<(String, String)> = map
                    .iter()
                    .map(|(key, value)| (key.clone(), value_text(value)))
                    .filter(|(_, value)| !value.is_empty())
                    .collect();
                headers.sort_by(|a, b| a.0.cmp(&b.0));
                headers
            })
            .unwrap_or_default();
        let oauth = oauth_config_from_entry(obj);
        let is_sse_kind = kind.contains("sse");
        let explicit_http = kind.contains("http") || is_sse_kind;
        if let Some(url) = url.filter(|_| command.is_none() || explicit_http) {
            if url.starts_with("http://") || url.starts_with("https://") {
                let transport = if is_sse_kind {
                    McpTransport::Sse
                } else {
                    McpTransport::Http
                };
                push_resolved(
                    &mut out,
                    McpServerConfig {
                        name: name.clone(),
                        command: String::new(),
                        args: Vec::new(),
                        env: Vec::new(),
                        url: Some(url),
                        headers,
                        transport,
                        oauth,
                    },
                );
            }
            continue;
        }
        let Some(command) = command else {
            continue;
        };
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(value_text)
                    .filter(|item| !item.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let env = obj
            .get("env")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(key, value)| (key.clone(), value_text(value)))
                    .collect()
            })
            .unwrap_or_default();
        push_resolved(
            &mut out,
            McpServerConfig {
                name: name.clone(),
                command,
                args,
                env,
                url: None,
                headers: Vec::new(),
                transport: McpTransport::Stdio,
                oauth: None,
            },
        );
    }
    Ok(out)
}

fn push_resolved(out: &mut Vec<McpServerConfig>, mut config: McpServerConfig) {
    match resolve_config_references(&mut config) {
        Ok(()) => out.push(config),
        Err(err) => crate::log_warn!("mcp server `{}` skipped: {}", config.name, err),
    }
}

/// Converts the workspace MCP config (`.winc-complete/mcp.json`, falling back to `.mcp.json`)
/// into ACP `mcpServers` entries for `session/new`, `session/load` and `session/resume`.
/// Missing or malformed config files yield an empty list.
pub fn workspace_mcp_servers(workspace_root: &Path) -> Vec<Value> {
    let Ok(configs) = load_configs(workspace_root) else {
        return Vec::new();
    };
    configs
        .into_iter()
        .map(|config| {
            if let Some(url) = config.url {
                let transport = if config.transport == McpTransport::Sse {
                    "sse"
                } else {
                    "http"
                };
                let mut entry = json!({
                    "name": config.name,
                    "type": transport,
                    "url": url,
                });
                if !config.headers.is_empty() {
                    entry["headers"] = json!(name_value_pairs(&config.headers));
                }
                entry
            } else {
                let mut entry = json!({
                    "name": config.name,
                    "command": config.command,
                    "args": config.args,
                });
                if !config.env.is_empty() {
                    entry["env"] = json!(name_value_pairs(&config.env));
                }
                entry
            }
        })
        .collect()
}

/// Keeps only the workspace MCP servers whose transport the ACP agent advertises support for.
/// Stdio servers are always kept; HTTP/SSE entries require the corresponding capability.
pub fn workspace_mcp_servers_for_capabilities(
    workspace_root: &Path,
    allow_http: bool,
    allow_sse: bool,
) -> Vec<Value> {
    workspace_mcp_servers(workspace_root)
        .into_iter()
        .filter(|server| match server.get("type").and_then(Value::as_str) {
            Some("http") => allow_http,
            Some("sse") => allow_sse,
            _ => true,
        })
        .collect()
}

/// Builds the stdio config for the plugin's built-in read-only workspace MCP server.
pub fn builtin_winc_server_config(
    workspace_root: &Path,
    extra_dirs: &[PathBuf],
) -> Option<McpServerConfig> {
    let exe = std::env::current_exe().ok()?;
    let mut args = vec![
        "--mcp-workspace".to_owned(),
        workspace_root.to_string_lossy().into_owned(),
    ];
    for dir in extra_dirs {
        if dir.is_dir() {
            args.push("--allow-dir".to_owned());
            args.push(dir.to_string_lossy().into_owned());
        }
    }
    Some(McpServerConfig {
        name: crate::workspace_mcp::SERVER_NAME.to_owned(),
        command: exe.to_string_lossy().into_owned(),
        args,
        env: Vec::new(),
        url: None,
        headers: Vec::new(),
        transport: McpTransport::Stdio,
        oauth: None,
    })
}

/// ACP `mcpServers` entry for the built-in read-only workspace server.
pub fn builtin_winc_server_entry(workspace_root: &Path, extra_dirs: &[PathBuf]) -> Option<Value> {
    let config = builtin_winc_server_config(workspace_root, extra_dirs)?;
    Some(json!({
        "name": config.name,
        "command": config.command,
        "args": config.args,
    }))
}

/// ACP `env` / `headers` wire format: `[{"name": key, "value": value}]` sorted by name.
fn name_value_pairs(pairs: &[(String, String)]) -> Vec<Value> {
    let mut sorted: Vec<&(String, String)> = pairs.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    sorted
        .into_iter()
        .map(|(key, value)| json!({ "name": key, "value": value }))
        .collect()
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}
