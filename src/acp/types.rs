use serde_json::{json, Value};

pub const INVALID_PARAMS: i64 = -32602;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INTERNAL: i64 = -32603;
/// The code of an agent error that asks the client to authenticate first.
pub const AUTH_REQUIRED: i64 = -32001;
/// The code of a request that did not finish within the client timeout.
pub const TIMEOUT: i64 = -32098;
/// The code of the error of a request cut short by the end of the agent process.
pub const CLOSED: i64 = -32099;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpError {
    pub code: i64,
    pub message: String,
}

impl AcpError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub(super) fn from_value(error: &Value) -> Self {
        Self {
            code: error
                .get("code")
                .and_then(Value::as_i64)
                .unwrap_or(INTERNAL),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Agent error")
                .to_owned(),
        }
    }

    pub(super) fn to_value(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }
}

/// Whether an agent error means the agent needs the user to sign in.
pub fn auth_error(err: &AcpError) -> bool {
    if err.code == AUTH_REQUIRED {
        return true;
    }
    let message = err.message.to_ascii_lowercase();
    [
        "auth",
        "login",
        "sign in",
        "unauthorized",
        "unauthenticated",
        "credentials",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// A message of the agent that is not a response to our request.
#[derive(Debug)]
pub enum Incoming {
    Notification {
        method: String,
        params: Value,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// The agent closed its output.
    Closed,
}

/// The command that starts an ACP agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Arguments appended verbatim on Windows (for `cmd /C` command lines with quotes).
    pub raw_args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Text(String),
    Diff {
        path: String,
        old: Option<String>,
        new: String,
    },
    Terminal(String),
}

/// An ACP image content block (`type: "image"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageData {
    pub mime: String,
    pub data: String,
}

/// The reported fields of a tool call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolReport {
    pub id: String,
    pub title: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub content: Option<Vec<Content>>,
    /// Images returned inside tool content blocks.
    pub images: Vec<ImageData>,
    /// Raw input of the tool as indented JSON.
    pub input: Option<String>,
    pub target: Option<String>,
}

/// What a session reports about one of its subagent child sessions (`subagent_update`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentReport {
    pub session: String,
    /// Outer `None` = field omitted; inner `None` = explicit null.
    pub title: Option<Option<String>>,
    pub description: Option<Option<String>>,
    pub cwd: Option<Option<String>>,
    /// Whether the client may cancel the child session alone.
    pub cancel: Option<bool>,
    /// Work state (`in_progress`/`pending`/`completed`/`cancelled`/`failed`/`unknown`)
    /// and optional error message.
    pub work: Option<(String, Option<String>)>,
}

/// Agent capabilities reported by `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `session/load` is available.
    pub load: bool,
    /// `session/list` is available.
    pub list: bool,
    /// `session/resume` is available.
    pub resume: bool,
    /// `session/close` is available.
    pub close: bool,
    /// `session/delete` is available.
    pub delete: bool,
    /// `session/fork` (experimental) is available.
    pub fork: bool,
    /// Session lifecycle requests accept `additionalDirectories`.
    pub additional_directories: bool,
    /// Prompts may contain images.
    pub image: bool,
    /// Prompts may contain embedded resources.
    pub embedded_context: bool,
    /// MCP servers may use the HTTP transport.
    pub mcp_http: bool,
    /// MCP servers may use the legacy SSE transport.
    pub mcp_sse: bool,
    /// `mcpCapabilities.acp`: MCP servers may be provided over the ACP channel.
    pub mcp_acp: bool,
    /// `sessionCapabilities.status`: `session/status` is available.
    pub status: bool,
    /// `sessionCapabilities.title`: `session/set_title` is available.
    pub title: bool,
    /// `sessionCapabilities.systemPrompt`: lifecycle requests accept `systemPrompt`.
    pub system_prompt: bool,
    /// `sessionCapabilities.systemPrompt.mode.override` is supported.
    pub system_prompt_override: bool,
    /// `sessionCapabilities.options`: `session/options` is available.
    pub options: bool,
    /// `sessionCapabilities.archive`: `session/archive`/`unarchive` and archived listing.
    pub archive: bool,
    /// `agentCapabilities.providers`: provider configuration methods are available.
    pub providers: bool,
    /// `agentCapabilities.auth.status`: `auth/status` is available.
    pub auth_status: bool,
    /// `agentCapabilities.auth.logout`: `logout` is available.
    pub auth_logout: bool,
    /// `agentCapabilities.quota`: `quota/status` is available.
    pub quota: bool,
}

