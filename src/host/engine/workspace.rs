use super::*;

impl Engine {
    pub(in crate::host) fn on_initialize(&mut self, params: &Value) {
        if let Some(tag) = params.get("locale").and_then(Value::as_str) {
            self.locale = UiLocale::from_tag(tag);
        }
        if let Some(settings) = params.get("settings") {
            self.raw_settings = settings.clone();
            let (cfg, key_setting) = self.effective_config();
            self.config = cfg;
            self.api_key_setting = key_setting;
        }
        self.chat.reasoning_effort = self.config.reasoning_effort.clone();
        self.workspace_root = extract_workspace_root(params);
        self.workspace_folders = extract_workspace_folders(params);
        self.sensitive
            .set_workspace_root(self.workspace_root.clone());
        self.context.set_workspace_root(self.workspace_root.clone());

        let caps = params.get("capabilities");
        let revision = caps
            .and_then(|c| c.get("revision"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let has_ghost = caps
            .and_then(|c| c.get("notifications"))
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("winc/setGhostText")));
        let show_page_supported = caps
            .and_then(|c| c.get("requests"))
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some("winc/showPage")));

        let mut max_ghost_bytes = DEFAULT_MAX_GHOST_BYTES;
        let mut max_ghost_lines = DEFAULT_MAX_GHOST_LINES;
        if let Some(limits) = caps.and_then(|c| c.get("limits")) {
            if let Some(b) = limits.get("ghostBytes").and_then(Value::as_u64) {
                max_ghost_bytes = (b as usize).clamp(512, DEFAULT_MAX_GHOST_BYTES);
            }
            if let Some(l) = limits.get("ghostLines").and_then(Value::as_u64) {
                max_ghost_lines = (l as usize).clamp(1, DEFAULT_MAX_GHOST_LINES);
            }
        }

        self.capabilities = Capabilities {
            ghost_supported: revision >= MIN_GHOST_PROTOCOL_REVISION || has_ghost,
            show_page_supported,
            images_supported: revision >= 37,
            max_ghost_bytes,
            max_ghost_lines,
        };
        page::set_image_previews(self.capabilities.images_supported);
        log_debug!(
            "initialized: protocol_rev={} ghost={} provider={} model={} has_root={}",
            revision,
            self.capabilities.ghost_supported,
            self.config.provider.as_str(),
            self.config.effective_model().unwrap_or("<unset>"),
            self.workspace_root.is_some(),
        );

        self.rpc.watch_selection(true);
        self.watch_config_file();
        self.request_api_key(false, None);
        self.refresh_mcp();
        self.refresh_embeddings_index();
        self.update_status();

        if !self.capabilities.ghost_supported {
            self.rpc.show_notice(self.locale.notice_upgrade());
        }
    }

    pub(in crate::host) fn watch_config_file(&mut self) {
        let mut patterns = Vec::new();
        let path = self.config.config_file.trim();
        if !path.is_empty() {
            patterns.push(path.to_owned());
        }
        patterns.push(".winc-complete/mcp.json".to_owned());
        patterns.push(".mcp.json".to_owned());
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::Ignore,
            },
        );
        self.rpc.watch_files(id, &patterns);
    }

    pub(in crate::host) fn on_settings_changed(&mut self, params: &Value) {
        let mut reset_active_acp = false;
        if let Some(settings) = params.get("settings") {
            self.raw_settings = settings.clone();
            let mut new_cfg = PluginConfig::from_settings(settings);
            if let Some(saved) = &self.panel_settings {
                saved.apply_to(&mut new_cfg);
            }
            let new_key_setting = apply_autocomplete_role(&mut new_cfg);
            let provider_changed = new_cfg.provider != self.config.provider;
            let key_changed = new_key_setting != self.api_key_setting || provider_changed;
            let behavior_changed = provider_changed
                || new_cfg.effective_model() != self.config.effective_model()
                || new_cfg.effective_base_url() != self.config.effective_base_url()
                || new_cfg.template != self.config.template
                || new_cfg.context_size != self.config.context_size
                || new_cfg.config_file != self.config.config_file;
            if behavior_changed {
                self.cancel_in_flight();
                self.clear_ghost(true);
                self.pending_trigger = None;
                self.stats = SessionStats::default();
                self.cache.clear();
                self.context.bump_epoch();
                self.context.clear_lsp_defs();
            }
            if key_changed {
                self.api_key = None;
                self.api_key_loaded = false;
                self.api_key_provider = None;
                self.api_key_recheck_at = None;
                self.missing_key_poll = None;
                self.last_error = None;
            }
            let old_backend = self.config.agent_backend;
            let old_acp_agent = crate::config::normalize_acp_agent_preset(&self.config.acp_agent);
            let old_acp_command = self.config.acp_command.clone();
            let old_acp_init = self.config.acp_init_command.clone();
            let active_conversation = self.chat.session.active_conversation_id();
            self.freeze_conversation_agents(Some(active_conversation));
            let config_file_changed = new_cfg.config_file != self.config.config_file;
            self.api_key_setting = new_key_setting;
            self.config = new_cfg;
            if config_file_changed {
                self.watch_config_file();
            }
            let agent_changed = self.config.agent_backend != old_backend
                || crate::config::normalize_acp_agent_preset(&self.config.acp_agent)
                    != old_acp_agent;
            let launch_changed = self.config.acp_command != old_acp_command
                || self.config.acp_init_command != old_acp_init;
            if agent_changed {
                self.chat.session.set_current_agent_choice(None, None);
            }
            reset_active_acp = agent_changed || launch_changed;
        }
        self.last_error = None;
        self.request_api_key(false, None);
        self.update_status();
        if reset_active_acp {
            self.chat_reset_acp();
            self.chat.acp_queue.clear();
            self.chat.acp_send_after_stop = None;
            self.prewarm_acp();
        }
        self.chat_on_settings_changed();
        self.refresh_embeddings_index();
    }

    pub(in crate::host) fn on_files_changed(&mut self, _params: &Value) {
        self.sensitive.refresh();
        let (new_cfg, new_key_setting) = self.effective_config();
        let behavior_changed = new_cfg.provider != self.config.provider
            || new_cfg.effective_model() != self.config.effective_model()
            || new_cfg.effective_base_url() != self.config.effective_base_url()
            || new_cfg.template != self.config.template;
        if !behavior_changed {
            self.api_key_setting = new_key_setting;
            self.config = new_cfg;
            self.refresh_mcp();
            return;
        }
        self.cancel_in_flight();
        self.clear_ghost(true);
        self.pending_trigger = None;
        self.cache.clear();
        self.context.bump_epoch();
        self.context.clear_lsp_defs();
        if new_cfg.provider != self.config.provider || new_key_setting != self.api_key_setting {
            self.api_key = None;
            self.api_key_loaded = false;
            self.api_key_provider = None;
            self.api_key_recheck_at = None;
            self.missing_key_poll = None;
            self.last_error = None;
        }
        self.api_key_setting = new_key_setting;
        self.config = new_cfg;
        self.request_api_key(false, None);
        self.update_status();
        self.refresh_mcp();
    }

    /// Effective config: Winc settings (secrets) + saved panel settings, then the config-file role.
    pub(in crate::host) fn effective_config(&self) -> (PluginConfig, Option<String>) {
        let mut cfg = PluginConfig::from_settings(&self.raw_settings);
        if let Some(saved) = &self.panel_settings {
            saved.apply_to(&mut cfg);
        }
        let key_setting = apply_autocomplete_role(&mut cfg);
        (cfg, key_setting)
    }

    /// Rebuilds the effective config from Winc settings + saved panel settings + autocomplete role.
    pub(crate) fn rebuild_config_with_overrides(&mut self) {
        let old = self.config.clone();
        let old_key_setting = self.api_key_setting.clone();
        let (cfg, key_setting) = self.effective_config();
        self.api_key_setting = key_setting;
        self.config = cfg;
        self.chat.reasoning_effort = self.config.reasoning_effort.clone();
        let provider_changed = self.config.provider != old.provider;
        let config_file_changed = self.config.config_file != old.config_file;
        let behavior_changed = provider_changed
            || self.config.effective_model() != old.effective_model()
            || self.config.effective_base_url() != old.effective_base_url()
            || self.config.template != old.template
            || self.config.context_size != old.context_size
            || config_file_changed
            || self.config.embedding_model != old.embedding_model
            || self.config.embedding_base_url != old.embedding_base_url;
        if behavior_changed {
            self.cancel_in_flight();
            self.clear_ghost(true);
            self.pending_trigger = None;
            self.cache.clear();
            self.context.bump_epoch();
            self.context.clear_lsp_defs();
        }
        if provider_changed || self.api_key_setting != old_key_setting {
            self.api_key = None;
            self.api_key_loaded = false;
            self.api_key_provider = None;
            self.api_key_recheck_at = None;
            self.missing_key_poll = None;
            self.last_error = None;
            self.stats = SessionStats::default();
            self.request_api_key(false, None);
        }
        if behavior_changed || provider_changed || self.api_key_setting != old_key_setting {
            self.update_status();
        }
        if config_file_changed {
            self.watch_config_file();
        }
        self.refresh_embeddings_index();
    }

    pub(in crate::host) fn embedding_config(&self) -> Option<crate::autocomplete::embeddings::EmbeddingConfig> {
        let model = self.config.embedding_model.trim();
        if model.is_empty() {
            return None;
        }
        let root = self.workspace_root.as_deref()?;
        let base = if !self.config.embedding_base_url.trim().is_empty() {
            self.config
                .embedding_base_url
                .trim()
                .trim_end_matches('/')
                .to_owned()
        } else {
            if self.config.provider == Provider::Anthropic {
                return None;
            }
            self.config
                .effective_base_url()?
                .trim_end_matches('/')
                .to_owned()
        };
        let ollama = self.config.provider == Provider::Ollama
            && self.config.embedding_base_url.trim().is_empty();
        let api_key = if ollama {
            String::new()
        } else {
            self.api_key.clone().unwrap_or_default()
        };
        let cache_path = if let Some(custom) =
            std::env::var_os("WINC_COMPLETE_EMBEDDINGS_CACHE").filter(|value| !value.is_empty())
        {
            PathBuf::from(custom)
        } else {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            root.to_string_lossy().hash(&mut hasher);
            model.hash(&mut hasher);
            let base = std::env::var_os("APPDATA")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .unwrap_or_else(std::env::temp_dir);
            base.join("winc-complete")
                .join(format!("embeddings-{:016x}.json", hasher.finish()))
        };
        Some(crate::autocomplete::embeddings::EmbeddingConfig {
            model: model.to_owned(),
            base_url: base,
            api_key,
            ollama,
            cache_path,
        })
    }

    /// Rebuilds the workspace embedding index in the background when `embeddingModel` is set.
    pub(crate) fn refresh_embeddings_index(&mut self) {
        self.embeddings_generation = self.embeddings_generation.wrapping_add(1);
        let generation = self.embeddings_generation;
        let Some(cfg) = self.embedding_config() else {
            self.embeddings_index = None;
            return;
        };
        let Some(root) = self.workspace_root.clone() else {
            self.embeddings_index = None;
            return;
        };
        let tx = self.worker_tx.clone();
        tokio::spawn(async move {
            let client = match reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(120))
                .build()
            {
                Ok(client) => client,
                Err(err) => {
                    let _ = tx.send(WorkerEvent::EmbeddingsReady {
                        generation,
                        result: Err(err.to_string()),
                    });
                    return;
                }
            };
            let result =
                crate::autocomplete::embeddings::index_workspace(&client, &cfg, &root).await;
            let _ = tx.send(WorkerEvent::EmbeddingsReady { generation, result });
        });
    }

    pub(in crate::host) fn on_workspace_changed(&mut self, params: &Value, root_changed: bool) {
        let folders = extract_workspace_folders(params);
        let folders_changed = folders != self.workspace_folders;
        self.workspace_folders = folders;
        if !root_changed && !folders_changed {
            return;
        }
        self.reset_all_acp();
        self.clear_all_background_terminals();
        if root_changed {
            self.workspace_root = extract_workspace_root(params);
            self.sensitive
                .set_workspace_root(self.workspace_root.clone());
            self.context.set_workspace_root(self.workspace_root.clone());
            self.lsp.clear();
            let ids = self.docs.ids();
            for id in ids {
                self.request_lsp_servers(id);
            }
        }
        self.refresh_mcp();
        self.refresh_embeddings_index();
        self.chat_on_settings_changed();
        self.update_status();
    }
}

