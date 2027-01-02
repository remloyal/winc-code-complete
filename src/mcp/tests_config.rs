use std::fs;

use serde_json::json;

use super::*;

#[test]
fn parses_workspace_mcp_config() {
    let root = std::env::temp_dir().join(format!("winc_complete_mcp_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    fs::write(
        root.join(".winc-complete/mcp.json"),
        r#"{
          "mcpServers": {
            "fs server": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"], "env": { "TOKEN": "abc", "N": 3 } },
            "remote": { "url": "https://example.com/mcp", "headers": { "Authorization": "Bearer abc" } },
            "typed": { "type": "http", "serverUrl": "http://localhost:9000/mcp" },
            "bad url": { "url": "ftp://example.com/mcp" },
            "broken": { "args": ["x"] }
          }
        }"#,
    )
    .unwrap();
    let configs = load_configs_from(&root, None).unwrap();
    assert_eq!(configs.len(), 3);
    let fs_server = configs
        .iter()
        .find(|config| config.name == "fs server")
        .unwrap();
    assert!(!fs_server.is_http());
    assert_eq!(fs_server.command, "npx");
    assert_eq!(fs_server.args.len(), 3);
    assert_eq!(
        fs_server.env,
        vec![
            ("N".to_owned(), "3".to_owned()),
            ("TOKEN".to_owned(), "abc".to_owned())
        ]
    );
    let remote = configs
        .iter()
        .find(|config| config.name == "remote")
        .unwrap();
    assert!(remote.is_http());
    assert_eq!(remote.url.as_deref(), Some("https://example.com/mcp"));
    assert_eq!(
        remote.headers,
        vec![("Authorization".to_owned(), "Bearer abc".to_owned())]
    );
    assert_eq!(remote.endpoint_label(), "https://example.com/mcp");
    let typed = configs
        .iter()
        .find(|config| config.name == "typed")
        .unwrap();
    assert_eq!(typed.url.as_deref(), Some("http://localhost:9000/mcp"));
    assert!(!configs.iter().any(|config| config.name == "bad url"));
    assert!(parse_config_file(&root.join("missing.json")).is_err());
    let _ = fs::remove_dir_all(&root);
}


