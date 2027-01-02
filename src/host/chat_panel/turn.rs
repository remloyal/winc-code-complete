use super::*;
use crate::host::agent_backend::{acp_backend_active, start_active_turn};

fn no_goal_notice(locale: UiLocale) -> String {
    match locale {
        UiLocale::En => "No goal set. Use /goal <objective>.".to_owned(),
        UiLocale::Zh => "尚未设置目标。使用 /goal <目标> 创建。".to_owned(),
    }
}

/// Goal subcommands that only inspect or update goal state without starting a new turn.
/// These remain available while a turn is streaming or waiting for approval/review.
fn is_goal_control_command(input: &str) -> bool {
    let mut parts = input.trim().splitn(2, char::is_whitespace);
    if !parts
        .next()
        .is_some_and(|token| token.eq_ignore_ascii_case("/goal"))
    {
        return false;
    }
    let rest = parts.next().unwrap_or("").trim();
    if rest.is_empty() {
        return true;
    }
    let sub = rest.split_whitespace().next().unwrap_or("");
    if sub.eq_ignore_ascii_case("pause") || sub.eq_ignore_ascii_case("resume") || sub.eq_ignore_ascii_case("clear") {
        return rest.eq_ignore_ascii_case(sub);
    }
    sub.eq_ignore_ascii_case("max") || sub.eq_ignore_ascii_case("edit")
}

