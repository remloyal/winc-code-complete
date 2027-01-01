use super::*;

use crate::agents::{
    Agents, CustomAgent, NodeTools, PrepareContext, PrepareError, PrepareSettings, Readiness, Target,
};
use crate::chat::{AgentCatalogEntry, CustomAgentDraft};

fn is_builtin_preset_id(id: &str) -> bool {
    let normalized = crate::config::normalize_acp_agent_preset(id);
    normalized != "custom"
        && crate::chat::panel_settings::ACP_AGENT_VALUES.contains(&normalized.as_str())
}

fn readiness_key(readiness: Readiness) -> &'static str {
    match readiness {
        Readiness::Cached => "cached",
        Readiness::OnPath => "on_path",
        Readiness::Downloads => "downloads",
        Readiness::NeedsNode => "needs_node",
        Readiness::Unsupported => "unsupported",
    }
}

fn join_command(program: &str, args: &[String]) -> String {
    let mut line = program.trim().to_owned();
    for arg in args {
        line.push(' ');
        line.push_str(arg);
    }
    line
}

fn catalog_entry(
    agents: &Agents,
    info: &crate::agents::AgentInfo,
    readiness: Readiness,
    target: &Target,
) -> AgentCatalogEntry {
    let custom_id = crate::agents::is_custom_id(&info.id);
    let custom_agent = if custom_id {
        agents.custom_store().get(&info.id).ok().flatten()
    } else {
        None
    };
    let (source_kind, source_detail, command) = match &info.source {
        crate::agents::Source::Binary { .. } => {
            let binary = target.binary(&info.distribution);
            let detail = binary.map(|binary| binary.archive.clone()).unwrap_or_default();
            let command = binary
                .map(|binary| join_command(&binary.cmd, &binary.args))
                .unwrap_or_default();
            ("binary", detail, command)
        }
        crate::agents::Source::Npm { package, .. } => {
            let spec = crate::agents::distribution::pin_package(package, &info.version)
                .map(|pinned| pinned.spec)
                .unwrap_or_else(|_| package.clone());
            let command = info
                .distribution
                .npx
                .as_ref()
                .map(|npx| join_command(&format!("npx -y {spec}"), &npx.args))
                .unwrap_or_default();
            ("npm", package.clone(), command)
        }
        crate::agents::Source::Custom { command } => {
            let actual = custom_agent
                .as_ref()
                .map(|agent| agent.command.clone())
                .unwrap_or_else(|| command.clone());
            let args = custom_agent
                .as_ref()
                .map(|agent| agent.args.clone())
                .unwrap_or_default();
            ("custom", actual.clone(), join_command(&actual, &args))
        }
        crate::agents::Source::Unknown => ("unknown", String::new(), String::new()),
    };
    let name = if info.name.trim().is_empty() {
        info.id.clone()
    } else {
        info.name.clone()
    };
    AgentCatalogEntry {
        id: info.id.clone(),
        name,
        description: info.description.clone(),
        version: info.version.clone(),
        source_kind: source_kind.to_owned(),
        source_detail,
        command,
        readiness: readiness_key(readiness).to_owned(),
        custom: custom_id && info.id != "custom",
    }
}

fn parse_custom_args(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn format_agent_progress(progress: &crate::agents::Progress, locale: UiLocale) -> String {
    let message = progress.message.trim();
    let base = if message.is_empty() {
        match locale {
            UiLocale::En => "Working…".to_owned(),
            UiLocale::Zh => "处理中…".to_owned(),
        }
    } else {
        message.to_owned()
    };
    match (progress.downloaded, progress.total.filter(|total| *total > 0)) {
        (Some(downloaded), Some(total)) => {
            let percent = downloaded.saturating_mul(100) / total;
            format!("{base} · {percent}%")
        }
        (Some(downloaded), None) => format!("{base} · {downloaded} B"),
        _ => base,
    }
}

#[cfg(windows)]
fn quote_shell_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_owned();
    }
    if arg.chars().any(|ch| {
        ch.is_whitespace() || matches!(ch, '"' | '&' | '|' | '<' | '>' | '^' | '(' | ')')
    }) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_owned()
    }
}