#[test]
fn merges_user_config_resolves_references_and_skips_disabled() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_mcp_user_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    let secret_file = root.join("token.txt");
    fs::write(&secret_file, "file-secret\n").unwrap();
    let user = root.join("user-mcp.json");
    fs::write(
        &user,
        format!(
            r#"{{
              "mcpServers": {{
                "shared": {{ "command": "user-cmd", "args": ["${{file:{}}}"] }},
                "user-only": {{ "command": "node", "env": {{ "A": "${{WINC_COMPLETE_UNSET_XYZ:-fallback}}" }} }},
                "disabled": {{ "command": "x", "disabled": true }},
                "missing-ref": {{ "command": "echo", "args": ["${{WINC_COMPLETE_UNSET_MISSING}}"] }}
              }}
            }}"#,
            secret_file.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    fs::write(
        root.join(".winc-complete/mcp.json"),
        r#"{
          "mcpServers": {
            "shared": { "command": "workspace-cmd" },
            "local": { "command": "node", "env": { "K": "ws" } }
          }
        }"#,
    )
    .unwrap();
    let configs = load_configs_from(&root, Some(&user)).unwrap();
    let names: Vec<&str> = configs.iter().map(|config| config.name.as_str()).collect();
    assert!(names.contains(&"user-only"), "{names:?}");
    assert!(names.contains(&"local"), "{names:?}");
    assert!(names.contains(&"shared"), "{names:?}");
    assert!(!names.contains(&"disabled"), "{names:?}");
    assert!(!names.contains(&"missing-ref"), "{names:?}");
    let shared = configs.iter().find(|config| config.name == "shared").unwrap();
    assert_eq!(shared.command, "workspace-cmd");
    assert_eq!(shared.args, Vec::<String>::new());
    let user_only = configs.iter().find(|config| config.name == "user-only").unwrap();
    assert_eq!(
        user_only.env,
        vec![("A".to_owned(), "fallback".to_owned())]
    );
    let local = configs.iter().find(|config| config.name == "local").unwrap();
    assert_eq!(local.env, vec![("K".to_owned(), "ws".to_owned())]);
    // User-only command kept when workspace does not override it.
    fs::write(
        &user,
        format!(
            r#"{{ "mcpServers": {{ "only": {{ "command": "node", "args": ["${{file:{}}}"] }} }} }}"#,
            secret_file.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    fs::remove_dir_all(root.join(".winc-complete")).unwrap();
    let configs = load_configs_from(&root, Some(&user)).unwrap();
    assert_eq!(configs.len(), 1);
    assert_eq!(configs[0].args, vec!["file-secret".to_owned()]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn builds_acp_mcp_servers_from_workspace_config() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_mcp_acp_export_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    fs::write(
        root.join(".winc-complete/mcp.json"),
        r#"{
          "mcpServers": {
            "local": { "command": "node", "args": ["server.js"], "env": { "TOKEN": "abc", "ALPHA": "1" } },
            "plain": { "command": "npx" },
            "http": { "type": "http", "url": "https://example.com/mcp", "headers": { "X-Key": "k", "A-Key": "a" } },
            "sse": { "type": "sse", "url": "https://example.com/sse" }
          }
        }"#,
    )
    .unwrap();
    let servers = workspace_mcp_servers(&root);
    assert_eq!(servers.len(), 4);
    let by_name = |name: &str| servers.iter().find(|item| item["name"] == name).unwrap();
    let local = by_name("local");
    assert_eq!(local["command"], "node");
    assert_eq!(local["args"], json!(["server.js"]));
    assert_eq!(
        local["env"],
        json!([
            { "name": "ALPHA", "value": "1" },
            { "name": "TOKEN", "value": "abc" }
        ])
    );
    assert!(local.get("type").is_none());
    let plain = by_name("plain");
    assert_eq!(plain["args"], json!([]));
    assert!(plain.get("env").is_none());
    let http = by_name("http");
    assert_eq!(http["type"], "http");
    assert_eq!(http["url"], "https://example.com/mcp");
    assert_eq!(
        http["headers"],
        json!([
            { "name": "A-Key", "value": "a" },
            { "name": "X-Key", "value": "k" }
        ])
    );
    let sse = by_name("sse");
    assert_eq!(sse["type"], "sse");
    assert_eq!(sse["url"], "https://example.com/sse");
    assert!(sse.get("headers").is_none());

    let stdio_only = workspace_mcp_servers_for_capabilities(&root, false, false);
    assert_eq!(stdio_only.len(), 2);
    assert!(stdio_only.iter().all(|item| item.get("type").is_none()));
    let http_only = workspace_mcp_servers_for_capabilities(&root, true, false);
    assert_eq!(http_only.len(), 3);
    assert!(http_only.iter().all(|item| item["type"] != "sse"));
    assert_eq!(
        workspace_mcp_servers_for_capabilities(&root, false, true).len(),
        3
    );

    fs::remove_dir_all(root.join(".winc-complete")).unwrap();
    fs::write(
        root.join(".mcp.json"),
        r#"{ "mcpServers": { "fallback": { "command": "echo" } } }"#,
    )
    .unwrap();
    assert_eq!(workspace_mcp_servers(&root).len(), 1);
    assert_eq!(workspace_mcp_servers(&root)[0]["name"], "fallback");

    fs::write(root.join(".mcp.json"), "{ not json").unwrap();
    assert!(workspace_mcp_servers(&root).is_empty());
    let _ = fs::remove_dir_all(&root);
}


#[test]
fn parses_oauth_server_config_variants() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_mcp_oauth_cfg_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let path = root.join("mcp.json");
    fs::write(
        &path,
        r#"{
          "mcpServers": {
            "auth-string": { "url": "https://example.com/mcp", "auth": "oauth" },
            "oauth-bool": { "url": "https://example.com/mcp", "oauth": true },
            "oauth-object": {
              "type": "sse",
              "url": "https://example.com/sse",
              "oauth": {
                "clientId": "cid",
                "clientSecret": "sec",
                "authorizationUrl": "https://auth.example/authorize",
                "tokenUrl": "https://auth.example/token",
                "registrationUrl": "https://auth.example/register",
                "scopes": "read write",
                "redirectPort": 43123
              }
            },
            "oauth-scopes-array": { "url": "https://example.com/mcp", "oauth": { "scopes": ["a", "b"] } },
            "plain": { "url": "https://example.com/mcp" },
            "local": { "command": "node", "oauth": true }
          }
        }"#,
    )
    .unwrap();
    let configs = parse_config_file(&path).unwrap();
    let by_name = |name: &str| configs.iter().find(|config| config.name == name).unwrap();
    assert_eq!(
        by_name("auth-string").oauth,
        Some(McpOAuthConfig::default())
    );
    assert_eq!(by_name("oauth-bool").oauth, Some(McpOAuthConfig::default()));
    let object = by_name("oauth-object");
    assert_eq!(object.transport, McpTransport::Sse);
    let oauth = object.oauth.as_ref().unwrap();
    assert_eq!(oauth.client_id.as_deref(), Some("cid"));
    assert_eq!(oauth.client_secret.as_deref(), Some("sec"));
    assert_eq!(
        oauth.authorization_url.as_deref(),
        Some("https://auth.example/authorize")
    );
    assert_eq!(
        oauth.token_url.as_deref(),
        Some("https://auth.example/token")
    );
    assert_eq!(
        oauth.registration_url.as_deref(),
        Some("https://auth.example/register")
    );
    assert_eq!(oauth.scopes, vec!["read".to_owned(), "write".to_owned()]);
    assert_eq!(oauth.redirect_port, Some(43123));
    assert_eq!(
        by_name("oauth-scopes-array").oauth.as_ref().unwrap().scopes,
        vec!["a".to_owned(), "b".to_owned()]
    );
    assert_eq!(by_name("plain").oauth, None);
    assert_eq!(by_name("local").oauth, None);
    let _ = fs::remove_dir_all(&root);
}


