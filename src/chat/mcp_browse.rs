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

/// Transient MCP resource/prompt browser state (kept on `Engine`, not persisted).
#[derive(Debug, Clone, Default)]
pub struct McpBrowserState {
    /// Whether the browser panel is expanded.
    pub open: bool,
    /// Optional server-name filter (`None` = all connected servers).
    pub server: Option<String>,
    pub resources: Vec<McpResourceItem>,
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

    /// Distinct server names currently present in resources or prompts (sorted).
    pub fn server_names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self
            .resources
            .iter()
            .map(|item| &item.server)
            .chain(self.prompts.iter().map(|(server, _)| server))
        {
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
        names.sort();
        names
    }
}
