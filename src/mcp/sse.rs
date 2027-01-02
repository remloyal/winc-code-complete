use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::mcp_oauth::{McpOAuthConfig, OAuthSession};

use super::common::{
    clip_text, error_message, record_http_error, server_request_reply, ChangeFlags,
    HANDSHAKE_TIMEOUT, MAX_LINE_BYTES, OAUTH_WAIT_GRACE,
};
use super::http::ReplyTarget;

enum SseCommand {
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

type SsePending = Arc<Mutex<HashMap<u64, tokio::sync::oneshot::Sender<Result<Value, String>>>>>;

/// A live legacy HTTP+SSE connection: a worker thread maintains the GET SSE stream and
/// POSTs JSON-RPC requests to the endpoint advertised by the first `endpoint` event.
pub struct SseConnection {
    tx: Mutex<Option<tokio::sync::mpsc::UnboundedSender<SseCommand>>>,
    next: AtomicU64,
    stopped: AtomicBool,
    errors: Arc<Mutex<String>>,
    pub(super) changes: ChangeFlags,
    pub(super) capabilities: Mutex<Value>,
    shutdown: tokio::sync::watch::Sender<bool>,
    oauth_enabled: bool,
}

impl std::fmt::Debug for SseConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SseConnection")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish()
    }
}

impl SseConnection {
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
        let handshake_timeout = if oauth_enabled {
            HANDSHAKE_TIMEOUT + OAUTH_WAIT_GRACE
        } else {
            HANDSHAKE_TIMEOUT
        };
        let ready_timeout = handshake_timeout + Duration::from_secs(5);
        let server_name = server_name.to_owned();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel::<SseCommand>();
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let url = url.to_owned();
        let headers = headers.to_vec();
        let errors = Arc::new(Mutex::new(String::new()));
        let worker_errors = errors.clone();
        let changes = ChangeFlags::default();
        let worker_changes = changes.clone();
        thread::Builder::new()
            .name("mcp-sse".to_owned())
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
                let runtime_handle = rt.handle().clone();
                rt.block_on(async move {
                    let mut shutdown_rx = shutdown_rx;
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
                    let base_url = match reqwest::Url::parse(&url) {
                        Ok(url) => url,
                        Err(err) => {
                            let _ = ready_tx.send(Err(format!("invalid MCP SSE URL: {err}")));
                            return;
                        }
                    };
                    let oauth = oauth_config
                        .as_ref()
                        .map(|config| OAuthSession::new(&server_name, &url, config));
                    let pending: SsePending = Arc::new(Mutex::new(HashMap::new()));
                    let (endpoint_tx, endpoint_rx) = tokio::sync::oneshot::channel();
                    let reader_pending = pending.clone();
                    let reader_changes = worker_changes.clone();
                    let reader_client = client.clone();
                    let reader_url = base_url.clone();
                    let reader_headers = headers.clone();
                    let reader_oauth = oauth.clone();
                    let reader_handle = runtime_handle.spawn(async move {
                        let result = run_sse_stream(
                            reader_client,
                            reader_url,
                            reader_headers,
                            reader_oauth,
                            reader_pending.clone(),
                            reader_changes,
                            endpoint_tx,
                        )
                        .await;
                        let reason = result
                            .err()
                            .unwrap_or_else(|| "MCP SSE stream closed".to_owned());
                        let mut guard =
                            reader_pending.lock().unwrap_or_else(|e| e.into_inner());
                        for (_, tx) in guard.drain() {
                            let _ = tx.send(Err(reason.clone()));
                        }
                    });
                    let endpoint = tokio::select! {
                        _ = shutdown_rx.changed() => Err("MCP server stopped".to_owned()),
                        res = tokio::time::timeout(handshake_timeout, endpoint_rx) => match res {
                            Ok(Ok(result)) => result,
                            Ok(Err(_)) => Err("MCP SSE stream closed before endpoint event".to_owned()),
                            Err(_) => Err(format!(
                                "MCP SSE handshake timed out after {}s",
                                handshake_timeout.as_secs()
                            )),
                        },
                    };
                    let endpoint = match endpoint {
                        Ok(endpoint) => endpoint,
                        Err(error) => {
                            reader_handle.abort();
                            let _ = ready_tx.send(Err(error));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    loop {
                        let command = tokio::select! {
                            _ = shutdown_rx.changed() => break,
                            command = cmd_rx.recv() => match command {
                                Some(command) => command,
                                None => break,
                            },
                        };
                        match command {
                            SseCommand::Stop => break,
                            SseCommand::Request {
                                id,
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = sse_request(
                                    &client,
                                    &endpoint,
                                    &headers,
                                    oauth.as_deref(),
                                    &pending,
                                    &mut shutdown_rx,
                                    id,
                                    &method,
                                    params,
                                    timeout,
                                )
                                .await;
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                            SseCommand::Notify {
                                method,
                                params,
                                timeout,
                                reply,
                            } => {
                                let result = sse_notify(
                                    &client,
                                    &endpoint,
                                    &headers,
                                    oauth.as_deref(),
                                    &mut shutdown_rx,
                                    &method,
                                    params,
                                    timeout,
                                )
                                .await;
                                if let Err(err) = &result {
                                    record_http_error(&worker_errors, err);
                                }
                                let _ = reply.send(result);
                            }
                        }
                    }
                    reader_handle.abort();
                    let mut guard = pending.lock().unwrap_or_else(|e| e.into_inner());
                    for (_, tx) in guard.drain() {
                        let _ = tx.send(Err("MCP server stopped".to_owned()));
                    }
                });
            })
            .map_err(|e| format!("spawn MCP SSE worker: {e}"))?;
        match ready_rx.recv_timeout(ready_timeout) {
            Ok(Ok(())) => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => {
                let _ = shutdown_tx.send(true);
                return Err("MCP SSE worker failed to start".to_owned());
            }
        }
        Ok(Arc::new(Self {
            tx: Mutex::new(Some(cmd_tx)),
            next: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            errors,
            changes,
            capabilities: Mutex::new(Value::Null),
            shutdown: shutdown_tx,
            oauth_enabled,
        }))
    }

