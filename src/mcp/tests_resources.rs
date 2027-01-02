use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::tests_support::read_http_request;
use super::*;

async fn spawn_resources_server() -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_srv = seen.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let Some((_headers, body)) = read_http_request(&mut socket).await else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(&body) else {
                continue;
            };
            let method = message.get("method").and_then(Value::as_str).unwrap_or("");
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            seen_srv.lock().unwrap().push(message.clone());
            let result = match method {
                "initialize" => json!({
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                    "serverInfo": { "name": "res-mock", "version": "1.0.0" }
                }),
                "tools/list" => json!({ "tools": [] }),
                "resources/list" => {
                    let cursor = message
                        .pointer("/params/cursor")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if cursor.is_empty() {
                        json!({
                            "resources": [
                                {
                                    "uri": "mem://a",
                                    "name": "First",
                                    "description": "first resource",
                                    "mimeType": "text/plain"
                                },
                                { "uri": "mem://unnamed", "mimeType": "application/json" },
                                { "name": "missing uri" }
                            ],
                            "nextCursor": "page-2"
                        })
                    } else {
                        json!({
                            "resources": [
                                {
                                    "uri": "mem://b",
                                    "name": "Second",
                                    "description": "second resource",
                                    "mimeType": "text/markdown"
                                }
                            ]
                        })
                    }
                }
                "resources/templates/list" => json!({
                    "resourceTemplates": [{
                        "uriTemplate": "mem://files/{path}",
                        "name": "Memory file",
                        "description": "Read a virtual file",
                        "mimeType": "text/plain"
                    }]
                }),
                "resources/subscribe" | "resources/unsubscribe" => json!({}),
                "resources/read" => {
                    let uri = message
                        .pointer("/params/uri")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match uri {
                        "mem://single" => json!({
                            "contents": [{ "uri": uri, "mimeType": "text/plain", "text": "hello single" }]
                        }),
                        "mem://multi" => json!({
                            "contents": [
                                { "uri": "mem://a", "text": "alpha" },
                                {
                                    "uri": "mem://blob",
                                    "mimeType": "application/octet-stream",
                                    "blob": "QUJDRA=="
                                },
                                { "uri": "mem://b", "text": "beta" }
                            ]
                        }),
                        "mem://huge" => json!({
                            "contents": [{ "uri": uri, "text": "x".repeat(200_000) }]
                        }),
                        "mem://empty" => json!({ "contents": [] }),
                        "mem://image" => json!({
                            "contents": [{
                                "uri": "mem://image",
                                "mimeType": "image/png",
                                "blob": crate::chat::image::base64_encode(b"\x89PNG\r\n\x1a\nimage-bytes")
                            }]
                        }),
                        _ => {
                            let err = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": format!("unknown uri {uri}") }
                            });
                            let body = err.to_string();
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = socket.write_all(response.as_bytes()).await;
                            let _ = socket.shutdown().await;
                            continue;
                        }
                    }
                }
                _ => {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    let _ = socket.shutdown().await;
                    continue;
                }
            };
            let payload = json!({ "jsonrpc": "2.0", "id": id, "result": result });
            let body = payload.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-res\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    (format!("http://{addr}/mcp"), seen, server)
}

