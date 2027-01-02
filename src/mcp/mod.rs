//! Model Context Protocol (MCP) client for the built-in Agent: loads workspace server
//! configs (stdio commands, Streamable HTTP URLs and legacy HTTP+SSE URLs), performs the
//! initialize/tools/list handshake and exposes/calls MCP tools (including synthetic resource
//! and prompt tools when the server advertises those capabilities).

mod client;
mod common;
mod config;
mod http;
mod mock;
mod sse;
mod stdio;
mod tools;

#[cfg(test)]
mod tests_common;
#[cfg(test)]
mod tests_config;
#[cfg(test)]
mod tests_http;
#[cfg(test)]
mod tests_resources;
#[cfg(test)]
mod tests_sse;
#[cfg(test)]
mod tests_support;
#[cfg(test)]
mod tests_tools;

#[allow(unused_imports)]
pub use crate::mcp_oauth::McpOAuthConfig;
#[allow(unused_imports)]
pub use client::{
    check_server, connect_servers_report, reconnect, refresh_server_tools, McpConnection,
    McpConnections, McpPrompt, McpPromptArg, McpResource, McpResourceContent, McpResourceTemplate,
    McpTool,
};
#[cfg(test)]
#[allow(unused_imports)]
pub use client::connect_servers;
#[allow(unused_imports)]
pub use common::CALL_TIMEOUT;
#[allow(unused_imports)]
pub use config::{
    builtin_winc_server_config, builtin_winc_server_entry, load_configs, load_configs_from,
    parse_config_file, user_config_path, workspace_mcp_servers,
    workspace_mcp_servers_for_capabilities, McpServerConfig, McpTransport,
};
#[allow(unused_imports)]
pub use http::HttpConnection;
#[allow(unused_imports)]
pub use mock::run_mock_server;
#[allow(unused_imports)]
pub use sse::SseConnection;
#[allow(unused_imports)]
pub use stdio::StdioConnection;
#[allow(unused_imports)]
pub use tools::{approval_summary, exposed_tool_name, format_tool_result, tool_schema};
