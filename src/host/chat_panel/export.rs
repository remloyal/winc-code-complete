use super::*;

impl Engine {
    pub(super) fn start_chat_export(&mut self, action: &str) {
        if self.chat.export_pending {
            return;
        }
        let Some(root) = self.workspace_root.clone() else {
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => "Open a workspace folder before exporting.".to_owned(),
                UiLocale::Zh => "请先打开工作区文件夹再导出。".to_owned(),
            });
            self.render_chat_full();
            return;
        };
        let export_all = self.chat.history_mode
            || matches!(action, "export_all_md" | "export_json" | "export_all_html");
        let stamp = export_timestamp();
        let (text, filename) = if action == "export_json" {
            match crate::chat::export::history_json(&self.chat.session.conversations) {
                Ok(text) => (text, format!("winc-complete-history-{stamp}.json")),
                Err(err) => {
                    self.chat.session.last_error = Some(format!("Export failed: {err}"));
                    self.render_chat_full();
                    return;
                }
            }
        } else if action == "export_html" {
            let conv = self.chat.session.current();
            let slug = crate::chat::export::slug(&conv.title);
            (
                crate::chat::export::conversation_html(conv),
                format!("winc-complete-chat-{slug}-{stamp}.html"),
            )
        } else if action == "export_all_html" {
            (
                crate::chat::export::history_html(&self.chat.session.conversations),
                format!("winc-complete-history-{stamp}.html"),
            )
        } else if export_all {
            (
                crate::chat::export::history_markdown(&self.chat.session.conversations),
                format!("winc-complete-history-{stamp}.md"),
            )
        } else {
            let conv = self.chat.session.current();
            let slug = crate::chat::export::slug(&conv.title);
            (
                crate::chat::export::conversation_markdown(conv),
                format!("winc-complete-chat-{slug}-{stamp}.md"),
            )
        };
        let abs_path = root.join(&filename).to_string_lossy().replace('\\', "/");
        let id = self.alloc_id();
        self.chat.export_pending = true;
        self.chat.session.last_error = None;
        self.chat.session.notice = Some(match self.locale {
            UiLocale::En => format!("Exporting to {filename}…"),
            UiLocale::Zh => format!("正在导出到 {filename}…"),
        });
        self.pending.insert(
            id,
            PendingRpcEntry {
                sent_at: Instant::now(),
                tab_id: self.active_tab_id,
                request: PendingRpcRequest::ChatExportWrite {
                    abs_path: abs_path.clone(),
                    display_path: filename,
                },
            },
        );
        self.rpc.request(
            id,
            "winc/writeFile",
            json!({ "path": abs_path, "text": text }),
        );
        self.render_chat_full();
    }
}
