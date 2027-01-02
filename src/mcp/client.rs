use std::path::Path;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::acp::{launch_for_program, Launch};
use crate::mcp_oauth::McpOAuthConfig;

use super::common::{CALL_TIMEOUT, HANDSHAKE_TIMEOUT, RawTool};
use super::config::{McpServerConfig, McpTransport};
use super::http::HttpConnection;
use super::sse::SseConnection;
use super::stdio::StdioConnection;
use super::tools::{
    build_mcp_tool, cursor_params, format_prompt_output, format_prompt_result, format_resource_read,
    pretty_json, synthetic_tools, text_tool_result,
};

#[derive(Debug, Clone)]
pub struct McpTool {
    /// OpenAI function name (`mcp__<server>__<tool>`, sanitized, max 64 chars).
    pub exposed_name: String,
    pub server: String,
    pub original_name: String,
    pub description: String,
    pub schema: Value,
}

/// Argument accepted by an MCP prompt template (`prompts/list`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct McpPromptArg {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub required: bool,
}

/// Prompt template advertised by an MCP server (`prompts/list`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct McpPrompt {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub arguments: Vec<McpPromptArg>,
}

/// One MCP resource entry advertised by `resources/list`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct McpResource {
    pub uri: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub mime_type: String,
}

/// One MCP resource template entry advertised by `resources/templates/list`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct McpResourceTemplate {
    #[serde(rename = "uriTemplate")]
    pub uri_template: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "mimeType")]
    pub mime_type: String,
}

/// Structured result of reading an MCP resource: display text plus decoded image blobs.
#[derive(Debug, Clone, Default)]
pub struct McpResourceContent {
    pub text: String,
    /// `(mime_type, decoded bytes)` for image `blob` contents.
    pub images: Vec<(String, Vec<u8>)>,
}

impl McpResourceContent {
    /// Caches decoded images in the plugin image cache so they can be attached to chat.
    pub fn image_attachments(&self) -> Vec<crate::chat::image::ImageAttachment> {
        self.images
            .iter()
            .filter_map(|(mime, bytes)| {
                let encoded = crate::chat::image::base64_encode(bytes);
                match crate::chat::image::ImageAttachment::from_base64(mime, &encoded, None) {
                    Ok(attachment) => Some(attachment),
                    Err(err) => {
                        crate::log_debug!("mcp resource image cache failed: {err}");
                        None
                    }
                }
            })
            .collect()
    }
}

fn is_image_mime(mime: &str) -> bool {
    matches!(
        mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/webp" | "image/gif" | "image/svg+xml"
    )
}

/// Maximum bytes of text returned by [`McpConnection::read_resource`].
const MAX_RESOURCE_TEXT_BYTES: usize = 128 * 1024;

fn clip_resource_text(mut text: String) -> String {
    if text.len() > MAX_RESOURCE_TEXT_BYTES {
        let notice = "\n\n[truncated: resource exceeded 128 KiB]";
        let mut end = MAX_RESOURCE_TEXT_BYTES.saturating_sub(notice.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(notice);
    }
    text
}

fn format_resource_content(result: &Value) -> McpResourceContent {
    let contents = result.get("contents").and_then(Value::as_array);
    let count = contents.map(Vec::len).unwrap_or(0);
    let mut parts = Vec::new();
    let mut images = Vec::new();
    if let Some(items) = contents {
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
                if count > 1 && !uri.is_empty() {
                    parts.push(format!("--- {uri} ---\n{text}"));
                } else {
                    parts.push(text.to_owned());
                }
            } else if let Some(blob) = item.get("blob").and_then(Value::as_str) {
                let mime = item
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream");
                if is_image_mime(mime) {
                    match crate::chat::image::base64_decode(blob) {
                        Ok(bytes) if !bytes.is_empty() => {
                            images.push((mime.split(';').next().unwrap_or(mime).to_owned(), bytes));
                        }
                        _ => parts.push(format!(
                            "[binary blob mimeType={mime}, {} base64 chars]",
                            blob.len()
                        )),
                    }
                } else {
                    parts.push(format!(
                        "[binary blob mimeType={mime}, {} base64 chars]",
                        blob.len()
                    ));
                }
            }
        }
    }
    let text = if parts.is_empty() {
        if contents.is_some_and(Vec::is_empty) {
            "(empty resource)".to_owned()
        } else if images.is_empty() {
            pretty_json(result)
        } else {
            String::new()
        }
    } else {
        parts.join("\n\n")
    };
    McpResourceContent {
        text: clip_resource_text(text),
        images,
    }
}

