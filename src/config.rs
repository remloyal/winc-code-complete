//! Plugin settings parsed from `winc/initialize.settings` / `winc/settingsChanged`.

use serde_json::Value;

pub const DEEPSEEK_DEFAULT_BASE: &str = "https://api.deepseek.com/beta";
pub const CODESTRAL_DEFAULT_BASE: &str = "https://api.mistral.ai/v1";
pub const OLLAMA_DEFAULT_BASE: &str = "http://localhost:11434";
pub const ANTHROPIC_DEFAULT_BASE: &str = "https://api.anthropic.com/v1";

pub const DEEPSEEK_DEFAULT_MODEL: &str = "deepseek-flash";
pub const CODESTRAL_DEFAULT_MODEL: &str = "codestral-latest";
pub const OLLAMA_DEFAULT_MODEL: &str = "qwen2.5-coder:7b";
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-sonnet-4-5";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    DeepSeek,
    Codestral,
    Ollama,
    Custom,
    Anthropic,
}

impl Provider {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "codestral" | "mistral" => Self::Codestral,
            "ollama" => Self::Ollama,
            "custom" => Self::Custom,
            "anthropic" | "claude" => Self::Anthropic,
            _ => Self::DeepSeek,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek",
            Self::Codestral => "codestral",
            Self::Ollama => "ollama",
            Self::Custom => "custom",
            Self::Anthropic => "anthropic",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::DeepSeek => "DeepSeek",
            Self::Codestral => "Codestral",
            Self::Ollama => "Ollama",
            Self::Custom => "Custom",
            Self::Anthropic => "Anthropic",
        }
    }

    pub fn requires_api_key(self) -> bool {
        matches!(self, Self::DeepSeek | Self::Codestral | Self::Anthropic)
    }

    /// Keychain secret key for this provider, or `None` for Ollama (never reads a key).
    pub fn api_key_secret_key(self) -> Option<&'static str> {
        match self {
            Self::DeepSeek => Some("deepseekApiKey"),
            Self::Codestral => Some("codestralApiKey"),
            Self::Custom => Some("customApiKey"),
            Self::Anthropic => Some("anthropicApiKey"),
            Self::Ollama => None,
        }
    }

    pub fn default_model(self) -> Option<&'static str> {
        match self {
            Self::DeepSeek => Some(DEEPSEEK_DEFAULT_MODEL),
            Self::Codestral => Some(CODESTRAL_DEFAULT_MODEL),
            Self::Ollama => Some(OLLAMA_DEFAULT_MODEL),
            Self::Anthropic => Some(ANTHROPIC_DEFAULT_MODEL),
            Self::Custom => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContextSize {
    Compact,
    #[default]
    Balanced,
    Large,
}

impl ContextSize {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "large" => Self::Large,
            _ => Self::Balanced,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Balanced => "balanced",
            Self::Large => "large",
        }
    }

    /// `(prefix_chars, suffix_chars, cross_file_chars, max_tokens)`.
    pub fn budgets(self) -> (usize, usize, usize, u32) {
        match self {
            Self::Compact => (3072, 768, 1536, 128),
            Self::Balanced => (8192, 2048, 4096, 256),
            Self::Large => (16384, 4096, 8192, 512),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MultilineMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl MultilineMode {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

/// Which agent tools may run without an approval card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalPolicy {
    /// Ask before every write or command (default).
    #[default]
    Ask,
    /// Auto-approve file writes; shell commands still ask.
    Edits,
    /// Auto-approve everything, including shell commands.
    Auto,
}

impl ApprovalPolicy {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "edits" | "edit" => Self::Edits,
            "auto" | "all" => Self::Auto,
            _ => Self::Ask,
        }
    }

    /// Whether `tool` skips approval under this policy.
    pub fn allows(self, tool: &str) -> bool {
        match self {
            Self::Ask => false,
            Self::Edits => matches!(tool, "edit_file" | "create_file"),
            Self::Auto => true,
        }
    }
}

/// Backend used by Agent mode: built-in tool-calling loop or an external ACP agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentBackend {
    #[default]
    Builtin,
    Acp,
}

impl AgentBackend {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "acp" => Self::Acp,
            _ => Self::Builtin,
        }
    }
}

/// Maps ACP registry ids / common aliases to the canonical preset keys used by the panel.
pub fn normalize_acp_agent_preset(value: &str) -> String {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "claude" | "claude-acp" | "claude-code" | "claude-code-acp" => "claude",
        "codex" | "codex-acp" => "codex",
        "gemini" | "gemini-cli" => "gemini",
        "copilot" | "github-copilot" | "github-copilot-cli" => "copilot",
        "cursor" | "cursor-agent" => "cursor",
        "opencode" | "opencode-v2" | "opencode-ai" => "opencode",
        "pi" | "pi-acp" => "pi",
        "cline" => "cline",
        "qwen" | "qwen-code" => "qwen",
        "kimi" | "kimi-code" => "kimi",
        "goose" => "goose",
        "amp" | "amp-acp" => "amp",
        "auggie" | "augment" => "auggie",
        "kilo" | "kilocode" => "kilo",
        "antigravity" | "antigravity-acp" | "agy" | "google-antigravity" => "antigravity",
        "mi" | "mi-agent" | "mi-acp" | "miyu" | "miyu-agent" => "mi",
        "custom" => "custom",
        _ => return normalized,
    }
    .to_owned()
}

