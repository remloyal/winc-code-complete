use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::mcp_oauth::{McpOAuthConfig, OAuthSession};

use super::common::{
    clip_text, error_message, record_http_error, server_request_reply, ChangeFlags,
    HANDSHAKE_TIMEOUT, MAX_HTTP_RESPONSE_BYTES, OAUTH_WAIT_GRACE,
};

#[derive(Default)]
struct HttpState {
    session_id: Option<String>,
    protocol_version: Option<String>,
}

enum HttpCommand {
    Request {
        id: u64,
        method: String,
        params: Value,
        timeout: Duration,
        reply: mpsc::Sender<Result<Value, String>>,
    },
    Notify {
        method: String,
        params: Value,
        timeout: Duration,
        reply: mpsc::Sender<Result<(), String>>,
    },
    Stop,
}

pub struct HttpConnection {
    tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<HttpCommand>>>,
    next: AtomicU64,
    stopped: AtomicBool,
    errors: Arc<Mutex<String>>,
    pub(super) changes: ChangeFlags,
    pub(super) capabilities: Mutex<Value>,
    oauth_enabled: bool,
}

impl std::fmt::Debug for HttpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl HttpConnection {
    pub(super) fn connect(
        url: &str,
        headers: &[(String, String)],
        server_name: &str,
        oauth_config: Option<&McpOAuthConfig>,
    ) -> Result<Arc<Self>, String> {
        let parsed =
            reqwest::Url::parse(url).map_err(|e| format!("invalid MCP URL `{url}`: {e}"))?;
        match parsed.scheme() {
            "http" | "https" => {}
            other => {
                return Err(format!(
                    "unsupported MCP URL scheme `{other}` (expected http or https)"
                ))
            }
        }
        let oauth_config = oauth_config
            .filter(|_| {
                !headers
                    .iter()
                    .any(|(key, _)| key.eq_ignore_ascii_case("authorization"))
            })
            .cloned();
        let oauth_enabled = oauth_config.is_some();
        let server_name = server_name.to_owned();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<HttpCommand>();
        let url = url.to_owned();
        let headers = headers.to_vec();
        let errors = Arc::new(Mutex::new(String::new()));
        let worker_errors = errors.clone();
        let changes = ChangeFlags::default();
        let worker_changes = changes.clone();
        thread::Builder::new()
            .name("mcp-http".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!("runtime: {err}")));
                        return;
                    }
                };
                rt.block_on(async move {
                    let client = match reqwest::Client::builder()
                        .connect_timeout(Duration::from_secs(10))
                        .build()
                    {
                        Ok(client) => client,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!("http client: {err}")));
                            return;
                        }
                    };
                    let oauth = oauth_config
                        .as_ref()
                        .map(|config| OAuthSession::new(&server_name, &url, config));
                    let _ = ready_tx.send(Ok(()));
                    let endpoint = HttpEndpoint {
                        client: &client,
                        url: &url,
                        headers: &headers,
                        oauth,
                    };
                    let mut state = HttpState::default();
                    while let Some(command) = cmd_rx.recv().await {
                        match command {
                            HttpCommand::Stop => break,
                            HttpCommand::Request {
                                id,
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = http_rpc(
                                    &endpoint,
                                    &mut state,
                                    Some(id),
                                    &method,
                                    params,
                                    timeout,
                                    &worker_changes,
                                )
                                .await;
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                            HttpCommand::Notify {
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = http_rpc(
                                    &endpoint,
                                    &mut state,
                                    None,
                                    &method,
                                    params,
                                    timeout,
                                    &worker_changes,
                                )
                                .await
                                .map(|_| ());
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                        }
                    }
                });
            })
            .map_err(|e| format!("spawn MCP HTTP worker: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => return Err("MCP HTTP worker failed to start".to_owned()),
        }
        Ok(Arc::new(Self {
            tx: Mutex::new(Some(cmd_tx)),
            next: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            errors,
            changes,
            capabilities: Mutex::new(Value::Null),
            oauth_enabled,
        }))
    }

    fn send_command(&self, command: HttpCommand) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MCP server stopped".to_owned());
        }
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(command)
                .map_err(|_| "MCP HTTP worker stopped".to_owned()),
            None => Err("MCP server stopped".to_owned()),
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.send_command(HttpCommand::Notify {
            method: method.to_owned(),
            params,
            timeout: HANDSHAKE_TIMEOUT,
            reply,
        })?;
        let wait = HANDSHAKE_TIMEOUT
            + Duration::from_secs(2)
            + if self.oauth_enabled {
                OAUTH_WAIT_GRACE
            } else {
                Duration::ZERO
            };
        match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                HANDSHAKE_TIMEOUT.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP HTTP worker stopped".to_owned()),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, rx) = mpsc::channel();
        self.send_command(HttpCommand::Request {
            id,
            method: method.to_owned(),
            params,
            timeout,
            reply,
        })?;
        let wait = timeout
            + Duration::from_secs(2)
            + if self.oauth_enabled {
                OAUTH_WAIT_GRACE
            } else {
                Duration::ZERO
            };
        match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP HTTP worker stopped".to_owned()),
        }
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = tx {
            let _ = tx.send(HttpCommand::Stop);
        }
    }

    pub fn error_output(&self) -> String {
        self.errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trim()
            .to_owned()
    }
}

