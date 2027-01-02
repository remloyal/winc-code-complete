use serde_json::Value;

use super::super::types::{AuthMethod, Capabilities};

/// Reads the capabilities of an `initialize` result.
pub fn capabilities(init: &Value) -> Capabilities {
    let caps = &init["agentCapabilities"];
    let session = &caps["sessionCapabilities"];
    let present = |value: &Value| value.is_object() || value == true;
    Capabilities {
        load: caps["loadSession"] == true,
        list: present(&session["list"]),
        resume: present(&session["resume"]),
        close: present(&session["close"]),
        delete: present(&session["delete"]),
        fork: present(&session["fork"]),
        additional_directories: present(&session["additionalDirectories"]),
        image: caps["promptCapabilities"]["image"] == true,
        embedded_context: caps["promptCapabilities"]["embeddedContext"] == true,
        mcp_http: caps["mcpCapabilities"]["http"] == true,
        mcp_sse: caps["mcpCapabilities"]["sse"] == true,
        mcp_acp: caps["mcpCapabilities"]["acp"] == true,
        status: present(&session["status"]),
        title: present(&session["title"]),
        system_prompt: present(&session["systemPrompt"]),
        system_prompt_override: present(&session["systemPrompt"]["mode"]["override"]),
        options: present(&session["options"]),
        archive: present(&session["archive"]),
        providers: present(&caps["providers"]),
        auth_status: present(&caps["auth"]["status"]),
        auth_logout: present(&caps["auth"]["logout"]),
        quota: present(&caps["quota"]),
    }
}

/// Validates the `protocolVersion` of an `initialize` result (ACP v1 only).
#[cfg(test)]
pub fn validate_protocol_version(init: &Value) -> Result<(), String> {
    match init.get("protocolVersion").and_then(Value::as_u64) {
        Some(1) => Ok(()),
        Some(version) => Err(format!(
            "Unsupported ACP protocolVersion {version} (expected 1)"
        )),
        None => Err("Missing ACP protocolVersion (expected 1)".to_owned()),
    }
}

/// Parses auth-method `env` as either an object map or a `[{name, value}]` array.
fn auth_method_env(value: &Value) -> Vec<(String, String)> {
    let entry = |key: &str, value: &Value| {
        let key = key.trim();
        if key.is_empty() || key.contains(['=', '\0']) {
            return None;
        }
        let value = value.as_str()?;
        Some((key.to_owned(), value.to_owned()))
    };
    match value {
        Value::Object(map) => map
            .iter()
            .filter_map(|(key, value)| entry(key, value))
            .collect(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let key = item.get("name")?.as_str()?;
                entry(key, item.get("value")?)
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads the sign-in methods of an `initialize` result.
pub fn auth_methods(value: &Value) -> Vec<AuthMethod> {
    value
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let name = item["name"].as_str().unwrap_or_default();
            let args = item["args"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|arg| arg.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let env = auth_method_env(&item["env"]);
            Some(AuthMethod {
                id: id.to_owned(),
                name: if name.trim().is_empty() {
                    id.to_owned()
                } else {
                    name.to_owned()
                },
                description: item["description"].as_str().unwrap_or_default().to_owned(),
                kind: item["type"].as_str().unwrap_or("agent").to_owned(),
                args,
                env,
            })
        })
        .collect()
}