pub type McpConnections = Vec<(String, Arc<McpConnection>)>;

/// A live MCP server connection: either a spawned stdio process, a Streamable HTTP
/// endpoint, or a legacy HTTP+SSE endpoint, the latter two handled by dedicated worker threads.
pub enum McpConnection {
    Stdio(Arc<StdioConnection>),
    Http(Arc<HttpConnection>),
    Sse(Arc<SseConnection>),
}

impl std::fmt::Debug for McpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stdio(conn) => conn.fmt(f),
            Self::Http(conn) => conn.fmt(f),
            Self::Sse(conn) => conn.fmt(f),
        }
    }
}

impl McpConnection {
    fn spawn(launch: &Launch, cwd: &str) -> Result<Arc<Self>, String> {
        StdioConnection::spawn(launch, cwd).map(|conn| Arc::new(Self::Stdio(conn)))
    }

    fn connect_http(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
        HttpConnection::connect(url, headers, server_name, oauth)
            .map(|conn| Arc::new(Self::Http(conn)))
    }

    fn connect_sse(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
        SseConnection::connect(url, headers, server_name, oauth)
            .map(|conn| Arc::new(Self::Sse(conn)))
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        match self {
            Self::Stdio(conn) => conn.notify(method, params),
            Self::Http(conn) => conn.notify(method, params),
            Self::Sse(conn) => conn.notify(method, params),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        match self {
            Self::Stdio(conn) => conn.request(method, params, timeout),
            Self::Http(conn) => conn.request(method, params, timeout),
            Self::Sse(conn) => conn.request(method, params, timeout),
        }
    }

    /// Calls a server tool. Names starting with `@` select synthetic resource/prompt tools
    /// (for example `@list_resources` -> `resources/list`, `@read_resource` -> `resources/read`,
    /// `@list_prompts` -> `prompts/list`, `@get_prompt` -> `prompts/get`).
    pub fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, String> {
        if let Some(synthetic) = name.strip_prefix('@') {
            return self.call_synthetic_tool(synthetic, arguments);
        }
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
            CALL_TIMEOUT,
        )
    }