struct HttpEndpoint<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    headers: &'a [(String, String)],
    oauth: Option<Arc<OAuthSession>>,
}

/// Destination for JSON-RPC responses to server-initiated requests.
#[derive(Clone)]
pub(super) struct ReplyTarget {
    pub(super) client: reqwest::Client,
    pub(super) url: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) session_id: Option<String>,
    pub(super) protocol_version: Option<String>,
    pub(super) oauth: Option<Arc<OAuthSession>>,
}

impl ReplyTarget {
    pub(super) fn spawn_reply(&self, message: Value) {
        let target = self.clone();
        tokio::spawn(async move {
            let _ = target.post(message).await;
        });
    }

    async fn post(&self, message: Value) -> Result<(), String> {
        let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
        let has_config_auth = self
            .headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
        let mut auth_header = self
            .oauth
            .as_ref()
            .and_then(|oauth| oauth.authorization_header());
        let mut attempts = 0;
        loop {
            let mut builder = self
                .client
                .post(&self.url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .header(reqwest::header::ACCEPT, "application/json")
                .timeout(Duration::from_secs(10))
                .body(body.clone());
            if let Some(session) = &self.session_id {
                builder = builder.header("Mcp-Session-Id", session);
            }
            if let Some(version) = &self.protocol_version {
                builder = builder.header("MCP-Protocol-Version", version);
            }
            for (key, value) in &self.headers {
                if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept")
                {
                    builder = builder.header(key, value);
                }
            }
            if let Some(auth) = auth_header.as_deref() {
                if !has_config_auth {
                    builder = builder.header(reqwest::header::AUTHORIZATION, auth);
                }
            }
            let response = builder.send().await.map_err(|e| e.to_string())?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
                if let Some(oauth) = self.oauth.as_deref() {
                    let www_authenticate = response
                        .headers()
                        .get(reqwest::header::WWW_AUTHENTICATE)
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    auth_header = Some(
                        oauth
                            .handle_unauthorized(
                                &self.client,
                                www_authenticate.as_deref(),
                                auth_header.as_deref(),
                            )
                            .await?,
                    );
                    attempts += 1;
                    continue;
                }
            }
            return Ok(());
        }
    }
}

fn handle_incoming_message(
    value: &Value,
    target_id: Option<u64>,
    reply_target: &ReplyTarget,
    changes: &ChangeFlags,
) -> Option<Result<Value, String>> {
    if let Some(items) = value.as_array() {
        let mut found = None;
        for item in items {
            if let Some(result) = handle_incoming_message(item, target_id, reply_target, changes) {
                found = Some(result);
            }
        }
        return found;
    }
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        if let Some(id) = value.get("id").filter(|id| !id.is_null()) {
            reply_target.spawn_reply(server_request_reply(method, id));
        } else {
            changes.note(method, value.get("params").unwrap_or(&Value::Null));
        }
        return None;
    }
    target_id.and_then(|id| find_response(value, id))
}

