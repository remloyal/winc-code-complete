use super::*;

impl Engine {
    pub(super) fn apply_profile_input(&mut self, id: &str, value: &str) -> bool {
        if let Some(rest) = id.strip_prefix("prof:") {
            let mut parts = rest.splitn(2, ':');
            let Some(index) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(profile) = self.chat.settings_draft.profiles.get_mut(index) else {
                return true;
            };
            match field {
                "name" => profile.name = value.to_owned(),
                "base_url" => profile.base_url = value.to_owned(),
                _ => {}
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("model:") {
            let mut parts = rest.splitn(3, ':');
            let (Some(p_index), Some(m_index)) = (
                parts.next().and_then(|s| s.parse::<usize>().ok()),
                parts.next().and_then(|s| s.parse::<usize>().ok()),
            ) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(profile) = self.chat.settings_draft.profiles.get_mut(p_index) else {
                return true;
            };
            if let Some(model) = profile.models.get_mut(m_index) {
                match field {
                    "id" => {
                        let old = model.id.trim().to_owned();
                        let new_id = value.trim().to_owned();
                        model.id = new_id.clone();
                        if profile.chat_model.trim() == old {
                            profile.chat_model = new_id.clone();
                        }
                        if profile.completion_model.trim() == old {
                            profile.completion_model = new_id.clone();
                        }
                        if model.display_name.trim().is_empty() || model.display_name.trim() == old
                        {
                            model.display_name = new_id;
                        }
                    }
                    "name" => model.display_name = value.to_owned(),
                    "ctx" => model.context_window = value.trim().parse().unwrap_or(0),
                    "max" => model.max_output_tokens = value.trim().parse().unwrap_or(0),
                    "params" => {
                        model.supported_parameters =
                            crate::chat::panel_settings::parse_tag_list(value)
                    }
                    field => {
                        if let Some(level_index) = field.strip_prefix("api:") {
                            if let Ok(level_index) = level_index.parse::<usize>() {
                                if let Some(level) = model.reasoning_levels.get_mut(level_index) {
                                    level.api_value = value.trim().to_owned();
                                }
                            }
                        }
                    }
                }
            }
            return true;
        }
        false
    }

    pub(super) fn handle_profile_change(&mut self, id: &str, value: &Value, index: Option<usize>) -> bool {
        if let Some(rest) = id.strip_prefix("prof:") {
            let mut parts = rest.splitn(2, ':');
            let Some(p_index) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(profile) = self.chat.settings_draft.profiles.get_mut(p_index) else {
                return true;
            };
            match field {
                "provider" => {
                    if let Some(v) = index.and_then(|i| PROVIDER_VALUES.get(i).copied()) {
                        profile.provider = v.to_owned();
                    }
                }
                "chat" => {
                    if let Some(model) = index.and_then(|i| profile.models.get(i)) {
                        profile.chat_model = model.id.clone();
                    }
                }
                "completion" => {
                    profile.completion_model = if index == Some(0) {
                        String::new()
                    } else {
                        index
                            .and_then(|i| profile.models.get(i - 1))
                            .map(|model| model.id.clone())
                            .unwrap_or_default()
                    };
                }
                _ => {}
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("model:") {
            let mut parts = rest.splitn(3, ':');
            let (Some(p_index), Some(m_index)) = (
                parts.next().and_then(|s| s.parse::<usize>().ok()),
                parts.next().and_then(|s| s.parse::<usize>().ok()),
            ) else {
                return true;
            };
            let field = parts.next().unwrap_or("");
            let Some(model) = self
                .chat
                .settings_draft
                .profiles
                .get_mut(p_index)
                .and_then(|profile| profile.models.get_mut(m_index))
            else {
                return true;
            };
            if let Some(level_index) = field.strip_prefix("level:") {
                let Ok(level_index) = level_index.parse::<usize>() else {
                    return true;
                };
                let options =
                    crate::chat::panel_settings::reasoning_tier_options(&model.reasoning_levels);
                if let Some(tier) = index.and_then(|index| options.get(index)).cloned() {
                    if let Some(level) = model.reasoning_levels.get_mut(level_index) {
                        let old = level.tier.clone();
                        level.tier = tier.clone();
                        if level.api_value.trim().is_empty()
                            || level.api_value.eq_ignore_ascii_case(&old)
                        {
                            level.api_value = tier;
                        }
                    }
                }
                return true;
            }
            match field {
                "image" => model.input_image = value.as_bool().unwrap_or(false),
                "text" => model.input_text = value.as_bool().unwrap_or(false),
                "reasoning_on" => {
                    let enabled = value.as_bool().unwrap_or(false);
                    model.reasoning = enabled;
                    if enabled && model.reasoning_levels.is_empty() {
                        model.reasoning_levels =
                            crate::chat::panel_settings::default_reasoning_levels();
                    }
                }
                _ => {}
            }
            return true;
        }
        false
    }

    pub(super) fn profile_add(&mut self) {
        if !self.chat.settings_mode {
            return;
        }
        let mut max_id = 0u32;
        for profile in &self.chat.settings_draft.profiles {
            if let Some(rest) = profile.id.strip_prefix('p') {
                if let Ok(n) = rest.parse::<u32>() {
                    max_id = max_id.max(n);
                }
            }
        }
        let id = format!("p{}", max_id + 1);
        let number = self.chat.settings_draft.profiles.len() + 1;
        let name = match self.locale {
            UiLocale::En => format!("Provider {number}"),
            UiLocale::Zh => format!("模型服务 {number}"),
        };
        self.chat.model_picker = None;
        self.chat.pending_models_profile = None;
        self.chat
            .settings_draft
            .profiles
            .push(crate::chat::panel_settings::ProviderProfile {
                id,
                name,
                provider: "custom".to_owned(),
                base_url: String::new(),
                chat_model: String::new(),
                completion_model: String::new(),
                models: vec![crate::chat::panel_settings::ModelProfile {
                    id: String::new(),
                    display_name: String::new(),
                    context_window: 0,
                    max_output_tokens: 0,
                    input_text: true,
                    input_image: false,
                    reasoning: false,
                    reasoning_levels: Vec::new(),
                    reasoning_selected: None,
                    supported_parameters: Vec::new(),
                }],
            });
        self.chat.connection_test = None;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    pub(super) fn profile_delete(&mut self, index: usize) {
        if !self.chat.settings_mode || self.chat.settings_draft.profiles.len() <= 1 {
            return;
        }
        if index >= self.chat.settings_draft.profiles.len() {
            return;
        }
        let removed = self.chat.settings_draft.profiles.remove(index);
        if self.chat.settings_draft.active_profile == removed.id {
            if let Some(first) = self.chat.settings_draft.profiles.first() {
                self.chat.settings_draft.active_profile = first.id.clone();
            }
        }
        self.chat.model_picker = None;
        self.chat.pending_models_profile = None;
        self.chat.connection_test = None;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    pub(super) fn profile_activate(&mut self, index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        if let Some(profile) = self.chat.settings_draft.profiles.get(index) {
            self.chat.settings_draft.active_profile = profile.id.clone();
            self.chat.model_picker = None;
            self.chat.pending_models_profile = None;
            self.chat.connection_test = None;
            self.render_chat_full();
        }
    }

    pub(super) fn refresh_model_picker_list(&mut self) {
        if !self.chat.open {
            return;
        }
        let Some(picker) = self.chat.model_picker.as_ref() else {
            return;
        };
        let list = page::model_picker_list_node(picker, self.locale);
        let select_all = page::model_picker_select_all_button(picker, self.locale);
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": page::MODEL_PICKER_LIST_ID,
                "node": list
            }),
        );
        self.rpc.notify(
            "winc/update",
            json!({
                "page": page::PAGE_ID,
                "id": "model_picker_select_all",
                "node": select_all
            }),
        );
    }

    pub(super) fn model_picker_toggle_all(&mut self) {
        let Some(picker) = self.chat.model_picker.as_mut() else {
            return;
        };
        if picker.all_selected() {
            picker.selected.clear();
        } else {
            picker
                .selected
                .extend(picker.available.iter().map(|model| model.id.clone()));
        }
        self.refresh_model_picker_list();
    }

    pub(super) fn apply_profile_model_picker(&mut self) {
        let Some(picker) = self.chat.model_picker.clone() else {
            return;
        };
        if picker.selected.is_empty() {
            return;
        }
        let Some(profile_index) = self
            .chat
            .settings_draft
            .profiles
            .iter()
            .position(|profile| profile.id == picker.profile_id)
        else {
            self.chat.model_picker = None;
            self.render_chat_full();
            return;
        };
        let profile = &mut self.chat.settings_draft.profiles[profile_index];
        let old_models = std::mem::take(&mut profile.models);
        let picked: Vec<crate::chat::llm::ModelInfo> = picker
            .available
            .iter()
            .filter(|model| picker.selected.contains(model.id.as_str()))
            .cloned()
            .collect();
        let new_models = crate::chat::panel_settings::merge_picked_models(&old_models, &picked);
        let count = new_models.len();
        profile.models = new_models;
        if !profile
            .models
            .iter()
            .any(|model| model.id.trim() == profile.chat_model.trim())
        {
            profile.chat_model = profile
                .models
                .first()
                .map(|model| model.id.clone())
                .unwrap_or_default();
        }
        if !profile.completion_model.trim().is_empty()
            && !profile
                .models
                .iter()
                .any(|model| model.id.trim() == profile.completion_model.trim())
        {
            profile.completion_model.clear();
        }
        self.chat.model_picker = None;
        self.chat.connection_test = None;
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Updated model list: {count} model(s)."),
            UiLocale::Zh => format!("已更新模型列表（{count} 个模型）。"),
        });
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    pub(super) fn profile_model_add(&mut self, index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        if let Some(profile) = self.chat.settings_draft.profiles.get_mut(index) {
            profile
                .models
                .push(crate::chat::panel_settings::ModelProfile {
                    id: String::new(),
                    display_name: String::new(),
                    context_window: 0,
                    max_output_tokens: 0,
                    input_text: true,
                    input_image: false,
                    reasoning: false,
                    reasoning_levels: Vec::new(),
                    reasoning_selected: None,
                    supported_parameters: Vec::new(),
                });
            self.render_chat_full();
            self.sync_settings_inputs();
        }
    }

    pub(super) fn profile_model_delete(&mut self, profile_index: usize, model_index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(profile) = self.chat.settings_draft.profiles.get_mut(profile_index) else {
            return;
        };
        if model_index >= profile.models.len() {
            return;
        }
        let removed = profile.models.remove(model_index);
        if !removed.id.is_empty() && profile.chat_model.trim() == removed.id.trim() {
            profile.chat_model = profile
                .models
                .first()
                .map(|model| model.id.clone())
                .unwrap_or_default();
        }
        if !removed.id.is_empty() && profile.completion_model.trim() == removed.id.trim() {
            profile.completion_model.clear();
        }
        self.chat.connection_test = None;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    pub(super) fn reasoning_level_add(&mut self, profile_index: usize, model_index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(model) = self
            .chat
            .settings_draft
            .profiles
            .get_mut(profile_index)
            .and_then(|profile| profile.models.get_mut(model_index))
        else {
            return;
        };
        let preferred = ["low", "medium", "high", "max", "minimal", "xhigh", "off"];
        let tier = preferred
            .iter()
            .chain(crate::chat::panel_settings::REASONING_TIERS.iter())
            .find(|tier| {
                !model
                    .reasoning_levels
                    .iter()
                    .any(|level| level.tier.eq_ignore_ascii_case(tier))
            })
            .copied()
            .unwrap_or("medium")
            .to_owned();
        model
            .reasoning_levels
            .push(crate::chat::panel_settings::ReasoningLevel::from_tier(tier));
        model.reasoning = true;
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    pub(super) fn reasoning_level_delete(
        &mut self,
        profile_index: usize,
        model_index: usize,
        level_index: usize,
    ) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(model) = self
            .chat
            .settings_draft
            .profiles
            .get_mut(profile_index)
            .and_then(|profile| profile.models.get_mut(model_index))
        else {
            return;
        };
        if level_index >= model.reasoning_levels.len() {
            return;
        }
        model.reasoning_levels.remove(level_index);
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    pub(super) fn start_fetch_profile_models(&mut self, index: usize) {
        if !self.chat.settings_mode {
            return;
        }
        let Some(profile) = self.chat.settings_draft.profiles.get(index).cloned() else {
            return;
        };
        let mut effective = self.config.clone();
        self.chat.settings_draft.apply_to(&mut effective);
        crate::chat::panel_settings::apply_profile_to_config(&profile, &mut effective);
        let cfg = ChatModelConfig::resolve(&effective);
        if cfg.base_url.trim().is_empty() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Set the provider Base URL before fetching models.".to_owned(),
                UiLocale::Zh => "请先填写该服务的 Base URL 再获取模型。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        let name = if profile.name.trim().is_empty() {
            profile.provider.clone()
        } else {
            profile.name.clone()
        };
        let profile_id = profile.id.clone();
        self.chat.model_picker = None;
        self.chat.pending_models_profile = Some(profile_id.clone());
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Fetching models from {name}…"),
            UiLocale::Zh => format!("正在从 {name} 获取可用模型…"),
        });
        self.render_chat_full();
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatProfileModelsGetSecret {
                            profile_id,
                            cfg: effective,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_profile_models(profile_id, effective, None),
        }
    }

    pub(super) fn spawn_profile_models(&mut self, profile_id: String, cfg: PluginConfig, key: Option<String>) {
        let tx = self.worker_tx.clone();
        tokio::spawn(async move {
            let result = crate::chat::llm::list_models(&cfg, key.as_deref()).await;
            let _ = tx.send(WorkerEvent::ProfileModels { profile_id, result });
        });
    }

    pub(in crate::host) fn chat_profile_models_event(
        &mut self,
        profile_id: String,
        result: Result<Vec<crate::chat::llm::ModelInfo>, String>,
    ) {
        if !self.chat.settings_mode || !self.chat.open {
            return;
        }
        if self.chat.pending_models_profile.as_deref() != Some(profile_id.as_str()) {
            return;
        }
        self.chat.pending_models_profile = None;
        let Some(index) = self
            .chat
            .settings_draft
            .profiles
            .iter()
            .position(|profile| profile.id == profile_id)
        else {
            return;
        };
        match result {
            Ok(models) => {
                let mut available: Vec<crate::chat::llm::ModelInfo> = Vec::new();
                for mut model in models {
                    let id = model.id.trim().to_owned();
                    if id.is_empty()
                        || available
                            .iter()
                            .any(|entry: &crate::chat::llm::ModelInfo| entry.id == id)
                    {
                        continue;
                    }
                    model.id = id;
                    if model.display_name.trim().is_empty() {
                        model.display_name = model.id.clone();
                    }
                    available.push(model);
                }
                if available.is_empty() {
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => "Could not fetch models: empty model list".to_owned(),
                        UiLocale::Zh => "获取模型失败：模型列表为空".to_owned(),
                    });
                } else {
                    let profile = &self.chat.settings_draft.profiles[index];
                    let selected: std::collections::HashSet<String> = profile
                        .models
                        .iter()
                        .filter_map(|model| {
                            let id = model.id.trim();
                            (!id.is_empty() && available.iter().any(|entry| entry.id == id))
                                .then(|| id.to_owned())
                        })
                        .collect();
                    let provider_name = if profile.name.trim().is_empty() {
                        profile.provider.clone()
                    } else {
                        profile.name.trim().to_owned()
                    };
                    let total = available.len();
                    self.chat.model_picker = Some(crate::chat::ModelPickerState {
                        profile_id,
                        provider_name,
                        available,
                        selected,
                        query: String::new(),
                    });
                    self.chat.session.notice = Some(match self.locale {
                        UiLocale::En => {
                            format!("Found {total} available model(s) — choose models to include.")
                        }
                        UiLocale::Zh => {
                            format!("获取到 {total} 个可用模型——请勾选要加入列表的模型。")
                        }
                    });
                }
            }
            Err(err) => {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Could not fetch models: {err}"),
                    UiLocale::Zh => format!("获取模型失败：{err}"),
                });
            }
        }
        self.render_chat_full();
    }
}
