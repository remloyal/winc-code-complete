use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::tests_support::{read_http_request, sse_message_events};
use super::*;

#[tokio::test]
async fn streamable_http_handshake_and_tool_call() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    let seen_server = seen.clone();
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(&body) else {
                continue;
            };
            let method = message
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            seen_server
                .lock()
                .unwrap()
                .push((headers, method.clone(), message.clone()));
            let response = match method.as_str() {
                "initialize" => {
                    let body = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "http-mock", "version": "1.0.0" }
                        }
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-123\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                }
                "notifications/initialized" => {
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                }
                "tools/list" => {
                    let event = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {
                                    "name": "echo",
                                    "description": "Echo supplied text back.",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "text": { "type": "string" } }
                                    }
                                },
                                {
                                    "name": "add",
                                    "description": "Add two numbers.",
                                    "inputSchema": { "type": "object", "properties": {} }
                                }
                            ]
                        }
                    });
                    let body = format!(
                        "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{}}}}\n\nevent: message\ndata: {event}\n\n"
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                }
                "tools/call" => {
                    let name = message
                        .pointer("/params/name")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let text = if name == "echo" {
                        format!(
                            "echo: {}",
                            message
                                .pointer("/params/arguments/text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                        )
                    } else {
                        "ok".to_owned()
                    };
                    let body = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "content": [{ "type": "text", "text": text }] }
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                }
                _ => {
                    "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                }
            };
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    let config = McpServerConfig {
        name: "remote".into(),
        command: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        url: Some(format!("http://{addr}/mcp")),
        headers: vec![("Authorization".into(), "Bearer test".into())],
        transport: McpTransport::Http,
        oauth: None,
    };
    let (connections, tools) =
        tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
            .await
            .unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].exposed_name, "mcp__remote__echo");
    let connection = connections[0].1.clone();
    let result = tokio::task::spawn_blocking(move || {
        connection.call_tool("echo", json!({ "text": "hi" }))
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(format_tool_result(&result).unwrap(), "echo: hi");
    connections[0].1.stop();
    server.abort();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    let request_headers = |method: &str| {
        seen.iter()
            .find(|(_, name, _)| name == method)
            .map(|(headers, _, _)| headers.to_ascii_lowercase())
            .unwrap_or_default()
    };
    let initialize = request_headers("initialize");
    assert!(initialize.contains("authorization: bearer test"));
    assert!(!initialize.contains("mcp-session-id"));
    assert!(!initialize.contains("mcp-protocol-version"));
    let notification = request_headers("notifications/initialized");
    assert!(notification.contains("mcp-session-id: sess-123"));
    assert!(notification.contains("mcp-protocol-version: 2025-03-26"));
    let list = request_headers("tools/list");
    assert!(list.contains("mcp-session-id: sess-123"));
    assert!(list.contains("mcp-protocol-version: 2025-03-26"));
    let call = seen
        .iter()
        .find(|(_, name, _)| name == "tools/call")
        .unwrap();
    assert_eq!(
        call.2.pointer("/params/name").and_then(Value::as_str),
        Some("echo")
    );
}


fn form_params(body: &str) -> HashMap<String, String> {
    body.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                crate::mcp_oauth::percent_decode(key),
                crate::mcp_oauth::percent_decode(value),
            )
        })
        .collect()
}


