//! Routing of default-agent turns to configured ACP agents via role heuristics, an optional
//! decision model, or a deferred suggestion card.

use serde_json::Value;

use crate::autocomplete::WorkerEvent;
use crate::chat::llm::{ChatModelConfig};
use crate::chat::panel_settings::{apply_profile_to_config, default_provider_profiles};
use crate::chat::routing::{AcpRouteAgent, AcpRoutingConfig, RouteSuggestion, RoutingMode};
use crate::chat::session::{ApplyTarget, ChatMessage, ContextItem};
use crate::chat::PendingRoute;
use crate::host::{Engine, PendingRpcEntry, PendingRpcRequest};
use crate::{log_debug, log_warn};

use super::acp_prompt_blocks;

enum ParsedDecision {
    Delegate(RouteSuggestion),
    Default,
    Invalid,
}

fn pick_route_agent<'a>(
    routing: &'a AcpRoutingConfig,
    requested_agent: Option<&str>,
    requested_role: Option<&str>,
) -> Option<&'a AcpRouteAgent> {
    let enabled = routing.enabled_agents();
    if let Some(query) = requested_agent
        .map(str::trim)
        .filter(|query| !query.is_empty())
    {
        if let Some(agent) = enabled.iter().copied().find(|agent| agent.matches(query)) {
            return Some(agent);
        }
    }
    if let Some(role) = requested_role
        .map(str::trim)
        .filter(|role| !role.is_empty())
    {
        let matching: Vec<&AcpRouteAgent> = enabled
            .iter()
            .copied()
            .filter(|agent| agent.has_role(role))
            .collect();
        if let Some(agent) = matching
            .iter()
            .find(|agent| agent.is_default)
            .or_else(|| matching.first())
        {
            return Some(*agent);
        }
    }
    None
}

fn parse_route_decision(routing: &AcpRoutingConfig, text: &str) -> ParsedDecision {
    let trimmed = text.trim();
    let json_text = trimmed
        .find('{')
        .and_then(|start| trimmed.rfind('}').map(|end| &trimmed[start..=end]))
        .unwrap_or(trimmed);
    let Ok(value) = serde_json::from_str::<Value>(json_text) else {
        return ParsedDecision::Invalid;
    };
    let action = value
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "default" | "none" | "decline" => ParsedDecision::Default,
        "delegate" | "route" | "acp" => {
            let agent_query = value
                .get("agent")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let role_query = value
                .get("role")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            let Some(agent) = pick_route_agent(routing, agent_query, role_query) else {
                return ParsedDecision::Invalid;
            };
            let query = agent
                .label
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(&agent.preset)
                .to_owned();
            let role = role_query
                .map(|role| role.to_ascii_lowercase())
                .filter(|role| !role.is_empty() && agent.has_role(role));
            let reason = value
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned();
            ParsedDecision::Delegate(RouteSuggestion {
                agent: query,
                label: agent.display_name(),
                role,
                reason: clip_route_text(&reason, 200),
            })
        }
        _ => ParsedDecision::Invalid,
    }
}

fn clip_route_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

fn heuristic_route_suggestion(
    routing: &AcpRoutingConfig,
    input: &str,
) -> Option<RouteSuggestion> {
    let lower = input.to_ascii_lowercase();
    let enabled = routing.enabled_agents();
    if enabled.is_empty() {
        return None;
    }
    let keywords: &[(&str, &[&str])] = &[
        (
            "review",
            &[
                "review",
                "code review",
                "pull request",
                "审查",
                "评审",
                "检查代码",
            ],
        ),
        (
            "coding",
            &[
                "implement",
                "fix",
                "refactor",
                "add feature",
                "write code",
                "bug",
                "实现",
                "修复",
                "重构",
                "写代码",
                "修改代码",
            ],
        ),
        (
            "research",
            &[
                "research",
                "investigate",
                "analyze",
                "explain the repo",
                "分析",
                "调研",
                "研究",
            ],
        ),
        ("testing", &["test", "tests", "unit test", "测试", "用例"]),
        ("docs", &["document", "documentation", "readme", "文档", "注释"]),
    ];
    for (role, needles) in keywords {
        let matching: Vec<&AcpRouteAgent> = enabled
            .iter()
            .copied()
            .filter(|agent| agent.has_role(role))
            .collect();
        if matching.is_empty() || !needles.iter().any(|needle| lower.contains(needle)) {
            continue;
        }
        let agent = matching
            .iter()
            .find(|agent| agent.is_default)
            .or_else(|| matching.first())?;
        let query = agent
            .label
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&agent.preset)
            .to_owned();
        return Some(RouteSuggestion {
            agent: query,
            label: agent.display_name(),
            role: Some((*role).to_owned()),
            reason: format!("Matches configured role: {role}"),
        });
    }
    None
}