impl Engine {
    pub(super) fn start_chat_turn(&mut self) {
        let acp_backend = acp_backend_active(self);
        let mut input = self.chat.session.draft.trim().to_owned();
        let has_images = !self.chat.session.attached_images.is_empty();
        let has_context = !self.chat.session.attached.is_empty();
        let can_send_empty = has_images || (acp_backend && has_context);
        let acp_command = self.acp_advertises_command(&input);
        if self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.session.current().pending_plan_review.is_some()
            || self.chat.subagents_active()
        {
            if !acp_command && is_goal_control_command(&input) {
                let rest = input
                    .split_once(char::is_whitespace)
                    .map(|(_, rest)| rest.trim().to_owned())
                    .unwrap_or_default();
                self.handle_goal_command(&rest);
                return;
            }
            if self.chat.session.streaming
                && self.acp_can_queue()
                && (!input.is_empty() || can_send_empty)
            {
                self.enqueue_acp_followup();
            }
            return;
        }
        self.chat.acp_option_picker = None;
        self.chat.acp_session_picker = None;
        self.chat.mode_menu_open = false;
        if input.is_empty() && !can_send_empty {
            return;
        }
        if self.chat.pending_route.is_some() {
            self.chat.pending_route = None;
            self.chat.route_seq = self.chat.route_seq.wrapping_add(1);
        }
        if !acp_command
            && input
                .split_whitespace()
                .next()
                .is_some_and(|token| token.eq_ignore_ascii_case("/plan"))
        {
            let rest = input
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .unwrap_or_default();
            if self.active_acp_backend() {
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => {
                        "Plan mode is only available for the default Agent backend. Switch to the default Agent backend to use /plan."
                            .to_owned()
                    }
                    UiLocale::Zh => {
                        "Plan 模式仅适用于默认 Agent 后端，请先切换默认 Agent 后端。".to_owned()
                    }
                });
                self.chat.session.draft.clear();
                self.set_chat_input("");
                self.render_chat_full();
                return;
            }
            if rest.eq_ignore_ascii_case("off") {
                self.chat.work_mode = crate::chat::WorkMode::Agent;
                self.save_tabs_state();
                self.chat.session.draft.clear();
                self.set_chat_input("");
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Exited Plan mode.".to_owned(),
                    UiLocale::Zh => "已退出 Plan 模式。".to_owned(),
                });
                self.render_chat_full();
                return;
            }
            self.chat.work_mode = crate::chat::WorkMode::Plan;
            self.save_tabs_state();
            if rest.is_empty() {
                self.chat.session.draft.clear();
                self.set_chat_input("");
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => {
                        "Plan mode enabled. Explore read-only and review the plan before execution."
                            .to_owned()
                    }
                    UiLocale::Zh => {
                        "已启用 Plan 模式。请只读探索，并在执行前审阅计划。".to_owned()
                    }
                });
                self.render_chat_full();
                return;
            }
            input = rest;
        }
        if !acp_command
            && input
                .split_whitespace()
                .next()
                .is_some_and(|token| token.eq_ignore_ascii_case("/goal"))
        {
            let rest = input
                .split_once(char::is_whitespace)
                .map(|(_, rest)| rest.trim().to_owned())
                .unwrap_or_default();
            self.handle_goal_command(&rest);
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/clear") {
            self.chat.session.clear_current();
            self.clear_acp_queue();
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.render_chat_full();
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/help") {
            self.chat.session.show_help = true;
            self.chat.session.draft.clear();
            self.chat.session.last_error = None;
            self.chat.session.notice = None;
            self.set_chat_input("");
            self.chat.history_mode = false;
            self.render_chat_full();
            self.reveal_chat_node("slash_panel");
            return;
        }
        if !acp_command && !acp_backend && crate::chat::has_mcp_prompt_prefix(&input) {
            self.start_mcp_prompt_turn(&input);
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/export html") {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.start_chat_export("export_html");
            return;
        }
        if !acp_command
            && (input.eq_ignore_ascii_case("/export md")
                || input.eq_ignore_ascii_case("/export markdown"))
        {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.start_chat_export("export");
            return;
        }
        if !acp_command && input.to_ascii_lowercase().starts_with("/export") {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Usage: /export md or /export html".to_owned(),
                UiLocale::Zh => "用法：/export md 或 /export html".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        if !acp_command && input.eq_ignore_ascii_case("/compact") {
            let result = self.chat.session.compact_current(2);
            self.chat.history_mode = false;
            self.set_chat_input("");
            self.chat.session.last_error = None;
            self.chat.session.notice = Some(match result {
                Some((summarized, kept)) => match self.locale {
                    UiLocale::En => {
                        format!("Compacted {summarized} messages into a summary ({kept} kept).")
                    }
                    UiLocale::Zh => {
                        format!("已将 {summarized} 条较早消息压缩为摘要（保留 {kept} 条）。")
                    }
                },
                None => match self.locale {
                    UiLocale::En => {
                        "Not enough history to compact (needs more than 2 user turns).".to_owned()
                    }
                    UiLocale::Zh => "历史较短，无需压缩（需要超过 2 轮对话）。".to_owned(),
                },
            });
            self.render_chat_full();
            return;
        }

        if !acp_command
            && mentions::parse_mentions(&input)
                .iter()
                .any(|mention| matches!(mention, Mention::Codebase))
        {
            if let Some(pending) = &self.chat.codebase_lookup {
                if pending.created.elapsed() < Duration::from_secs(20) {
                    return;
                }
                self.chat.codebase_lookup = None;
            }
            if let (Some(cfg), Some(index)) =
                (self.embedding_config(), self.embeddings_index.clone())
            {
                let query = input
                    .split_whitespace()
                    .filter(|token| !token.eq_ignore_ascii_case("@codebase"))
                    .collect::<Vec<_>>()
                    .join(" ");
                let query = if query.trim().is_empty() {
                    input.clone()
                } else {
                    query
                };
                self.chat.codebase_lookup = Some(crate::chat::PendingCodebaseLookup {
                    input: input.clone(),
                    created: Instant::now(),
                });
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => "Searching codebase…".to_owned(),
                    UiLocale::Zh => "正在检索代码库…".to_owned(),
                });
                let tx = self.worker_tx.clone();
                let tab_id = self.active_tab_id;
                let event_input = input.clone();
                tokio::spawn(async move {
                    let result = async {
                        let client = reqwest::Client::builder()
                            .connect_timeout(Duration::from_secs(10))
                            .timeout(Duration::from_secs(30))
                            .build()
                            .map_err(|e| e.to_string())?;
                        let mut vectors = crate::autocomplete::embeddings::fetch_embeddings(
                            &client,
                            &cfg,
                            &[query],
                        )
                        .await?;
                        let vector = vectors
                            .pop()
                            .ok_or_else(|| "embedding response was empty".to_owned())?;
                        let results = crate::autocomplete::embeddings::search(&index, &vector, 5);
                        if results.is_empty() {
                            Err("no matching codebase chunks found".to_owned())
                        } else {
                            Ok(crate::autocomplete::embeddings::format_results(
                                &results, 9000,
                            ))
                        }
                    }
                    .await;
                    let _ = tx.send(WorkerEvent::CodebaseReady {
                        tab_id,
                        input: event_input,
                        result,
                    });
                });
                self.render_chat_full();
                return;
            }
        }

        if let Some(lookup) = &self.chat.symbol_lookup {
            if lookup.created.elapsed() < Duration::from_secs(8) {
                return;
            }
            self.chat.symbol_lookup = None;
        }
        let symbols: Vec<String> = mentions::parse_mentions(&input)
            .into_iter()
            .filter_map(|mention| match mention {
                Mention::Symbol(name) => Some(name),
                _ => None,
            })
            .collect();
        if !symbols.is_empty() {
            if let Some((document, revision, uri)) = self.active_lsp_document() {
                let id = self.alloc_id();
                self.chat.symbol_lookup = Some(crate::chat::PendingSymbolLookup {
                    input: input.clone(),
                    symbols: symbols.clone(),
                    document,
                    created: Instant::now(),
                });
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::ChatResolveSymbols,
                    },
                );
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Resolving symbols: {}…", symbols.join(", ")),
                    UiLocale::Zh => format!("正在解析符号：{}…", symbols.join(", ")),
                });
                self.render_chat_full();
                self.rpc.lsp_request(
                    id,
                    document,
                    revision,
                    "textDocument/documentSymbol",
                    json!({ "textDocument": { "uri": uri } }),
                );
                return;
            }
        }
        self.begin_chat_turn(input, Vec::new());
    }

    /// Handles `/goal` status and control subcommands, clearing the composer input.
    fn handle_goal_command(&mut self, rest: &str) {
        if self.active_acp_backend() {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "Goal mode is only available for the default Agent backend. Switch to the default Agent backend to use /goal."
                        .to_owned()
                }
                UiLocale::Zh => {
                    "Goal 模式仅适用于默认 Agent 后端，请先切换默认 Agent 后端。".to_owned()
                }
            });
            self.finish_goal_command();
            return;
        }
        let rest = rest.trim();
        if rest.is_empty() {
            let notice = match self.chat.session.current_goal() {
                Some(goal) => {
                    let phase = match self.locale {
                        UiLocale::En => goal.phase.as_str().to_owned(),
                        UiLocale::Zh => match goal.phase {
                            GoalPhase::Active => "进行中".to_owned(),
                            GoalPhase::Paused => "已暂停".to_owned(),
                            GoalPhase::Blocked => "已阻塞".to_owned(),
                            GoalPhase::Complete => "已完成".to_owned(),
                        },
                    };
                    let round = match (self.locale, goal.max_rounds) {
                        (UiLocale::En, Some(max)) => format!("round {}/{}", goal.rounds, max),
                        (UiLocale::En, None) => format!("round {}", goal.rounds),
                        (UiLocale::Zh, Some(max)) => format!("轮次 {}/{}", goal.rounds, max),
                        (UiLocale::Zh, None) => format!("轮次 {}", goal.rounds),
                    };
                    let mut message = match self.locale {
                        UiLocale::En => format!("Goal ({phase}): {} — {round}", goal.objective),
                        UiLocale::Zh => format!("目标（{phase}）：{} — {round}", goal.objective),
                    };
                    if let Some(reason) = goal
                        .blocker
                        .as_deref()
                        .map(str::trim)
                        .filter(|reason| !reason.is_empty())
                    {
                        let line = match self.locale {
                            UiLocale::En => format!("\nBlocked: {reason}"),
                            UiLocale::Zh => format!("\n阻塞：{reason}"),
                        };
                        message.push_str(&line);
                    }
                    message
                }
                None => no_goal_notice(self.locale),
            };
            self.chat.session.notice = Some(notice);
            self.finish_goal_command();
            return;
        }
        if rest.eq_ignore_ascii_case("pause") {
            let notice = match self.chat.session.current_goal().cloned() {
                Some(mut goal) => {
                    goal.phase = GoalPhase::Paused;
                    self.chat.session.set_goal(Some(goal));
                    match self.locale {
                        UiLocale::En => "Goal paused.".to_owned(),
                        UiLocale::Zh => "目标已暂停。".to_owned(),
                    }
                }
                None => no_goal_notice(self.locale),
            };
            self.chat.session.notice = Some(notice);
            self.finish_goal_command();
            return;
        }
        if rest.eq_ignore_ascii_case("resume") {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.resume_goal();
            return;
        }
        if rest.eq_ignore_ascii_case("clear") {
            self.chat.session.draft.clear();
            self.set_chat_input("");
            self.clear_goal();
            return;
        }
        let is_max = rest.eq_ignore_ascii_case("max")
            || rest
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("max "));
        if is_max {
            let arg = rest.get(4..).map(str::trim).unwrap_or("");
            let notice = if arg.is_empty() {
                match self.locale {
                    UiLocale::En => "Usage: /goal max <rounds>|off.".to_owned(),
                    UiLocale::Zh => "用法：/goal max <轮数>|off。".to_owned(),
                }
            } else if let Some(mut goal) = self.chat.session.current_goal().cloned() {
                if arg.eq_ignore_ascii_case("off")
                    || arg == "0"
                    || arg.eq_ignore_ascii_case("none")
                {
                    goal.max_rounds = None;
                    self.chat.session.set_goal(Some(goal));
                    match self.locale {
                        UiLocale::En => "Goal round limit disabled (unlimited).".to_owned(),
                        UiLocale::Zh => "已取消目标轮次上限（不限制轮数）。".to_owned(),
                    }
                } else if let Ok(limit) = arg.parse::<u32>() {
                    if limit == 0 || limit > 1_000_000 {
                        match self.locale {
                            UiLocale::En => "Usage: /goal max <rounds>|off.".to_owned(),
                            UiLocale::Zh => "用法：/goal max <轮数>|off。".to_owned(),
                        }
                    } else {
                        goal.max_rounds = Some(limit);
                        self.chat.session.set_goal(Some(goal));
                        match self.locale {
                            UiLocale::En => format!("Goal round limit set to {limit}."),
                            UiLocale::Zh => format!("目标轮次上限已设为 {limit}。"),
                        }
                    }
                } else {
                    match self.locale {
                        UiLocale::En => "Usage: /goal max <rounds>|off.".to_owned(),
                        UiLocale::Zh => "用法：/goal max <轮数>|off。".to_owned(),
                    }
                }
            } else {
                no_goal_notice(self.locale)
            };
            self.chat.session.notice = Some(notice);
            self.finish_goal_command();
            return;
        }
        let is_edit = rest.eq_ignore_ascii_case("edit")
            || rest
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("edit "));
        if is_edit {
            let objective = rest.get(5..).map(str::trim).unwrap_or("");
            let notice = if objective.is_empty() {
                match self.locale {
                    UiLocale::En => "Usage: /goal edit <objective>.".to_owned(),
                    UiLocale::Zh => "用法：/goal edit <目标>。".to_owned(),
                }
            } else if let Some(mut goal) = self.chat.session.current_goal().cloned() {
                goal.objective = objective.to_owned();
                self.chat.session.set_goal(Some(goal));
                match self.locale {
                    UiLocale::En => "Goal updated.".to_owned(),
                    UiLocale::Zh => "目标已更新。".to_owned(),
                }
            } else {
                no_goal_notice(self.locale)
            };
            self.chat.session.notice = Some(notice);
            self.finish_goal_command();
            return;
        }
        let locked_by_existing = self
            .chat
            .session
            .current_goal()
            .is_some_and(|goal| matches!(goal.phase, GoalPhase::Active | GoalPhase::Paused));
        if locked_by_existing {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => {
                    "A goal already exists. Use /goal edit <objective>, /goal pause, or /goal clear."
                        .to_owned()
                }
                UiLocale::Zh => {
                    "已存在目标。请使用 /goal edit <目标>、/goal pause 或 /goal clear。".to_owned()
                }
            });
            self.finish_goal_command();
            return;
        }
        let goal = GoalState::new(rest);
        self.chat.session.set_goal(Some(goal));
        self.chat.work_mode = crate::chat::WorkMode::Goal;
        self.save_tabs_state();
        self.chat.session.draft.clear();
        self.set_chat_input("");
        self.begin_chat_turn(rest.to_owned(), Vec::new());
    }

    fn finish_goal_command(&mut self) {
        self.chat.session.draft.clear();
        self.set_chat_input("");
        self.render_chat_full();
    }

    /// Continues an active Goal-mode goal after a completed turn until it completes, blocks,
    /// pauses, or reaches its round limit.
    pub(super) fn maybe_continue_goal_turn(&mut self) {
        if !self.chat.work_mode.is_goal()
            || self.active_acp_backend()
            || self.chat.session.streaming
            || self.chat.agent_turn_active
            || self.chat.pending_approval.is_some()
            || self.chat.session.current().pending_plan_review.is_some()
            || self.chat.subagents_active()
        {
            return;
        }
        let Some(mut goal) = self.chat.session.current_goal().cloned() else {
            return;
        };
        if !goal.is_active() {
            return;
        }
        if goal
            .max_rounds
            .is_some_and(|max| goal.rounds >= max)
        {
            goal.phase = GoalPhase::Blocked;
            goal.blocker = Some("Round limit reached.".to_owned());
            self.chat.session.set_goal(Some(goal));
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => "Goal blocked: round limit reached.".to_owned(),
                UiLocale::Zh => "目标已阻塞：已达到轮次上限。".to_owned(),
            });
            self.render_chat_full();
            return;
        }
        goal.rounds = goal.rounds.saturating_add(1);
        let rounds = goal.rounds;
        let round_label = match goal.max_rounds {
            Some(max) => format!("{rounds}/{max}"),
            None => rounds.to_string(),
        };
        let objective = goal.objective.clone();
        self.chat.session.set_goal(Some(goal));
        let prompt = format!(
            "Goal round {round_label} — continue working autonomously toward the goal objective:\n{objective}\n\nReview progress so far, take the next concrete step with tools, and call update_goal with action \"complete\" when fully achieved, or action \"block\" with a reason if you cannot proceed."
        );
        self.begin_goal_continuation_turn(prompt, rounds);
    }

    /// Starts an automatic goal continuation turn without auto-attaching the active editor
    /// selection/file (goal rounds are driven by the persisted objective, not editor context).
    fn begin_goal_continuation_turn(&mut self, prompt: String, round: u32) {
        if !self.validate_turn_model_support(false, true) {
            self.pause_active_goal();
            self.render_chat_full();
            return;
        }
        let _ = self.chat.session.auto_compact_if_needed();
        let Some((expanded, context)) = self.chat.session.prepare_user_turn_raw(&prompt) else {
            return;
        };
        self.chat.session.mark_last_user_goal_round(round);
        self.launch_prepared_turn(expanded, context, None);
    }

    pub(super) fn active_lsp_document(&self) -> Option<(u64, u64, String)> {
        let document = self.cursor.as_ref()?.document;
        if !self.has_attached_lsp(document) {
            return None;
        }
        let doc = self.docs.get(document)?;
        let path = doc.path.as_deref()?;
        Some((document, doc.revision, file_uri_from_path(path)))
    }

    pub(super) fn on_symbol_lookup_response(&mut self, msg: &Value) {
        let Some(lookup) = self.chat.symbol_lookup.take() else {
            return;
        };
        let lsp_result = msg.get("result").and_then(|result| result.get("result"));
        let mut resolved: Vec<(String, ContextItem)> = Vec::new();
        if let (Some(result), Some(doc)) = (lsp_result, self.docs.get(lookup.document)) {
            let encoding = self
                .lsp
                .get(&lookup.document)
                .and_then(|value| *value)
                .unwrap_or(LspEncoding::Utf16);
            let symbols = parse_lsp_document_symbols(result);
            let display = doc
                .path
                .as_deref()
                .map(|path| {
                    crate::autocomplete::lsp_context::format_display_path(
                        path,
                        self.workspace_root.as_deref(),
                    )
                })
                .unwrap_or_else(|| doc.name.clone());
            for wanted in &lookup.symbols {
                let found = symbols
                    .iter()
                    .find(|symbol| symbol.name.eq_ignore_ascii_case(wanted))
                    .or_else(|| {
                        let lower = wanted.to_lowercase();
                        symbols
                            .iter()
                            .find(|symbol| symbol.name.to_lowercase().contains(&lower))
                    });
                let Some(symbol) = found else {
                    continue;
                };
                let Some((start, end)) = lsp_range_to_chars(
                    doc,
                    (symbol.start_line, symbol.start_character),
                    (symbol.end_line, symbol.end_character),
                    encoding,
                ) else {
                    continue;
                };
                if end <= start {
                    continue;
                }
                let code = doc.rope.slice(start..end).to_string();
                let label = if symbol.start_line == symbol.end_line {
                    format!("{display}:{}", symbol.start_line + 1)
                } else {
                    format!(
                        "{display}:{}-{}",
                        symbol.start_line + 1,
                        symbol.end_line + 1
                    )
                };
                resolved.push((
                    wanted.clone(),
                    ContextItem {
                        label,
                        code: tools::truncate_output(&code, 12_000),
                        target: None,
                    },
                ));
            }
        }
        self.chat.session.notice = None;
        self.begin_chat_turn(lookup.input, resolved);
    }

    pub(in crate::host) fn chat_codebase_event(&mut self, input: String, result: Result<String, String>) {
        if !self
            .chat
            .codebase_lookup
            .as_ref()
            .is_some_and(|lookup| lookup.input == input)
        {
            return;
        }
        self.chat.codebase_lookup = None;
        if self.chat.session.streaming || self.chat.agent_turn_active {
            return;
        }
        let mut error = None;
        match result {
            Ok(code) => self.chat.session.attach_context(ContextItem {
                label: "codebase".to_owned(),
                code,
                target: None,
            }),
            Err(err) => error = Some(err),
        }
        self.begin_chat_turn(input, Vec::new());
        if let Some(err) = error {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!("@codebase: {err}"),
                UiLocale::Zh => format!("@codebase：{err}"),
            });
            self.render_chat_full();
        }
    }

    pub(super) fn begin_chat_turn(&mut self, input: String, resolved_symbols: Vec<(String, ContextItem)>) {
        self.chat.session.notice = None;
        let acp_command = self.acp_advertises_command(&input);
        let acp_backend = acp_backend_active(self);
        if !acp_backend
            && !acp_command
            && self.chat.work_mode.is_goal()
            && !input.trim().is_empty()
        {
            let needs_new_goal = self
                .chat
                .session
                .current_goal()
                .is_none_or(|goal| goal.phase == GoalPhase::Complete);
            if needs_new_goal {
                let goal = GoalState::new(input.trim());
                self.chat.session.set_goal(Some(goal));
            }
        }
        let mention_notice = if acp_command {
            None
        } else {
            self.resolve_mentions(&input, &resolved_symbols);
            let notice = self.chat.session.notice.take();
            self.auto_attach_context();
            notice
        };
        if !acp_backend
            && !self.validate_turn_model_support(
                !self.chat.session.attached_images.is_empty(),
                self.chat.is_agent_mode(),
            )
        {
            return;
        }
        let custom_commands = commands::load_commands(self.workspace_root.as_deref());
        self.chat.session.custom_commands =
            custom_commands.iter().map(|c| c.name.clone()).collect();
        let auto_compacted = if acp_command {
            None
        } else {
            self.chat.session.auto_compact_if_needed()
        };
        let turn_target = self.chat.session.attached.iter().find_map(|i| i.target);
        let prepared = if acp_command || (acp_backend && input.trim().is_empty()) {
            self.chat.session.prepare_user_turn_raw(&input)
        } else {
            self.chat
                .session
                .prepare_user_turn_with_commands(&input, &custom_commands)
        };
        let Some((expanded, context)) = prepared else {
            return;
        };
        if mention_notice.is_some() {
            self.chat.session.notice = mention_notice;
        }
        if let Some((summarized, kept)) = auto_compacted {
            self.chat.session.notice = Some(match self.locale {
                UiLocale::En => format!(
                    "Auto-compacted {summarized} older messages into a summary ({kept} kept)."
                ),
                UiLocale::Zh => {
                    format!("已自动将 {summarized} 条较早消息压缩为摘要（保留 {kept} 条）。")
                }
            });
        }
        if !acp_backend
            && !acp_command
            && matches!(self.chat.work_mode, crate::chat::WorkMode::Agent)
            && self.intercept_route_suggestion(&expanded, &context, turn_target)
        {
            return;
        }
        self.launch_prepared_turn(expanded, context, turn_target);
    }

    /// Starts a prepared turn (context/mentions already resolved) through the active backend.
    pub(in crate::host) fn launch_prepared_turn(
        &mut self,
        expanded: String,
        context: Vec<ContextItem>,
        turn_target: Option<ApplyTarget>,
    ) {
        self.chat.pending_apply_target = turn_target;
        self.chat.turn_expanded = expanded;
        self.chat.turn_context = context;
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.stream_thought.clear();
        self.chat.turn_started_at = Some(Instant::now());
        self.chat.tool_batch_started_at = None;
        self.chat.session.begin_stream();
        start_active_turn(self, seq);
    }

    /// Shared model capability check used by both new turns and retries (checked before
    /// mutating stored history). Sets localized error and renders when unsupported.
    pub(in crate::host) fn validate_turn_model_support(
        &mut self,
        has_images: bool,
        require_tools: bool,
    ) -> bool {
        if let Some(model) = self.active_saved_model_profile() {
            if has_images && !model.input_image {
                self.chat.session.last_error = Some(match self.locale {
                    UiLocale::En => {
                        "The active model does not support image input. Enable \"Image\" for this model in panel settings or remove the attached image.".to_owned()
                    }
                    UiLocale::Zh => {
                        "当前模型不支持图片输入。请在面板设置中为该模型勾选“图片”，或移除附加的图片。".to_owned()
                    }
                });
                self.render_chat_full();
                return false;
            }
            if !model.input_text && !has_images {
                self.chat.session.last_error = Some(match self.locale {
                    UiLocale::En => {
                        "The active model does not support text input; attach an image instead."
                            .to_owned()
                    }
                    UiLocale::Zh => "当前模型不支持文本输入，请附加图片后再发送。".to_owned(),
                });
                self.render_chat_full();
                return false;
            }
        }
        if require_tools && !self.config.supports_tools() {
            self.chat.session.last_error = Some(match self.locale {
                UiLocale::En => {
                    "The active model does not advertise tool support (supported_parameters lacks \"tools\"). Switch to Chat mode or choose another model.".to_owned()
                }
                UiLocale::Zh => {
                    "当前模型的 supported_parameters 未声明 \"tools\"，不支持 Agent 工具调用。请切换到 Chat 模式或更换模型。".to_owned()
                }
            });
            self.render_chat_full();
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::is_goal_control_command;

    #[test]
    fn goal_control_commands_are_limited_to_non_turn_actions() {
        assert!(is_goal_control_command("/goal"));
        assert!(is_goal_control_command("  /GOAL   pause "));
        assert!(is_goal_control_command("/goal resume"));
        assert!(is_goal_control_command("/goal clear"));
        assert!(is_goal_control_command("/goal max 10"));
        assert!(is_goal_control_command("/goal max off"));
        assert!(is_goal_control_command("/goal edit new objective"));
        assert!(!is_goal_control_command("/goal Ship feature"));
        assert!(!is_goal_control_command("/goal pause extra"));
        assert!(!is_goal_control_command("/plan"));
        assert!(!is_goal_control_command("hello /goal"));
    }
}