#[test]
fn parses_sse_config_and_transport_types() {
    let root =
        std::env::temp_dir().join(format!("winc_complete_mcp_sse_cfg_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let path = root.join("mcp.json");
    fs::write(
        &path,
        r#"{
          "mcpServers": {
            "legacy": { "type": "sse", "url": "https://example.com/sse", "headers": { "X-Api-Key": "k" } },
            "legacy2": { "transport": "sse", "serverUrl": "http://localhost:7000/sse" },
            "stream": { "url": "http://localhost:7000/mcp" },
            "stream2": { "type": "http", "url": "http://localhost:7000/mcp" },
            "local": { "command": "node", "args": ["server.js"] }
          }
        }"#,
    )
    .unwrap();
    let configs = parse_config_file(&path).unwrap();
    let by_name = |name: &str| configs.iter().find(|config| config.name == name).unwrap();
    assert_eq!(by_name("legacy").transport, McpTransport::Sse);
    assert!(by_name("legacy").is_sse());
    assert!(by_name("legacy").is_http());
    assert_eq!(
        by_name("legacy").headers,
        vec![("X-Api-Key".to_owned(), "k".to_owned())]
    );
    assert_eq!(by_name("legacy2").transport, McpTransport::Sse);
    assert_eq!(by_name("stream").transport, McpTransport::Http);
    assert!(!by_name("stream").is_sse());
    assert_eq!(by_name("stream2").transport, McpTransport::Http);
    assert_eq!(by_name("local").transport, McpTransport::Stdio);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn acp_servers_use_proxy_when_tools_disabled_and_keep_capability_filtering() {
    let root = std::env::temp_dir().join(format!(
        "winc_complete_mcp_acp_proxy_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".winc-complete")).unwrap();
    fs::write(
        root.join(".winc-complete/mcp.json"),
        r#"{
          "mcpServers": {
            "local": { "command": "node", "args": ["server.js"] },
            "remote": { "type": "http", "url": "https://example.com/mcp", "headers": { "X-Key": "k" } },
            "events": { "type": "sse", "url": "https://example.com/sse" }
          }
        }"#,
    )
    .unwrap();
    let keys = vec![
        "local::echo".to_owned(),
        "remote::fetch".to_owned(),
        "events::stream".to_owned(),
        "winc::read_file".to_owned(),
    ];
    let servers = workspace_mcp_servers_for_acp(&root, true, true, Some(&keys));
    let by_name = |name: &str| {
        servers
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
    };
    let local = by_name("local");
    assert!(local.get("type").is_none(), "{local}");
    assert_eq!(local["command"], clean_exe_path(&std::env::current_exe().unwrap()));
    assert_eq!(local["args"], json!([]));
    let config_json = local["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "WINC_MCP_PROXY_CONFIG")
        .and_then(|item| item["value"].as_str())
        .expect("proxy config env");
    let parsed: McpServerConfig = serde_json::from_str(config_json).unwrap();
    assert_eq!(parsed.name, "local");
    assert_eq!(parsed.command, "node");
    assert_eq!(parsed.args, vec!["server.js".to_owned()]);
    let disabled_json = local["env"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "WINC_MCP_PROXY_DISABLED")
        .and_then(|item| item["value"].as_str())
        .expect("disabled env");
    assert_eq!(disabled_json, "[\"echo\"]");

    let remote = by_name("remote");
    assert!(remote.get("type").is_none());
    assert!(remote.get("url").is_none());
    let remote_config: McpServerConfig = serde_json::from_str(
        remote["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "WINC_MCP_PROXY_CONFIG")
            .and_then(|item| item["value"].as_str())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(remote_config.url.as_deref(), Some("https://example.com/mcp"));
    assert_eq!(
        remote_config.headers,
        vec![("X-Key".to_owned(), "k".to_owned())]
    );
    assert_eq!(remote_config.transport, McpTransport::Http);
    assert_eq!(
        remote["env"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == "WINC_MCP_PROXY_DISABLED")
            .and_then(|item| item["value"].as_str()),
        Some("[\"fetch\"]")
    );
    // Proxy wrapping works even for transports the agent does not advertise.
    let stdio_only = workspace_mcp_servers_for_acp(&root, false, false, Some(&keys));
    assert!(stdio_only.iter().any(|item| item["name"] == "remote"));
    assert!(stdio_only.iter().any(|item| item["name"] == "events"));

    // Without disabled tools, capability filtering and direct entries are unchanged.
    let direct = workspace_mcp_servers_for_acp(&root, false, false, Some(&[]));
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0]["name"], "local");
    assert_eq!(direct[0]["command"], "node");
    let http_only = workspace_mcp_servers_for_acp(&root, true, false, Some(&[]));
    assert!(http_only.iter().any(|item| item["name"] == "remote"));
    assert!(!http_only.iter().any(|item| item["name"] == "events"));

    let builtin = builtin_winc_server_entry_with_disabled(
        &root,
        &[],
        &["read_file".to_owned(), "search_files".to_owned()],
    )
    .expect("builtin entry");
    let args: Vec<&str> = builtin["args"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(args.windows(2).any(|pair| pair == ["--disabled-tool", "read_file"]));
    assert!(args.windows(2).any(|pair| pair == ["--disabled-tool", "search_files"]));
    let plain = builtin_winc_server_entry(&root, &[]).expect("builtin entry");
    assert!(!plain.to_string().contains("--disabled-tool"));

    assert_eq!(
        disabled_tool_names("local", Some(&keys)),
        vec!["echo".to_owned()]
    );
    assert!(disabled_tool_names("unknown", Some(&keys)).is_empty());
    assert!(disabled_tool_names("winc", Some(&keys))
        .iter()
        .any(|name| name == "read_file"));
    let _ = fs::remove_dir_all(&root);
}