    fn call_synthetic_tool(&self, kind: &str, arguments: Value) -> Result<Value, String> {
        match kind {
            "list_resources" => {
                let result =
                    self.request("resources/list", cursor_params(&arguments), CALL_TIMEOUT)?;
                Ok(text_tool_result(pretty_json(&result)))
            }
            "read_resource" => {
                let uri = arguments
                    .get("uri")
                    .and_then(Value::as_str)
                    .or_else(|| arguments.as_str())
                    .map(str::trim)
                    .filter(|uri| !uri.is_empty())
                    .ok_or_else(|| "`uri` argument is required".to_owned())?;
                let result = self.request("resources/read", json!({ "uri": uri }), CALL_TIMEOUT)?;
                Ok(text_tool_result(format_resource_read(&result)))
            }
            "list_prompts" => {
                let result =
                    self.request("prompts/list", cursor_params(&arguments), CALL_TIMEOUT)?;
                Ok(text_tool_result(pretty_json(&result)))
            }
            "get_prompt" => {
                let name = arguments
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| "`name` argument is required".to_owned())?;
                let mut params = json!({ "name": name });
                if let Some(values) = arguments.get("arguments").filter(|value| !value.is_null()) {
                    params["arguments"] = values.clone();
                }
                let result = self.request("prompts/get", params, CALL_TIMEOUT)?;
                Ok(text_tool_result(format_prompt_result(&result)))
            }
            other => Err(format!("unknown MCP synthetic tool `@{other}`")),
        }
    }

    /// Fetches the prompt templates advertised by this server (`prompts/list`), following
    /// `nextCursor` pagination for at most 5 pages.
    pub fn list_prompts(&self) -> Result<Vec<McpPrompt>, String> {
        let mut prompts = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..5 {
            let params = cursor
                .as_ref()
                .map(|cursor| json!({ "cursor": cursor }))
                .unwrap_or_else(|| json!({}));
            let result = self.request("prompts/list", params, CALL_TIMEOUT)?;
            if let Some(items) = result.get("prompts").and_then(Value::as_array) {
                for item in items {
                    let Some(name) = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                    else {
                        continue;
                    };
                    let description = item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned();
                    let mut arguments = Vec::new();
                    if let Some(args) = item.get("arguments").and_then(Value::as_array) {
                        for arg in args {
                            let Some(arg_name) = arg
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                            else {
                                continue;
                            };
                            arguments.push(McpPromptArg {
                                name: arg_name.to_owned(),
                                description: arg
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned(),
                                required: arg
                                    .get("required")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            });
                        }
                    }
                    prompts.push(McpPrompt {
                        name: name.to_owned(),
                        description,
                        arguments,
                    });
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(prompts)
    }

    /// Renders an MCP prompt (`prompts/get`) and returns readable text including the prompt
    /// description (when present) and its messages.
    pub fn get_prompt(&self, name: &str, arguments: Value) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("prompt name is required".to_owned());
        }
        let mut params = json!({ "name": name });
        if !arguments.is_null() {
            params["arguments"] = arguments;
        }
        let result = self.request("prompts/get", params, CALL_TIMEOUT)?;
        Ok(format_prompt_output(&result))
    }

    /// True when the server advertised the given capability (e.g. `"resources"` or `"prompts"`).
    /// Returns true when capabilities are unknown so callers can still probe the method.
    pub fn has_capability(&self, name: &str) -> bool {
        let caps = self.capabilities();
        if caps.is_null() {
            return true;
        }
        super::tools::capability_present(&caps, name)
    }

    /// Fetches the resources advertised by this server (`resources/list`), following
    /// `nextCursor` pagination for at most 5 pages.
    pub fn list_resources(&self) -> Result<Vec<McpResource>, String> {
        let mut resources = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..5 {
            let params = cursor
                .as_ref()
                .map(|cursor| json!({ "cursor": cursor }))
                .unwrap_or_else(|| json!({}));
            let result = self.request("resources/list", params, CALL_TIMEOUT)?;
            if let Some(items) = result.get("resources").and_then(Value::as_array) {
                for item in items {
                    let Some(uri) = item
                        .get("uri")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|uri| !uri.is_empty())
                    else {
                        continue;
                    };
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(uri);
                    resources.push(McpResource {
                        uri: uri.to_owned(),
                        name: name.to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        mime_type: item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    });
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(resources)
    }

    /// Fetches resource templates advertised by this server (`resources/templates/list`),
    /// following `nextCursor` pagination for at most 5 pages.
    pub fn list_resource_templates(&self) -> Result<Vec<McpResourceTemplate>, String> {
        let mut templates = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..5 {
            let params = cursor
                .as_ref()
                .map(|cursor| json!({ "cursor": cursor }))
                .unwrap_or_else(|| json!({}));
            let result = self.request("resources/templates/list", params, CALL_TIMEOUT)?;
            if let Some(items) = result.get("resourceTemplates").and_then(Value::as_array) {
                for item in items {
                    let Some(uri_template) = item
                        .get("uriTemplate")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|uri| !uri.is_empty())
                    else {
                        continue;
                    };
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .unwrap_or(uri_template);
                    templates.push(McpResourceTemplate {
                        uri_template: uri_template.to_owned(),
                        name: name.to_owned(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                        mime_type: item
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned(),
                    });
                }
            }
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(templates)
    }

    /// Reads an MCP resource (`resources/read`) and formats its text contents for display.
    /// Binary `blob` items are summarized by MIME type and base64 length; output is capped
    /// at 128 KiB.
    #[cfg(test)]
    pub fn read_resource(&self, uri: &str) -> Result<String, String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("resource uri is required".to_owned());
        }
        let result = self.request("resources/read", json!({ "uri": uri }), CALL_TIMEOUT)?;
        Ok(format_resource_content(&result).text)
    }

    /// Reads an MCP resource and decodes image `blob` contents for preview and chat attachment.
    /// Non-image blobs remain descriptive summaries in `text`.
    pub fn read_resource_content(&self, uri: &str) -> Result<McpResourceContent, String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("resource uri is required".to_owned());
        }
        let result = self.request("resources/read", json!({ "uri": uri }), CALL_TIMEOUT)?;
        Ok(format_resource_content(&result))
    }

    /// Best-effort subscription to `notifications/resources/updated` for `uri`.
    pub fn subscribe_resource(&self, uri: &str) -> Result<(), String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("resource uri is required".to_owned());
        }
        self.request("resources/subscribe", json!({ "uri": uri }), CALL_TIMEOUT)?;
        Ok(())
    }

    /// Best-effort cancellation of a resource subscription.
    #[cfg(test)]
    pub fn unsubscribe_resource(&self, uri: &str) -> Result<(), String> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("resource uri is required".to_owned());
        }
        self.request("resources/unsubscribe", json!({ "uri": uri }), CALL_TIMEOUT)?;
        Ok(())
    }

    /// Returns and clears URIs reported by `notifications/resources/updated`.
    pub fn take_updated_resources(&self) -> Vec<String> {
        match self {
            Self::Stdio(conn) => conn.changes.take_updated(),
            Self::Http(conn) => conn.changes.take_updated(),
            Self::Sse(conn) => conn.changes.take_updated(),
        }
    }

    pub fn stop(&self) {
        match self {
            Self::Stdio(conn) => conn.stop(),
            Self::Http(conn) => conn.stop(),
            Self::Sse(conn) => conn.stop(),
        }
    }

    pub fn error_output(&self) -> String {
        match self {
            Self::Stdio(conn) => conn.error_output(),
            Self::Http(conn) => conn.error_output(),
            Self::Sse(conn) => conn.error_output(),
        }
    }

    /// Returns true (and resets the flag) when the server sent
    /// `notifications/tools/list_changed` since the last check.
    pub fn take_tools_changed(&self) -> bool {
        match self {
            Self::Stdio(conn) => conn.changes.take_tools(),
            Self::Http(conn) => conn.changes.take_tools(),
            Self::Sse(conn) => conn.changes.take_tools(),
        }
    }

    /// Returns true (and resets the flag) when the server sent
    /// `notifications/resources/list_changed` since the last check.
    pub fn take_resources_changed(&self) -> bool {
        match self {
            Self::Stdio(conn) => conn.changes.take_resources(),
            Self::Http(conn) => conn.changes.take_resources(),
            Self::Sse(conn) => conn.changes.take_resources(),
        }
    }

    /// Requests all pages of `tools/list` and clears the pending `list_changed` flag on
    /// success. Use [`refresh_server_tools`] to obtain a rebuilt [`McpTool`] list.
    #[cfg(test)]
    pub fn refresh_tools(&self) -> Result<(), String> {
        let _ = self.take_tools_changed();
        match fetch_server_tools(self, HANDSHAKE_TIMEOUT) {
            Ok(_) => Ok(()),
            Err(error) => {
                self.mark_tools_changed();
                Err(error)
            }
        }
    }

    #[cfg(test)]
    fn mark_tools_changed(&self) {
        match self {
            Self::Stdio(conn) => conn.changes.tools.store(true, Ordering::Release),
            Self::Http(conn) => conn.changes.tools.store(true, Ordering::Release),
            Self::Sse(conn) => conn.changes.tools.store(true, Ordering::Release),
        }
    }

    pub(super) fn capabilities(&self) -> Value {
        match self {
            Self::Stdio(conn) => conn
                .capabilities
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            Self::Http(conn) => conn
                .capabilities
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            Self::Sse(conn) => conn
                .capabilities
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    fn set_capabilities(&self, capabilities: Value) {
        let mut guard = match self {
            Self::Stdio(conn) => conn.capabilities.lock().unwrap_or_else(|e| e.into_inner()),
            Self::Http(conn) => conn.capabilities.lock().unwrap_or_else(|e| e.into_inner()),
            Self::Sse(conn) => conn.capabilities.lock().unwrap_or_else(|e| e.into_inner()),
        };
        *guard = capabilities;
    }
}

/// Connects configured servers, skipping disabled ones and collecting per-server errors.
pub fn connect_servers_report(
    configs: &[McpServerConfig],
    cwd: &Path,
    disabled: &[String],
) -> (McpConnections, Vec<McpTool>, Vec<(String, String)>) {
    let cwd = cwd.to_string_lossy().to_string();
    let mut connections = Vec::new();
    let mut tools = Vec::new();
    let mut failures = Vec::new();
    for config in configs {
        if disabled.iter().any(|name| name == &config.name) {
            continue;
        }
        match connect_one(config, &cwd) {
            Ok((connection, server_tools)) => {
                for raw in server_tools {
                    tools.push(build_mcp_tool(&config.name, raw));
                }
                connections.push((config.name.clone(), connection));
            }
            Err(error) => {
                crate::log_warn!(
                    "mcp server `{}` failed: {} ({})",
                    config.name,
                    error,
                    config.endpoint_label()
                );
                failures.push((config.name.clone(), error));
            }
        }
    }
    (connections, tools, failures)
}

/// Connects to each configured server, runs initialize + tools/list, and returns live
/// connections plus the flattened MCP tool list. Failed servers are skipped with a warning.
#[cfg(test)]
pub fn connect_servers(configs: &[McpServerConfig], cwd: &Path) -> (McpConnections, Vec<McpTool>) {
    let (connections, tools, _) = connect_servers_report(configs, cwd, &[]);
    (connections, tools)
}

/// Opens a fresh connection to `config` (initialize, notifications/initialized, tools/list
/// and synthetic resource/prompt tools when advertised) and returns the connection plus its
/// exposed [`McpTool`] list. Callers should stop any previous connection for the same server.
pub fn reconnect(
    config: &McpServerConfig,
    cwd: &Path,
) -> Result<(Arc<McpConnection>, Vec<McpTool>), String> {
    let cwd = cwd.to_string_lossy();
    let (connection, raw) = connect_inner(config, &cwd)?;
    let tools = raw
        .into_iter()
        .map(|raw| build_mcp_tool(&config.name, raw))
        .collect();
    Ok((connection, tools))
}

/// Re-queries `tools/list` on an existing connection and rebuilds the exposed [`McpTool`]
/// list, including synthetic resource/prompt tools when the server advertised them. The
/// pending `tools/list_changed` flag is consumed on success; poll
/// [`McpConnection::take_tools_changed`] and call this to hot-refresh tools.
#[cfg(test)]
pub fn refresh_server_tools(
    config: &McpServerConfig,
    connection: &McpConnection,
) -> Result<Vec<McpTool>, String> {
    let pending = connection.take_tools_changed();
    let mut raw = match fetch_server_tools(connection, HANDSHAKE_TIMEOUT) {
        Ok(raw) => raw,
        Err(error) => {
            if pending {
                connection.mark_tools_changed();
            }
            return Err(error);
        }
    };
    raw.extend(synthetic_tools(&connection.capabilities()));
    Ok(raw
        .into_iter()
        .map(|raw| build_mcp_tool(&config.name, raw))
        .collect())
}

fn connect_one(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Vec<RawTool>), String> {
    let (connection, tools) = reconnect(config, Path::new(cwd))?;
    let raw = tools
        .into_iter()
        .map(|tool| (tool.original_name, tool.description, tool.schema))
        .collect();
    Ok((connection, raw))
}

fn connect_handshake(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Value), String> {
    let connection = if let Some(url) = &config.url {
        if config.transport == McpTransport::Sse {
            McpConnection::connect_sse(url, &config.headers, &config.name, config.oauth.as_ref())?
        } else {
            McpConnection::connect_http(url, &config.headers, &config.name, config.oauth.as_ref())?
        }
    } else {
        let launch = launch_for_program(&config.command, &config.args, config.env.clone())?;
        McpConnection::spawn(&launch, cwd).map_err(|e| format!("spawn failed: {e}"))?
    };
    let init = match connection.request(
        "initialize",
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {
                "name": "winc-complete",
                "version": env!("CARGO_PKG_VERSION")
            }
        }),
        HANDSHAKE_TIMEOUT,
    ) {
        Ok(init) => init,
        Err(error) => {
            let tail = connection.error_output();
            connection.stop();
            return Err(if tail.is_empty() {
                error
            } else {
                format!("{error} (stderr: {tail})")
            });
        }
    };
    crate::log_debug!(
        "mcp server `{}` initialized ({}): protocol={}",
        config.name,
        if config.is_sse() {
            "sse"
        } else if config.is_http() {
            "http"
        } else {
            "stdio"
        },
        init.get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("?")
    );
    if let Err(error) = connection.notify("notifications/initialized", json!({})) {
        connection.stop();
        return Err(error);
    }
    let capabilities = init.get("capabilities").cloned().unwrap_or(Value::Null);
    connection.set_capabilities(capabilities.clone());
    Ok((connection, capabilities))
}