    fn send_command(&self, command: SseCommand) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("MCP server stopped".to_owned());
        }
        let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(tx) => tx
                .send(command)
                .map_err(|_| "MCP SSE worker stopped".to_owned()),
            None => Err("MCP server stopped".to_owned()),
        }
    }

    pub fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let (reply, rx) = mpsc::channel();
        self.send_command(SseCommand::Notify {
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
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP SSE worker stopped".to_owned()),
        }
    }

    pub fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (reply, rx) = mpsc::channel();
        self.send_command(SseCommand::Request {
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
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("MCP SSE worker stopped".to_owned()),
        }
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        let tx = self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        let _ = self.shutdown.send(true);
        if let Some(tx) = tx {
            let _ = tx.send(SseCommand::Stop);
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

#[allow(clippy::too_many_arguments)]
async fn sse_request(
    client: &reqwest::Client,
    endpoint: &reqwest::Url,
    headers: &[(String, String)],
    oauth: Option<&OAuthSession>,
    pending: &SsePending,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    id: u64,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value, String> {
    let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, tx);
    if let Err(error) = sse_post(
        client,
        endpoint,
        headers,
        oauth,
        body,
        method,
        timeout,
        shutdown_rx,
    )
    .await
    {
        pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        return Err(error);
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let result = tokio::select! {
        _ = shutdown_rx.changed() => Err("MCP server stopped".to_owned()),
        res = tokio::time::timeout_at(deadline, rx) => match res {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("MCP SSE stream closed".to_owned()),
            Err(_) => Err(format!(
                "MCP request `{method}` timed out after {}s",
                timeout.as_secs()
            )),
        },
    };
    pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    result
}

#[allow(clippy::too_many_arguments)]
async fn sse_notify(
    client: &reqwest::Client,
    endpoint: &reqwest::Url,
    headers: &[(String, String)],
    oauth: Option<&OAuthSession>,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<(), String> {
    let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
    let body = serde_json::to_string(&message).map_err(|e| e.to_string())?;
    sse_post(
        client,
        endpoint,
        headers,
        oauth,
        body,
        method,
        timeout,
        shutdown_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn sse_post(
    client: &reqwest::Client,
    endpoint: &reqwest::Url,
    headers: &[(String, String)],
    oauth: Option<&OAuthSession>,
    body: String,
    method: &str,
    timeout: Duration,
    shutdown_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let has_config_auth = headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
    let mut auth_header = oauth.and_then(|oauth| oauth.authorization_header());
    let mut attempts = 0;
    loop {
        let mut builder = client
            .post(endpoint.as_str())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body.clone());
        for (key, value) in headers {
            if !key.eq_ignore_ascii_case("content-type") && !key.eq_ignore_ascii_case("accept") {
                builder = builder.header(key, value);
            }
        }
        if let Some(auth) = auth_header.as_deref() {
            if !has_config_auth {
                builder = builder.header(reqwest::header::AUTHORIZATION, auth);
            }
        }
        let response = tokio::select! {
            _ = shutdown_rx.changed() => return Err("MCP server stopped".to_owned()),
            res = tokio::time::timeout(timeout, builder.send()) => match res {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    return Err(format!("MCP SSE request `{method}` failed: {error}"))
                }
                Err(_) => return Err(format!("MCP SSE request `{method}` timed out")),
            },
        };
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
            if let Some(oauth) = oauth {
                let www_authenticate = response
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                auth_header = Some(
                    oauth
                        .handle_unauthorized(
                            client,
                            www_authenticate.as_deref(),
                            auth_header.as_deref(),
                        )
                        .await
                        .map_err(|error| format!("MCP SSE `{method}` OAuth failed: {error}"))?,
                );
                attempts += 1;
                continue;
            }
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(format!("MCP SSE {status}: {}", clip_text(body.trim(), 500)));
        }
        return Ok(());
    }
}

#[derive(Default)]
struct SseEventState {
    event: String,
    data: Vec<String>,
}

impl SseEventState {
    fn push_line(&mut self, line: &str) -> Option<(String, String)> {
        if line.is_empty() {
            return self.flush();
        }
        if let Some(rest) = line.strip_prefix("event:") {
            self.event = rest.trim().to_owned();
        } else if let Some(rest) = line.strip_prefix("data:") {
            self.data.push(rest.trim_start().to_owned());
        }
        None
    }

    fn flush(&mut self) -> Option<(String, String)> {
        if self.data.is_empty() && self.event.is_empty() {
            return None;
        }
        let event = std::mem::take(&mut self.event);
        let data = std::mem::take(&mut self.data).join("\n");
        Some((event, data))
    }
}

async fn run_sse_stream(
    client: reqwest::Client,
    base_url: reqwest::Url,
    headers: Vec<(String, String)>,
    oauth: Option<Arc<OAuthSession>>,
    pending: SsePending,
    changes: ChangeFlags,
    endpoint_tx: tokio::sync::oneshot::Sender<Result<reqwest::Url, String>>,
) -> Result<(), String> {
    let mut endpoint_tx = Some(endpoint_tx);
    let result = sse_stream_inner(
        &client,
        &base_url,
        &headers,
        oauth.as_deref(),
        &oauth,
        &pending,
        &changes,
        &mut endpoint_tx,
    )
    .await;
    if let Err(error) = &result {
        if let Some(tx) = endpoint_tx.take() {
            let _ = tx.send(Err(error.clone()));
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn sse_stream_inner(
    client: &reqwest::Client,
    base_url: &reqwest::Url,
    headers: &[(String, String)],
    oauth_session: Option<&OAuthSession>,
    oauth: &Option<Arc<OAuthSession>>,
    pending: &SsePending,
    changes: &ChangeFlags,
    endpoint_tx: &mut Option<tokio::sync::oneshot::Sender<Result<reqwest::Url, String>>>,
) -> Result<(), String> {
    let has_config_auth = headers
        .iter()
        .any(|(key, _)| key.eq_ignore_ascii_case("authorization"));
    let mut auth_header = oauth_session.and_then(|oauth| oauth.authorization_header());
    let mut attempts = 0;
    let response = loop {
        let mut builder = client
            .get(base_url.as_str())
            .header(reqwest::header::ACCEPT, "text/event-stream");
        for (key, value) in headers {
            if !key.eq_ignore_ascii_case("accept") {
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
            .map_err(|error| format!("MCP SSE connect failed: {error}"))?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED && attempts == 0 {
            if let Some(session) = oauth_session {
                let www_authenticate = response
                    .headers()
                    .get(reqwest::header::WWW_AUTHENTICATE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                auth_header = Some(
                    session
                        .handle_unauthorized(
                            client,
                            www_authenticate.as_deref(),
                            auth_header.as_deref(),
                        )
                        .await
                        .map_err(|error| format!("MCP SSE OAuth failed: {error}"))?,
                );
                attempts += 1;
                continue;
            }
        }
        break response;
    };
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "MCP SSE GET {status}: {}",
            clip_text(body.trim(), 500)
        ));
    }
    let mut stream = response.bytes_stream();
    let mut line_buf: Vec<u8> = Vec::new();
    let mut event_state = SseEventState::default();
    let mut endpoint: Option<reqwest::Url> = None;
    let mut reply_target: Option<ReplyTarget> = None;
    loop {
        let chunk = match stream.next().await {
            Some(Ok(chunk)) => chunk,
            Some(Err(error)) => return Err(format!("MCP SSE stream failed: {error}")),
            None => {
                if !line_buf.is_empty() {
                    let line = String::from_utf8_lossy(&line_buf);
                    let line = line.trim_end_matches(['\r', '\n']);
                    if let Some((event, data)) = event_state.push_line(line) {
                        handle_sse_event(
                            &event,
                            &data,
                            base_url,
                            &mut endpoint,
                            endpoint_tx,
                            &mut reply_target,
                            client,
                            headers,
                            oauth,
                            pending,
                            changes,
                        )?;
                    }
                    line_buf.clear();
                }
                if let Some((event, data)) = event_state.flush() {
                    handle_sse_event(
                        &event,
                        &data,
                        base_url,
                        &mut endpoint,
                        endpoint_tx,
                        &mut reply_target,
                        client,
                        headers,
                        oauth,
                        pending,
                        changes,
                    )?;
                }
                return Err("MCP SSE stream ended".to_owned());
            }
        };
        line_buf.extend_from_slice(&chunk);
        if line_buf.len() > MAX_LINE_BYTES {
            line_buf.clear();
        }
        while let Some(pos) = line_buf.iter().position(|&byte| byte == b'\n') {
            let line_bytes: Vec<u8> = line_buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some((event, data)) = event_state.push_line(line) {
                handle_sse_event(
                    &event,
                    &data,
                    base_url,
                    &mut endpoint,
                    endpoint_tx,
                    &mut reply_target,
                    client,
                    headers,
                    oauth,
                    pending,
                    changes,
                )?;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_sse_event(
    event: &str,
    data: &str,
    base_url: &reqwest::Url,
    endpoint: &mut Option<reqwest::Url>,
    endpoint_tx: &mut Option<tokio::sync::oneshot::Sender<Result<reqwest::Url, String>>>,
    reply_target: &mut Option<ReplyTarget>,
    client: &reqwest::Client,
    headers: &[(String, String)],
    oauth: &Option<Arc<OAuthSession>>,
    pending: &SsePending,
    changes: &ChangeFlags,
) -> Result<(), String> {
    let trimmed = data.trim();
    let is_endpoint = event.eq_ignore_ascii_case("endpoint")
        || (event.is_empty() && endpoint.is_none() && looks_like_endpoint_payload(trimmed));
    if is_endpoint {
        let url = resolve_sse_endpoint(base_url, trimmed)?;
        if let Some(tx) = endpoint_tx.take() {
            let _ = tx.send(Ok(url.clone()));
        }
        *reply_target = Some(ReplyTarget {
            client: client.clone(),
            url: url.as_str().to_owned(),
            headers: headers.to_vec(),
            session_id: None,
            protocol_version: None,
            oauth: oauth.clone(),
        });
        *endpoint = Some(url);
        return Ok(());
    }
    if endpoint.is_none() || trimmed.is_empty() {
        return Ok(());
    }
    let Some(target) = reply_target.as_ref() else {
        return Ok(());
    };
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(());
    };
    route_sse_message(&value, pending, target, changes);
    Ok(())
}

fn looks_like_endpoint_payload(data: &str) -> bool {
    if data.is_empty() || serde_json::from_str::<Value>(data).is_ok() {
        return false;
    }
    data.starts_with('/')
        || data.starts_with("http://")
        || data.starts_with("https://")
        || !data.chars().any(char::is_whitespace)
}

fn resolve_sse_endpoint(base: &reqwest::Url, endpoint: &str) -> Result<reqwest::Url, String> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return Err("MCP SSE endpoint event was empty".to_owned());
    }
    let url = base
        .join(endpoint)
        .map_err(|error| format!("invalid MCP SSE endpoint: {error}"))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(format!(
            "unsupported MCP SSE endpoint scheme `{other}` (expected http or https)"
        )),
    }
}

fn route_sse_message(
    value: &Value,
    pending: &SsePending,
    target: &ReplyTarget,
    changes: &ChangeFlags,
) {
    if let Some(items) = value.as_array() {
        for item in items {
            route_sse_message(item, pending, target, changes);
        }
        return;
    }
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        if let Some(id) = value.get("id").filter(|id| !id.is_null()) {
            target.spawn_reply(server_request_reply(method, id));
        } else {
            changes.note(method, value.get("params").unwrap_or(&Value::Null));
        }
        return;
    }
    let Some(id) = value.get("id").and_then(Value::as_u64) else {
        return;
    };
    let Some(tx) = pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id)
    else {
        return;
    };
    let result = if let Some(error) = value.get("error") {
        Err(error_message(error))
    } else {
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    };
    let _ = tx.send(result);
}
