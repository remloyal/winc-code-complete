use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::tests_support::{read_http_request, sse_message_events};
use super::*;

async fn write_sse_socket(
    socket: &tokio::sync::Mutex<Option<tokio::net::TcpStream>>,
    payload: &str,
) -> bool {
    use tokio::io::AsyncWriteExt;
    let mut guard = socket.lock().await;
    let Some(stream) = guard.as_mut() else {
        return false;
    };
    if stream.write_all(payload.as_bytes()).await.is_err() {
        return false;
    }
    stream.flush().await.is_ok()
}


#[tokio::test]
async fn legacy_sse_handshake_tools_resources_prompts_and_server_requests() {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let sse_socket: Arc<tokio::sync::Mutex<Option<tokio::net::TcpStream>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let seen_get = Arc::new(Mutex::new(String::new()));
    let seen_posts = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
    let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let tools_list_calls = Arc::new(Mutex::new(0usize));
    let server = tokio::spawn({
        let sse_socket = sse_socket.clone();
        let seen_get = seen_get.clone();
        let seen_posts = seen_posts.clone();
        let replies = replies.clone();
        let tools_list_calls = tools_list_calls.clone();
        async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let sse_socket = sse_socket.clone();
                let seen_get = seen_get.clone();
                let seen_posts = seen_posts.clone();
                let replies = replies.clone();
                let tools_list_calls = tools_list_calls.clone();
                tokio::spawn(async move {
                    let Some((headers, body)) = read_http_request(&mut socket).await else {
                        return;
                    };
                    let request_line = headers.lines().next().unwrap_or("").to_owned();
                    if request_line.starts_with("GET ") {
                        *seen_get.lock().unwrap() = headers;
                        let mut guard = sse_socket.lock().await;
                        let response = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\nevent: endpoint\ndata: /messages?sessionId=abc\n\n";
                        if socket.write_all(response.as_bytes()).await.is_ok() {
                            let _ = socket.flush().await;
                            *guard = Some(socket);
                        }
                        return;
                    }
                    let Ok(message) = serde_json::from_str::<Value>(&body) else {
                        return;
                    };
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let _ = socket.shutdown().await;
                    let path = request_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_owned();
                    seen_posts
                        .lock()
                        .unwrap()
                        .push((path, headers, message.clone()));
                    if message.get("method").is_none() {
                        replies.lock().unwrap().push(message);
                        return;
                    }
                    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                    let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
                        return;
                    };
                    let result = match method {
                        "initialize" => json!({
                            "protocolVersion": "2024-11-05",
                            "capabilities": {
                                "tools": {},
                                "resources": { "subscribe": true, "listChanged": true },
                                "prompts": {}
                            },
                            "serverInfo": { "name": "sse-mock", "version": "1.0.0" }
                        }),
                        "tools/list" => json!({
                            "tools": [{
                                "name": "echo",
                                "description": "Echo supplied text.",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": { "text": { "type": "string" } }
                                }
                            }]
                        }),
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
                            json!({ "content": [{ "type": "text", "text": text }] })
                        }
                        "resources/list" => json!({
                            "resources": [{
                                "uri": "file:///tmp/a.txt",
                                "name": "a",
                                "mimeType": "text/plain"
                            }]
                        }),
                        "resources/read" => json!({
                            "contents": [{
                                "uri": "file:///tmp/a.txt",
                                "mimeType": "text/plain",
                                "text": "file contents"
                            }]
                        }),
                        "prompts/list" => json!({
                            "prompts": [{ "name": "greet", "description": "Greeting prompt" }]
                        }),
                        "prompts/get" => json!({
                            "description": "Greeting prompt",
                            "messages": [{
                                "role": "user",
                                "content": {
                                    "type": "text",
                                    "text": format!(
                                        "hello {}",
                                        message
                                            .pointer("/params/arguments/name")
                                            .and_then(Value::as_str)
                                            .unwrap_or("world")
                                    )
                                }
                            }]
                        }),
                        _ => {
                            let payload = sse_message_events(&[json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": format!("unknown: {method}") }
                            })]);
                            write_sse_socket(&sse_socket, &payload).await;
                            return;
                        }
                    };
                    let target = json!({ "jsonrpc": "2.0", "id": id, "result": result });
                    let first_list = if method == "tools/list" {
                        let mut count = tools_list_calls.lock().unwrap();
                        *count += 1;
                        *count == 1
                    } else {
                        false
                    };
                    let mut messages = Vec::new();
                    if first_list {
                        messages.push(
                            json!({"jsonrpc":"2.0","id":101,"method":"ping","params":{}}),
                        );
                        messages.push(
                            json!({"jsonrpc":"2.0","id":102,"method":"roots/list","params":{}}),
                        );
                        messages.push(json!({"jsonrpc":"2.0","id":103,"method":"custom/unknown","params":{}}));
                        messages.push(json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":{}}));
                        messages.push(json!({"jsonrpc":"2.0","method":"notifications/resources/list_changed","params":{}}));
                    }
                    messages.push(target);
                    write_sse_socket(&sse_socket, &sse_message_events(&messages)).await;
                });
            }
        }
    });

    let config = McpServerConfig {
        name: "legacy".into(),
        command: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        url: Some(format!("http://{addr}/sse")),
        headers: vec![("Authorization".into(), "Bearer sse-secret".into())],
        transport: McpTransport::Sse,
        oauth: None,
    };
    let connect_config = config.clone();
    let (connections, tools) = tokio::task::spawn_blocking(move || {
        connect_servers(&[connect_config], &std::env::temp_dir())
    })
    .await
    .unwrap();
    assert_eq!(connections.len(), 1);
    assert_eq!(tools.len(), 5);
    for expected in [
        "mcp__legacy__echo",
        "mcp__legacy__list_resources",
        "mcp__legacy__read_resource",
        "mcp__legacy__list_prompts",
        "mcp__legacy__get_prompt",
    ] {
        assert!(
            tools.iter().any(|tool| tool.exposed_name == expected),
            "missing {expected}"
        );
    }
    let list_resources = tools
        .iter()
        .find(|tool| tool.exposed_name == "mcp__legacy__list_resources")
        .unwrap();
    assert_eq!(list_resources.original_name, "@list_resources");
    assert_eq!(list_resources.server, "legacy");

    let connection = connections[0].1.clone();
    assert!(connection.take_tools_changed());
    assert!(!connection.take_tools_changed());
    assert!(connection.take_resources_changed());
    assert!(!connection.take_resources_changed());

    let call_connection = connection.clone();
    let (echo, list, read, prompts, prompt) = tokio::task::spawn_blocking(move || {
        let echo = call_connection
            .call_tool("echo", json!({ "text": "hi" }))
            .and_then(|value| format_tool_result(&value));
        let list = call_connection
            .call_tool("@list_resources", json!({}))
            .and_then(|value| format_tool_result(&value));
        let read = call_connection
            .call_tool("@read_resource", json!({ "uri": "file:///tmp/a.txt" }))
            .and_then(|value| format_tool_result(&value));
        let prompts = call_connection
            .call_tool("@list_prompts", json!({}))
            .and_then(|value| format_tool_result(&value));
        let prompt = call_connection
            .call_tool(
                "@get_prompt",
                json!({ "name": "greet", "arguments": { "name": "Bob" } }),
            )
            .and_then(|value| format_tool_result(&value));
        (echo, list, read, prompts, prompt)
    })
    .await
    .unwrap();
    assert_eq!(echo.unwrap(), "echo: hi");
    assert!(list.unwrap().contains("file:///tmp/a.txt"));
    assert_eq!(read.unwrap(), "file contents");
    assert!(prompts.unwrap().contains("greet"));
    assert_eq!(prompt.unwrap(), "user: hello Bob");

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
    assert_eq!(reply_for(101).get("result"), Some(&json!({})));
    assert_eq!(reply_for(102).get("result"), Some(&json!({ "roots": [] })));
    assert_eq!(reply_for(103).pointer("/error/code"), Some(&json!(-32601)));

    let get_headers = seen_get.lock().unwrap().to_ascii_lowercase();
    assert!(get_headers.contains("accept: text/event-stream"));
    assert!(get_headers.contains(&format!("authorization: bearer {}", "sse-secret")));
    let posts = seen_posts.lock().unwrap().clone();
    assert!(!posts.is_empty());
    for (path, headers, _) in &posts {
        assert_eq!(path, "/messages?sessionId=abc");
        assert!(headers
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {}", "sse-secret")));
    }
    let methods: Vec<String> = posts
        .iter()
        .filter_map(|(_, _, message)| {
            message
                .get("method")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    for expected in [
        "initialize",
        "notifications/initialized",
        "tools/list",
        "tools/call",
        "resources/list",
        "resources/read",
        "prompts/list",
        "prompts/get",
    ] {
        assert!(
            methods.iter().any(|method| method == expected),
            "missing {expected} in {methods:?}"
        );
    }

    let refresh_config = config.clone();
    let refresh_connection = connection.clone();
    let refreshed = tokio::task::spawn_blocking(move || {
        refresh_server_tools(&refresh_config, &refresh_connection)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(refreshed.len(), 5);
    assert!(refreshed.iter().any(|tool| {
        tool.exposed_name == "mcp__legacy__read_resource"
            && tool.original_name == "@read_resource"
    }));
    assert!(!connection.take_tools_changed());
    let refresh_connection = connection.clone();
    assert!(
        tokio::task::spawn_blocking(move || refresh_connection.refresh_tools())
            .await
            .unwrap()
            .is_ok()
    );

    connection.stop();
    let stopped_connection = connection.clone();
    let stopped = tokio::task::spawn_blocking(move || {
        stopped_connection.call_tool("echo", json!({ "text": "bye" }))
    })
    .await
    .unwrap();
    assert!(stopped.is_err());

    let reconnect_config = config.clone();
    let (new_connection, new_tools) = tokio::task::spawn_blocking(move || {
        reconnect(&reconnect_config, &std::env::temp_dir())
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(new_tools.len(), 5);
    new_connection.stop();
    server.abort();
}