fn program_in_dir(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    if cfg!(windows) {
        for ext in ["exe", "cmd", "bat", "com"] {
            let candidate = dir.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    } else {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn program_path_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if let Some(found) = program_in_dir(&dir, name) {
            return Some(found);
        }
    }
    None
}

fn program_on_path(name: &str) -> bool {
    program_path_on_path(name).is_some()
}

fn node_exe_in(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let candidates = if cfg!(windows) {
        vec![dir.join("node.exe")]
    } else {
        vec![dir.join("bin").join("node"), dir.join("node")]
    };
    candidates.into_iter().find(|path| path.is_file())
}

fn npx_cli_in(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    [
        dir.join("node_modules")
            .join("npm")
            .join("bin")
            .join("npx-cli.js"),
        dir.join("lib")
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npx-cli.js"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// Finds Node installed through `fnm` (the default alias) when Node/npx is not on PATH.
fn fnm_node_installation() -> Option<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("FNM_DIR").filter(|value| !value.is_empty()) {
        roots.push(std::path::PathBuf::from(dir));
    }
    if let Some(fnm) = program_path_on_path("fnm") {
        if let Some(parent) = fnm.parent() {
            roots.push(parent.to_path_buf());
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        roots.push(std::path::PathBuf::from(home).join(".fnm"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(std::path::PathBuf::from(appdata).join("fnm"));
    }
    for root in roots {
        let alias = root.join("aliases").join("default");
        if let Ok(dir) = std::fs::canonicalize(&alias) {
            let dir = strip_verbatim_prefix(dir);
            if node_exe_in(&dir).is_some() && npx_cli_in(&dir).is_some() {
                return Some(dir);
            }
        }
    }
    None
}

/// `canonicalize` returns `\\?\D:\...` on Windows, which is invalid inside `PATH`.
fn strip_verbatim_prefix(path: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    path
}

fn resolve_npx_prefix() -> Option<String> {
    // Prefer fnm's configured default Node even when another npx is on PATH (for example a
    // parent shell's fnm multishell at an older version); pi and other npm agents are installed
    // under the default version.
    if let Some(dir) = fnm_node_installation() {
        if let (Some(node), Some(cli)) = (node_exe_in(&dir), npx_cli_in(&dir)) {
            return Some(format!(
                "\"{}\" \"{}\"",
                node.to_string_lossy(),
                cli.to_string_lossy()
            ));
        }
    }
    if program_on_path("npx") {
        return Some("npx".to_owned());
    }
    None
}

fn acp_preset_command_with(
    preset: &str,
    has_program: &dyn Fn(&str) -> bool,
    npx: &dyn Fn(&str) -> String,
) -> Option<String> {
    let choose = |local_program: &str, local: &str, args: &str| -> String {
        if has_program(local_program) {
            local.to_owned()
        } else {
            npx(args)
        }
    };
    let command = match preset {
        "claude" => npx("@agentclientprotocol/claude-agent-acp"),
        "codex" => npx("@agentclientprotocol/codex-acp"),
        "gemini" => choose("gemini", "gemini --acp", "@google/gemini-cli --acp"),
        "copilot" => choose("copilot", "copilot --acp", "@github/copilot --acp"),
        "cursor" => "cursor-agent acp".to_owned(),
        "opencode" => choose("opencode", "opencode acp", "opencode-ai acp"),
        "pi" => choose("pi-acp", "pi-acp", "pi-acp"),
        "cline" => choose("cline", "cline --acp", "cline --acp"),
        "qwen" => choose("qwen", "qwen --acp", "@qwen-code/qwen-code --acp"),
        "kimi" => choose("kimi", "kimi acp", "@moonshot-ai/kimi-code acp"),
        "goose" => "goose acp".to_owned(),
        "amp" => "amp-acp".to_owned(),
        "auggie" => choose("auggie", "auggie --acp", "@augmentcode/auggie --acp"),
        "kilo" => choose("kilo", "kilo acp", "@kilocode/cli acp"),
        "antigravity" => "agy acp --process-per-session".to_owned(),
        "mi" => "mi acp".to_owned(),
        _ => return None,
    };
    Some(command)
}

#[cfg(test)]
fn acp_preset_command_for(preset: &str, has_program: &dyn Fn(&str) -> bool) -> Option<String> {
    acp_preset_command_with(preset, has_program, &|args| format!("npx -y {args}"))
}

/// Built-in ACP agent presets. Prefers an installed CLI on `PATH` when one exists, and can
/// launch npm packages through a local Node installation (e.g. fnm) when `npx` is not on PATH.
pub fn acp_preset_command(preset: &str) -> Option<String> {
    let prefix = resolve_npx_prefix().unwrap_or_else(|| "npx".to_owned());
    acp_preset_command_with(preset, &program_on_path, &|args| {
        format!("{prefix} -y {args}")
    })
}

fn acp_init_needs_fnm_env(init: &str) -> bool {
    let lower = init.to_ascii_lowercase();
    (lower.contains("fnm use") || lower.contains("fnm.exe use"))
        && !lower.contains("fnm env")
        && !lower.contains("fnm exec")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)]
pub enum ConfigIssue {
    MissingBaseUrl,
    MissingModel,
    MissingApiKey,
}

/// Plugin settings mirroring the keys declared in `plugin.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginConfig {
    pub provider: Provider,
    pub base_url: String,
    pub model_override: String,
    pub template: String,
    pub context_size: ContextSize,
    pub multiline: MultilineMode,
    pub debounce_ms: u64,
    pub disabled_languages: Vec<String>,
    /// Optional Continue-style `models` + `roles` JSON config file.
    pub config_file: String,
    /// Optional chat model override (used by the chat panel when no `chat` role is configured).
    pub chat_model: String,
    /// Optional rules file; empty auto-detects AGENTS.md / .winc-complete/rules.md / rules dir.
    pub rules_file: String,
    /// Automatically attach the active editor selection/file when sending without context.
    pub auto_context: bool,
    /// Generate a short conversation title with the chat model after the first reply.
    pub auto_title: bool,
    /// Hide thoughts and tool calls in the main chat transcript.
    pub concise_chat: bool,
    /// Which agent tools run without an approval card.
    pub approval_policy: ApprovalPolicy,
    /// Agent mode backend: built-in tool loop or external ACP agent.
    pub agent_backend: AgentBackend,
    /// ACP agent preset (`custom`, `claude`, `codex`, `gemini`, `opencode`, `pi`, ...).
    pub acp_agent: String,
    /// Custom ACP agent command line when `acp_agent` is `custom`.
    pub acp_command: String,
    /// Optional shell command run before starting the ACP agent (supports `{command}`).
    pub acp_init_command: String,
    /// Optional embedding model for `@codebase` / semantic FIM retrieval (empty = disabled).
    pub embedding_model: String,
    /// Optional embedding endpoint base URL override (defaults to the active provider base).
    pub embedding_base_url: String,
    /// Include recent approved terminal output in FIM context.
    pub terminal_context: bool,
    /// Number of inline completion candidates to request when supported (1-4).
    pub candidate_count: usize,
    /// Explicit chat context window in tokens (0 = infer from the model name).
    pub context_window: u64,
    /// Include clipboard content in chat context.
    pub clipboard_context: bool,
    /// Tool names that skip approval across chats.
    pub always_allow_tools: Vec<String>,
    /// Active model metadata: max output tokens (0 = provider default).
    pub max_output_tokens: u64,
    /// Active model metadata: accepts text input.
    pub input_text: bool,
    /// Active model metadata: accepts image input.
    pub input_image: bool,
    /// Active model metadata: parameters advertised by the provider (empty = unknown).
    pub supported_parameters: Vec<String>,
    /// Persisted reasoning API value selected for the active model (None = default).
    pub reasoning_effort: Option<String>,
}

impl Default for PluginConfig {
    fn default() -> Self {
        Self {
            provider: Provider::DeepSeek,
            base_url: String::new(),
            model_override: String::new(),
            template: "auto".to_owned(),
            context_size: ContextSize::Balanced,
            multiline: MultilineMode::Auto,
            debounce_ms: 250,
            disabled_languages: vec!["markdown".to_owned(), "plaintext".to_owned()],
            config_file: String::new(),
            chat_model: String::new(),
            rules_file: String::new(),
            auto_context: true,
            auto_title: true,
            concise_chat: false,
            approval_policy: ApprovalPolicy::Ask,
            agent_backend: AgentBackend::Builtin,
            acp_agent: "claude".to_owned(),
            acp_command: String::new(),
            acp_init_command: String::new(),
            embedding_model: String::new(),
            embedding_base_url: String::new(),
            terminal_context: true,
            candidate_count: 1,
            context_window: 0,
            clipboard_context: false,
            always_allow_tools: Vec::new(),
            max_output_tokens: 0,
            input_text: true,
            input_image: false,
            supported_parameters: Vec::new(),
            reasoning_effort: None,
        }
    }
}

/// Normalizes a single tool name to lowercase safe ASCII (alphanumeric, `_`, `-`), 1-64 chars.
fn normalize_tool_name(raw: &str) -> Option<String> {
    let name = raw.trim().to_ascii_lowercase();
    (1..=64)
        .contains(&name.len())
        .then_some(name)
        .filter(|name| {
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        })
}

fn push_tool_name(tools: &mut Vec<String>, raw: &str) {
    if let Some(name) = normalize_tool_name(raw) {
        if !tools.contains(&name) {
            tools.push(name);
        }
    }
}

/// Parses a comma-separated list of tool names, keeping first-seen order and ignoring invalid items.
pub fn parse_always_allow_tools(raw: &str) -> Vec<String> {
    let mut tools = Vec::new();
    for part in raw.split(',') {
        push_tool_name(&mut tools, part);
    }
    tools
}

/// Formats tool names for display in a text input.
pub fn format_always_allow_tools(tools: &[String]) -> String {
    tools.join(", ")
}

/// Normalizes and deduplicates an existing list of tool names.
pub fn normalize_always_allow_list(tools: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for tool in tools {
        push_tool_name(&mut normalized, tool);
    }
    normalized
}

fn parse_always_allow_setting(value: &Value) -> Vec<String> {
    let mut tools = Vec::new();
    match value {
        Value::Array(items) => {
            for item in items {
                if let Some(raw) = item.as_str() {
                    push_tool_name(&mut tools, raw);
                }
            }
            tools
        }
        Value::String(raw) => parse_always_allow_tools(raw),
        _ => tools,
    }
}

impl PluginConfig {
    pub fn from_settings(value: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(obj) = value.as_object() else {
            return cfg;
        };

        if let Some(v) = obj.get("provider").and_then(Value::as_str) {
            if !v.trim().is_empty() {
                cfg.provider = Provider::parse(v);
            }
        }
        if let Some(v) = obj.get("baseUrl").and_then(Value::as_str) {
            cfg.base_url = v.trim().trim_end_matches('/').to_owned();
        }
        if let Some(v) = obj.get("model").and_then(Value::as_str) {
            cfg.model_override = v.trim().to_owned();
        }
        if let Some(v) = obj.get("template").and_then(Value::as_str) {
            if !v.trim().is_empty() {
                cfg.template = v.trim().to_ascii_lowercase();
            }
        }
        if let Some(v) = obj.get("contextSize").and_then(Value::as_str) {
            cfg.context_size = ContextSize::parse(v);
        }
        if let Some(v) = obj.get("multiline").and_then(Value::as_str) {
            cfg.multiline = MultilineMode::parse(v);
        }
        if let Some(v) = obj.get("debounceMs").and_then(Value::as_u64) {
            cfg.debounce_ms = v.clamp(50, 3000);
        }
        if let Some(v) = obj.get("disabledLanguages").and_then(Value::as_str) {
            cfg.disabled_languages = v
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(v) = obj.get("configFile").and_then(Value::as_str) {
            cfg.config_file = v.trim().to_owned();
        }
        if let Some(v) = obj.get("chatModel").and_then(Value::as_str) {
            cfg.chat_model = v.trim().to_owned();
        }
        if let Some(v) = obj.get("rulesFile").and_then(Value::as_str) {
            cfg.rules_file = v.trim().to_owned();
        }
        if let Some(v) = obj.get("autoContext").and_then(Value::as_bool) {
            cfg.auto_context = v;
        }
        if let Some(v) = obj.get("autoTitle").and_then(Value::as_bool) {
            cfg.auto_title = v;
        }
        if let Some(v) = obj.get("conciseChat").and_then(Value::as_bool) {
            cfg.concise_chat = v;
        }
        if let Some(v) = obj.get("approvalPolicy").and_then(Value::as_str) {
            cfg.approval_policy = ApprovalPolicy::parse(v);
        }
        if let Some(v) = obj.get("agentBackend").and_then(Value::as_str) {
            cfg.agent_backend = AgentBackend::parse(v);
        }
        if let Some(v) = obj.get("acpAgent").and_then(Value::as_str) {
            let preset = normalize_acp_agent_preset(v);
            if !preset.is_empty() {
                cfg.acp_agent = preset;
            }
        }
        if let Some(v) = obj.get("acpCommand").and_then(Value::as_str) {
            cfg.acp_command = v.trim().to_owned();
        }
        if let Some(v) = obj.get("acpInitCommand").and_then(Value::as_str) {
            cfg.acp_init_command = v.trim().to_owned();
        }
        if let Some(v) = obj.get("embeddingModel").and_then(Value::as_str) {
            cfg.embedding_model = v.trim().to_owned();
        }
        if let Some(v) = obj.get("embeddingBaseUrl").and_then(Value::as_str) {
            cfg.embedding_base_url = v.trim().trim_end_matches('/').to_owned();
        }
        if let Some(v) = obj.get("terminalContext").and_then(Value::as_bool) {
            cfg.terminal_context = v;
        }
        if let Some(v) = obj.get("candidates").and_then(Value::as_u64) {
            cfg.candidate_count = (v as usize).clamp(1, 4);
        }
        if let Some(v) = obj.get("contextWindow") {
            let tokens = v
                .as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
            if let Some(tokens) = tokens {
                cfg.context_window = tokens;
            }
        }
        if let Some(v) = obj.get("clipboardContext").and_then(Value::as_bool) {
            cfg.clipboard_context = v;
        }
        if let Some(v) = obj.get("alwaysAllowTools") {
            cfg.always_allow_tools = parse_always_allow_setting(v);
        }

        cfg
    }

    pub fn prefix_chars(&self) -> usize {
        self.context_size.budgets().0
    }

    pub fn suffix_chars(&self) -> usize {
        self.context_size.budgets().1
    }

    pub fn cross_file_chars(&self) -> usize {
        self.context_size.budgets().2
    }

    pub fn max_tokens(&self) -> u32 {
        self.context_size.budgets().3
    }

    /// Whether the active model advertises tool calling (unknown parameter list = allow).
    pub fn supports_tools(&self) -> bool {
        self.supported_parameters.is_empty()
            || self
                .supported_parameters
                .iter()
                .any(|parameter| parameter.eq_ignore_ascii_case("tools"))
    }

    /// Effective API base URL, or `None` when `custom` has no URL configured.
    pub fn effective_base_url(&self) -> Option<&str> {
        match self.provider {
            Provider::DeepSeek => Some(DEEPSEEK_DEFAULT_BASE),
            Provider::Codestral => Some(CODESTRAL_DEFAULT_BASE),
            Provider::Ollama => {
                if self.base_url.is_empty() {
                    Some(OLLAMA_DEFAULT_BASE)
                } else {
                    Some(&self.base_url)
                }
            }
            Provider::Anthropic => {
                if self.base_url.is_empty() {
                    Some(ANTHROPIC_DEFAULT_BASE)
                } else {
                    Some(&self.base_url)
                }
            }
            Provider::Custom => (!self.base_url.is_empty()).then_some(self.base_url.as_str()),
        }
    }

    /// Effective model identifier, or `None` when `custom` has no model configured.
    pub fn effective_model(&self) -> Option<&str> {
        if !self.model_override.is_empty() {
            Some(&self.model_override)
        } else {
            self.provider.default_model()
        }
    }

    /// Command line used to start the external ACP agent, or `None` when not configured.
    pub fn acp_command_line(&self) -> Option<String> {
        if self.acp_agent == "custom" {
            let command = self.acp_command.trim();
            (!command.is_empty()).then(|| command.to_owned())
        } else if !self.acp_init_command.trim().is_empty() {
            // Let the user's init command choose Node/npx from PATH.
            acp_preset_command_with(&self.acp_agent, &program_on_path, &|args| {
                format!("npx -y {args}")
            })
        } else {
            acp_preset_command(&self.acp_agent)
        }
    }

    /// Effective shell line combining `acp_init_command` with the agent command.
    pub fn acp_launch_line(&self, command: &str) -> Option<String> {
        let init = self.acp_init_command.trim();
        if init.is_empty() {
            return None;
        }
        let joined = init
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" && ");
        let mut line = String::new();
        if acp_init_needs_fnm_env(&joined) {
            if cfg!(windows) {
                line.push_str(r#"(for /f "delims=" %i in ('fnm env --shell cmd') do @%i) && "#);
            } else {
                line.push_str(r#"eval "$(fnm env --shell bash)" && "#);
            }
        }
        if joined.contains("{command}") {
            line.push_str(&joined.replace("{command}", command));
        } else {
            line.push_str(&joined);
            line.push_str(" && ");
            line.push_str(command);
        }
        Some(line)
    }

    /// Environment used when launching preset ACP agents: Node's directory from fnm is
    /// prepended so npm `.cmd` shims and nested `node` calls use the same default Node, and
    /// pi-acp gets the resolved pi executable.
    pub fn acp_environment(&self) -> Vec<(String, String)> {
        if self.acp_agent == "custom" {
            return Vec::new();
        }
        let mut env = Vec::new();
        let node_dir = fnm_node_installation();
        if let Some(node_dir) = &node_dir {
            if let Some(path) = std::env::var_os("PATH") {
                let joined: Result<std::ffi::OsString, _> = std::env::join_paths(
                    std::iter::once(node_dir.clone()).chain(std::env::split_paths(&path)),
                );
                if let Ok(joined) = joined {
                    env.push(("PATH".to_owned(), joined.to_string_lossy().into_owned()));
                }
            }
        }
        if self.acp_agent == "pi" {
            let pi = node_dir
                .as_deref()
                .and_then(|dir| program_in_dir(dir, "pi"))
                .or_else(|| program_path_on_path("pi"));
            if let Some(pi) = pi {
                env.push((
                    "PI_ACP_PI_COMMAND".to_owned(),
                    pi.to_string_lossy().into_owned(),
                ));
            }
        }
        env
    }

    /// Builds the interactive terminal launch for a terminal-based ACP sign-in method.
    /// Extra arguments are appended to the configured agent invocation and extra environment
    /// variables override the base launch environment. `PATH`/`HOME`/`USERPROFILE` are omitted
    /// because Winc terminals inherit them and reject overrides.
    pub fn acp_terminal_auth_launch(
        &self,
        extra_args: &[String],
        extra_env: &[(String, String)],
    ) -> Result<crate::acp::TerminalLaunch, String> {
        let command = self
            .acp_command_line()
            .ok_or_else(|| "ACP agent command is not configured".to_owned())?;
        let with_args = crate::acp::append_command_args(&command, extra_args);
        let mut merged = std::collections::BTreeMap::new();
        for (name, value) in self
            .acp_environment()
            .into_iter()
            .chain(extra_env.iter().cloned())
        {
            if ["PATH", "HOME", "USERPROFILE"]
                .iter()
                .any(|reserved| reserved.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            if !name.is_empty() && !name.contains(['=', '\0']) && !value.contains('\0') {
                merged.insert(name, value);
            }
        }
        let env: Vec<(String, String)> = merged.into_iter().collect();
        if let Some(line) = self.acp_launch_line(&with_args) {
            let argv = if cfg!(windows) {
                vec!["cmd.exe".to_owned(), "/C".to_owned(), line.clone()]
            } else {
                vec!["sh".to_owned(), "-c".to_owned(), line.clone()]
            };
            return Ok(crate::acp::TerminalLaunch {
                argv,
                env,
                display: line,
            });
        }
        let launch = crate::acp::launch_for_command(&with_args)?;
        let mut argv = vec![launch.program];
        argv.extend(launch.args);
        Ok(crate::acp::TerminalLaunch {
            argv,
            env,
            display: with_args,
        })
    }

    /// Short label shown in the chat header for the ACP backend.
    pub fn acp_label(&self) -> String {
        if self.acp_agent == "custom" {
            self.acp_command
                .split_whitespace()
                .next()
                .map(|program| {
                    std::path::Path::new(program)
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .unwrap_or(program)
                        .to_owned()
                })
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| "custom".to_owned())
        } else {
            self.acp_agent.clone()
        }
    }

    /// Validates required provider settings before any network request is issued.
    pub fn config_issue(&self, has_api_key: bool) -> Option<ConfigIssue> {
        if self.effective_base_url().is_none() {
            return Some(ConfigIssue::MissingBaseUrl);
        }
        if self.effective_model().is_none() {
            return Some(ConfigIssue::MissingModel);
        }
        if self.provider.requires_api_key() && !has_api_key {
            return Some(ConfigIssue::MissingApiKey);
        }
        None
    }

    pub fn is_language_disabled(&self, language: &str) -> bool {
        let lower = language.to_ascii_lowercase();
        self.disabled_languages.iter().any(|l| l == &lower)
    }
}

/// Secret setting keys declared as `secret` in plugin.json; a role config `apiKey` must name one.
pub const ALLOWED_SECRET_KEYS: &[&str] = &[
    "deepseekApiKey",
    "codestralApiKey",
    "customApiKey",
    "anthropicApiKey",
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleModel {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub template: Option<String>,
    pub api_key: Option<String>,
}

/// Reads the first model entry with `role_name` (`"autocomplete"`, `"chat"`, ...) from a
/// Continue-style JSON config `{ "models": [ { "roles": [...], ... } ] }`.
pub fn load_role(path: &str, role_name: &str) -> Result<Option<RoleModel>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let value: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let Some(models) = value.get("models").and_then(Value::as_array) else {
        return Ok(None);
    };
    for model in models {
        let matches_role = match model.get("roles") {
            Some(Value::Array(roles)) => roles.iter().any(|r| r.as_str() == Some(role_name)),
            Some(Value::String(role)) => role == role_name,
            _ => false,
        };
        if !matches_role {
            continue;
        }
        let field = |keys: &[&str]| {
            keys.iter()
                .find_map(|k| model.get(*k).and_then(Value::as_str))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        return Ok(Some(RoleModel {
            provider: field(&["provider"]),
            model: field(&["model"]),
            base_url: field(&["baseUrl", "base_url", "apiBase", "api_base"]),
            template: field(&["template"]),
            api_key: field(&["apiKey", "api_key"]),
        }));
    }
    Ok(None)
}

pub fn load_autocomplete_role(path: &str) -> Result<Option<RoleModel>, String> {
    load_role(path, "autocomplete")
}

/// Applies the `autocomplete` role model (when a config file is configured) on top of settings.
/// Returns the secret setting key to read via `winc/getSecret` for the effective provider.
pub fn apply_autocomplete_role(cfg: &mut PluginConfig) -> Option<String> {
    let mut api_key_setting = cfg.provider.api_key_secret_key().map(str::to_owned);
    let path = cfg.config_file.trim();
    if path.is_empty() {
        return api_key_setting;
    }
    match load_autocomplete_role(path) {
        Ok(Some(role)) => {
            if let Some(provider) = &role.provider {
                cfg.provider = Provider::parse(provider);
            }
            if let Some(model) = &role.model {
                cfg.model_override = model.clone();
            }
            if let Some(base_url) = &role.base_url {
                cfg.base_url = base_url.trim().trim_end_matches('/').to_owned();
            }
            if let Some(template) = &role.template {
                cfg.template = template.to_ascii_lowercase();
            }
            let explicit = role
                .api_key
                .filter(|k| ALLOWED_SECRET_KEYS.contains(&k.as_str()));
            api_key_setting =
                explicit.or_else(|| cfg.provider.api_key_secret_key().map(str::to_owned));
        }
        Ok(None) => {}
        Err(error) => crate::log_warn!("config file {}: {}", path, error),
    }
    api_key_setting
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_provider_rules_and_clamping() {
        let custom_empty = PluginConfig::from_settings(&json!({ "provider": "custom" }));
        assert_eq!(
            custom_empty.config_issue(true),
            Some(ConfigIssue::MissingBaseUrl)
        );
        let custom_no_model = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": "http://localhost:8000/v1/"
        }));
        assert_eq!(
            custom_no_model.effective_base_url(),
            Some("http://localhost:8000/v1")
        );
        assert_eq!(
            custom_no_model.config_issue(false),
            Some(ConfigIssue::MissingModel)
        );

        assert_eq!(
            Provider::DeepSeek.api_key_secret_key(),
            Some("deepseekApiKey")
        );
        assert_eq!(Provider::Ollama.api_key_secret_key(), None);
        assert_eq!(
            PluginConfig::from_settings(&json!({ "provider": "ollama" })).config_issue(false),
            None
        );
        assert_eq!(Provider::parse("anthropic"), Provider::Anthropic);
        assert_eq!(
            Provider::Anthropic.api_key_secret_key(),
            Some("anthropicApiKey")
        );
        let anthropic = PluginConfig::from_settings(&json!({ "provider": "anthropic" }));
        assert_eq!(anthropic.effective_base_url(), Some(ANTHROPIC_DEFAULT_BASE));
        assert_eq!(
            anthropic.config_issue(false),
            Some(ConfigIssue::MissingApiKey)
        );
        assert_eq!(anthropic.config_issue(true), None);
        assert!(ALLOWED_SECRET_KEYS.contains(&"anthropicApiKey"));

        let cfg = PluginConfig::from_settings(&json!({
            "provider": "custom",
            "baseUrl": "http://localhost:11434/v1/",
            "model": "qwen2.5-coder:7b",
            "template": "Qwen-Coder",
            "contextSize": "large",
            "multiline": "never",
            "debounceMs": 10,
            "disabledLanguages": "Markdown, JSON",
            "rulesFile": " docs/rules.md ",
            "approvalPolicy": "edits",
        }));
        assert_eq!(cfg.debounce_ms, 50);
        assert_eq!(cfg.max_tokens(), 512);
        assert_eq!(cfg.template, "qwen-coder");
        assert_eq!(cfg.multiline, MultilineMode::Never);
        assert!(cfg.is_language_disabled("json"));
        assert_eq!(cfg.config_issue(false), None);
        assert_eq!(cfg.cross_file_chars(), 8192);
        assert_eq!(cfg.rules_file, "docs/rules.md");
        assert_eq!(cfg.approval_policy, ApprovalPolicy::Edits);
        assert!(cfg.approval_policy.allows("edit_file"));
        assert!(cfg.approval_policy.allows("create_file"));
        assert!(!cfg.approval_policy.allows("run_command"));
        assert!(!ApprovalPolicy::Ask.allows("edit_file"));
        assert!(ApprovalPolicy::Auto.allows("run_command"));
        assert_eq!(ApprovalPolicy::parse("ALL"), ApprovalPolicy::Auto);
        assert_eq!(ApprovalPolicy::parse("unknown"), ApprovalPolicy::Ask);
    }

    #[test]
    fn applies_continue_style_autocomplete_role() {
        let path =
            std::env::temp_dir().join(format!("winc_complete_role_{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{
                "models": [
                    { "roles": ["chat"], "provider": "ollama", "model": "chat-model" },
                    {
                        "roles": ["autocomplete"],
                        "provider": "custom",
                        "model": "qwen2.5-coder:7b",
                        "baseUrl": "http://localhost:8000/v1/",
                        "template": "qwen-coder",
                        "apiKey": "customApiKey"
                    }
                ]
            }"#,
        )
        .unwrap();
        let mut cfg = PluginConfig::from_settings(&json!({
            "provider": "deepseek",
            "configFile": path.to_string_lossy()
        }));
        let key = apply_autocomplete_role(&mut cfg);
        assert_eq!(cfg.provider, Provider::Custom);
        assert_eq!(cfg.effective_model(), Some("qwen2.5-coder:7b"));
        assert_eq!(cfg.effective_base_url(), Some("http://localhost:8000/v1"));
        assert_eq!(cfg.template, "qwen-coder");
        assert_eq!(key.as_deref(), Some("customApiKey"));
        let _ = std::fs::remove_file(&path);

        // Unknown apiKey names fall back to the provider's declared secret key.
        let path = std::env::temp_dir().join(format!(
            "winc_complete_role_badkey_{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"models":[{"roles":["autocomplete"],"provider":"deepseek","apiKey":"notDeclared"}]}"#,
        )
        .unwrap();
        let mut cfg = PluginConfig::from_settings(&json!({
            "configFile": path.to_string_lossy()
        }));
        let key = apply_autocomplete_role(&mut cfg);
        assert_eq!(cfg.provider, Provider::DeepSeek);
        assert_eq!(key.as_deref(), Some("deepseekApiKey"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn accepts_continue_style_api_base_alias() {
        let path = std::env::temp_dir().join(format!(
            "winc_complete_role_apibase_{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"models":[{"roles":["chat"],"provider":"custom","apiBase":"http://localhost:9000/v1/"}]}"#,
        )
        .unwrap();
        let role = load_role(&path.to_string_lossy(), "chat")
            .unwrap()
            .expect("chat role");
        assert_eq!(role.base_url.as_deref(), Some("http://localhost:9000/v1/"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parses_acp_agent_settings() {
        let cfg = PluginConfig::from_settings(&json!({
            "agentBackend": "acp",
            "acpAgent": "custom",
            "acpCommand": "npx -y @agentclientprotocol/claude-agent-acp"
        }));
        assert_eq!(cfg.agent_backend, AgentBackend::Acp);
        assert_eq!(cfg.acp_agent, "custom");
        assert_eq!(
            cfg.acp_command_line().as_deref(),
            Some("npx -y @agentclientprotocol/claude-agent-acp")
        );
        assert_eq!(cfg.acp_label(), "npx");

        let codex = PluginConfig::from_settings(&json!({ "acpAgent": "codex" }));
        let codex_cmd = codex.acp_command_line().expect("codex command");
        assert!(
            codex_cmd.contains("@agentclientprotocol/codex-acp"),
            "{codex_cmd}"
        );
        assert_eq!(codex.acp_label(), "codex");
        let default_cmd = PluginConfig::default().acp_command_line().unwrap();
        assert!(
            default_cmd.contains("@agentclientprotocol/claude-agent-acp"),
            "{default_cmd}"
        );
        assert_eq!(
            PluginConfig::from_settings(&json!({ "acpAgent": "custom" })).acp_command_line(),
            None
        );
        assert!(PluginConfig::default().auto_context);
        assert!(!PluginConfig::from_settings(&json!({ "autoContext": false })).auto_context);
        assert!(PluginConfig::default().auto_title);
        assert!(!PluginConfig::from_settings(&json!({ "autoTitle": false })).auto_title);
    }

    #[test]
    fn parses_acp_init_command_and_builds_launch_line() {
        let cfg = PluginConfig::from_settings(&json!({
            "acpAgent": "pi",
            "acpInitCommand": "  fnm use 26  "
        }));
        assert_eq!(cfg.acp_init_command, "fnm use 26");
        let line = cfg.acp_launch_line("npx -y pi-acp").expect("launch line");
        if cfg!(windows) {
            assert!(
                line.starts_with(r#"(for /f "delims=" %i in ('fnm env --shell cmd') do @%i) && "#),
                "{line}"
            );
        } else {
            assert!(
                line.starts_with(r#"eval "$(fnm env --shell bash)" && "#),
                "{line}"
            );
        }
        assert!(line.ends_with("fnm use 26 && npx -y pi-acp"), "{line}");

        let claude = PluginConfig {
            acp_agent: "claude".to_owned(),
            acp_init_command: "fnm use 26".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            claude.acp_command_line().as_deref(),
            Some("npx -y @agentclientprotocol/claude-agent-acp")
        );

        let placeholder = PluginConfig {
            acp_init_command: "set FOO=1 && {command}".to_owned(),
            ..Default::default()
        };
        assert_eq!(
            placeholder.acp_launch_line("agent --acp").as_deref(),
            Some("set FOO=1 && agent --acp")
        );

        let explicit = PluginConfig {
            acp_init_command: r#"eval "$(fnm env)" && fnm use 26"#.to_owned(),
            ..Default::default()
        };
        let line = explicit.acp_launch_line("npx -y pi-acp").unwrap();
        assert!(!line.contains("fnm env --shell cmd"), "{line}");
        assert!(line.ends_with("fnm use 26 && npx -y pi-acp"), "{line}");
        assert!(PluginConfig::default().acp_launch_line("agent").is_none());
    }

    #[test]
    fn builds_terminal_auth_launch_with_args_env_and_init() {
        let cfg = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: r#""C:\Program Files\agent.exe" --acp"#.to_owned(),
            ..Default::default()
        };
        let launch = cfg
            .acp_terminal_auth_launch(
                &["--login".to_owned(), "two words".to_owned()],
                &[
                    ("FOO".to_owned(), "bar".to_owned()),
                    ("PATH".to_owned(), "/tmp/bin".to_owned()),
                ],
            )
            .unwrap();
        assert_eq!(launch.argv[0], r"C:\Program Files\agent.exe");
        assert_eq!(launch.argv[1], "--acp");
        assert_eq!(launch.argv[2], "--login");
        assert_eq!(launch.argv[3], "two words");
        assert_eq!(launch.env, vec![("FOO".to_owned(), "bar".to_owned())]);

        let with_init = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: "agent --acp".to_owned(),
            acp_init_command: "set FOO=1 && {command}".to_owned(),
            ..Default::default()
        };
        let launch = with_init
            .acp_terminal_auth_launch(&["--login".to_owned()], &[])
            .unwrap();
        let line = "set FOO=1 && agent --acp --login";
        assert_eq!(launch.display, line);
        if cfg!(windows) {
            assert_eq!(launch.argv, vec!["cmd.exe", "/C", line]);
        } else {
            assert_eq!(launch.argv, vec!["sh", "-c", line]);
        }
    }

    #[test]
    fn resolves_registry_acp_presets_and_aliases() {
        let none = |_: &str| false;
        assert_eq!(
            acp_preset_command_for("opencode", &none).as_deref(),
            Some("npx -y opencode-ai acp")
        );
        assert_eq!(
            acp_preset_command_for("opencode", &|program| program == "opencode").as_deref(),
            Some("opencode acp")
        );
        assert_eq!(
            acp_preset_command_for("pi", &none).as_deref(),
            Some("npx -y pi-acp")
        );
        assert_eq!(
            acp_preset_command_for("pi", &|program| program == "pi-acp").as_deref(),
            Some("pi-acp")
        );
        assert_eq!(
            acp_preset_command_for("kimi", &|program| program == "kimi").as_deref(),
            Some("kimi acp")
        );
        assert_eq!(
            acp_preset_command_for("kimi", &none).as_deref(),
            Some("npx -y @moonshot-ai/kimi-code acp")
        );
        assert_eq!(
            acp_preset_command_for("copilot", &none).as_deref(),
            Some("npx -y @github/copilot --acp")
        );
        assert_eq!(
            acp_preset_command_for("cursor", &none).as_deref(),
            Some("cursor-agent acp")
        );
        assert_eq!(
            acp_preset_command_for("goose", &none).as_deref(),
            Some("goose acp")
        );
        assert_eq!(
            acp_preset_command_for("amp", &none).as_deref(),
            Some("amp-acp")
        );
        assert_eq!(
            acp_preset_command_for("auggie", &none).as_deref(),
            Some("npx -y @augmentcode/auggie --acp")
        );
        assert_eq!(
            acp_preset_command_for("kilo", &|program| program == "kilo").as_deref(),
            Some("kilo acp")
        );
        assert_eq!(
            acp_preset_command_for("antigravity", &none).as_deref(),
            Some("agy acp --process-per-session")
        );
        assert_eq!(
            acp_preset_command_for("mi", &none).as_deref(),
            Some("mi acp")
        );
        assert!(acp_preset_command_for("missing", &none).is_none());

        assert_eq!(normalize_acp_agent_preset("pi-acp"), "pi");
        assert_eq!(normalize_acp_agent_preset("mi-agent"), "mi");
        assert_eq!(normalize_acp_agent_preset("miyu-agent"), "mi");
        assert_eq!(normalize_acp_agent_preset("opencode-v2"), "opencode");
        assert_eq!(normalize_acp_agent_preset("kimi-code"), "kimi");
        assert_eq!(normalize_acp_agent_preset("antigravity-acp"), "antigravity");
        assert_eq!(normalize_acp_agent_preset("github-copilot-cli"), "copilot");
        let parsed = PluginConfig::from_settings(&json!({ "acpAgent": "opencode-v2" }));
        assert_eq!(parsed.acp_agent, "opencode");
        assert_eq!(parsed.acp_label(), "opencode");
    }

    #[test]
    fn resolves_npx_prefix_for_bundled_node_and_strips_verbatim_paths() {
        let none = |_: &str| false;
        let command = acp_preset_command_with("pi", &none, &|args| format!("node npx-cli {args}"));
        assert_eq!(command.as_deref(), Some("node npx-cli pi-acp"));

        #[cfg(windows)]
        {
            assert_eq!(
                strip_verbatim_prefix(std::path::PathBuf::from(r"\\?\D:\node")),
                std::path::PathBuf::from(r"D:\node")
            );
            assert_eq!(
                strip_verbatim_prefix(std::path::PathBuf::from(r"\\?\UNC\server\share\node")),
                std::path::PathBuf::from(r"\\server\share\node")
            );
        }
    }

    #[test]
    fn custom_acp_agent_has_no_injected_environment() {
        let cfg = PluginConfig {
            acp_agent: "custom".to_owned(),
            acp_command: "my-agent --acp".to_owned(),
            ..Default::default()
        };
        assert!(cfg.acp_environment().is_empty());
    }

    #[test]
    fn parses_context_window_and_clipboard_context() {
        let defaults = PluginConfig::default();
        assert_eq!(defaults.context_window, 0);
        assert!(!defaults.clipboard_context);
        assert_eq!(MultilineMode::Auto.as_str(), "auto");
        assert_eq!(MultilineMode::Always.as_str(), "always");
        assert_eq!(MultilineMode::Never.as_str(), "never");

        let cfg = PluginConfig::from_settings(&json!({
            "contextWindow": 32000,
            "clipboardContext": true
        }));
        assert_eq!(cfg.context_window, 32_000);
        assert!(cfg.clipboard_context);

        let cfg = PluginConfig::from_settings(&json!({ "contextWindow": " 4096 " }));
        assert_eq!(cfg.context_window, 4_096);
        let cfg = PluginConfig::from_settings(&json!({ "contextWindow": "bogus" }));
        assert_eq!(cfg.context_window, 0);
        assert!(PluginConfig::default().always_allow_tools.is_empty());
    }

    #[test]
    fn parses_always_allow_tools_from_array_and_csv() {
        let long = "a".repeat(65);
        let max = "b".repeat(64);
        let from_array = PluginConfig::from_settings(&json!({
            "alwaysAllowTools": [
                " run_command ",
                "edit_file",
                "Run_Command",
                "",
                "bad tool",
                "bad/name",
                "tool-1",
                long.clone(),
                max.clone()
            ]
        }));
        assert_eq!(
            from_array.always_allow_tools,
            vec!["run_command", "edit_file", "tool-1", max.as_str()]
        );

        let from_csv = PluginConfig::from_settings(&json!({
            "alwaysAllowTools": " read_file, run_command , READ_FILE, bad name, tool-2, tool-2 "
        }));
        assert_eq!(
            from_csv.always_allow_tools,
            vec!["read_file", "run_command", "tool-2"]
        );

        let invalid = PluginConfig::from_settings(&json!({ "alwaysAllowTools": 42 }));
        assert!(invalid.always_allow_tools.is_empty());

        assert_eq!(
            parse_always_allow_tools(" Read_File , run-command , x, !!! "),
            vec!["read_file", "run-command", "x"]
        );
        assert_eq!(
            format_always_allow_tools(&["read_file".to_owned(), "run_command".to_owned()]),
            "read_file, run_command"
        );
    }
}