fn route_decision_messages(routing: &AcpRoutingConfig, input: &str) -> Vec<ChatMessage> {
    let candidates: Vec<String> = routing
        .enabled_agents()
        .iter()
        .map(|agent| {
            format!(
                "- agent: {} (preset: {}), roles: {}",
                agent.display_name(),
                agent.preset,
                agent.roles.join(", ")
            )
        })
        .collect();
    let system = "You route coding requests inside the Winc editor to specialized ACP agents. Decide whether the request should be handled by the configured default agent or delegated to one of the listed ACP agents. Reply ONLY with compact JSON: {\"action\":\"delegate\",\"agent\":\"<listed agent preset or label>\",\"role\":\"<role or empty>\",\"reason\":\"<short reason>\"} or {\"action\":\"default\",\"reason\":\"<short reason>\"}. Only delegate when an agent's roles clearly match the request.";
    let user = format!(
        "User request:\n{}\n\nConfigured ACP agents:\n{}\n\nChoose delegate or default.",
        clip_route_text(input.trim(), 4000),
        candidates.join("\n")
    );
    vec![
        ChatMessage::new("system", system),
        ChatMessage::new("user", user),
    ]
}

impl Engine {
    fn decision_model_config(&self, routing: &AcpRoutingConfig) -> Option<ChatModelConfig> {
        let choice = routing
            .decision_model
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())?;
        if choice.eq_ignore_ascii_case("active") {
            return Some(ChatModelConfig::resolve(&self.config));
        }
        let profiles = self
            .panel_settings
            .as_ref()
            .and_then(|saved| saved.provider_profiles.clone())
            .unwrap_or_else(|| default_provider_profiles(&self.config));
        let profile = profiles.iter().find(|profile| profile.id == choice)?;
        let mut config = self.config.clone();
        apply_profile_to_config(profile, &mut config);
        Some(ChatModelConfig::resolve(&config))
    }

    fn start_route_decision(
        &mut self,
        seq: u64,
        cfg: ChatModelConfig,
        messages: Vec<ChatMessage>,
    ) {
        match cfg.api_key_secret.clone() {
            Some(key_name) => {
                let id = self.alloc_id();
                self.pending.insert(
                    id,
                    PendingRpcEntry {
                        sent_at: tokio::time::Instant::now(),
                        tab_id: self.active_tab_id,
                        request: PendingRpcRequest::RouteDecisionGetSecret {
                            seq,
                            cfg,
                            messages,
                        },
                    },
                );
                self.rpc.get_secret(id, &key_name);
            }
            None => self.spawn_route_decision_task(seq, cfg, String::new(), messages),
        }
    }

    pub(in crate::host) fn spawn_route_decision_task(
        &mut self,
        seq: u64,
        cfg: ChatModelConfig,
        key: String,
        messages: Vec<ChatMessage>,
    ) {
        let Some(client) = self.chat_client.clone() else {
            self.route_decision_event(
                seq,
                Err("chat HTTP client unavailable for routing decision.".to_owned()),
            );
            return;
        };
        let tx = self.worker_tx.clone();
        let tab_id = self.active_tab_id;
        tokio::spawn(async move {
            let result = client
                .chat_stream(&cfg, &key, &messages, None, None, |_| {})
                .await
                .map(|turn| turn.content)
                .map_err(|err| format!("{}: {}", err.short_label(), err.detail()));
            let _ = tx.send(WorkerEvent::RouteDecision {
                tab_id,
                seq,
                result,
            });
        });
    }

    /// Intercepts a prepared default-agent turn and shows a routing suggestion card when a
    /// configured ACP route matches (or when a decision model is evaluating).
    pub(in crate::host) fn intercept_route_suggestion(
        &mut self,
        expanded: &str,
        context: &[ContextItem],
        turn_target: Option<ApplyTarget>,
    ) -> bool {
        let routing = self.acp_routing();
        if routing.mode == RoutingMode::Manual
            || !routing.has_configured_agents()
            || expanded.trim().is_empty()
        {
            return false;
        }
        let heuristic = heuristic_route_suggestion(&routing, expanded);
        let model_cfg = self.decision_model_config(&routing);
        if model_cfg.is_none() && heuristic.is_none() {
            return false;
        }
        self.chat.route_seq = self.chat.route_seq.wrapping_add(1);
        let seq = self.chat.route_seq;
        let evaluating = model_cfg.is_some();
        let messages = if evaluating {
            Some(route_decision_messages(&routing, expanded))
        } else {
            None
        };
        self.chat.pending_route = Some(PendingRoute {
            seq,
            expanded: expanded.to_owned(),
            context: context.to_vec(),
            turn_target,
            suggestion: heuristic,
            evaluating,
        });
        self.set_chat_input("");
        self.render_chat_full();
        if let (Some(cfg), Some(messages)) = (model_cfg, messages) {
            log_debug!("routing decision model start seq={}", seq);
            self.start_route_decision(seq, cfg, messages);
        }
        true
    }

    fn continue_pending_route_default(&mut self) {
        let Some(pending) = self.chat.pending_route.take() else {
            return;
        };
        self.chat.route_seq = self.chat.route_seq.wrapping_add(1);
        self.launch_prepared_turn(pending.expanded, pending.context, pending.turn_target);
    }

    pub(in crate::host) fn route_decision_event(
        &mut self,
        seq: u64,
        result: Result<String, String>,
    ) {
        if seq != self.chat.route_seq {
            return;
        }
        let Some(pending) = self.chat.pending_route.as_ref() else {
            return;
        };
        if pending.seq != seq || !pending.evaluating {
            return;
        }
        let fallback = pending.suggestion.clone();
        let outcome = match &result {
            Ok(text) => parse_route_decision(&self.acp_routing(), text),
            Err(err) => {
                log_warn!("routing decision model failed: {}", err);
                ParsedDecision::Invalid
            }
        };
        match outcome {
            ParsedDecision::Delegate(suggestion) => {
                if let Some(pending) = self.chat.pending_route.as_mut() {
                    pending.evaluating = false;
                    pending.suggestion = Some(suggestion);
                }
                self.render_chat_full();
            }
            ParsedDecision::Default => {
                self.continue_pending_route_default();
            }
            ParsedDecision::Invalid => {
                if fallback.is_some() {
                    if let Some(pending) = self.chat.pending_route.as_mut() {
                        pending.evaluating = false;
                    }
                    self.render_chat_full();
                } else {
                    self.continue_pending_route_default();
                }
            }
        }
    }

    /// Handles the routing suggestion card buttons: use the suggested ACP agent or keep default.
    pub(in crate::host) fn route_accept_suggestion(&mut self, use_acp: bool) {
        let Some(pending) = self.chat.pending_route.take() else {
            return;
        };
        self.chat.route_seq = self.chat.route_seq.wrapping_add(1);
        if !use_acp {
            self.launch_prepared_turn(pending.expanded, pending.context, pending.turn_target);
            return;
        }
        let Some(suggestion) = pending.suggestion else {
            self.launch_prepared_turn(pending.expanded, pending.context, pending.turn_target);
            return;
        };
        let blocks = acp_prompt_blocks(self, &pending.expanded, &pending.context);
        self.chat.pending_apply_target = pending.turn_target;
        self.chat.turn_expanded = pending.expanded.clone();
        self.chat.turn_context = pending.context;
        self.chat.next_seq = self.chat.next_seq.wrapping_add(1);
        let seq = self.chat.next_seq;
        self.chat.stream_seq = seq;
        self.chat.session.begin_stream();
        self.chat.agent_turn_active = false;
        self.chat.pending_tool_calls.clear();
        self.chat.agent_in_flight.clear();
        self.chat.pending_approval = None;
        log_debug!("routing delegated turn seq={seq} agent={}", suggestion.label);
        match self.start_delegated_acp_task(
            Some(&suggestion.agent),
            suggestion.role.as_deref(),
            pending.expanded.clone(),
            blocks,
            None,
        ) {
            Ok(_) => {
                self.set_chat_input("");
                self.render_chat_full();
            }
            Err(err) => {
                let message = match self.locale {
                    crate::i18n::UiLocale::En => {
                        format!("Could not delegate to ACP agent: {err}")
                    }
                    crate::i18n::UiLocale::Zh => format!("无法委派给 ACP Agent：{err}"),
                };
                self.finish_chat_error(message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routing_config() -> AcpRoutingConfig {
        AcpRoutingConfig {
            mode: RoutingMode::Suggest,
            decision_model: None,
            agents: vec![
                AcpRouteAgent {
                    preset: "codex".into(),
                    label: Some("Reviewer".into()),
                    roles: vec!["review".into()],
                    command: None,
                    init_command: None,
                    enabled: true,
                    is_default: true,
                },
                AcpRouteAgent {
                    preset: "opencode".into(),
                    label: Some("Coder".into()),
                    roles: vec!["coding".into()],
                    command: None,
                    init_command: None,
                    enabled: true,
                    is_default: false,
                },
            ],
        }
    }

    #[test]
    fn heuristic_matches_configured_roles() {
        let routing = routing_config();
        let review = heuristic_route_suggestion(&routing, "Please review this patch")
            .expect("review suggestion");
        assert_eq!(review.agent, "Reviewer");
        assert_eq!(review.label, "Reviewer");
        assert_eq!(review.role.as_deref(), Some("review"));
        assert!(review.reason.contains("review"));
        let coding = heuristic_route_suggestion(&routing, "Refactor the parser module")
            .expect("coding suggestion");
        assert_eq!(coding.label, "Coder");
        assert_eq!(coding.role.as_deref(), Some("coding"));
        assert!(heuristic_route_suggestion(&routing, "hello there").is_none());
    }

    #[test]
    fn parses_decision_model_json() {
        let routing = routing_config();
        let parsed = parse_route_decision(
            &routing,
            "```json\n{\"action\":\"delegate\",\"agent\":\"codex\",\"role\":\"review\",\"reason\":\"needs review\"}\n```",
        );
        match parsed {
            ParsedDecision::Delegate(suggestion) => {
                assert_eq!(suggestion.agent, "Reviewer");
                assert_eq!(suggestion.label, "Reviewer");
                assert_eq!(suggestion.role.as_deref(), Some("review"));
                assert_eq!(suggestion.reason, "needs review");
            }
            _ => panic!("expected delegate decision"),
        }
        assert!(matches!(
            parse_route_decision(&routing, "{\"action\":\"default\",\"reason\":\"simple\"}"),
            ParsedDecision::Default
        ));
        assert!(matches!(
            parse_route_decision(&routing, "not json"),
            ParsedDecision::Invalid
        ));
        assert!(matches!(
            parse_route_decision(&routing, "{\"action\":\"delegate\",\"agent\":\"missing\"}"),
            ParsedDecision::Invalid
        ));
        let by_role = parse_route_decision(
            &routing,
            "{\"action\":\"delegate\",\"role\":\"coding\",\"reason\":\"implementation\"}",
        );
        assert!(matches!(
            by_role,
            ParsedDecision::Delegate(RouteSuggestion { ref label, .. }) if label == "Coder"
        ));
    }
}
