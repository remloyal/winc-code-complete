use std::fs;
use std::io::{BufRead, BufReader, Write};

use serde_json::{json, Value};

/// Hidden mock MCP server used by tests (`winc-complete --mcp-mock`).
pub fn run_mock_server() {
    fn send(out: &mut impl Write, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap_or_default();
        line.push('\n');
        let _ = out.write_all(line.as_bytes());
        let _ = out.flush();
    }
    fn log(line: &str) {
        if let Some(path) = std::env::var_os("WINC_MCP_MOCK_LOG") {
            if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{line}");
            }
        }
    }
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        log(&format!(
            "method={method} id={} params={params}",
            id.as_ref().map(Value::to_string).unwrap_or_default()
        ));
        let Some(id) = id else {
            continue;
        };
        let reply = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": params
                        .get("protocolVersion")
                        .and_then(Value::as_str)
                        .unwrap_or("2024-11-05"),
                    "capabilities": { "tools": {}, "prompts": {}, "resources": {} },
                    "serverInfo": { "name": "winc-mcp-mock", "version": "1.0.0" }
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [
                        {
                            "name": "echo",
                            "description": "Echo supplied text back.",
                            "inputSchema": {
                                "type": "object",
                                "properties": { "text": { "type": "string" } },
                                "required": ["text"]
                            }
                        },
                        {
                            "name": "add",
                            "description": "Add two numbers.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "a": { "type": "number" },
                                    "b": { "type": "number" }
                                },
                                "required": ["a", "b"]
                            }
                        }
                    ]
                }
            }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(Value::Null);
                let (text, is_error) = match name {
                    "echo" => (
                        format!(
                            "echo: {}",
                            args.get("text").and_then(Value::as_str).unwrap_or("")
                        ),
                        false,
                    ),
                    "add" => {
                        let a = args.get("a").and_then(Value::as_f64).unwrap_or(0.0);
                        let b = args.get("b").and_then(Value::as_f64).unwrap_or(0.0);
                        (format!("sum: {}", a + b), false)
                    }
                    other => (format!("unknown tool: {other}"), true),
                };
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": is_error
                    }
                })
            }
            "prompts/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "prompts": [
                        {
                            "name": "greet",
                            "description": "Greeting prompt",
                            "arguments": [
                                {
                                    "name": "who",
                                    "description": "Who to greet",
                                    "required": true
                                }
                            ]
                        }
                    ]
                }
            }),
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                if name != "greet" {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": format!("unknown prompt: {name}") }
                    })
                } else {
                    let who = params
                        .pointer("/arguments/who")
                        .and_then(Value::as_str)
                        .filter(|who| !who.is_empty())
                        .unwrap_or("world");
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "description": "Greeting prompt",
                            "messages": [{
                                "role": "user",
                                "content": {
                                    "type": "text",
                                    "text": format!("Hello, {who}!")
                                }
                            }]
                        }
                    })
                }
            }
            "resources/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "resources": [
                        {
                            "uri": "mock://readme",
                            "name": "Mock README",
                            "description": "README resource served by the mock MCP server",
                            "mimeType": "text/markdown"
                        },
                        {
                            "uri": "mock://notes",
                            "name": "Mock notes",
                            "description": "Plain-text notes resource",
                            "mimeType": "text/plain"
                        }
                    ]
                }
            }),
            "resources/templates/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "resourceTemplates": [{
                        "uriTemplate": "mock://files/{path}",
                        "name": "Mock file",
                        "description": "Read a mock file by path",
                        "mimeType": "text/plain"
                    }]
                }
            }),
            "resources/subscribe" | "resources/unsubscribe" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {}
            }),
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                let (mime, text) = match uri {
                    "mock://readme" => (
                        "text/markdown",
                        "# Mock README\n\nThis resource comes from the mock MCP server.".to_owned(),
                    ),
                    "mock://notes" => {
                        ("text/plain", "Mock notes resource body.".to_owned())
                    }
                    _ if uri.starts_with("mock://files/") => (
                        "text/plain",
                        format!("Mock file content for {}", &uri["mock://files/".len()..]),
                    ),
                    _ => ("", String::new()),
                };
                if mime.is_empty() {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32602, "message": format!("unknown resource: {uri}") }
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "contents": [{
                                "uri": uri,
                                "mimeType": mime,
                                "text": text
                            }]
                        }
                    })
                }
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unknown method: {method}") }
            }),
        };
        send(&mut stdout, reply);
    }
}
