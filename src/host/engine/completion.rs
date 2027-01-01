use super::*;

impl Engine {
    pub(in crate::host) fn is_auto_enabled(&self) -> bool {
        !self.paused
    }

    pub(in crate::host) fn is_auto_backed_off(&self) -> bool {
        self.last_error
            .as_ref()
            .is_some_and(|e| e.is_active(Instant::now()))
    }

    pub(in crate::host) fn classify_trigger_pacing(
        &self,
        document: u64,
        position: Position,
        inserted: &str,
    ) -> TriggerPacing {
        if is_fast_trigger(inserted) {
            return TriggerPacing::Fast;
        }
        if self.has_attached_lsp(document)
            && self
                .docs
                .get(document)
                .is_some_and(|doc| is_lsp_yield_trigger(doc, position, inserted))
        {
            return TriggerPacing::SuppressForLsp;
        }
        TriggerPacing::Normal
    }

    pub(in crate::host) fn schedule_trigger(
        &mut self,
        document: u64,
        revision: u64,
        position: Position,
        manual: bool,
        pacing: TriggerPacing,
    ) {
        if !self.capabilities.ghost_supported {
            return;
        }
        if !manual && !self.is_auto_enabled() {
            return;
        }
        if self.is_doc_sensitive(document) {
            self.pending_trigger = None;
            if manual {
                self.rpc.show_notice(self.locale.notice_protected_file());
            }
            self.update_status();
            return;
        }
        if !manual && self.is_auto_backed_off() {
            return;
        }
        let Some(doc) = self.docs.get(document) else {
            return;
        };
        if doc.read_only || doc.desynced {
            return;
        }
        if !manual && self.config.is_language_disabled(&doc.language) {
            return;
        }
        if !manual && pacing == TriggerPacing::SuppressForLsp {
            self.pending_trigger = None;
            log_debug!(
                "auto-trigger suppressed (lsp): doc={} rev={} pos={}:{}",
                document,
                revision,
                position.line,
                position.column,
            );
            self.prefetch_lsp_context(document, revision, position);
            return;
        }

        let delay_ms = if manual {
            0
        } else {
            match pacing {
                TriggerPacing::Fast => (self.config.debounce_ms * 3 / 4).max(120),
                TriggerPacing::Normal | TriggerPacing::SuppressForLsp => self.config.debounce_ms,
            }
        };
        self.pending_trigger = Some(PendingTrigger {
            document,
            revision,
            position,
            manual,
            deadline: Instant::now() + Duration::from_millis(delay_ms),
        });
        // Overlap the LSP lookup with the typing debounce window.
        self.prefetch_lsp_context(document, revision, position);
    }

    pub(in crate::host) fn resume_trigger(&mut self, t: PendingTrigger) {
        let doc_ok = self
            .docs
            .get(t.document)
            .is_some_and(|d| d.revision == t.revision && !d.read_only && !d.desynced);
        let cursor_ok = self.cursor.as_ref().is_none_or(|c| {
            c.document == t.document
                && c.position == t.position
                && !c.has_selection
                && !c.multi_cursor
        });
        if !doc_ok || !cursor_ok || self.is_doc_sensitive(t.document) {
            return;
        }
        self.pending_trigger = Some(PendingTrigger {
            deadline: Instant::now(),
            ..t
        });
    }

    pub(in crate::host) fn has_key(&self) -> bool {
        self.api_key
            .as_deref()
            .is_some_and(|k| !k.trim().is_empty())
    }

    pub(in crate::host) fn current_config_issue(&self) -> Option<ConfigIssue> {
        if self.config.provider.requires_api_key() && !self.api_key_loaded {
            if self.config.effective_base_url().is_none() {
                return Some(ConfigIssue::MissingBaseUrl);
            }
            if self.config.effective_model().is_none() {
                return Some(ConfigIssue::MissingModel);
            }
            return None;
        }
        let has_key = if self.config.provider.requires_api_key() {
            self.has_key()
        } else {
            true
        };
        self.config.config_issue(has_key)
    }

