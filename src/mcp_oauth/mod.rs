//! OAuth 2.1 (PKCE) support for remote MCP servers: protected-resource and authorization-server
//! discovery, dynamic client registration, local loopback callback, token exchange/refresh and
//! token persistence.

mod callback;
mod config;
mod discovery;
mod flow;
mod pkce;
mod store;
mod token;
mod util;

#[cfg(test)]
mod tests;

pub use config::{oauth_config_from_entry, McpOAuthConfig};
pub use flow::OAuthSession;
pub(crate) use store::{clear_token, has_token};
#[cfg(test)]
pub(crate) use store::TOKEN_FILE_ENV_LOCK;
pub(crate) use pkce::{pkce_challenge, sha256};
pub(crate) use util::percent_decode;
