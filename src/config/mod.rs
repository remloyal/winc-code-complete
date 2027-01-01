//! Plugin settings parsed from `winc/initialize.settings` / `winc/settingsChanged`.

mod parse;
mod provider;
mod roles;
mod types;

#[cfg(test)]
mod tests;

pub use parse::{format_always_allow_tools, normalize_always_allow_list, parse_always_allow_tools};
#[allow(unused_imports)]
pub use provider::{
    acp_preset_command, normalize_acp_agent_preset, ANTHROPIC_DEFAULT_BASE,
    ANTHROPIC_DEFAULT_MODEL, CODESTRAL_DEFAULT_BASE, CODESTRAL_DEFAULT_MODEL,
    DEEPSEEK_DEFAULT_BASE, DEEPSEEK_DEFAULT_MODEL, OLLAMA_DEFAULT_BASE, OLLAMA_DEFAULT_MODEL,
    Provider,
};
#[allow(unused_imports)]
pub use roles::{
    apply_autocomplete_role, load_autocomplete_role, load_role, ALLOWED_SECRET_KEYS, RoleModel,
};
pub use types::{
    AgentBackend, AgentEngine, ApprovalPolicy, ConfigIssue, ContextSize, MultilineMode,
    PluginConfig,
};
