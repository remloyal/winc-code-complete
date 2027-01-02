//! UI state for browsing MCP resources and prompt templates in the settings view.

/// One MCP resource entry advertised by `resources/list`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpResourceItem {
    pub server: String,
    pub uri: String,
    pub name: String,
    pub description: String,
    pub mime_type: String,
}

/// Editable value for one argument of a prompt command form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpPromptArgDraft {
    pub name: String,
    pub description: String,
    pub required: bool,
    pub value: String,
}

/// In-progress prompt argument form for a selected MCP prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPromptDraft {
    pub server: String,
    pub prompt: crate::mcp::McpPrompt,
    pub args: Vec<McpPromptArgDraft>,
}

/// Transient MCP resource/prompt browser state (kept on `Engine`, not persisted).
#[derive(Debug, Clone, Default)]
pub struct McpBrowserState {
    /// Whether the browser panel is expanded.
    pub open: bool,
    /// Optional server-name filter (`None` = all connected servers).
    pub server: Option<String>,
    pub resources: Vec<McpResourceItem>,
    pub resource_templates: Vec<(String, crate::mcp::McpResourceTemplate)>,
    pub prompts: Vec<(String, crate::mcp::McpPrompt)>,
    pub loading: bool,
    pub error: Option<String>,
    /// Monotonic sequence for `list` refreshes; stale responses are ignored.
    pub request_seq: u64,
    /// Servers that have not yet replied to the current `list` refresh.
    pub pending_servers: Vec<String>,
    /// Monotonic sequence for `read` requests; separate from `request_seq` so reads
    /// do not invalidate in-flight list refreshes.
    pub read_seq: u64,
    /// Last fetched resource/prompt body shown in the detail card.
    pub detail_title: Option<String>,
    pub detail_text: Option<String>,
    /// Resource URI attached to detail_text so "Attach to chat" can label it.
    pub detail_uri: Option<String>,
    /// Image blobs decoded from the last resource read, cached for chat attachment.
    pub detail_images: Vec<crate::chat::image::ImageAttachment>,
    /// Custom or templated URI entered in the URI read field.
    pub uri_input: String,
    /// Active prompt argument form (when a prompt with arguments was selected).
    pub prompt_draft: Option<McpPromptDraft>,
    /// Validation error shown in the prompt argument form.
    pub prompt_error: Option<String>,
    /// `(server, uri)` pairs subscribed to `notifications/resources/updated`.
    pub subscribed: Vec<(String, String)>,
    /// Servers waiting for an interactive OAuth re-authorization / reconnect to finish.
    pub oauth_pending: Vec<String>,
}

impl McpBrowserState {
    /// Resources matching `server` filter, paired with their index in `self.resources`
    /// so action ids can index `resources` directly regardless of filtering.
    pub fn filtered_resources(&self) -> Vec<(usize, &McpResourceItem)> {
        self.resources
            .iter()
            .enumerate()
            .filter(|(_, item)| self.server.as_ref().is_none_or(|s| item.server == *s))
            .collect()
    }

    /// Resource templates matching `server` filter as `(original_index, server, template)`.
    pub fn filtered_templates(&self) -> Vec<(usize, &str, &crate::mcp::McpResourceTemplate)> {
        self.resource_templates
            .iter()
            .enumerate()
            .filter(|(_, (server, _))| {
                self.server.as_ref().is_none_or(|filter| server == filter)
            })
            .map(|(index, (server, template))| (index, server.as_str(), template))
            .collect()
    }

    /// Prompts matching `server` filter as `(original_index, server_name, prompt)`.
    pub fn filtered_prompts(&self) -> Vec<(usize, &str, &crate::mcp::McpPrompt)> {
        self.prompts
            .iter()
            .enumerate()
            .filter(|(_, (server, _))| {
                self.server.as_ref().is_none_or(|filter| server == filter)
            })
            .map(|(index, (server, prompt))| (index, server.as_str(), prompt))
            .collect()
    }

    /// Distinct server names currently present in resources, templates or prompts (sorted).
    pub fn server_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self
            .resources
            .iter()
            .map(|item| &item.server)
            .chain(self.resource_templates.iter().map(|(server, _)| server))
            .chain(self.prompts.iter().map(|(server, _)| server))
        {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names.sort();
        names
    }

    pub fn is_subscribed(&self, server: &str, uri: &str) -> bool {
        self.subscribed
            .iter()
            .any(|(s, u)| s == server && u == uri)
    }

    pub fn is_oauth_pending(&self, server: &str) -> bool {
        self.oauth_pending.iter().any(|name| name == server)
    }
}
