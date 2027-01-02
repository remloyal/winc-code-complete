//! Agent Client Protocol (ACP) v1 client: line-delimited JSON-RPC 2.0 over the standard streams
//! of an external agent process, plus the typed readers for session updates and permission
//! requests.

mod client;
mod mock;
mod params;
mod parse;
mod requests;
mod types;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use client::{
    append_command_args, kill_child, launch_for_command, launch_for_program, launch_for_shell_line,
    parse_command_line, Connection,
};
#[allow(unused_imports)]
pub use mock::run_mock_agent;
#[allow(unused_imports)]
pub use params::{
    authenticate_params, context_resource_block, context_resource_uri, session_fork_params,
    session_fork_params_with_dirs, session_id_params, session_list_params,
    session_list_params_with_archived, session_load_params, session_load_params_with_dirs,
    session_new_params, session_new_params_with_dirs, session_options_params,
    session_resume_params, session_resume_params_with_dirs, session_set_config_option_params,
    session_set_mode_params, with_system_prompt,
};
#[allow(unused_imports)]
pub use parse::{
    auth_methods, auth_status, auth_status_text, available_commands, capabilities, chunk_text,
    command_argument_choices, config_options, listed_sessions, providers, quota_status,
    quota_status_text, session_modes, session_options, update,
};
#[allow(unused_imports)]
pub use requests::{
    authenticate, choose_permission_option, permission_request, session_close, session_delete,
    session_list_with_archived, session_set_config_option, session_set_mode,
};
#[allow(unused_imports)]
pub use types::{
    auth_error, AcpCommand, AcpError, AcpEvent, AcpUsage, AuthAccountInfo, AuthMethod, AuthStatus,
    Capabilities, ConfigOption, ConfigOptionKind, ConfigValue, Content, ControlKind, ImageData,
    Incoming, Launch, ListedSession, ModeOption, PermissionDecision, PermissionOption,
    ProviderChange, ProviderCurrentConfig, ProviderInfo, ProviderListPurpose, QuotaMeter, QuotaPool,
    QuotaStatus, SessionModes, SessionOptions, SubagentReport, TerminalLaunch, ToolReport, Update,
    AUTH_REQUIRED, CLOSED, INTERNAL, INVALID_PARAMS, METHOD_NOT_FOUND, TIMEOUT,
};