pub(in crate::host) fn extract_workspace_root(params: &Value) -> Option<PathBuf> {
    if let Some(ws) = params.get("workspace") {
        if let Some(s) = ws.as_str().filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(s));
        }
        if let Some(s) = ws
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(PathBuf::from(s));
        }
    }
    // `winc/workspaceChanged` passes a `place(root)` object directly (`{ path, remote }`).
    if let Some(s) = params
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(s));
    }
    if let Some(folders) = params.get("folders").and_then(Value::as_array) {
        if let Some(first) = folders.first() {
            if let Some(s) = first.as_str().filter(|s| !s.is_empty()) {
                return Some(PathBuf::from(s));
            }
            if let Some(s) = first
                .get("path")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(PathBuf::from(s));
            }
        }
    }
    None
}

/// Extracts local extra workspace folders from Winc `folders` payloads (skipping remote folders).
pub(in crate::host) fn extract_workspace_folders(params: &Value) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    let Some(items) = params.get("folders").and_then(Value::as_array) else {
        return folders;
    };
    for item in items {
        if item.get("remote").is_some_and(|remote| !remote.is_null()) {
            continue;
        }
        let path = item
            .as_str()
            .or_else(|| item.get("path").and_then(Value::as_str))
            .map(str::trim)
            .filter(|path| !path.is_empty());
        if let Some(path) = path {
            let folder = PathBuf::from(path);
            if !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_workspace_root_and_extra_folders() {
        let init = json!({
            "workspace": { "path": "C:/work/root" },
            "folders": [
                { "path": "C:/work/extra", "remote": null },
                { "path": "/remote/path", "remote": { "host": "box", "path": "/remote/path" } },
                "C:/work/string-extra"
            ]
        });
        assert_eq!(
            extract_workspace_root(&init),
            Some(PathBuf::from("C:/work/root"))
        );
        assert_eq!(
            extract_workspace_folders(&init),
            vec![
                PathBuf::from("C:/work/extra"),
                PathBuf::from("C:/work/string-extra")
            ]
        );
        let changed = json!({ "path": "C:/work/new-root", "remote": null });
        assert_eq!(
            extract_workspace_root(&changed),
            Some(PathBuf::from("C:/work/new-root"))
        );
        assert!(extract_workspace_folders(&changed).is_empty());
        assert_eq!(
            extract_workspace_folders(&json!({
                "folders": [{ "path": "C:/work/extra" }, { "path": "C:/work/extra" }]
            })),
            vec![PathBuf::from("C:/work/extra")]
        );
    }
}
