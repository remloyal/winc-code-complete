use std::time::{Duration, Instant};

use crate::autocomplete::lsp_context::{LspDefinitionEntry, LspDiagnostic};

use super::ContextEngine;

impl ContextEngine {
    pub fn record_lsp_definition(&mut self, entry: LspDefinitionEntry) {
        self.lsp_defs.retain(|(e, _)| {
            !(e.symbol == entry.symbol
                && e.path == entry.path
                && e.start_line == entry.start_line
                && e.hover == entry.hover)
        });
        self.lsp_defs.push_front((entry, Instant::now()));
        while self.lsp_defs.len() > 24 {
            self.lsp_defs.pop_back();
        }
        self.pinned = None;
    }

    pub fn clear_lsp_defs(&mut self) {
        self.lsp_defs.clear();
        self.diagnostics.clear();
        self.pinned = None;
    }

    pub fn record_diagnostics(&mut self, doc: u64, items: Vec<LspDiagnostic>) {
        self.diagnostics.retain(|(d, _, _)| *d != doc);
        self.diagnostics.push_front((doc, items, Instant::now()));
        while self.diagnostics.len() > 4 {
            self.diagnostics.pop_back();
        }
        self.pinned = None;
    }

    /// True when diagnostics for `doc` were fetched recently, so prefetch can be skipped.
    pub fn has_recent_diagnostics(&self, doc: u64) -> bool {
        let now = Instant::now();
        self.diagnostics
            .iter()
            .any(|(d, _, at)| *d == doc && now.duration_since(*at) < Duration::from_secs(30))
    }

    /// True when a recent (within 30s) LSP entry exists for `symbol`, so duplicate
    /// prefetch requests can be skipped.
    pub fn has_recent_lsp_symbol(&self, symbol: &str) -> bool {
        let now = Instant::now();
        self.lsp_defs
            .iter()
            .any(|(e, at)| e.symbol == symbol && now.duration_since(*at) < Duration::from_secs(30))
    }
}
