use super::*;

impl Engine {
    pub fn new(
        rpc: RpcSender,
        fim: FimClient,
        worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    ) -> Self {
        let mut engine = Self {
            rpc,
            worker_tx,
            fim,
            capabilities: Capabilities::default(),
            locale: UiLocale::En,
            workspace_root: None,
            workspace_folders: Vec::new(),
            docs: DocumentStore::default(),
            cursor: None,
            lsp: HashMap::new(),
            sensitive: SensitiveMatcher::new(),
            context: ContextEngine::new(),
            cache: CompletionCache::new(64),
            config: PluginConfig::default(),
            raw_settings: Value::Null,
            agents: std::sync::Arc::new(crate::agents::Agents::default()),
            panel_settings: SavedPanelSettings::load(),
            api_key_setting: Provider::DeepSeek.api_key_secret_key().map(str::to_owned),
            api_key: None,
            api_key_loaded: false,
            api_key_provider: None,
            api_key_recheck_at: None,
            missing_key_poll: None,
            active_ghost: None,
            just_accepted: None,
            pending_trigger: None,
            awaiting_selection_for: None,
            in_flight_seq: 0,
            in_flight: None,
            in_flight_task: None,
            paused: false,
            last_error: None,
            stats: SessionStats::default(),
            pending: HashMap::new(),
            next_rpc_id: 0,
            chat: crate::chat::ChatRuntime::default(),
            tabs: Vec::new(),
            tab_order: vec![1],
            active_tab_id: 1,
            next_tab_id: 2,
            background_dispatch: false,
            chat_client: crate::chat::llm::ChatClient::new().ok(),
            terminal_history: crate::chat::context_extras::TerminalHistory::default(),
            embeddings_index: None,
            embeddings_generation: 0,
            ghost_candidates: Vec::new(),
            ghost_candidate_index: 0,
            terminal_poll_at: None,
            mcp_poll_at: None,
            pictures: crate::chat::pictures::PictureManager::default(),
            exit: false,
        };
        if let Some(saved) = &engine.panel_settings {
            engine.chat.mcp_disabled = saved.mcp_disabled.clone().unwrap_or_default();
        }
        engine.chat.agent_catalog = engine.cached_agent_catalog();
        engine.restore_tabs_state();
        engine
    }

    pub fn should_exit(&self) -> bool {
        self.exit
    }

    pub fn cancel_in_flight(&mut self) {
        self.in_flight_seq = self.in_flight_seq.wrapping_add(1);
        self.in_flight = None;
        if let Some(handle) = self.in_flight_task.take() {
            handle.abort();
        }
    }

    pub fn next_wake_deadline(&self) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut consider = |t: Instant| {
            next = Some(next.map_or(t, |n| n.min(t)));
        };
        if let Some(p) = &self.pending_trigger {
            consider(p.deadline);
        }
        if let Some(err) = &self.last_error {
            if let Some(t) = err.retry_at {
                consider(t);
            }
        }
        if let Some((t, _)) = self.missing_key_poll {
            consider(t);
        }
        if let Some(t) = self.chat_next_wake_deadline() {
            consider(t);
        }
        if let Some(t) = self.terminal_poll_at {
            consider(t);
        }
        if let Some(t) = self.mcp_poll_at {
            consider(t);
        }
        next
    }

    pub(in crate::host) fn poll_winc_terminal(&mut self) {
        if self.chat.winc_terminal_id.is_none() {
            return;
        }
        if self.pending.values().any(|entry| {
            matches!(
                entry.request,
                PendingRpcRequest::TerminalList | PendingRpcRequest::TerminalOutput
            )
        }) {
            return;
        }
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::TerminalList,
            },
        );
        self.rpc.request(id, "winc/listTerminals", json!({}));
    }

    pub fn on_timer_tick(&mut self) {
        let now = Instant::now();
        self.sensitive.refresh();

        let retry_due = self
            .last_error
            .as_ref()
            .and_then(|e| e.retry_at)
            .is_some_and(|t| now >= t);
        if retry_due {
            self.last_error = None;
            self.update_status();
        }

        if let Some((next, remaining)) = self.missing_key_poll {
            if now >= next {
                if !self.has_pending_secret_query() && self.api_key_setting.is_some() {
                    self.request_api_key(false, None);
                }
                if remaining <= 1 {
                    self.missing_key_poll = None;
                } else {
                    self.missing_key_poll = Some((now + API_KEY_POLL_INTERVAL, remaining - 1));
                }
            }
        }

        let trigger_due = self
            .pending_trigger
            .as_ref()
            .is_some_and(|p| p.deadline <= now);
        if trigger_due {
            self.fire_pending_trigger();
        }

        self.evict_stale_pending_rpc();
        self.chat_on_timer_tick();
        if self
            .terminal_poll_at
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.terminal_poll_at = None;
            self.poll_winc_terminal();
        }
        if self
            .mcp_poll_at
            .is_some_and(|deadline| deadline <= Instant::now())
        {
            self.mcp_poll_at = None;
            self.poll_mcp_changes();
        }
    }
}