    pub(in crate::host) fn fire_pending_trigger(&mut self) {
        self.evict_stale_pending_rpc();
        let Some(trigger) = self.pending_trigger.take() else {
            return;
        };
        if self.is_doc_sensitive(trigger.document) {
            if trigger.manual {
                self.rpc.show_notice(self.locale.notice_protected_file());
            }
            self.update_status();
            return;
        }
        if !trigger.manual && self.is_auto_backed_off() {
            return;
        }
        let Some(doc) = self.docs.get(trigger.document).cloned() else {
            return;
        };
        if doc.revision != trigger.revision || doc.read_only || doc.desynced {
            return;
        }
        if let Some(ref c) = self.cursor {
            if c.document != trigger.document
                || c.position != trigger.position
                || c.has_selection
                || c.multi_cursor
            {
                return;
            }
        }

        // Waiting for the keychain read of the active provider's secret.
        if self.config.provider.requires_api_key()
            && !self.api_key_loaded
            && self.config.effective_base_url().is_some()
            && self.config.effective_model().is_some()
        {
            if !self.has_pending_secret_query() {
                self.request_api_key(trigger.manual, Some(trigger));
            }
            self.update_status();
            return;
        }

        let api_key = self.api_key.clone().unwrap_or_default();
        if let Some(issue) = self.current_config_issue() {
            if issue == ConfigIssue::MissingApiKey {
                self.arm_missing_key_poll();
                self.maybe_recheck_missing_key();
                self.update_status();
                return;
            }
            if trigger.manual {
                let notice = self
                    .locale
                    .notice_config_issue(issue, self.config.provider.display_name());
                self.rpc.show_notice(&notice);
            }
            self.update_status();
            return;
        }

        let (Some(base_url), Some(model_name)) = (
            self.config.effective_base_url().map(ToOwned::to_owned),
            self.config.effective_model().map(ToOwned::to_owned),
        ) else {
            self.update_status();
            return;
        };

        let Some(ctx) = extract_fim_context(
            &doc,
            trigger.position,
            self.config.prefix_chars(),
            self.config.suffix_chars(),
            self.config.multiline,
        ) else {
            return;
        };

        if !trigger.manual && ctx.prefix.trim().is_empty() && ctx.suffix.trim().is_empty() {
            return;
        }

        let mut context_header = if self.config.cross_file_chars() >= 128 {
            self.context.build_header(
                &doc,
                trigger.position,
                &self.docs,
                &self.sensitive,
                self.config.cross_file_chars(),
                trigger.manual,
            )
        } else {
            String::new()
        };
        let terminal = if self.config.terminal_context {
            self.terminal_history.latest_text(1500)
        } else {
            None
        };
        let clipboard = if self.config.clipboard_context {
            let text = if let Ok(override_text) = std::env::var("WINC_COMPLETE_CLIPBOARD_TEXT") {
                Some(override_text)
            } else {
                crate::chat::context_extras::read_clipboard_text().ok()
            };
            text.map(|text| crate::autocomplete::context::sanitize_clipboard(&text, 2000))
                .filter(|text| !text.trim().is_empty())
        } else {
            None
        };
        let extra = crate::autocomplete::context::extra_context_header(
            terminal.as_deref(),
            clipboard.as_deref(),
            2000,
        );
        if !extra.is_empty() {
            if !context_header.is_empty() {
                context_header.push_str("\n\n");
            }
            context_header.push_str(&extra);
        }
        let file_path = doc
            .path
            .as_deref()
            .map(|p| format_display_path(p, self.workspace_root.as_deref()))
            .unwrap_or_else(|| doc.name.clone());
        let repo_name = self
            .workspace_root
            .as_ref()
            .and_then(|r| r.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let cache_key = CompletionCache::make_key(
            self.config.provider.as_str(),
            &base_url,
            &model_name,
            &self.config.template,
            &context_header,
            &ctx.prefix,
            &ctx.suffix,
            ctx.single_line,
        );
        if !trigger.manual {
            if let Some(cached) = self.cache.get(cache_key) {
                self.stats.cache_served_local += 1;
                log_debug!(
                    "cache hit: doc={} rev={}",
                    trigger.document,
                    trigger.revision
                );
                self.publish_ghost(trigger.document, trigger.revision, trigger.position, cached);
                self.update_status();
                return;
            }
        }

        self.cancel_in_flight();
        let seq = self.in_flight_seq;
        self.in_flight = Some(InFlight { seq });

        let semantic = self
            .embedding_config()
            .zip(self.embeddings_index.clone())
            .map(|(cfg, index)| {
                let mut query: String = ctx.prefix.chars().rev().take(1500).collect();
                query = query.chars().rev().collect();
                query.push('\n');
                query.extend(ctx.suffix.chars().take(500));
                (cfg, index, query)
            });
        let fim_req = FimRequest {
            provider: self.config.provider,
            base_url,
            api_key,
            model: model_name,
            template: self.config.template.clone(),
            prefix: ctx.prefix,
            suffix: ctx.suffix,
            context: context_header,
            file_path,
            repo_name,
            max_tokens: if self.config.max_output_tokens > 0 {
                self.config
                    .max_tokens()
                    .min(self.config.max_output_tokens.min(u32::MAX as u64) as u32)
                    .max(1)
            } else {
                self.config.max_tokens()
            },
            single_line: ctx.single_line,
            max_bytes: self.capabilities.max_ghost_bytes,
            max_lines: self.capabilities.max_ghost_lines,
            candidates: self.config.candidate_count.clamp(1, 4),
            reasoning_effort: self.config.reasoning_effort.clone(),
        };

        self.last_error = None;
        self.update_status();
        log_debug!(
            "req #{}: doc={} rev={} pos={}:{} model={} single_line={} prompt_bytes={} suffix_bytes={} ctx_bytes={}",
            seq,
            trigger.document,
            trigger.revision,
            trigger.position.line,
            trigger.position.column,
            fim_req.model,
            fim_req.single_line,
            fim_req.prefix.len(),
            fim_req.suffix.len(),
            fim_req.context.len(),
        );

        let client = self.fim.clone();
        let worker_tx = self.worker_tx.clone();
        let document = trigger.document;
        let revision = trigger.revision;
        let position = trigger.position;
        let single_line = fim_req.single_line;

        let handle = tokio::spawn(async move {
            let mut fim_req = fim_req;
            if let Some((cfg, index, query)) = semantic {
                if let Ok(http) = reqwest::Client::builder()
                    .connect_timeout(Duration::from_secs(10))
                    .timeout(Duration::from_secs(20))
                    .build()
                {
                    if let Ok(mut vectors) =
                        crate::autocomplete::embeddings::fetch_embeddings(&http, &cfg, &[query])
                            .await
                    {
                        if let Some(vector) = vectors.pop() {
                            let results =
                                crate::autocomplete::embeddings::search(&index, &vector, 4);
                            if !results.is_empty() {
                                if !fim_req.context.is_empty() {
                                    fim_req.context.push_str("\n\n");
                                }
                                fim_req.context.push_str("// Semantic codebase matches:\n");
                                fim_req.context.push_str(
                                    &crate::autocomplete::embeddings::format_results(
                                        &results, 2500,
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            let partial_tx = worker_tx.clone();
            let partial_suffix = fim_req.suffix.clone();
            let result = client
                .complete_streaming(&fim_req, move |partial| {
                    let _ = partial_tx.send(WorkerEvent::Partial {
                        seq,
                        document,
                        revision,
                        position,
                        suffix: partial_suffix.clone(),
                        single_line,
                        raw: partial.to_owned(),
                    });
                })
                .await;
            let _ = worker_tx.send(WorkerEvent::Done {
                seq,
                document,
                revision,
                position,
                suffix: fim_req.suffix.clone(),
                single_line,
                cache_key,
                candidates: result
                    .as_ref()
                    .map(|response| response.candidates.clone())
                    .unwrap_or_default(),
                result,
            });
        });

        self.in_flight_task = Some(handle);
    }

    pub(in crate::host) fn is_cursor_still_at(&self, document: u64, revision: u64, position: Position) -> bool {
        let Some(doc) = self.docs.get(document) else {
            return false;
        };
        if doc.revision != revision || doc.read_only {
            return false;
        }
        self.cursor.as_ref().is_none_or(|c| {
            c.document == document && c.position == position && !c.has_selection && !c.multi_cursor
        })
    }

    pub(in crate::host) fn publish_ghost(&mut self, document: u64, revision: u64, position: Position, text: String) {
        if self.active_ghost.as_ref().is_some_and(|g| {
            g.document == document
                && g.revision == revision
                && g.position == position
                && g.text == text
        }) {
            return;
        }
        self.active_ghost = Some(ActiveGhost {
            document,
            revision,
            position,
            text: text.clone(),
        });
        self.rpc.set_ghost_text(document, revision, position, &text);
        self.rpc.notify(
            "winc/setDecorations",
            json!({
                "document": document,
                "revision": revision,
                "items": [{
                    "line": position.line,
                    "text": "AI",
                    "icon": "winc:generate",
                    "color": "accent",
                    "tooltip": "Winc Complete suggestion (Tab to accept, Esc to dismiss)",
                    "id": "winc-complete-ghost"
                }]
            }),
        );
    }

    pub(in crate::host) fn clear_ghost(&mut self, notify_editor: bool) {
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;
        if let Some(ghost) = self.active_ghost.take() {
            if notify_editor {
                if let Some(doc) = self.docs.get(ghost.document) {
                    self.rpc
                        .set_ghost_text(ghost.document, doc.revision, ghost.position, "");
                    self.rpc.notify(
                        "winc/setDecorations",
                        json!({
                            "document": ghost.document,
                            "revision": doc.revision,
                            "items": []
                        }),
                    );
                }
            }
        }
    }
}

pub(in crate::host) fn completion_reply(params: &Value, ghost: Option<&ActiveGhost>, candidates: &[String]) -> Value {
    let empty = json!({ "items": [] });
    if params.get("trigger").and_then(Value::as_str) != Some("invoked") {
        return empty;
    }
    let Some(ghost) = ghost else {
        return empty;
    };
    if ghost.text.trim().is_empty() {
        return empty;
    }
    let document = params.get("document").and_then(Value::as_u64);
    let position = params.get("position").and_then(Position::from_json);
    if document != Some(ghost.document) || position != Some(ghost.position) {
        return empty;
    }
    let mut texts: Vec<&str> = Vec::new();
    for candidate in
        std::iter::once(ghost.text.as_str()).chain(candidates.iter().map(String::as_str))
    {
        let candidate = candidate.trim_end();
        if candidate.trim().is_empty()
            || texts
                .iter()
                .any(|existing| existing.trim() == candidate.trim())
        {
            continue;
        }
        texts.push(candidate);
        if texts.len() >= 4 {
            break;
        }
    }
    let mut items = Vec::new();
    for (index, text) in texts.iter().enumerate() {
        let mut insert_text = String::new();
        for ch in text.chars() {
            if insert_text.len() + ch.len_utf8() > 16 * 1024 {
                break;
            }
            insert_text.push(ch);
        }
        if insert_text.is_empty() {
            continue;
        }
        let first_line = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("Winc Complete");
        let label: String = first_line.chars().take(80).collect();
        items.push(json!({
            "label": label,
            "kind": 1,
            "detail": if texts.len() > 1 {
                format!("Winc Complete ({}/{})", index + 1, texts.len())
            } else {
                "Winc Complete".to_owned()
            },
            "insertText": insert_text,
            "snippet": false,
            "range": { "start": ghost.position.to_json(), "end": ghost.position.to_json() }
        }));
    }
    if items.is_empty() {
        return empty;
    }
    let mut reply = json!({ "items": items });
    if let Some(items) = params.get("items").and_then(Value::as_array) {
        let keep: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let insert = item
                    .get("insertText")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                !texts.iter().any(|text| text.trim() == insert)
            })
            .map(|(index, _)| index)
            .collect();
        reply["keep"] = json!(keep);
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ghost() -> ActiveGhost {
        ActiveGhost {
            document: 7,
            revision: 3,
            position: Position { line: 4, column: 9 },
            text: "println!(\"hi\");\n}".into(),
        }
    }

    #[test]
    fn completion_popup_only_answers_manual_invoke() {
        let ghost = ghost();
        let invoked = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "invoked"
        });
        let reply = completion_reply(&invoked, Some(&ghost), &[]);
        let items = reply["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["insertText"], "println!(\"hi\");\n}");
        let multi = completion_reply(
            &invoked,
            Some(&ghost),
            &["return 0;".to_owned(), "println!(\"hi\");\n}".to_owned()],
        );
        let multi_items = multi["items"].as_array().unwrap();
        assert_eq!(multi_items.len(), 2);
        assert_eq!(multi_items[1]["insertText"], "return 0;");
        assert_eq!(
            items[0]["range"]["start"],
            json!({ "line": 4, "column": 9 })
        );
        assert_eq!(items[0]["range"]["end"], json!({ "line": 4, "column": 9 }));

        // Automatic triggers stay empty so the popup does not compete with ghost text.
        let automatic = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "character",
            "character": "."
        });
        assert_eq!(
            completion_reply(&automatic, Some(&ghost), &[])["items"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        // Stale positions or missing ghost return no items.
        let stale = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 5, "column": 1 },
            "trigger": "invoked"
        });
        assert!(completion_reply(&stale, Some(&ghost), &[])["items"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(completion_reply(&invoked, None, &[])["items"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn completion_transform_mode_filters_duplicate_lsp_item() {
        let ghost = ghost();
        let request = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "invoked",
            "items": [
                { "label": "println!", "insertText": "println!(\"hi\");\n}" },
                { "label": "print", "insertText": "print" },
                { "label": "other" }
            ]
        });
        let reply = completion_reply(&request, Some(&ghost), &[]);
        assert_eq!(reply["items"].as_array().unwrap().len(), 1);
        assert_eq!(reply["keep"], json!([1, 2]));
        // Automatic transform requests keep all LSP items and add nothing.
        let automatic = json!({
            "document": 7,
            "revision": 3,
            "position": { "line": 4, "column": 9 },
            "trigger": "character",
            "character": ".",
            "items": [{ "label": "foo", "insertText": "foo" }]
        });
        let reply = completion_reply(&automatic, Some(&ghost), &[]);
        assert!(reply["items"].as_array().unwrap().is_empty());
        assert!(reply.get("keep").is_none());
    }
}
