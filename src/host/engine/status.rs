use super::*;

impl Engine {
    pub(in crate::host) fn on_status_clicked(&mut self, params: &Value) {
        let Some(id) = params.get("id").and_then(Value::as_str) else {
            return;
        };
        if id != STATUS_ID {
            return;
        }
        if let Some(err) = &self.last_error {
            if err.is_active(Instant::now()) {
                self.last_error = None;
                self.pending_trigger = None;
                self.update_status();
                return;
            }
        }
        self.toggle_paused();
    }

    pub(in crate::host) fn toggle_paused(&mut self) {
        self.paused = !self.paused;
        if !self.is_auto_enabled() {
            self.pending_trigger = None;
            self.cancel_in_flight();
            self.clear_ghost(true);
        }
        self.update_status();
    }

    pub(in crate::host) fn update_status(&mut self) {
        let (text, tooltip) = self.status_text();
        self.rpc.set_status(STATUS_ID, Some(&text), Some(&tooltip));
    }

    pub(in crate::host) fn status_text(&self) -> (String, String) {
        let now = Instant::now();
        let provider = self.config.provider;
        let model = self.config.effective_model().unwrap_or("");
        let base_tip = format!(
            "Winc Complete · {}/{} · ctx {} · req {} · local {} · tokens {}+{} · cache hit {}/{}",
            provider.as_str(),
            if model.is_empty() { "<unset>" } else { model },
            self.config.context_size.as_str(),
            self.stats.requests,
            self.stats.cache_served_local,
            self.stats.prompt_tokens,
            self.stats.completion_tokens,
            self.stats.cache_hit_tokens,
            self.stats.cache_hit_tokens + self.stats.cache_miss_tokens,
        );

        if !self.capabilities.ghost_supported {
            return (self.locale.upgrade_winc().to_owned(), base_tip);
        }
        if self.paused {
            return (self.locale.paused().to_owned(), base_tip);
        }
        if let Some(issue) = self.current_config_issue() {
            let label = match issue {
                ConfigIssue::MissingApiKey => self.locale.no_key(),
                ConfigIssue::MissingBaseUrl => self.locale.no_url(),
                ConfigIssue::MissingModel => self.locale.no_model(),
            };
            return (label.to_owned(), base_tip);
        }
        if let Some(err) = &self.last_error {
            if err.is_active(now) {
                return (
                    err.kind.label(self.locale).to_owned(),
                    format!("{base_tip}\n{}", err.detail),
                );
            }
        }
        let short = if model.is_empty() {
            provider.display_name().to_owned()
        } else {
            truncate_chars(model, 24)
        };
        (short, base_tip)
    }
}

pub(in crate::host) fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

