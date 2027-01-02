//! Stdio MCP proxy (`--mcp-proxy`) launched by ACP session forwarding when a workspace server
//! has individually disabled tools. Connects to the resolved upstream server config passed via
//! `WINC_MCP_PROXY_CONFIG` and filters `WINC_MCP_PROXY_DISABLED` tool names.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

use super::client::{connect_proxy_server, fetch_server_tools, McpConnection};
use super::common::CALL_TIMEOUT;
use super::config::McpServerConfig;
use crate::workspace_mcp::DISABLED_TOOL_MESSAGE;

const MAX_PROXY_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_PROTOCOL_VERSION: &str = "2024-11-05";

fn parse_proxy_config(raw: &str) -> Option<McpServerConfig> {
    let config: McpServerConfig = serde_json::from_str(raw).ok()?;
    (!config.name.trim().is_empty()).then_some(config)
}

fn parse_disabled(raw: Option<String>) -> Vec<String> {
    raw.and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}

fn initialize_result(connection: &McpConnection, params: &Value) -> Value {
    let caps = connection.capabilities();
    let advertised = |key: &str| {
        caps.get(key)
            .is_some_and(|value| !value.is_null() && *value != Value::Bool(false))
    };
    let mut capabilities = json!({ "tools": {} });
    if advertised("prompts") {
        capabilities["prompts"] = json!({});
    }
    if advertised("resources") {
        capabilities["resources"] = json!({});
    }
    json!({
        "protocolVersion": params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_PROTOCOL_VERSION),
        "capabilities": capabilities,
        "serverInfo": {
            "name": "winc-mcp-proxy",
            "version": env!("CARGO_PKG_VERSION")
        }
    })
}

fn list_filtered_tools(
    connection: &McpConnection,
    disabled: &[String],
) -> Result<Value, String> {
    let tools = fetch_server_tools(connection, CALL_TIMEOUT)?;
    let items: Vec<Value> = tools
        .into_iter()
        .filter(|(name, _, _)| !disabled.iter().any(|off| off == name))
        .map(|(name, description, schema)| {
            json!({
                "name": name,
                "description": description,
                "inputSchema": schema,
            })
        })
        .collect();
    Ok(json!({ "tools": items }))
}

fn call_tool(
    connection: &McpConnection,
    params: &Value,
    disabled: &[String],
) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "tools/call requires `name`".to_owned())?;
    if disabled.iter().any(|off| off == name) {
        return Ok(json!({
            "content": [{ "type": "text", "text": DISABLED_TOOL_MESSAGE }],
            "isError": true
        }));
    }
    let arguments = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    connection.call_tool(name, arguments)
}

fn write_line(writer: &mut impl Write, line: &str) -> std::io::Result<()> {
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn send_result(writer: &mut impl Write, id: &Value, result: Value) -> std::io::Result<()> {
    let response = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    let line = response.to_string();
    if line.len() > MAX_PROXY_RESPONSE_BYTES {
        return send_error(
            writer,
            id,
            -32603,
            "MCP response exceeded proxy size limit",
        );
    }
    write_line(writer, &line)
}

fn send_error(writer: &mut impl Write, id: &Value, code: i64, message: &str) -> std::io::Result<()> {
    let response = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    });
    write_line(writer, &response.to_string())
}

pub(super) fn serve_proxy<R: BufRead, W: Write>(
    reader: R,
    mut writer: W,
    connection: &McpConnection,
    disabled: &[String],
) -> std::io::Result<()> {
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = message.get("id").filter(|id| !id.is_null()).cloned() else {
            continue;
        };
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            "initialize" => send_result(&mut writer, &id, initialize_result(connection, &params))?,
            "ping" => send_result(&mut writer, &id, json!({}))?,
            "tools/list" => match list_filtered_tools(connection, disabled) {
                Ok(result) => send_result(&mut writer, &id, result)?,
                Err(err) => send_error(&mut writer, &id, -32603, &err)?,
            },
            "tools/call" => match call_tool(connection, &params, disabled) {
                Ok(result) => send_result(&mut writer, &id, result)?,
                Err(err) => send_error(&mut writer, &id, -32603, &err)?,
            },
            method if method.starts_with("prompts/") || method.starts_with("resources/") => {
                let params = if params.is_null() { json!({}) } else { params };
                match connection.request(method, params, CALL_TIMEOUT) {
                    Ok(result) => send_result(&mut writer, &id, result)?,
                    Err(err) => send_error(&mut writer, &id, -32603, &err)?,
                }
            }
            _ => send_error(&mut writer, &id, -32601, "Method not found")?,
        }
    }
    Ok(())
}

pub fn run_mcp_proxy() {
    let Some(config) = std::env::var("WINC_MCP_PROXY_CONFIG")
        .ok()
        .and_then(|raw| parse_proxy_config(&raw))
    else {
        eprintln!("usage: winc-complete --mcp-proxy (WINC_MCP_PROXY_CONFIG env required)");
        std::process::exit(2);
    };
    let disabled = parse_disabled(std::env::var("WINC_MCP_PROXY_DISABLED").ok());
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    let connection = match connect_proxy_server(&config, &cwd) {
        Ok(connection) => connection,
        Err(_) => {
            // Never print the resolved config or secrets.
            eprintln!("mcp proxy: failed to connect to upstream MCP server");
            std::process::exit(1);
        }
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = serve_proxy(stdin.lock(), &mut out, &connection, &disabled);
    connection.stop();
}