#[tokio::test]
async fn streamable_http_handles_server_requests_and_list_changed() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let server = tokio::spawn({
        let replies = replies.clone();
        async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let replies = replies.clone();
                tokio::spawn(async move {
                    let Some((_headers, body)) = read_http_request(&mut socket).await else {
                        return;
                    };
                    let Ok(message) = serde_json::from_str::<Value>(&body) else {
                        return;
                    };
                    if message.get("method").is_none() {
                        replies.lock().unwrap().push(message);
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        let _ = socket.shutdown().await;
                        return;
                    }
                    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = message.get("id").cloned().unwrap_or(Value::Null);
                    let response = match method {
                        "initialize" => {
                            let body = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "http-mock", "version": "1.0.0" }
                                }
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        "notifications/initialized" => {
                            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_owned()
                        }
                        "tools/list" => {
                            let target = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [{
                                        "name": "echo",
                                        "description": "Echo.",
                                        "inputSchema": { "type": "object", "properties": {} }
                                    }]
                                }
                            });
                            let events = sse_message_events(&[
                                json!({"jsonrpc":"2.0","id":71,"method":"ping","params":{}}),
                                json!({"jsonrpc":"2.0","id":72,"method":"roots/list","params":{}}),
                                json!({"jsonrpc":"2.0","id":73,"method":"custom/unknown","params":{}}),
                                json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}),
                                json!({"jsonrpc":"2.0","method":"notifications/resources/list_changed","params":{}}),
                                json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"mem://a"}}),
                                target,
                            ]);
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{events}",
                                events.len()
                            )
                        }
                        _ => {
                            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_owned()
                        }
                    };
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        }
    });
    let config = McpServerConfig {
        name: "remote".into(),
        command: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        url: Some(format!("http://{addr}/mcp")),
        headers: vec![("Authorization".into(), "Bearer test".into())],
        transport: McpTransport::Http,
        oauth: None,
    };
    let (connections, tools) =
        tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
            .await
            .unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(tools.len(), 1);
    let connection = connections[0].1.clone();
    assert!(connection.take_tools_changed());
    assert!(!connection.take_tools_changed());
    assert!(connection.take_resources_changed());
    assert!(!connection.take_resources_changed());
    assert_eq!(connection.take_updated_resources(), vec!["mem://a".to_owned()]);
    assert!(connection.take_updated_resources().is_empty());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if replies.lock().unwrap().len() >= 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server requests were not answered: {:?}",
            replies.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let replies = replies.lock().unwrap().clone();
    let reply_for = |id: i64| {
        replies
            .iter()
            .find(|message| message.get("id").and_then(Value::as_i64) == Some(id))
            .unwrap()
    };
    assert_eq!(reply_for(71).get("result"), Some(&json!({})));
    assert_eq!(reply_for(72).get("result"), Some(&json!({ "roots": [] })));
    assert_eq!(reply_for(73).pointer("/error/code"), Some(&json!(-32601)));
    connection.stop();
    server.abort();
}


