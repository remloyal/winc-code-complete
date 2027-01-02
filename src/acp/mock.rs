use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;

use serde_json::{json, Value};

use super::types::METHOD_NOT_FOUND;

mod prompt;
mod session;
mod status;
mod tools;

/// Hidden mock ACP agent used by the e2e tests (`winc-complete --acp-mock`).
pub fn run_mock_agent() {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    Mock::new(&mut reader, &mut out).run();
}

/// Mock agent state shared by the request handlers.
struct Mock<'a> {
    reader: &'a mut dyn BufRead,
    out: &'a mut dyn Write,
    log_path: Option<PathBuf>,
    hang_init: bool,
    fail_control: bool,
    fail_mcp: bool,
    slow_ms: u64,
    mcp_acp: bool,
    terminal_auth: bool,
    protocol_version: Value,
    resume_capability: Value,
    status_capability: Value,
    title_capability: Value,
    system_prompt_capability: Value,
    options_capability: Value,
    archive_capability: bool,
    archive_cap: Value,
    providers_capability: Value,
    auth_capability: Value,
    quota_capability: Value,
    session_status_mode: Option<String>,
    auth_marker: PathBuf,
    reset_config_on_reopen: bool,
    session: String,
    cwd: String,
    mode_current: String,
    model_current: String,
    verbosity_current: String,
    fast_current: bool,
    subagent_session: Option<String>,
    subagent_active: bool,
    subagent_count: u64,
    authenticated: bool,
    logged_out: bool,
    archived_sessions: HashSet<String>,
    providers_state: Vec<Value>,
    next_id: u64,
}

