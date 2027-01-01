use super::*;

impl Engine {
    pub(in crate::host) fn on_lsp_lookup_response(
        &mut self,
        document: u64,
        _revision: u64,
        method: &str,
        symbol: String,
        msg: &Value,
    ) {
        let Some(result_obj) = msg.get("result") else {
            return;
        };
        let Some(lsp_result) = result_obj.get("result") else {
            return;
        };
        if lsp_result.is_null() {
            return;
        }
        if method == "textDocument/hover" {
            if let Some(text) = parse_lsp_hover_text(lsp_result) {
                if let Some(doc) = self.docs.get(document) {
                    let path = doc.path.clone().unwrap_or_default();
                    let display_path = doc
                        .path
                        .as_deref()
                        .map(|p| format_display_path(p, self.workspace_root.as_deref()))
                        .unwrap_or_else(|| doc.name.clone());
                    self.context.record_lsp_definition(LspDefinitionEntry {
                        symbol,
                        path,
                        display_path,
                        start_line: 0,
                        content: text,
                        hover: true,
                    });
                }
            }
            return;
        }

        self.sensitive.refresh();
        let locations = parse_lsp_locations(lsp_result);
        let root = self.workspace_root.clone();
        for location in locations.into_iter().take(2) {
            let name = location
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if self.sensitive.is_sensitive(Some(&location.path), name) {
                continue;
            }
            let content = if let Some(open) = self
                .docs
                .iter()
                .find(|(_, d)| d.path.as_deref() == Some(location.path.as_path()))
                .map(|(_, d)| d)
            {
                extract_rope_lines(&open.rope, location.start_line, location.end_line)
            } else {
                match self.context.read_disk_cached(&location.path) {
                    Some(text) => extract_text_lines(&text, location.start_line, location.end_line),
                    None => continue,
                }
            };
            if content.trim().is_empty() {
                continue;
            }
            let display_path = format_display_path(&location.path, root.as_deref());
            self.context.record_lsp_definition(LspDefinitionEntry {
                symbol: symbol.clone(),
                path: location.path,
                display_path,
                start_line: location.start_line,
                content,
                hover: false,
            });
        }
    }

    pub(in crate::host) fn has_attached_lsp(&self, document: u64) -> bool {
        self.lsp.get(&document).is_some_and(|v| v.is_some())
    }

    pub(in crate::host) fn lsp_encoding(&self, document: u64) -> LspEncoding {
        self.lsp.get(&document).and_then(|v| *v).unwrap_or_default()
    }