#[cfg(not(windows))]
fn quote_shell_arg(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./:@%+=,".contains(ch))
    {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn shell_command_line(program: &str, args: &[String]) -> String {
    let mut line = quote_shell_arg(program.trim());
    for arg in args {
        line.push(' ');
        line.push_str(&quote_shell_arg(arg));
    }
    line
}

impl Engine {
    /// Builds the registry/custom agent catalog from the on-disk cache and custom store.
    pub(in crate::host) fn cached_agent_catalog(&self) -> Vec<AgentCatalogEntry> {
        let target = Target::current();
        let node = NodeTools::detect();
        let path_dirs = crate::agents::readiness::path_folders();
        let mut entries = Vec::new();
        for info in self.agents.cached_list() {
            if is_builtin_preset_id(&info.id) {
                continue;
            }
            let readiness =
                self.agents
                    .readiness_with_tools(&info, &target, &node, &path_dirs);
            entries.push(catalog_entry(&self.agents, &info, readiness, &target));
        }
        entries
    }

    pub(in crate::host) fn reload_agent_catalog(&mut self) {
        let catalog = self.cached_agent_catalog();
        self.chat.agent_catalog = catalog;
    }

    fn catalog_display_name(&self, id: &str) -> String {
        self.chat
            .agent_catalog
            .iter()
            .find(|entry| entry.id.eq_ignore_ascii_case(id))
            .map(|entry| entry.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| page::acp_agent_label(id, self.locale))
    }

    pub(in crate::host) fn catalog_agent_label(&self, id: &str) -> Option<String> {
        let normalized = crate::config::normalize_acp_agent_preset(id);
        self.chat
            .agent_catalog
            .iter()
            .find(|entry| {
                entry.id.eq_ignore_ascii_case(id.trim())
                    || entry.id.eq_ignore_ascii_case(&normalized)
            })
            .map(|entry| entry.name.clone())
            .filter(|name| !name.trim().is_empty())
    }

    /// Handles settings actions for the Agent registry section; returns true when consumed.
    pub(in crate::host) fn handle_agent_catalog_action(&mut self, id: &str) -> bool {
        match id {
            "acp_agents_refresh" => {
                self.start_agents_refresh();
                return true;
            }
            "acp_agent_cancel_install" => {
                self.chat.agents_install_confirm = None;
                self.render_chat_full();
                return true;
            }
            "acp_custom_new" => {
                self.chat.custom_agent_draft = Some(CustomAgentDraft::default());
                self.chat.custom_agents_error = None;
                self.render_chat_full();
                self.sync_settings_inputs();
                return true;
            }
            "acp_custom_save" => {
                self.save_custom_agent_form();
                return true;
            }
            "acp_custom_cancel" => {
                self.chat.custom_agent_draft = None;
                self.chat.custom_agents_error = None;
                self.render_chat_full();
                self.sync_settings_inputs();
                return true;
            }
            _ => {}
        }
        if let Some(rest) = id.strip_prefix("acp_agent_use:") {
            if let Ok(index) = rest.parse::<usize>() {
                if let Some(entry) = self.chat.agent_catalog.get(index).cloned() {
                    self.apply_agent_choice("acp", Some(&entry.id));
                }
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("acp_agent_install:") {
            if let Ok(index) = rest.parse::<usize>() {
                self.confirm_install_prompt(index);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("acp_agent_confirm_install:") {
            if let Ok(index) = rest.parse::<usize>() {
                self.start_agent_install(index);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("acp_custom_edit:") {
            if let Ok(index) = rest.parse::<usize>() {
                self.edit_custom_agent(index);
            }
            return true;
        }
        if let Some(rest) = id.strip_prefix("acp_custom_delete:") {
            if let Ok(index) = rest.parse::<usize>() {
                self.delete_custom_agent(index);
            }
            return true;
        }
        false
    }

    fn confirm_install_prompt(&mut self, index: usize) {
        let Some(entry) = self.chat.agent_catalog.get(index).cloned() else {
            return;
        };
        if entry.custom || self.chat.agents_installing.is_some() {
            return;
        }
        self.chat.agents_install_confirm = Some(entry.id);
        self.chat.agents_error = None;
        self.render_chat_full();
    }

    fn start_agent_install(&mut self, index: usize) {
        let Some(entry) = self.chat.agent_catalog.get(index).cloned() else {
            return;
        };
        if entry.custom || self.chat.agents_install_confirm.as_deref() != Some(entry.id.as_str()) {
            return;
        }
        if self.chat.agents_installing.is_some() {
            return;
        }
        self.chat.agents_install_confirm = None;
        self.chat.agents_error = None;
        self.chat.agents_installing = Some(entry.id.clone());
        self.chat.agents_install_progress = Some(match self.locale {
            UiLocale::En => "Preparing…".to_owned(),
            UiLocale::Zh => "准备中…".to_owned(),
        });
        let agents = self.agents.clone();
        let tx = self.worker_tx.clone();
        let agent_id = entry.id;
        let workspace = self.workspace_root.clone();
        tokio::spawn(async move {
            let context = PrepareContext::new(PrepareSettings::default(), workspace);
            let progress_tx = tx.clone();
            let progress_id = agent_id.clone();
            let result = agents
                .prepare(
                    &agent_id,
                    &context,
                    true,
                    move |progress| {
                        let _ = progress_tx.send(WorkerEvent::AgentInstallProgress {
                            agent_id: progress_id.clone(),
                            progress,
                        });
                    },
                    || false,
                )
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            let _ = tx.send(WorkerEvent::AgentInstallDone { agent_id, result });
        });
        self.render_chat_full();
    }

    pub(in crate::host) fn start_agents_refresh(&mut self) {
        if self.chat.agents_loading {
            return;
        }
        self.chat.agents_loading = true;
        self.chat.agents_error = None;
        let agents = self.agents.clone();
        let tx = self.worker_tx.clone();
        tokio::spawn(async move {
            let result = agents
                .refresh_registry()
                .await
                .map(|_| ())
                .map_err(|error| error.to_string());
            let _ = tx.send(WorkerEvent::AgentRegistryRefreshed { result });
        });
        self.render_chat_full();
    }

    pub(in crate::host) fn agent_registry_event(&mut self, result: Result<(), String>) {
        self.chat.agents_loading = false;
        match result {
            Ok(()) => {
                self.reload_agent_catalog();
                self.chat.agents_error = None;
                let count = self.chat.agent_catalog.len();
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Agent registry refreshed ({count} agent(s))."),
                    UiLocale::Zh => format!("Agent 列表已刷新（{count} 个 Agent）。"),
                });
            }
            Err(error) => {
                self.chat.agents_error = Some(error);
            }
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(in crate::host) fn agent_install_progress_event(
        &mut self,
        agent_id: &str,
        progress: &crate::agents::Progress,
    ) {
        if self.chat.agents_installing.as_deref() != Some(agent_id) {
            return;
        }
        let text = format_agent_progress(progress, self.locale);
        if self.chat.agents_install_progress.as_deref() == Some(text.as_str()) {
            return;
        }
        self.chat.agents_install_progress = Some(text);
        if self.chat.open {
            self.render_chat_full();
        }
    }

    pub(in crate::host) fn agent_install_done_event(
        &mut self,
        agent_id: &str,
        result: Result<(), String>,
    ) {
        if self.chat.agents_installing.as_deref() != Some(agent_id) {
            return;
        }
        self.chat.agents_installing = None;
        self.chat.agents_install_progress = None;
        let name = self.catalog_display_name(agent_id);
        self.reload_agent_catalog();
        match result {
            Ok(()) => {
                self.chat.agents_error = None;
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Agent ready: {name}"),
                    UiLocale::Zh => format!("Agent 已就绪：{name}"),
                });
            }
            Err(error) => {
                self.chat.agents_error = Some(match self.locale {
                    UiLocale::En => format!("Install failed for {name}: {error}"),
                    UiLocale::Zh => format!("安装 {name} 失败：{error}"),
                });
            }
        }
        if self.chat.open {
            self.render_chat_full();
        }
    }

    fn edit_custom_agent(&mut self, index: usize) {
        let Some(entry) = self.chat.agent_catalog.get(index).cloned() else {
            return;
        };
        if !entry.custom {
            return;
        }
        match self.agents.custom_store().get(&entry.id) {
            Ok(Some(agent)) => {
                self.chat.custom_agent_draft = Some(CustomAgentDraft {
                    editing_id: Some(agent.id.clone()),
                    name: agent.name.clone(),
                    command: agent.command.clone(),
                    args: agent.args.join("\n"),
                });
                self.chat.custom_agents_error = None;
            }
            Ok(None) => {
                self.chat.custom_agents_error =
                    Some(format!("custom agent not found: {}", entry.id));
            }
            Err(error) => self.chat.custom_agents_error = Some(error.to_string()),
        }
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    fn delete_custom_agent(&mut self, index: usize) {
        let Some(entry) = self.chat.agent_catalog.get(index).cloned() else {
            return;
        };
        if !entry.custom {
            return;
        }
        match self.agents.custom_store().delete(&entry.id) {
            Ok(true) => {
                if self
                    .chat
                    .custom_agent_draft
                    .as_ref()
                    .and_then(|draft| draft.editing_id.as_deref())
                    == Some(entry.id.as_str())
                {
                    self.chat.custom_agent_draft = None;
                }
                if self.chat.agents_install_confirm.as_deref() == Some(entry.id.as_str()) {
                    self.chat.agents_install_confirm = None;
                }
                self.reload_agent_catalog();
                self.chat.custom_agents_error = None;
                let name = if entry.name.trim().is_empty() {
                    entry.id.clone()
                } else {
                    entry.name.clone()
                };
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Deleted custom agent: {name}"),
                    UiLocale::Zh => format!("已删除自定义 Agent：{name}"),
                });
            }
            Ok(false) => {
                self.chat.custom_agents_error =
                    Some(format!("custom agent not found: {}", entry.id));
            }
            Err(error) => self.chat.custom_agents_error = Some(error.to_string()),
        }
        self.render_chat_full();
    }

    fn save_custom_agent_form(&mut self) {
        let Some(draft) = self.chat.custom_agent_draft.clone() else {
            return;
        };
        let editing = draft.editing_id.clone();
        let env = editing
            .as_deref()
            .and_then(|id| self.agents.custom_store().get(id).ok().flatten())
            .map(|agent| agent.env)
            .unwrap_or_default();
        let agent = CustomAgent {
            id: editing.clone().unwrap_or_default(),
            name: draft.name.trim().to_owned(),
            command: draft.command.trim().to_owned(),
            args: parse_custom_args(&draft.args),
            env,
        };
        let result = match editing.as_deref() {
            Some(id) => self.agents.custom_store().update(id, agent),
            None => self.agents.custom_store().create(agent),
        };
        match result {
            Ok(saved) => {
                self.chat.custom_agent_draft = None;
                self.chat.custom_agents_error = None;
                self.reload_agent_catalog();
                let name = saved.label();
                self.chat.session.notice = Some(match self.locale {
                    UiLocale::En => format!("Saved custom agent: {name}"),
                    UiLocale::Zh => format!("已保存自定义 Agent：{name}"),
                });
            }
            Err(error) => {
                self.chat.custom_agents_error = Some(error.to_string());
            }
        }
        self.render_chat_full();
        self.sync_settings_inputs();
    }

    /// Updates the custom agent form draft from `winc/input` without re-rendering inputs.
    pub(in crate::host) fn apply_agent_registry_input(
        &mut self,
        id: &str,
        value: &str,
    ) -> bool {
        if !matches!(id, "acp_custom_name" | "acp_custom_command" | "acp_custom_args") {
            return false;
        }
        if let Some(draft) = self.chat.custom_agent_draft.as_mut() {
            match id {
                "acp_custom_name" => draft.name = value.to_owned(),
                "acp_custom_command" => draft.command = value.to_owned(),
                "acp_custom_args" => draft.args = value.to_owned(),
                _ => {}
            }
        }
        true
    }

    /// Prepares the active non-preset ACP agent (custom:<id> or cached registry agent)
    /// synchronously without touching the network, applying `acp_init_command` when set.
    pub(in crate::host) fn prepared_acp_launch(
        &self,
    ) -> Result<(crate::acp::Launch, String), PrepareError> {
        let agent_id = self.active_acp_agent();
        let context = PrepareContext::new(PrepareSettings::default(), self.workspace_root.clone());
        let prepared = self.agents.prepare_cached(&agent_id, &context)?;
        let acp_config = self.active_acp_config();
        let mut env = prepared.env.clone();
        for (name, value) in acp_config.acp_environment() {
            if !env
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(&name))
            {
                env.push((name, value));
            }
        }
        let command_line = shell_command_line(&prepared.program, &prepared.args);
        let mut launch = prepared;
        launch.env = env.clone();
        let display = if let Some(line) = acp_config.acp_launch_line(&command_line) {
            let mut shell = crate::acp::launch_for_shell_line(&line);
            shell.env = env;
            launch = shell;
            line
        } else {
            command_line
        };
        Ok((launch, display))
    }

    /// Terminal sign-in launch for the active ACP agent, including custom/registry agents.
    pub(in crate::host) fn acp_terminal_auth_launch(
        &self,
        extra_args: &[String],
        extra_env: &[(String, String)],
    ) -> Result<crate::acp::TerminalLaunch, String> {
        let acp_config = self.active_acp_config();
        if acp_config.acp_command_line().is_some() {
            return acp_config.acp_terminal_auth_launch(extra_args, extra_env);
        }
        if self.active_acp_agent() == "custom" {
            return Err("ACP agent command is not configured".to_owned());
        }
        let (prepared, _) = self.prepared_acp_launch().map_err(|error| match error {
            PrepareError::NeedsInstall => match self.locale {
                UiLocale::En => {
                    "ACP agent is not installed. Open Settings → Agent & context → ACP agents and install/confirm it."
                        .to_owned()
                }
                UiLocale::Zh => {
                    "ACP Agent 尚未安装，请在设置 → Agent 与上下文 → ACP agents 中安装/确认。".to_owned()
                }
            },
            other => other.to_string(),
        })?;
        let mut args = prepared.args;
        args.extend(extra_args.iter().cloned());
        let mut merged = std::collections::BTreeMap::new();
        for (name, value) in prepared
            .env
            .into_iter()
            .chain(extra_env.iter().cloned())
        {
            if ["PATH", "HOME", "USERPROFILE"]
                .iter()
                .any(|reserved| reserved.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            if !name.is_empty() && !name.contains(['=', '\0']) && !value.contains('\0') {
                merged.insert(name, value);
            }
        }
        let env: Vec<(String, String)> = merged.into_iter().collect();
        let command_line = shell_command_line(&prepared.program, &args);
        if let Some(line) = acp_config.acp_launch_line(&command_line) {
            let argv = if cfg!(windows) {
                vec!["cmd.exe".to_owned(), "/C".to_owned(), line.clone()]
            } else {
                vec!["sh".to_owned(), "-c".to_owned(), line.clone()]
            };
            return Ok(crate::acp::TerminalLaunch {
                argv,
                env,
                display: line,
            });
        }
        let launch = crate::acp::launch_for_program(&prepared.program, &args, Vec::new())?;
        let mut argv = vec![launch.program];
        argv.extend(launch.args);
        Ok(crate::acp::TerminalLaunch {
            argv,
            env,
            display: command_line,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{format_agent_progress, parse_custom_args, shell_command_line};
    use crate::agents::Progress;
    use crate::i18n::UiLocale;

    #[test]
    fn parses_custom_args_one_per_line_skipping_blank_lines() {
        assert_eq!(
            parse_custom_args("--acp\n\n  --verbose  \n--model x\n"),
            vec!["--acp", "--verbose", "--model x"]
        );
        assert!(parse_custom_args("\n  \n").is_empty());
    }

    #[test]
    fn formats_install_progress_messages() {
        let download = Progress {
            stage: crate::agents::ProgressStage::Download,
            message: "Downloading Demo".to_owned(),
            downloaded: Some(25),
            total: Some(100),
        };
        assert_eq!(
            format_agent_progress(&download, UiLocale::En),
            "Downloading Demo · 25%"
        );
        let unknown = Progress {
            stage: crate::agents::ProgressStage::Commit,
            message: String::new(),
            downloaded: None,
            total: None,
        };
        assert_eq!(format_agent_progress(&unknown, UiLocale::Zh), "处理中…");
    }

    #[test]
    fn builds_shell_command_line_with_argument_quoting() {
        let line = shell_command_line("/tmp/demo agent", &["--acp".to_owned(), "a b".to_owned()]);
        assert!(line.contains("--acp"));
        assert!(line.contains("a b"));
        assert!(line.contains("demo agent"));
    }
}
