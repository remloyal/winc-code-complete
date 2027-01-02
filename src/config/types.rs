use super::provider::{
    ANTHROPIC_DEFAULT_BASE, CODESTRAL_DEFAULT_BASE, DEEPSEEK_DEFAULT_BASE, OLLAMA_DEFAULT_BASE,
    Provider,
};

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

/// Backend used by Agent mode: the rig-agent loop or an external ACP agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentBackend {
    #[default]
    Rig,
    Acp,
}

impl AgentBackend {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "acp" => Self::Acp,
            _ => Self::Rig,
        }
    }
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
    /// Enable explicit provider prompt caching breakpoints (Anthropic cache_control).
    pub prompt_caching: bool,
    /// Which agent tools run without an approval card.
    pub approval_policy: ApprovalPolicy,
    /// Agent mode backend: rig-agent loop or external ACP agent.
    pub agent_backend: AgentBackend,
    /// ACP agent preset (`custom`, `claude`, `codex`, `gemini`, `opencode`, `pi`, ...).
    pub acp_agent: String,
    /// Custom ACP agent command line when `acp_agent` is `custom`.
    pub acp_command: String,
    /// Optional client system prompt sent to ACP agents advertising
    /// `sessionCapabilities.systemPrompt`.
    pub acp_system_prompt: String,
    /// System prompt delivery mode: `"append"` (default) or `"override"`.
    pub acp_system_prompt_mode: String,
    /// Optional OpenAI-compatible `prompt_cache_key` sent when non-empty.
    pub prompt_cache_key: String,
    /// Optional prompt cache retention (`in_memory`, `24h`, or empty for provider default).
    pub prompt_cache_retention: String,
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
            prompt_caching: false,
            approval_policy: ApprovalPolicy::Ask,
            agent_backend: AgentBackend::Rig,
            acp_agent: "claude".to_owned(),
            acp_command: String::new(),
            acp_init_command: String::new(),
            acp_system_prompt: String::new(),
            acp_system_prompt_mode: "append".to_owned(),
            prompt_cache_key: String::new(),
            prompt_cache_retention: String::new(),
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

impl PluginConfig {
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