/// A sign-in method of an `initialize` result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    pub description: String,
    /// `agent` for `authenticate`, or `terminal` for an interactive sign-in command.
    pub kind: String,
    /// Extra arguments appended to the agent invocation for terminal sign-in.
    pub args: Vec<String>,
    /// Extra environment variables merged into the agent invocation for terminal sign-in.
    pub env: Vec<(String, String)>,
}

/// One account entry reported by `auth/status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthAccountInfo {
    pub label: String,
    pub description: Option<String>,
    pub active: bool,
    pub name: Option<String>,
    pub email: Option<String>,
    pub organization: Option<String>,
}

/// Result of `auth/status`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthStatus {
    pub state: String,
    pub accounts: Vec<AuthAccountInfo>,
}

/// One meter of a `quota/status` pool.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuotaMeter {
    pub meter_id: String,
    pub label: Option<String>,
    pub unit: Option<String>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    pub percent: Option<f64>,
    pub status: Option<String>,
    pub reset_at: Option<String>,
}

/// One quota pool reported by `quota/status`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuotaPool {
    pub pool_id: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub url: Option<String>,
    pub state: Option<String>,
    pub meters: Vec<QuotaMeter>,
}

/// Result of `quota/status` and `quota/status_update`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QuotaStatus {
    pub pools: Vec<QuotaPool>,
}

/// Current provider configuration (`providers/list` `ProviderCurrentConfig`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderCurrentConfig {
    pub api_type: Option<String>,
    pub base_url: Option<String>,
    /// Headers as key/value pairs.
    pub headers: Vec<(String, String)>,
}

/// One provider reported by `providers/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderInfo {
    pub provider_id: String,
    pub supported: Vec<String>,
    pub required: bool,
    /// Optional explicit enabled flag when the agent reports one.
    pub enabled: Option<bool>,
    pub current: Option<ProviderCurrentConfig>,
}

impl ProviderInfo {
    /// Whether the provider is currently enabled (configured unless reported otherwise).
    pub fn is_enabled(&self) -> bool {
        self.enabled.unwrap_or(self.current.is_some())
    }
}

/// Result of `session/options`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionOptions {
    pub modes: Option<SessionModes>,
    pub config_options: Vec<ConfigOption>,
}

/// What a `providers/list` background request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderListPurpose {
    Configure,
    Disable,
    RefreshCache,
}

/// Which provider mutation succeeded or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderChange {
    Set,
    Disable,
}

/// One selectable mode of a session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModeOption {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// The session modes reported by `session/new`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionModes {
    pub current_mode_id: String,
    pub available_modes: Vec<ModeOption>,
}

/// A selectable value of a config option.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigValue {
    pub value: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConfigOptionKind {
    #[default]
    Select,
    Boolean,
}

/// A config option reported by `session/new` or `config_option_update`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: Option<String>,
    pub kind: ConfigOptionKind,
    pub current_value: String,
    pub boolean_value: bool,
    pub options: Vec<ConfigValue>,
}

/// A slash command advertised by the ACP agent (`available_commands_update`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpCommand {
    pub name: String,
    pub description: String,
    /// Present when the command accepts unstructured text input; the string is the agent's hint.
    pub input_hint: Option<String>,
}

/// A session entry of a `session/list` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSession {
    pub id: String,
    pub cwd: String,
    pub title: Option<String>,
    pub updated: Option<String>,
    pub archived: bool,
}

/// Token usage and optional cost reported by a `usage_update` notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpUsage {
    pub used: u64,
    pub size: u64,
    /// Cost amount when the agent reports one.
    pub cost: Option<f64>,
    /// Currency of `cost` when reported (for example `USD`).
    pub currency: Option<String>,
}