fn server_config(url: String) -> McpServerConfig {
    McpServerConfig {
        name: "res-server".into(),
        command: String::new(),
        args: Vec::new(),
        env: Vec::new(),
        url: Some(url),
        headers: Vec::new(),
        transport: McpTransport::Http,
        oauth: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_resources_paginates_and_maps_fields() {
    let (url, seen, server) = spawn_resources_server().await;
    let config = server_config(url);
    let (connections, _) =
        tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
            .await
            .unwrap();
    assert_eq!(connections.len(), 1);
    let connection = connections[0].1.clone();
    assert!(connection.has_capability("resources"));
    assert!(connection.has_capability("prompts"));

    let resources = tokio::task::spawn_blocking(move || connection.list_resources())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resources.len(), 3, "{resources:?}");
    assert_eq!(
        resources[0],
        McpResource {
            uri: "mem://a".into(),
            name: "First".into(),
            description: "first resource".into(),
            mime_type: "text/plain".into(),
        }
    );
    assert_eq!(resources[1].uri, "mem://unnamed");
    assert_eq!(resources[1].name, "mem://unnamed");
    assert_eq!(resources[2].uri, "mem://b");
    assert_eq!(resources[2].name, "Second");
    assert_eq!(resources[2].mime_type, "text/markdown");

    let list_calls: Vec<Value> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.get("method").and_then(Value::as_str) == Some("resources/list"))
        .cloned()
        .collect();
    assert_eq!(list_calls.len(), 2);
    assert_eq!(
        list_calls[1].pointer("/params/cursor").and_then(Value::as_str),
        Some("page-2")
    );

    connections[0].1.stop();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_resource_formats_text_blob_and_truncates() {
    let (url, _seen, server) = spawn_resources_server().await;
    let config = server_config(url);
    let (connections, _) =
        tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
            .await
            .unwrap();
    assert_eq!(connections.len(), 1);
    let connection = connections[0].1.clone();

    let single = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource("mem://single")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(single, "hello single");

    let multi = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource("mem://multi")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(multi.contains("--- mem://a ---\nalpha"), "{multi}");
    assert!(multi.contains("--- mem://b ---\nbeta"), "{multi}");
    assert!(
        multi.contains("[binary blob mimeType=application/octet-stream, 8 base64 chars]"),
        "{multi}"
    );
    assert!(!multi.contains("QUJDRA=="), "raw base64 must not leak: {multi}");

    let huge = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource("mem://huge")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(huge.len() <= 128 * 1024, "len={}", huge.len());
    assert!(huge.ends_with("[truncated: resource exceeded 128 KiB]"));

    let empty = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource("mem://empty")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(empty, "(empty resource)");

    let err = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource("mem://missing")
    })
    .await
    .unwrap()
    .unwrap_err();
    assert!(err.contains("unknown uri mem://missing"), "{err}");

    assert!(connection.read_resource("   ").is_err());

    connections[0].1.stop();
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_resource_templates_and_read_resource_content_images() {
    let (url, _seen, server) = spawn_resources_server().await;
    let config = server_config(url);
    let (connections, _) =
        tokio::task::spawn_blocking(move || connect_servers(&[config], &std::env::temp_dir()))
            .await
            .unwrap();
    let connection = connections[0].1.clone();

    let templates = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.list_resource_templates()
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0].uri_template, "mem://files/{path}");
    assert_eq!(templates[0].name, "Memory file");
    assert_eq!(templates[0].mime_type, "text/plain");

    let content = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource_content("mem://image")
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(content.images.len(), 1);
    assert_eq!(content.images[0].0, "image/png");
    assert_eq!(content.images[0].1, b"\x89PNG\r\n\x1a\nimage-bytes");

    let temp_cache = std::env::temp_dir().join(format!(
        "winc_complete_mcp_image_cache_{}",
        std::process::id()
    ));
    let old_cache = std::env::var_os("WINC_COMPLETE_IMAGE_CACHE");
    std::env::set_var("WINC_COMPLETE_IMAGE_CACHE", &temp_cache);
    let attachments = content.image_attachments();
    match old_cache {
        Some(value) => std::env::set_var("WINC_COMPLETE_IMAGE_CACHE", value),
        None => std::env::remove_var("WINC_COMPLETE_IMAGE_CACHE"),
    }
    assert_eq!(attachments.len(), 1);
    assert!(attachments[0].can_preview());
    assert_eq!(attachments[0].mime().unwrap(), "image/png");
    let _ = std::fs::remove_dir_all(&temp_cache);

    let multi = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || conn.read_resource_content("mem://multi")
    })
    .await
    .unwrap()
    .unwrap();
    assert!(multi.text.contains("[binary blob mimeType=application/octet-stream, 8 base64 chars]"));
    assert!(multi.images.is_empty());
    let sub = tokio::task::spawn_blocking({
        let conn = connection.clone();
        move || {
            (
                conn.subscribe_resource("mem://a"),
                conn.unsubscribe_resource("mem://a"),
            )
        }
    })
    .await
    .unwrap();
    assert!(sub.0.is_ok());
    assert!(sub.1.is_ok());
    assert!(connection.subscribe_resource(" ").is_err());

    connections[0].1.stop();
    server.abort();
}
