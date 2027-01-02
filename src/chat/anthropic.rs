//! Native Anthropic Messages API client (`/v1/messages`): request shaping and
//! streaming SSE / non-streaming JSON response parsing.

mod body;
mod client;
mod stream;

#[cfg(test)]
pub use body::{build_messages_body, build_messages_body_with_caching};
pub use client::{stream_messages, stream_messages_with_caching};

const ANTHROPIC_DEFAULT_MESSAGES_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";

/// Normalizes a base URL to the Anthropic Messages endpoint.
pub fn resolve_messages_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return ANTHROPIC_DEFAULT_MESSAGES_ENDPOINT.to_owned();
    }
    if trimmed.ends_with("/messages") {
        trimmed.to_owned()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    }
}

#[cfg(test)]
mod tests;
