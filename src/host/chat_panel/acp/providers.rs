use super::*;

impl Engine {
    fn acp_spawn_providers_list(&mut self, purpose: crate::acp::ProviderListPurpose) -> bool {
        let Some((conn, supported)) = self
            .chat
            .acp
            .as_ref()
            .map(|rt| (rt.conn.clone(), rt.capabilities.providers))
        else {
            if purpose != crate::acp::ProviderListPurpose::RefreshCache {
                self.acp_ext_notice(
                    "Start an ACP session first to manage providers.",
                    "请先启动 ACP 会话，再管理 Provider。",
                );
            }
            return false;
        };
        if !supported {
            if purpose != crate::acp::ProviderListPurpose::RefreshCache {
                self.acp_ext_notice(
                    "This ACP agent does not support provider management.",
                    "当前 ACP Agent 不支持 Provider 管理。",
                );
            }
            return false;
        }
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let result =
                conn.request_timeout("providers/list", json!({}), ACP_EXTENDED_TIMEOUT);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: crate::acp::AcpEvent::ProvidersListed { purpose, result },
            });
        });
        true
    }

    fn acp_refresh_providers_cache(&mut self) {
        let _ = self.acp_spawn_providers_list(crate::acp::ProviderListPurpose::RefreshCache);
    }

    fn acp_cached_providers(&self) -> Vec<crate::acp::ProviderInfo> {
        self.chat
            .acp_providers_json
            .as_ref()
            .map(crate::acp::providers)
            .unwrap_or_default()
    }

    pub(super) fn start_acp_configure_provider(&mut self) {
        if self.chat.acp.is_none() {
            self.acp_ext_notice(
                "Start an ACP session first to configure providers.",
                "请先启动 ACP 会话，再配置 Provider。",
            );
            return;
        }
        if let Some(value) = self.chat.acp_providers_json.clone() {
            self.acp_open_provider_picker(&value, false);
            return;
        }
        self.chat.acp_menu_state = Some(json!({
            "flow": "provider_configure",
            "step": "fetching"
        }));
        self.chat.session.notice =
            Some(self.acp_ext_text("Loading ACP providers…", "正在加载 ACP Provider…"));
        self.acp_ext_render();
        if !self.acp_spawn_providers_list(crate::acp::ProviderListPurpose::Configure) {
            self.chat.acp_menu_state = None;
            self.acp_ext_render();
        }
    }

    pub(super) fn start_acp_disable_provider(&mut self) {
        if self.chat.acp.is_none() {
            self.acp_ext_notice(
                "Start an ACP session first to manage providers.",
                "请先启动 ACP 会话，再管理 Provider。",
            );
            return;
        }
        if let Some(value) = self.chat.acp_providers_json.clone() {
            self.acp_open_provider_picker(&value, true);
            return;
        }
        self.chat.acp_menu_state = Some(json!({
            "flow": "provider_disable",
            "step": "fetching"
        }));
        self.chat.session.notice =
            Some(self.acp_ext_text("Loading ACP providers…", "正在加载 ACP Provider…"));
        self.acp_ext_render();
        if !self.acp_spawn_providers_list(crate::acp::ProviderListPurpose::Disable) {
            self.chat.acp_menu_state = None;
            self.acp_ext_render();
        }
    }

    fn acp_provider_picker_state(&self, provider: &crate::acp::ProviderInfo) -> String {
        match (provider.is_enabled(), provider.required) {
            (true, true) => self.acp_ext_text("enabled · required", "已启用 · 必需"),
            (true, false) => self.acp_ext_text("enabled · optional", "已启用 · 可选"),
            (false, true) => self.acp_ext_text("disabled · required", "已禁用 · 必需"),
            (false, false) => self.acp_ext_text("disabled · optional", "已禁用 · 可选"),
        }
    }

    fn acp_open_provider_picker(&mut self, value: &Value, disable: bool) {
        let providers = crate::acp::providers(value);
        let eligible: Vec<&crate::acp::ProviderInfo> = providers
            .iter()
            .filter(|provider| !disable || (provider.is_enabled() && !provider.required))
            .collect();
        if eligible.is_empty() {
            self.chat.acp_menu_state = None;
            self.acp_ext_notice(
                if disable {
                    "No enabled non-required ACP providers to disable."
                } else {
                    "No ACP providers are available to configure."
                },
                if disable {
                    "没有可禁用的已启用非必需 ACP Provider。"
                } else {
                    "没有可配置的 ACP Provider。"
                },
            );
            return;
        }
        let protocol_detail = self.acp_ext_text("Protocols", "协议");
        let no_protocols = self.acp_ext_text("No protocols advertised", "未声明协议");
        let items: Vec<Value> = eligible
            .iter()
            .map(|provider| {
                let state = self.acp_provider_picker_state(provider);
                let detail = if provider.supported.is_empty() {
                    no_protocols.clone()
                } else {
                    format!("{protocol_detail}: {}", provider.supported.join(", "))
                };
                json!({
                    "label": format!("{} · {state}", provider.provider_id),
                    "detail": detail
                })
            })
            .collect();
        let (purpose, flow) = if disable {
            ("acp_provider_disable_select", "provider_disable")
        } else {
            ("acp_provider_select", "provider_configure")
        };
        self.chat.acp_menu_state = Some(json!({
            "flow": flow,
            "step": "pick_provider"
        }));
        if disable {
            self.acp_open_menu_pick(
                purpose,
                ("Disable ACP provider", "禁用 ACP Provider"),
                (
                    "Choose an ACP provider to disable…",
                    "选择要禁用的 ACP Provider…",
                ),
                items,
                0,
            );
        } else {
            self.acp_open_menu_pick(
                purpose,
                ("Configure ACP provider", "配置 ACP Provider"),
                ("Choose an ACP provider…", "选择 ACP Provider…"),
                items,
                0,
            );
        }
    }

    fn acp_open_menu_pick(
        &mut self,
        purpose: &str,
        title: (&str, &str),
        placeholder: (&str, &str),
        items: Vec<Value>,
        selected: usize,
    ) {
        let title = self.acp_ext_text(title.0, title.1);
        let placeholder = self.acp_ext_text(placeholder.0, placeholder.1);
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AcpMenuPick {
                    purpose: purpose.to_owned(),
                },
            },
        );
        self.rpc.request(
            id,
            "winc/showPick",
            json!({
                "title": title,
                "items": items,
                "placeholder": placeholder,
                "selected": selected
            }),
        );
    }

    fn acp_open_menu_input(
        &mut self,
        purpose: &str,
        title_en: &str,
        title_zh: &str,
        value: &str,
    ) {
        let title = self.acp_ext_text(title_en, title_zh);
        let id = self.alloc_id();
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::AcpMenuInput {
                    purpose: purpose.to_owned(),
                },
            },
        );
        self.rpc
            .request(id, "winc/showInput", json!({ "title": title, "value": value }));
    }

    pub(super) fn acp_providers_listed(
        &mut self,
        purpose: crate::acp::ProviderListPurpose,
        result: Result<Value, crate::acp::AcpError>,
    ) {
        use crate::acp::ProviderListPurpose;
        match purpose {
            ProviderListPurpose::RefreshCache => match result {
                Ok(value) => {
                    self.chat.acp_providers_json = Some(value);
                    log_debug!("acp providers cache refreshed");
                }
                Err(err) => log_debug!(
                    "acp providers cache refresh failed ({}): {}",
                    err.code,
                    err.message
                ),
            },
            ProviderListPurpose::Configure | ProviderListPurpose::Disable => {
                let disable = purpose == ProviderListPurpose::Disable;
                let expected_flow = if disable {
                    "provider_disable"
                } else {
                    "provider_configure"
                };
                let flow_matches = self
                    .chat
                    .acp_menu_state
                    .as_ref()
                    .and_then(|state| state.get("flow"))
                    .and_then(Value::as_str)
                    == Some(expected_flow);
                match result {
                    Ok(value) => {
                        self.chat.acp_providers_json = Some(value.clone());
                        if flow_matches {
                            self.acp_open_provider_picker(&value, disable);
                        }
                    }
                    Err(err) => {
                        if flow_matches {
                            self.chat.acp_menu_state = None;
                            self.acp_ext_notice_error("providers/list", &err);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn acp_provider_changed(
        &mut self,
        action: crate::acp::ProviderChange,
        provider_id: String,
        result: Result<Value, crate::acp::AcpError>,
    ) {
        self.chat.acp_menu_state = None;
        match result {
            Ok(_) => {
                let message = match (action, self.locale) {
                    (crate::acp::ProviderChange::Set, UiLocale::En) => {
                        format!("Configured ACP provider {provider_id}.")
                    }
                    (crate::acp::ProviderChange::Set, UiLocale::Zh) => {
                        format!("已配置 ACP Provider {provider_id}。")
                    }
                    (crate::acp::ProviderChange::Disable, UiLocale::En) => {
                        format!("Disabled ACP provider {provider_id}.")
                    }
                    (crate::acp::ProviderChange::Disable, UiLocale::Zh) => {
                        format!("已禁用 ACP Provider {provider_id}。")
                    }
                };
                self.chat.session.notice = Some(message);
                self.acp_refresh_providers_cache();
                self.acp_ext_render();
            }
            Err(err) => {
                let action_label = match action {
                    crate::acp::ProviderChange::Set => "configure provider",
                    crate::acp::ProviderChange::Disable => "disable provider",
                };
                self.acp_ext_notice_error(action_label, &err);
            }
        }
    }

    fn acp_start_provider_mutation(
        &mut self,
        action: crate::acp::ProviderChange,
        provider_id: String,
        params: Value,
    ) {
        let Some(conn) = self.chat.acp.as_ref().map(|rt| rt.conn.clone()) else {
            self.chat.acp_menu_state = None;
            self.acp_ext_notice("No ACP agent is connected.", "尚未连接 ACP Agent。");
            return;
        };
        self.chat.acp_menu_state = Some(json!({
            "flow": "provider_mutation",
            "step": "submit",
            "provider_id": provider_id
        }));
        let notice = match action {
            crate::acp::ProviderChange::Set => {
                self.acp_ext_text("Configuring ACP provider…", "正在配置 ACP Provider…")
            }
            crate::acp::ProviderChange::Disable => {
                self.acp_ext_text("Disabling ACP provider…", "正在禁用 ACP Provider…")
            }
        };
        self.chat.session.notice = Some(notice);
        self.acp_ext_render();
        let method = match action {
            crate::acp::ProviderChange::Set => "providers/set",
            crate::acp::ProviderChange::Disable => "providers/disable",
        };
        let worker_tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        std::thread::spawn(move || {
            let result = conn.request_timeout(method, params, ACP_EXTENDED_TIMEOUT);
            let _ = worker_tx.send(WorkerEvent::Acp {
                tab_id,
                event: crate::acp::AcpEvent::ProviderChanged {
                    action,
                    provider_id,
                    result,
                },
            });
        });
    }

    fn acp_provider_selected(&mut self, msg: &Value) {
        let Some(index) = acp_pick_index(msg) else {
            self.chat.acp_menu_state = None;
            return;
        };
        let providers = self.acp_cached_providers();
        let Some(provider) = providers.get(index).cloned() else {
            self.chat.acp_menu_state = None;
            self.acp_ext_notice(
                "The selected ACP provider is no longer available.",
                "所选 ACP Provider 已不可用。",
            );
            return;
        };
        if provider.supported.is_empty() {
            self.chat.acp_menu_state = None;
            self.acp_ext_notice(
                "The ACP provider does not advertise any protocols.",
                "该 ACP Provider 未声明可用协议。",
            );
            return;
        }
        let current_api = provider
            .current
            .as_ref()
            .and_then(|current| current.api_type.clone())
            .unwrap_or_default();
        let current_base = provider
            .current
            .as_ref()
            .and_then(|current| current.base_url.clone())
            .unwrap_or_default();
        let current_headers = provider
            .current
            .as_ref()
            .map(|current| acp_headers_json(&current.headers))
            .unwrap_or(Value::Null);
        let selected = provider
            .supported
            .iter()
            .position(|api_type| api_type == &current_api)
            .unwrap_or(0);
        let supported = provider.supported.clone();
        self.chat.acp_menu_state = Some(json!({
            "flow": "provider_configure",
            "step": "pick_protocol",
            "provider_id": provider.provider_id,
            "supported": supported,
            "current_api_type": current_api,
            "current_base_url": current_base,
            "current_headers": current_headers
        }));
        let detail = self.acp_ext_text("Protocol", "协议");
        let items: Vec<Value> = supported
            .iter()
            .map(|api_type| json!({ "label": api_type, "detail": detail }))
            .collect();
        self.acp_open_menu_pick(
            "acp_provider_protocol",
            ("Choose provider protocol", "选择 Provider 协议"),
            ("Choose an API protocol…", "选择 API 协议…"),
            items,
            selected,
        );
    }

    fn acp_provider_disable_selected(&mut self, msg: &Value) {
        let Some(index) = acp_pick_index(msg) else {
            self.chat.acp_menu_state = None;
            return;
        };
        let providers = self.acp_cached_providers();
        let eligible: Vec<&crate::acp::ProviderInfo> = providers
            .iter()
            .filter(|provider| provider.is_enabled() && !provider.required)
            .collect();
        let Some(provider) = eligible.get(index) else {
            self.chat.acp_menu_state = None;
            self.acp_ext_notice(
                "The selected ACP provider is no longer available.",
                "所选 ACP Provider 已不可用。",
            );
            return;
        };
        let provider_id = provider.provider_id.clone();
        let params = json!({ "providerId": provider_id });
        self.acp_start_provider_mutation(
            crate::acp::ProviderChange::Disable,
            provider_id,
            params,
        );
    }

    fn acp_provider_protocol_selected(&mut self, msg: &Value) {
        let Some(index) = acp_pick_index(msg) else {
            self.chat.acp_menu_state = None;
            return;
        };
        let Some(state) = self.chat.acp_menu_state.clone() else {
            return;
        };
        let provider_id = state
            .get("provider_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let supported: Vec<String> = state
            .get("supported")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let Some(api_type) = supported.get(index).cloned() else {
            self.chat.acp_menu_state = None;
            return;
        };
        let base_url = state
            .get("current_base_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let current_headers = state
            .get("current_headers")
            .cloned()
            .unwrap_or(Value::Null);
        self.chat.acp_menu_state = Some(json!({
            "flow": "provider_configure",
            "step": "base_url",
            "provider_id": provider_id,
            "api_type": api_type,
            "current_base_url": base_url,
            "current_headers": current_headers
        }));
        self.acp_open_menu_input(
            "acp_provider_base_url",
            "ACP provider base URL",
            "ACP Provider Base URL",
            &base_url,
        );
    }

    fn acp_provider_base_url_entered(&mut self, msg: &Value) {
        let Some(state) = self.chat.acp_menu_state.clone() else {
            return;
        };
        if state.get("flow").and_then(Value::as_str) != Some("provider_configure") {
            return;
        }
        let Some(base_url) = acp_input_value(msg).map(|text| text.trim().to_owned()) else {
            self.chat.acp_menu_state = None;
            return;
        };
        if base_url.is_empty() {
            self.chat.acp_menu_state = None;
            self.acp_ext_notice(
                "ACP provider base URL is required.",
                "ACP Provider Base URL 不能为空。",
            );
            return;
        }
        let provider_id = state
            .get("provider_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let api_type = state
            .get("api_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let current_headers = state
            .get("current_headers")
            .cloned()
            .unwrap_or(Value::Null);
        let headers_prefill = match &current_headers {
            Value::Object(map) if !map.is_empty() => {
                serde_json::to_string(&current_headers).unwrap_or_default()
            }
            _ => String::new(),
        };
        self.chat.acp_menu_state = Some(json!({
            "flow": "provider_configure",
            "step": "headers",
            "provider_id": provider_id,
            "api_type": api_type,
            "base_url": base_url,
            "current_headers": current_headers
        }));
        self.acp_open_menu_input(
            "acp_provider_headers",
            "Provider headers JSON (optional)",
            "Provider 请求头 JSON（可选）",
            &headers_prefill,
        );
    }

    fn acp_provider_headers_entered(&mut self, msg: &Value) {
        let Some(state) = self.chat.acp_menu_state.clone() else {
            return;
        };
        if state.get("flow").and_then(Value::as_str) != Some("provider_configure") {
            return;
        }
        let Some(text) = acp_input_value(msg) else {
            self.chat.acp_menu_state = None;
            return;
        };
        let trimmed = text.trim();
        let headers = if trimmed.is_empty() {
            None
        } else {
            let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                self.chat.acp_menu_state = None;
                self.acp_ext_notice(
                    "Headers must be a JSON object with string values.",
                    "请求头必须是字符串值的 JSON 对象。",
                );
                return;
            };
            let Some(map) = value.as_object() else {
                self.chat.acp_menu_state = None;
                self.acp_ext_notice(
                    "Headers must be a JSON object with string values.",
                    "请求头必须是字符串值的 JSON 对象。",
                );
                return;
            };
            if !map.values().all(Value::is_string) {
                self.chat.acp_menu_state = None;
                self.acp_ext_notice(
                    "Headers must be a JSON object with string values.",
                    "请求头必须是字符串值的 JSON 对象。",
                );
                return;
            }
            Some(Value::Object(map.clone()))
        };
        let provider_id = state
            .get("provider_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let api_type = state
            .get("api_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let base_url = state
            .get("base_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let mut params = json!({
            "providerId": provider_id,
            "apiType": api_type,
            "baseUrl": base_url
        });
        if let Some(headers) = headers {
            params["headers"] = headers;
        }
        self.acp_start_provider_mutation(
            crate::acp::ProviderChange::Set,
            provider_id,
            params,
        );
    }

    /// Handles the `winc/showPick` reply for an ACP menu action.
    pub(in crate::host) fn acp_menu_pick_response(&mut self, purpose: &str, msg: &Value) {
        match purpose {
            "acp_provider_select" => self.acp_provider_selected(msg),
            "acp_provider_protocol" => self.acp_provider_protocol_selected(msg),
            "acp_provider_disable_select" => self.acp_provider_disable_selected(msg),
            _ => {}
        }
        self.acp_ext_render();
    }

    /// Handles the `winc/showInput` reply for an ACP menu action.
    pub(in crate::host) fn acp_menu_input_response(&mut self, purpose: &str, msg: &Value) {
        match purpose {
            "acp_provider_base_url" => self.acp_provider_base_url_entered(msg),
            "acp_provider_headers" => self.acp_provider_headers_entered(msg),
            _ => {}
        }
        self.acp_ext_render();
    }
}
