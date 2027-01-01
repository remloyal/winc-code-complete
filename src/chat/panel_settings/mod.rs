//! In-page chat settings: values edited from the chat panel are stored in a small JSON file
//! under the plugin's user data directory and laid over the Winc plugin settings. Only fields
//! that differ from the Winc settings are persisted, so unrelated Winc settings keep working.

mod draft;
mod model;
mod profiles;
mod storage;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use crate::config::{format_always_allow_tools, parse_always_allow_tools};
pub use draft::SettingsDraft;
#[allow(unused_imports)]
pub use model::{
    agent_backend_name, agent_engine_name, approval_policy_name, default_reasoning_levels,
    format_tag_list, parse_tag_list, reasoning_tier_options, value_index, APPROVAL_VALUES,
    ACP_AGENT_VALUES, BACKEND_VALUES, ENGINE_VALUES, PROVIDER_VALUES, REASONING_TIERS,
    ReasoningLevel, ModelProfile,
};
#[allow(unused_imports)]
pub use profiles::{
    active_model_profile, apply_profile_to_config, default_provider_profiles, merge_picked_models,
    quick_model_choices, ProviderProfile, QuickModelChoice,
};
pub use storage::{remove_stored, SavedPanelSettings};
#[allow(unused_imports)]
pub use crate::chat::routing::{
    join_roles, parse_roles, AcpRouteAgent, AcpRoutingConfig, RoutingMode,
};