    /// Asks Winc's attached language server for definitions / hover of the symbol under
    /// the cursor; results are cached in the context engine and injected into later prompts.
    pub(in crate::host) fn prefetch_lsp_context(&mut self, document: u64, revision: u64, position: Position) {
        if !self.has_attached_lsp(document) || self.is_doc_sensitive(document) {
            return;
        }
        let doc_uri = self
            .docs
            .get(document)
            .and_then(|doc| doc.path.as_deref())
            .map(file_uri_from_path);
        if let Some(uri) = doc_uri {
            let already_pending = self
                .pending
                .values()
                .any(|e| matches!(&e.request, PendingRpcRequest::LspDiagnostics { document: d } if *d == document));
            if !self.context.has_recent_diagnostics(document) && !already_pending {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::LspDiagnostics { document },
                    },
                );
                self.rpc.lsp_request(
                    id,
                    document,
                    revision,
                    "textDocument/diagnostic",
                    serde_json::json!({ "textDocument": { "uri": uri } }),
                );
            }
        }
        let prepared = {
            let Some(doc) = self.docs.get(document) else {
                return;
            };
            let Some(target) = find_lsp_query_symbol(doc, position) else {
                return;
            };
            let Some(path) = doc.path.clone() else {
                return;
            };
            let encoding = self.lsp_encoding(document);
            let Some((line, character)) = to_lsp_position(doc, target.position, encoding) else {
                return;
            };
            (target.symbol, file_uri_from_path(&path), line, character)
        };
        let (symbol, uri, line, character) = prepared;
        if self.context.has_recent_lsp_symbol(&symbol) {
            return;
        }
        let params = serde_json::json!({
            "textDocument": { "uri": uri },
            "position": { "line": line, "character": character }
        });
        for method in [
            "textDocument/typeDefinition",
            "textDocument/definition",
            "textDocument/hover",
        ] {
            let already_pending = self.pending.values().any(|e| {
                matches!(
                    &e.request,
                    PendingRpcRequest::LspLookup {
                        document: d,
                        method: m,
                        symbol: s,
                        ..
                    } if *d == document && m == method && s == &symbol
                )
            });
            if already_pending {
                continue;
            }
            let id = self.alloc_id();
            self.pending.insert(
                id,
                PendingRpcEntry {
                    sent_at: Instant::now(),
                    tab_id: self.active_tab_id,
                    request: PendingRpcRequest::LspLookup {
                        document,
                        revision,
                        method: method.to_owned(),
                        symbol: symbol.clone(),
                    },
                },
            );
            self.rpc
                .lsp_request(id, document, revision, method, params.clone());
        }
    }

    pub(in crate::host) fn publish_lsp_diagnostics(&self, document: u64, result: &Value) {
        let Some(doc) = self.docs.get(document) else {
            return;
        };
        let Some(path) = doc.path.clone() else {
            return;
        };
        let items = result
            .get("items")
            .and_then(Value::as_array)
            .or_else(|| result.as_array());
        let Some(items) = items else {
            return;
        };
        let diag_items: Vec<Value> = items
            .iter()
            .take(1000)
            .filter_map(|item| {
                let range = item.get("range")?;
                let start_line = range.pointer("/start/line")?.as_u64()? + 1;
                let start_col = range
                    .pointer("/start/character")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    + 1;
                let severity = match item.get("severity").and_then(Value::as_u64) {
                    Some(1) => "error",
                    Some(2) => "warning",
                    Some(3) => "info",
                    _ => "hint",
                };
                let message = item
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let mut obj = json!({
                    "start": { "line": start_line, "column": start_col },
                    "severity": severity,
                    "message": message,
                });
                if let Some(end_line) = range.pointer("/end/line").and_then(Value::as_u64) {
                    let end_col = range
                        .pointer("/end/character")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        + 1;
                    obj["end"] = json!({
                        "line": end_line + 1,
                        "column": end_col,
                    });
                }
                if let Some(code) = item.get("code") {
                    let code = code
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| code.to_string());
                    if !code.is_empty() {
                        obj["code"] = json!(code);
                    }
                }
                Some(obj)
            })
            .collect();
        let path_ref = self.winc_file_ref(&path);
        self.rpc.notify(
            "winc/setDiagnostics",
            json!({
                "files": [{
                    "path": path_ref,
                    "revision": doc.revision,
                    "items": diag_items,
                }]
            }),
        );
    }
}

pub(in crate::host) fn extract_rope_lines(rope: &ropey::Rope, start_line: usize, end_line: usize) -> String {
    let len_lines = rope.len_lines();
    let start_idx = start_line.saturating_sub(1).min(len_lines);
    let end_idx = end_line.max(start_line).min(len_lines);
    if start_idx >= end_idx || start_idx >= len_lines {
        return String::new();
    }
    let start_char = rope.line_to_char(start_idx);
    let end_char = if end_idx >= len_lines {
        rope.len_chars()
    } else {
        rope.line_to_char(end_idx)
    };
    if start_char >= end_char {
        return String::new();
    }
    rope.slice(start_char..end_char).to_string()
}

pub(in crate::host) fn extract_text_lines(text: &str, start_line: usize, end_line: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start_idx = start_line.saturating_sub(1).min(lines.len());
    let end_idx = end_line.max(start_line).min(lines.len());
    if start_idx >= end_idx {
        return String::new();
    }
    lines[start_idx..end_idx].join("\n")
}