/// What a `session/update` notification says (the subset rendered by the chat panel).
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    Message(String),
    UserMessage(String),
    Thought(String),
    /// An image in a message of the agent (`agent_message_chunk` with image content).
    Image(ImageData),
    /// An image in a replayed user message (`user_message_chunk` with image content).
    UserImage(ImageData),
    Tool(ToolReport),
    Plan(Vec<(String, String)>),
    /// `plan_update` (experimental): entries of one plan id.
    PlanEntries {
        plan_id: String,
        entries: Vec<(String, String)>,
    },
    /// `plan_removed` (experimental): remove all entries of one plan id.
    PlanRemoved(String),
    /// Experimental `compaction_update` (one entry per compaction id).
    Compaction {
        id: String,
        status: String,
        summary: Option<Option<String>>,
        error: Option<Option<String>>,
    },
    /// Experimental `compaction_summary_chunk` appended to an in-progress compaction summary.
    CompactionSummary {
        id: String,
        text: String,
    },
    /// ACP `notice` update (newer protocol): user-visible warning/info during a session.
    Notice {
        severity: String,
        title: String,
    },
    Commands(Vec<AcpCommand>),
    ConfigOptions(Vec<ConfigOption>),
    Mode(String),
    Usage(AcpUsage),
    /// `session_info_update`: authoritative session title and/or last-activity time.
    SessionInfo {
        title: Option<String>,
        updated: Option<String>,
    },
    /// `subagent_update`: a child session in which a subagent works.
    Subagent(SubagentReport),
    /// `session_message` / `session_message_chunk`: a message between sessions.
    Directed {
        id: String,
        sender: Option<String>,
        recipient: Option<String>,
        text: String,
        more: bool,
    },
    Ignored,
}

/// The kind of an active client request, used to apply its result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlKind {
    SetMode(String),
    SetConfig {
        id: String,
        value: Value,
    },
    Authenticate(String),
    Load {
        session_id: String,
        cwd: String,
    },
    Resume {
        session_id: String,
        cwd: String,
    },
    Close(String),
    Delete(String),
    /// Experimental `session/fork`: fork the active session into a new session id.
    Fork {
        session_id: String,
        cwd: String,
    },
}

/// An option of a `session/request_permission` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

/// Process launch for a terminal-based ACP sign-in command, sent to `winc/openTerminal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLaunch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Human-readable command line for logs and error messages.
    pub display: String,
}

/// Events sent from ACP worker/reader threads to the plugin's main event loop.
#[derive(Debug)]
pub enum AcpEvent {
    Incoming {
        conn_id: u64,
        incoming: Incoming,
    },
    /// The agent answered `initialize` with its capabilities and sign-in methods.
    Initialized {
        seq: u64,
        capabilities: Capabilities,
        auth_methods: Vec<AuthMethod>,
    },
    /// The agent supports `session/load` but not `session/resume` for a persisted session.
    /// The engine clears local history, backs it up, and performs the load request itself.
    DeferredLoad {
        seq: u64,
        session_id: String,
        cwd: String,
    },
    SessionReady {
        seq: u64,
        session_id: String,
        capabilities: Capabilities,
        auth_methods: Vec<AuthMethod>,
        modes: Option<SessionModes>,
        config_options: Vec<ConfigOption>,
    },
    PromptDone {
        seq: u64,
        result: Result<Value, AcpError>,
    },
    ControlDone {
        kind: ControlKind,
        result: Result<Value, AcpError>,
    },
    ListDone {
        result: Result<(Vec<ListedSession>, Option<String>), AcpError>,
        append: bool,
        quiet: bool,
    },
    /// Combined result of the status menu queries (`auth/status`, `quota/status`, `providers/list`).
    StatusDone {
        auth: Option<Result<Value, AcpError>>,
        quota: Option<Result<Value, AcpError>>,
        providers: Option<Result<Value, AcpError>>,
    },
    ProvidersListed {
        purpose: ProviderListPurpose,
        result: Result<Value, AcpError>,
    },
    ProviderChanged {
        action: ProviderChange,
        provider_id: String,
        result: Result<Value, AcpError>,
    },
    LogoutDone {
        result: Result<Value, AcpError>,
    },
    SessionOptionsDone {
        result: Result<Value, AcpError>,
    },
    ArchiveDone {
        session_id: String,
        result: Result<Value, AcpError>,
    },
    UnarchiveDone {
        session_id: String,
        cwd: String,
        load: bool,
        result: Result<Value, AcpError>,
    },
}