impl<'a> Mock<'a> {
    fn new(reader: &'a mut dyn BufRead, out: &'a mut dyn Write) -> Self {
        let env_flag = |name: &str| {
            std::env::var(name)
                .map(|value| value == "1" || value.eq_ignore_ascii_case("true"))
                .unwrap_or(false)
        };
        let terminal_auth = env_flag("WINC_ACP_MOCK_TERMINAL_AUTH");
        let no_resume = env_flag("WINC_ACP_MOCK_NO_RESUME");
        let resume_capability = if no_resume { Value::Null } else { json!({}) };
        let auth_marker = std::env::var_os("WINC_ACP_MOCK_AUTH_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("winc-complete-acp-mock-auth"));
        let fail_control = env_flag("WINC_ACP_MOCK_FAIL_CONTROL");
        let hang_init = env_flag("WINC_ACP_MOCK_HANG_INIT");
        let fail_mcp = env_flag("WINC_ACP_MOCK_FAIL_MCP");
        let reset_config_on_reopen = env_flag("WINC_ACP_MOCK_RESET_CONFIG_ON_REOPEN");
        let slow_ms = std::env::var("WINC_ACP_MOCK_SLOW_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(400);
        let protocol_version = std::env::var("WINC_ACP_MOCK_PROTOCOL_VERSION")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(|value| serde_json::from_str::<Value>(&value).unwrap_or(Value::String(value)))
            .unwrap_or_else(|| json!(1));
        let mcp_acp = env_flag("WINC_ACP_MOCK_MCP_ACP");
        let session_status_mode = std::env::var("WINC_ACP_MOCK_SESSION_STATUS")
            .ok()
            .map(|value| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty());
        let status_capability = if session_status_mode.is_some() {
            json!({})
        } else {
            Value::Null
        };
        let title_capability = if env_flag("WINC_ACP_MOCK_TITLE") {
            json!({})
        } else {
            Value::Null
        };
        let system_prompt_capability = match std::env::var("WINC_ACP_MOCK_SYSTEM_PROMPT") {
            Ok(value) if value.trim().eq_ignore_ascii_case("override") => {
                json!({ "mode": { "override": {} } })
            }
            Ok(value)
                if value == "1"
                    || value.eq_ignore_ascii_case("true")
                    || value.eq_ignore_ascii_case("append") =>
            {
                json!({})
            }
            _ => Value::Null,
        };
        let status_menu = env_flag("WINC_ACP_MOCK_STATUS_MENU");
        let archive_capability = status_menu || env_flag("WINC_ACP_MOCK_ARCHIVE");
        let options_capability = if status_menu { json!({}) } else { Value::Null };
        let archive_cap = if archive_capability {
            json!({})
        } else {
            Value::Null
        };
        let providers_capability = if status_menu { json!({}) } else { Value::Null };
        let auth_capability = if status_menu {
            json!({ "status": {}, "logout": {} })
        } else {
            Value::Null
        };
        let quota_capability = if status_menu { json!({}) } else { Value::Null };
        let mut archived_sessions = HashSet::new();
        if archive_capability {
            archived_sessions.insert("mock-session-archived".to_owned());
        }
        let authenticated = std::env::var("WINC_ACP_MOCK_AUTH_REQUIRED")
            .map(|value| value != "1" && !value.eq_ignore_ascii_case("true"))
            .unwrap_or(true);
        let providers_state = vec![
            json!({
                "providerId": "mock-provider",
                "supported": ["api-key", "oauth"],
                "required": true,
                "current": {
                    "apiType": "api-key",
                    "baseUrl": "https://api.example.test",
                    "headers": { "X-Test": "1" }
                }
            }),
            json!({
                "providerId": "mock-secondary",
                "supported": ["api-key"],
                "required": false,
                "current": {
                    "apiType": "api-key",
                    "baseUrl": "https://secondary.example.test"
                }
            }),
            json!({
                "providerId": "mock-disabled",
                "supported": ["api-key"],
                "required": false,
                "current": null
            }),
        ];
        Self {
            reader,
            out,
            log_path: std::env::var_os("WINC_ACP_MOCK_LOG").map(PathBuf::from),
            hang_init,
            fail_control,
            fail_mcp,
            slow_ms,
            mcp_acp,
            terminal_auth,
            protocol_version,
            resume_capability,
            status_capability,
            title_capability,
            system_prompt_capability,
            options_capability,
            archive_capability,
            archive_cap,
            providers_capability,
            auth_capability,
            quota_capability,
            session_status_mode,
            auth_marker,
            reset_config_on_reopen,
            session: "mock-session-1".to_owned(),
            cwd: std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            mode_current: "ask".to_owned(),
            model_current: "mock-model-1".to_owned(),
            verbosity_current: "low".to_owned(),
            fast_current: false,
            subagent_session: None,
            subagent_active: false,
            subagent_count: 0,
            authenticated,
            logged_out: false,
            archived_sessions,
            providers_state,
            next_id: 100,
        }
    }

    fn log(&self, line: &str) {
        if let Some(path) = &self.log_path {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                let _ = writeln!(file, "{line}");
            }
        }
    }

    fn send(&mut self, message: Value) {
        let mut line = serde_json::to_string(&message).unwrap_or_default();
        line.push('\n');
        let _ = self.out.write_all(line.as_bytes());
        let _ = self.out.flush();
    }

    fn reply(&mut self, id: &Value, result: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
    }

    fn error_reply(&mut self, id: &Value, code: i64, message: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }));
    }

    fn update(&mut self, session: &str, update: Value) {
        self.send(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": session, "update": update }
        }));
    }

    fn chunk(&mut self, session: &str, text: &str) {
        self.update(
            session,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            }),
        );
    }

    fn wait_reply(&mut self, id: u64) -> Value {
        let mut line = String::new();
        loop {
            line.clear();
            if self.reader.read_line(&mut line).unwrap_or(0) == 0 {
                return Value::Null;
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_none()
                && message.get("id").and_then(Value::as_u64) == Some(id)
            {
                self.log(&format!("reply {id}: {message}"));
                return message;
            }
        }
    }

    fn next_request_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn run(&mut self) {
        let mut line = String::new();
        while self.reader.read_line(&mut line).unwrap_or(0) > 0 {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                line.clear();
                continue;
            };
            line.clear();
            let Some(method) = message.get("method").and_then(Value::as_str) else {
                continue;
            };
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            match method {
                "initialize" | "session/new" | "session/set_mode" | "session/set_config_option"
                | "session/list" | "session/load" | "session/resume" | "session/close"
                | "session/delete" | "session/fork" | "session/status" | "session/set_title"
                | "session/options" | "session/archive" | "session/unarchive"
                | "session/cancel" => session::handle(self, method, &id, &params),
                "auth/status" | "logout" | "auth/logout" | "authenticate" | "quota/status"
                | "providers/list" | "providers/disable" | "providers/set" => {
                    status::handle(self, method, &id, &params)
                }
                "session/prompt" => prompt::handle(self, &id, &params),
                other => {
                    self.log(&format!("unsupported: {other}"));
                    if message.get("id").is_some() {
                        self.send(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": METHOD_NOT_FOUND, "message": format!("unsupported method {other}") }
                        }));
                    }
                }
            }
        }
    }
}