/// Connects to an upstream server for the `--mcp-proxy` bridge (handshake only; raw tools are
/// fetched on demand via [`fetch_server_tools`]).
pub(super) fn connect_proxy_server(
    config: &McpServerConfig,
    cwd: &Path,
) -> Result<Arc<McpConnection>, String> {
    let (connection, _capabilities) = connect_handshake(config, &cwd.to_string_lossy())?;
    Ok(connection)
}

fn connect_inner(
    config: &McpServerConfig,
    cwd: &str,
) -> Result<(Arc<McpConnection>, Vec<RawTool>), String> {
    let (connection, capabilities) = connect_handshake(config, cwd)?;
    let mut tools = match fetch_server_tools(&connection, HANDSHAKE_TIMEOUT) {
        Ok(tools) => tools,
        Err(error) => {
            connection.stop();
            return Err(error);
        }
    };
    tools.extend(synthetic_tools(&capabilities));
    Ok((connection, tools))
}

pub(super) fn fetch_server_tools(
    connection: &McpConnection,
    timeout: Duration,
) -> Result<Vec<RawTool>, String> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let params = cursor
            .as_ref()
            .map(|cursor| json!({ "cursor": cursor }))
            .unwrap_or_else(|| json!({}));
        let result = connection.request("tools/list", params, timeout)?;
        if let Some(items) = result.get("tools").and_then(Value::as_array) {
            for item in items {
                let Some(name) = item
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    continue;
                };
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let schema = item
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                tools.push((name.to_owned(), description, schema));
            }
        }
        cursor = result
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    Ok(tools)
}