async fn http_rpc(
    endpoint: &HttpEndpoint<'_>,
    state: &mut HttpState,
    id: Option<u64>,
    method: &str,
    params: Value,
    timeout: Duration,
    changes: &ChangeFlags,
) -> Result<Value, String> {
    let mut message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    if let Some(id) = id {
        message["id"] = json!(id);
    }
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    let session_id = state.session_id.clone();
    let protocol_version = state.protocol_version.clone();
    let has_config_auth = endpoint
        .headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
    let mut auth_header = endpoint
        .oauth
        .as_ref()
        .and_then(|oauth| oauth.authorization_header());
    let mut attempts = 0;
    let response = loop {
        let mut builder = endpoint
            .client
            .post(endpoint.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .timeout(timeout)
            .body(body.clone());
        if let Some(session) = &session_id {
            builder = builder.header("Mcp-Session-Id", session);
        }
        if let Some(version) = &protocol_version {
            builder = builder.header("MCP-Protocol-Version", version);
        }
        for (key, value) in endpoint.headers {
            if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept") {
                builder = builder.header(key, value);
            }
        }
        if let Some(auth) = auth_header.as_deref() {
            if !has_config_auth {
                builder = builder.header(reqwest::header::AUTHORIZATION, auth);
            }
        }
        let response = builder
            .send()
            .await
            .map_err(|e| format!("MCP HTTP request `{method}` failed: {e}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
            if let Some(oauth) = endpoint.oauth.as_deref() {
                let www_authenticate = response
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                auth_header = Some(
                    oauth
                        .handle_unauthorized(
                            endpoint.client,
                            www_authenticate.as_deref(),
                            auth_header.as_deref(),
                        )
                        .await
                        .map_err(|error| format!("MCP HTTP `{method}` OAuth failed: {error}"))?,
                );
                attempts += 1;
                continue;
            }
        }
        break response;
    };
    let status = response.status();
    if let Some(session) = response
        .headers()
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|session| !session.is_empty())
    {
        state.session_id = Some(session.to_owned());
    }
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "MCP HTTP {status}: {}",
            clip_text(body.trim(), 500)
        ));
    }
    let Some(id) = id else {
        return Ok(Value::Null);
    };
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let value = if content_type.contains("text/event-stream") {
        let reply_target = ReplyTarget {
            client: endpoint.client.clone(),
            url: endpoint.url.to_owned(),
            headers: endpoint.headers.to_vec(),
            session_id: state.session_id.clone(),
            protocol_version: state.protocol_version.clone(),
            oauth: endpoint.oauth.clone(),
        };
        read_sse_response(response, id, method, timeout, &reply_target, changes).await?
    } else {
        let text = response
            .text()
            .await
            .map_err(|e| format!("MCP HTTP read `{method}` failed: {e}"))?;
        parse_jsonrpc_response(&text, id, method)?
    };
    if method == "initialize" {
        state.protocol_version = Some(
            value
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05")
                .to_owned(),
        );
    }
    Ok(value)
}

async fn read_sse_response(
    response: reqwest::Response,
    target_id: u64,
    method: &str,
    timeout: Duration,
    reply_target: &ReplyTarget,
    changes: &ChangeFlags,
) -> Result<Value, String> {
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();
    let mut total = 0usize;
    let fut = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("MCP HTTP stream `{method}` failed: {e}"))?;
            total += chunk.len();
            if total > MAX_HTTP_RESPONSE_BYTES {
                return Err(format!("MCP HTTP `{method}` response is too large"));
            }
            buffer.extend_from_slice(&chunk);
            while let Some(pos) = buffer.iter().position(|&byte| byte == b'\n') {
                let line_bytes: Vec<u8> = buffer.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let line = line.trim_end_matches(['\r', '\n']);
                if line.is_empty() {
                    if let Some(result) =
                        take_sse_event(&mut data_lines, target_id, reply_target, changes)
                    {
                        return result;
                    }
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_owned());
                }
            }
        }
        if !buffer.is_empty() {
            let line = String::from_utf8_lossy(&buffer);
            if let Some(rest) = line.trim_end_matches(['\r', '\n']).strip_prefix("data:") {
                data_lines.push(rest.trim_start().to_owned());
            }
        }
        if let Some(result) = take_sse_event(&mut data_lines, target_id, reply_target, changes) {
            return result;
        }
        Err(format!(
            "MCP HTTP `{method}` SSE stream ended without a response"
        ))
    };
    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        format!(
            "MCP request `{method}` timed out after {}s",
            timeout.as_secs()
        )
    })?
}

fn take_sse_event(
    data_lines: &mut Vec<String>,
    target_id: u64,
    reply_target: &ReplyTarget,
    changes: &ChangeFlags,
) -> Option<Result<Value, String>> {
    if data_lines.is_empty() {
        return None;
    }
    let data = data_lines.join("\n");
    data_lines.clear();
    let Ok(value) = serde_json::from_str::<Value>(&data) else {
        return None;
    };
    handle_incoming_message(&value, Some(target_id), reply_target, changes)
}

fn parse_jsonrpc_response(text: &str, id: u64, method: &str) -> Result<Value, String> {
    if text.trim().is_empty() {
        return Err(format!("MCP HTTP `{method}` returned an empty response"));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|e| format!("MCP HTTP `{method}` returned invalid JSON: {e}"))?;
    find_response(&value, id).ok_or_else(|| {
        format!(
            "MCP HTTP `{method}` response missing id {id}: {}",
            clip_text(text.trim(), 300)
        )
    })?
}

fn find_response(value: &Value, id: u64) -> Option<Result<Value, String>> {
    if let Some(items) = value.as_array() {
        for item in items {
            if let Some(result) = find_response(item, id) {
                return Some(result);
            }
        }
        return None;
    }
    let message_id = value.get("id").and_then(Value::as_u64)?;
    if message_id != id || value.get("method").is_some() {
        return None;
    }
    Some(if let Some(error) = value.get("error") {
        Err(error_message(error))
    } else {
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    })
}