#[tokio::test]
async fn http_oauth_flow_discovers_registers_pkce_refreshes_and_persists_tokens() {
    let _token_env_guard = crate::mcp_oauth::TOKEN_FILE_ENV_LOCK.lock().await;
    use tokio::io::AsyncWriteExt;

    let root = std::env::temp_dir().join(format!(
        "winc_complete_mcp_oauth_flow_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let tokens_path = root.join("mcp-tokens.json");
    let auth_url_path = root.join("auth-url.txt");
    std::env::set_var("WINC_COMPLETE_MCP_OAUTH_NO_BROWSER", "1");
    std::env::set_var("WINC_COMPLETE_MCP_TOKENS", &tokens_path);
    std::env::set_var("WINC_COMPLETE_MCP_OAUTH_AUTH_URL_FILE", &auth_url_path);

    let auth_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_addr = auth_listener.local_addr().unwrap();
    let mcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_addr = mcp_listener.local_addr().unwrap();
    let register_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let token_bodies = Arc::new(Mutex::new(Vec::<String>::new()));
    let expected_challenge: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let access1_valid = Arc::new(AtomicBool::new(true));

    let auth_task = tokio::spawn({
        let register_bodies = register_bodies.clone();
        let token_bodies = token_bodies.clone();
        let expected_challenge = expected_challenge.clone();
        async move {
            loop {
                let Ok((mut socket, _)) = auth_listener.accept().await else {
                    break;
                };
                let register_bodies = register_bodies.clone();
                let token_bodies = token_bodies.clone();
                let expected_challenge = expected_challenge.clone();
                tokio::spawn(async move {
                    let Some((headers, body)) = read_http_request(&mut socket).await else {
                        return;
                    };
                    let request_line = headers.lines().next().unwrap_or("").to_owned();
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or("");
                    let path = parts.next().unwrap_or("");
                    let respond = |value: &Value, status: &str| {
                        let body = value.to_string();
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    };
                    let response = match (method, path) {
                        ("GET", "/.well-known/oauth-protected-resource") => respond(
                            &json!({
                                "authorization_servers": [format!("http://{auth_addr}")],
                                "resource": format!("http://{mcp_addr}/mcp")
                            }),
                            "200 OK",
                        ),
                        ("GET", "/.well-known/oauth-authorization-server") => respond(
                            &json!({
                                "authorization_endpoint": format!("http://{auth_addr}/authorize"),
                                "token_endpoint": format!("http://{auth_addr}/token"),
                                "registration_endpoint": format!("http://{auth_addr}/register"),
                                "scopes_supported": ["mcp:tools"],
                                "code_challenge_methods_supported": ["S256"]
                            }),
                            "200 OK",
                        ),
                        ("POST", "/register") => {
                            if let Ok(value) = serde_json::from_str::<Value>(&body) {
                                register_bodies.lock().unwrap().push(value);
                            }
                            respond(&json!({ "client_id": "dyn-client" }), "200 OK")
                        }
                        ("POST", "/token") => {
                            token_bodies.lock().unwrap().push(body.clone());
                            let params = form_params(&body);
                            match params.get("grant_type").map(String::as_str) {
                                Some("authorization_code") => {
                                    let challenge = expected_challenge.lock().unwrap().clone();
                                    let verifier = params
                                        .get("code_verifier")
                                        .cloned()
                                        .unwrap_or_default();
                                    let computed = crate::mcp_oauth::pkce_challenge(&verifier);
                                    let valid = params.get("code").map(String::as_str)
                                        == Some("auth-code-1")
                                        && params.get("client_id").map(String::as_str)
                                            == Some("dyn-client")
                                        && params.contains_key("redirect_uri")
                                        && verifier.len() >= 43
                                        && challenge.as_deref() == Some(computed.as_str());
                                    if valid {
                                        respond(
                                            &json!({
                                                "access_token": "access-1",
                                                "token_type": "Bearer",
                                                "expires_in": 3600,
                                                "refresh_token": "refresh-1"
                                            }),
                                            "200 OK",
                                        )
                                    } else {
                                        respond(
                                            &json!({
                                                "error": "invalid_grant",
                                                "error_description": "pkce or code mismatch"
                                            }),
                                            "400 Bad Request",
                                        )
                                    }
                                }
                                Some("refresh_token") => {
                                    let valid = params.get("refresh_token").map(String::as_str)
                                        == Some("refresh-1")
                                        && params.get("client_id").map(String::as_str)
                                            == Some("dyn-client");
                                    if valid {
                                        respond(
                                            &json!({
                                                "access_token": "access-2",
                                                "token_type": "Bearer",
                                                "expires_in": 3600,
                                                "refresh_token": "refresh-2"
                                            }),
                                            "200 OK",
                                        )
                                    } else {
                                        respond(
                                            &json!({ "error": "invalid_grant" }),
                                            "400 Bad Request",
                                        )
                                    }
                                }
                                _ => respond(
                                    &json!({ "error": "unsupported_grant_type" }),
                                    "400 Bad Request",
                                ),
                            }
                        }
                        _ => respond(&json!({ "error": "not_found" }), "404 Not Found"),
                    };
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        }
    });

    let mcp_task = tokio::spawn({
        let access1_valid = access1_valid.clone();
        async move {
            loop {
                let Ok((mut socket, _)) = mcp_listener.accept().await else {
                    break;
                };
                let access1_valid = access1_valid.clone();
                tokio::spawn(async move {
                    let Some((headers, body)) = read_http_request(&mut socket).await else {
                        return;
                    };
                    let authorization = headers.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        if key.trim().eq_ignore_ascii_case("authorization") {
                            Some(value.trim().to_owned())
                        } else {
                            None
                        }
                    });
                    let authorized = match authorization.as_deref() {
                        Some("Bearer access-1") => access1_valid.load(Ordering::Acquire),
                        Some("Bearer access-2") => true,
                        _ => false,
                    };
                    if !authorized {
                        let body = json!({ "error": "unauthorized" }).to_string();
                        let response = format!(
                            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"http://{auth_addr}/.well-known/oauth-protected-resource\"\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                        return;
                    }
                    let Ok(message) = serde_json::from_str::<Value>(&body) else {
                        return;
                    };
                    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                    let id = message.get("id").cloned().unwrap_or(Value::Null);
                    let response = match method {
                        "initialize" => {
                            let body = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "oauth-mock", "version": "1.0.0" }
                                }
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        "notifications/initialized" => {
                            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_owned()
                        }
                        "tools/list" => {
                            let body = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [{
                                        "name": "echo",
                                        "description": "Echo supplied text.",
                                        "inputSchema": {
                                            "type": "object",
                                            "properties": { "text": { "type": "string" } }
                                        }
                                    }]
                                }
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        "tools/call" => {
                            let text = format!(
                                "echo: {}",
                                message
                                    .pointer("/params/arguments/text")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                            );
                            let body = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "content": [{ "type": "text", "text": text }] }
                            })
                            .to_string();
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        _ => {
                            "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_owned()
                        }
                    };
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        }
    });

    let config = McpServerConfig {
        name: "remote".into(),
        command: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        url: Some(format!("http://{mcp_addr}/mcp")),
        headers: Vec::new(),
        transport: McpTransport::Http,
        oauth: Some(McpOAuthConfig::default()),
    };
    let connect_task = tokio::task::spawn_blocking({
        let config = config.clone();
        move || connect_servers(&[config], &std::env::temp_dir())
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let auth_url = loop {
        if let Ok(text) = fs::read_to_string(&auth_url_path) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                break trimmed.to_owned();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "OAuth authorization URL was not produced"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let parsed = reqwest::Url::parse(&auth_url).unwrap();
    assert_eq!(parsed.path(), "/authorize");
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("response_type").map(String::as_str),
        Some("code")
    );
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("dyn-client")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(params.get("scope").map(String::as_str), Some("mcp:tools"));
    let state = params.get("state").cloned().unwrap();
    let challenge = params.get("code_challenge").cloned().unwrap();
    assert_eq!(challenge.len(), 43);
    let redirect_uri = params.get("redirect_uri").cloned().unwrap();
    assert!(redirect_uri.starts_with("http://127.0.0.1:"));
    assert!(redirect_uri.ends_with("/callback"));
    *expected_challenge.lock().unwrap() = Some(challenge.clone());
    let redirect = reqwest::Url::parse(&redirect_uri).unwrap();
    let callback_addr = format!(
        "{}:{}",
        redirect.host_str().unwrap(),
        redirect.port_or_known_default().unwrap()
    );
    let callback_target = format!("/callback?code=auth-code-1&state={state}");
    let callback_response = tokio::task::spawn_blocking(move || {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(callback_addr).unwrap();
        let request = format!(
            "GET {callback_target} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    })
    .await
    .unwrap();
    assert!(callback_response.contains("200 OK"));
    assert!(callback_response.contains("Authorization complete. You can close this window."));

    let (connections, tools) = connect_task.await.unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(tools.len(), 1);

    let registrations = register_bodies.lock().unwrap().clone();
    assert_eq!(registrations.len(), 1);
    let registration = &registrations[0];
    assert_eq!(registration["client_name"], "winc-complete");
    assert_eq!(
        registration["grant_types"],
        json!(["authorization_code", "refresh_token"])
    );
    assert_eq!(registration["response_types"], json!(["code"]));
    assert_eq!(registration["token_endpoint_auth_method"], "none");
    assert!(registration["redirect_uris"][0]
        .as_str()
        .unwrap()
        .ends_with("/callback"));
    let requests = token_bodies.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    let first = form_params(&requests[0]);
    assert_eq!(
        first.get("grant_type").map(String::as_str),
        Some("authorization_code")
    );
    assert_eq!(first.get("code").map(String::as_str), Some("auth-code-1"));
    assert_eq!(
        first.get("client_id").map(String::as_str),
        Some("dyn-client")
    );
    assert_eq!(
        first.get("redirect_uri").map(String::as_str),
        Some(redirect_uri.as_str())
    );
    let verifier = first.get("code_verifier").cloned().unwrap();
    assert!(verifier.len() >= 43 && verifier.len() <= 128);
    assert_eq!(crate::mcp_oauth::pkce_challenge(&verifier), challenge);

    access1_valid.store(false, Ordering::Release);
    let connection = connections[0].1.clone();
    let result = tokio::task::spawn_blocking(move || {
        connection.call_tool("echo", json!({ "text": "hi" }))
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(format_tool_result(&result).unwrap(), "echo: hi");
    let requests = token_bodies.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    let refresh = form_params(&requests[1]);
    assert_eq!(
        refresh.get("grant_type").map(String::as_str),
        Some("refresh_token")
    );
    assert_eq!(
        refresh.get("refresh_token").map(String::as_str),
        Some("refresh-1")
    );
    assert_eq!(
        refresh.get("client_id").map(String::as_str),
        Some("dyn-client")
    );

    let saved = fs::read_to_string(&tokens_path).unwrap();
    assert!(saved.contains("access-2"));
    assert!(saved.contains("refresh-2"));
    assert!(!saved.contains("client_secret"));
    let saved_json: Value = serde_json::from_str(&saved).unwrap();
    let entry = saved_json["tokens"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert_eq!(entry["access_token"], json!("access-2"));
    assert_eq!(entry["client_id"], json!("dyn-client"));
    connections[0].1.stop();

    let second_config = config.clone();
    let (second_connections, second_tools) = tokio::task::spawn_blocking(move || {
        connect_servers(&[second_config], &std::env::temp_dir())
    })
    .await
    .unwrap();
    assert_eq!(second_connections.len(), 1);
    assert_eq!(second_tools.len(), 1);
    assert_eq!(register_bodies.lock().unwrap().len(), 1);
    assert_eq!(token_bodies.lock().unwrap().len(), 2);
    second_connections[0].1.stop();

    auth_task.abort();
    mcp_task.abort();
    std::env::remove_var("WINC_COMPLETE_MCP_OAUTH_NO_BROWSER");
    std::env::remove_var("WINC_COMPLETE_MCP_TOKENS");
    std::env::remove_var("WINC_COMPLETE_MCP_OAUTH_AUTH_URL_FILE");
    let _ = fs::remove_dir_all(&root);
}

