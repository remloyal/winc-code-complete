use super::*;

impl Engine {
    pub(in crate::host) fn on_document_opened(&mut self, params: &Value) {
        if let Some(id) = self.docs.open_from_params(params) {
            self.sensitive.refresh();
            self.context.bump_epoch();
            self.lsp.remove(&id);
            self.request_lsp_servers(id);
            if let Some(doc) = self.docs.get(id) {
                log_debug!(
                    "document opened: id={} rev={} lang={} chars={}",
                    doc.id,
                    doc.revision,
                    doc.language,
                    doc.rope.len_chars()
                );
            }
            self.update_status();
        }
    }

    pub(in crate::host) fn on_document_closed(&mut self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        if let Some(doc) = self.docs.get(doc_id) {
            if let Some(path) = doc.path.clone() {
                let path_ref = self.winc_file_ref(&path);
                self.rpc.notify(
                    "winc/setDiagnostics",
                    json!({ "files": [{ "path": path_ref, "items": [] }] }),
                );
            }
        }
        self.docs.close(doc_id);
        self.lsp.remove(&doc_id);
        self.context.bump_epoch();
        if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| g.document == doc_id)
        {
            self.active_ghost = None;
        }
        if self
            .pending_trigger
            .as_ref()
            .is_some_and(|p| p.document == doc_id)
        {
            self.pending_trigger = None;
        }
        if self.cursor.as_ref().is_some_and(|c| c.document == doc_id) {
            self.cursor = None;
            self.cancel_in_flight();
            self.update_status();
        }
    }

    pub(in crate::host) fn on_document_changed(&mut self, params: &Value) {
        let Some(doc_id) = params.get("document").and_then(Value::as_u64) else {
            return;
        };
        let Some(revision) = params.get("revision").and_then(Value::as_u64) else {
            return;
        };
        self.sensitive.refresh();
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;

        let mut single_insert: Option<(Position, String)> = None;
        let mut inserted_any = false;
        let mut synced = false;

        if let Some(doc) = self.docs.get_mut(doc_id) {
            if let Some(full_text) = params.get("text").and_then(Value::as_str) {
                doc.apply_full_text(revision, full_text);
                inserted_any = !full_text.is_empty();
                synced = true;
            } else if let Some(changes_val) = params.get("changes") {
                if let Some(changes) = parse_changes(changes_val) {
                    inserted_any = changes.iter().any(|c| !c.text.is_empty());
                    if changes.len() == 1
                        && changes[0].start == changes[0].end
                        && !changes[0].text.is_empty()
                    {
                        single_insert = Some((changes[0].start, changes[0].text.clone()));
                    }
                    let base = params.get("baseRevision").and_then(Value::as_u64);
                    synced = doc.apply_changes(revision, base, &changes);
                }
            }
        }

        if !synced {
            self.active_ghost = None;
            self.just_accepted = None;
            self.cancel_in_flight();
            self.request_resync_editor();
            return;
        }

        let edit_mark = single_insert.as_ref().map(|(pos, _)| *pos);
        let single_insert_info = single_insert.map(|(insert_pos, inserted)| {
            let normalized = normalize_lf(&inserted);
            let new_pos = advance_position(insert_pos, &normalized);
            let pacing = self.classify_trigger_pacing(doc_id, new_pos, &normalized);
            (insert_pos, inserted, new_pos, pacing)
        });

        // If this change is Winc inserting the suggestion the user just accepted, update the
        // cursor but do not immediately ask for another completion; the next keystroke will.
        let accepted_insert =
            single_insert_info
                .as_ref()
                .is_some_and(|(insert_pos, inserted, _, _)| {
                    self.just_accepted.as_ref().is_some_and(|(doc, pos, text)| {
                        *doc == doc_id
                            && pos == insert_pos
                            && normalize_lf(inserted) == text.as_str()
                    })
                });
        self.just_accepted = None;
        if !accepted_insert {
            if let Some(pos) = edit_mark {
                self.context.record_edit(doc_id, pos);
            }
        }

        // Keep prefix-eating in lockstep with Winc's native ghost following, except when
        // yielding to an LSP completion point (where leftover ghost must not steal Tab).
        if let Some((insert_pos, ref inserted, new_pos, pacing)) = single_insert_info {
            if pacing == TriggerPacing::SuppressForLsp {
                if self
                    .active_ghost
                    .as_ref()
                    .is_some_and(|g| g.document == doc_id)
                {
                    self.active_ghost = None;
                    self.rpc.set_ghost_text(doc_id, revision, new_pos, "");
                }
            } else if let Some(ghost) = self.active_ghost.clone() {
                match ghost.follow_single_insert(doc_id, revision, insert_pos, inserted) {
                    GhostAdvance::MatchedRemaining(next_ghost) => {
                        let next_pos = next_ghost.position;
                        let next_text = next_ghost.text.clone();
                        self.active_ghost = Some(next_ghost);
                        self.cursor = Some(CursorState {
                            document: doc_id,
                            revision,
                            position: next_pos,
                            selection_start: next_pos,
                            selection_end: next_pos,
                            has_selection: false,
                            multi_cursor: false,
                        });
                        self.pending_trigger = None;
                        self.rpc
                            .set_ghost_text(doc_id, revision, next_pos, &next_text);
                        return;
                    }
                    GhostAdvance::Completed | GhostAdvance::Mismatch => {
                        self.active_ghost = None;
                    }
                }
            }
        } else if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| g.document == doc_id)
        {
            self.active_ghost = None;
        }

        self.cancel_in_flight();

        if let Some((_, _, new_pos, pacing)) = single_insert_info {
            self.cursor = Some(CursorState {
                document: doc_id,
                revision,
                position: new_pos,
                selection_start: new_pos,
                selection_end: new_pos,
                has_selection: false,
                multi_cursor: false,
            });
            self.awaiting_selection_for = None;
            self.maybe_recheck_missing_key();
            if !accepted_insert {
                self.schedule_trigger(doc_id, revision, new_pos, false, pacing);
            }
        } else if inserted_any {
            self.pending_trigger = None;
            self.awaiting_selection_for = Some((doc_id, revision));
        } else {
            // Pure deletion: don't immediately re-suggest the code the user just removed.
            self.pending_trigger = None;
            self.awaiting_selection_for = None;
        }
    }

    pub(in crate::host) fn on_selection_changed(&mut self, params: &Value) {
        let Some(parsed) = parse_selection_changed(params) else {
            return;
        };
        let Some(new_cursor) = parsed else {
            self.cursor = None;
            self.pending_trigger = None;
            self.awaiting_selection_for = None;
            self.active_ghost = None;
            self.cancel_in_flight();
            self.update_status();
            return;
        };

        let doc_switched = self
            .cursor
            .as_ref()
            .is_none_or(|prev| prev.document != new_cursor.document);
        let same_spot = self.cursor.as_ref().is_some_and(|prev| prev == &new_cursor);
        if !same_spot {
            self.ghost_candidates.clear();
            self.ghost_candidate_index = 0;
        }
        self.cursor = Some(new_cursor.clone());

        if doc_switched {
            self.update_status();
        }
        self.maybe_recheck_missing_key();

        if self.awaiting_selection_for == Some((new_cursor.document, new_cursor.revision)) {
            self.awaiting_selection_for = None;
            if !new_cursor.has_selection && !new_cursor.multi_cursor {
                self.schedule_trigger(
                    new_cursor.document,
                    new_cursor.revision,
                    new_cursor.position,
                    false,
                    TriggerPacing::Normal,
                );
            }
            return;
        }

        if let Some(ref mut pending) = self.pending_trigger {
            if pending.document == new_cursor.document && pending.revision == new_cursor.revision {
                if new_cursor.has_selection || new_cursor.multi_cursor {
                    self.pending_trigger = None;
                } else {
                    pending.position = new_cursor.position;
                }
            }
        }

        if same_spot {
            return;
        }

        if let Some(ref ghost) = self.active_ghost {
            if ghost.document != new_cursor.document
                || ghost.revision != new_cursor.revision
                || ghost.position != new_cursor.position
                || new_cursor.has_selection
                || new_cursor.multi_cursor
            {
                self.active_ghost = None;
                self.cancel_in_flight();
                self.pending_trigger = None;
            }
        }
    }

    pub(in crate::host) fn on_ghost_accepted(&mut self) {
        let accepted = self.active_ghost.take();
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;
        self.just_accepted = accepted.map(|g| (g.document, g.position, g.text));
        self.pending_trigger = None;
        self.awaiting_selection_for = None;
        self.cancel_in_flight();
        self.last_error = None;
        self.update_status();
    }

    pub(in crate::host) fn on_ghost_dismissed(&mut self, params: &Value) {
        let doc_id = params.get("document").and_then(Value::as_u64);
        if self
            .active_ghost
            .as_ref()
            .is_some_and(|g| doc_id.is_none_or(|id| id == g.document))
        {
            self.active_ghost = None;
        }
        self.ghost_candidates.clear();
        self.ghost_candidate_index = 0;
        self.just_accepted = None;
        let reason = params.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason == "escape" {
            self.pending_trigger = None;
            self.cancel_in_flight();
        }
    }

    pub(in crate::host) fn on_action(&mut self, params: &Value) {
        let Some(action) = params.get("action").and_then(Value::as_str) else {
            return;
        };
        match action {
            "trigger" => {
                if let Some(c) = self.cursor.clone() {
                    if !c.has_selection && !c.multi_cursor {
                        self.last_error = None;
                        self.schedule_trigger(
                            c.document,
                            c.revision,
                            c.position,
                            true,
                            TriggerPacing::Fast,
                        );
                    }
                }
            }
            "toggle" => self.toggle_paused(),
            "next-candidate" | "nextCandidate" => self.cycle_candidate(true),
            "prev-candidate" | "prevCandidate" => self.cycle_candidate(false),
            "next-edit" | "nextEdit" => self.start_next_edit(),
            _ => {}
        }
    }

    pub(in crate::host) fn cycle_candidate(&mut self, forward: bool) {
        let Some(ghost) = self.active_ghost.clone() else {
            return;
        };
        if self.ghost_candidates.len() <= 1 {
            return;
        }
        if !self.is_cursor_still_at(ghost.document, ghost.revision, ghost.position) {
            return;
        }
        let len = self.ghost_candidates.len();
        let next = if forward {
            (self.ghost_candidate_index + 1) % len
        } else {
            (self.ghost_candidate_index + len - 1) % len
        };
        self.ghost_candidate_index = next;
        let text = self.ghost_candidates[next].clone();
        self.publish_ghost(ghost.document, ghost.revision, ghost.position, text);
    }

    pub(in crate::host) fn winc_file_ref(&self, path: &std::path::Path) -> String {
        if let Some(root) = &self.workspace_root {
            if let Ok(root) = root.canonicalize() {
                if let Ok(rel) = path.strip_prefix(&root) {
                    return rel.to_string_lossy().replace('\\', "/");
                }
            }
        }
        path.to_string_lossy().replace('\\', "/")
    }
}
