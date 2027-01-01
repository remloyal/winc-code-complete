use super::types::PluginConfig;

pub const DEEPSEEK_DEFAULT_BASE: &str = "https://api.deepseek.com/beta";
pub const CODESTRAL_DEFAULT_BASE: &str = "https://api.mistral.ai/v1";
pub const OLLAMA_DEFAULT_BASE: &str = "http://localhost:11434";
pub const ANTHROPIC_DEFAULT_BASE: &str = "https://api.anthropic.com/v1";

pub const DEEPSEEK_DEFAULT_MODEL: &str = "deepseek-flash";
pub const CODESTRAL_DEFAULT_MODEL: &str = "codestral-latest";
pub const OLLAMA_DEFAULT_MODEL: &str = "qwen2.5-coder:7b";
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-sonnet-4-5";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    DeepSeek,
    Codestral,
    Ollama,
    Custom,
    Anthropic,
}

impl Provider {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "codestral" | "mistral" => Self::Codestral,
            "ollama" => Self::Ollama,
            "custom" => Self::Custom,
            "anthropic" | "claude" => Self::Anthropic,
            _ => Self::DeepSeek,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeepSeek => "deepseek",
            Self::Codestral => "codestral",
            Self::Ollama => "ollama",
            Self::Custom => "custom",
            Self::Anthropic => "anthropic",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::DeepSeek => "DeepSeek",
            Self::Codestral => "Codestral",
            Self::Ollama => "Ollama",
            Self::Custom => "Custom",
            Self::Anthropic => "Anthropic",
        }
    }

    pub fn requires_api_key(self) -> bool {
        matches!(self, Self::DeepSeek | Self::Codestral | Self::Anthropic)
    }

    /// Keychain secret key for this provider, or `None` for Ollama (never reads a key).
    pub fn api_key_secret_key(self) -> Option<&'static str> {
        match self {
            Self::DeepSeek => Some("deepseekApiKey"),
            Self::Codestral => Some("codestralApiKey"),
            Self::Custom => Some("customApiKey"),
            Self::Anthropic => Some("anthropicApiKey"),
            Self::Ollama => None,
        }
    }

    pub fn default_model(self) -> Option<&'static str> {
        match self {
            Self::DeepSeek => Some(DEEPSEEK_DEFAULT_MODEL),
            Self::Codestral => Some(CODESTRAL_DEFAULT_MODEL),
            Self::Ollama => Some(OLLAMA_DEFAULT_MODEL),
            Self::Anthropic => Some(ANTHROPIC_DEFAULT_MODEL),
            Self::Custom => None,
        }
    }
}

/// Maps ACP registry ids / common aliases to the canonical preset keys used by the panel.
pub fn normalize_acp_agent_preset(value: &str) -> String {
    let trimmed = value.trim();
    if let Some((prefix, _)) = trimmed.split_once(':') {
        if prefix.eq_ignore_ascii_case("custom") {
            // Legacy `custom:<id>` agents fall back to the plain custom preset + acpCommand.
            return "custom".to_owned();
        }
    }
    let normalized = trimmed.to_ascii_lowercase();
    match normalized.as_str() {
        "claude" | "claude-acp" | "claude-code" | "claude-code-acp" => "claude",
        "codex" | "codex-acp" => "codex",
        "gemini" | "gemini-cli" => "gemini",
        "copilot" | "github-copilot" | "github-copilot-cli" => "copilot",
        "cursor" | "cursor-agent" => "cursor",
        "opencode" | "opencode-v2" | "opencode-ai" => "opencode",
        "pi" | "pi-acp" => "pi",
        "cline" => "cline",
        "qwen" | "qwen-code" => "qwen",
        "kimi" | "kimi-code" => "kimi",
        "goose" => "goose",
        "amp" | "amp-acp" => "amp",
        "auggie" | "augment" => "auggie",
        "kilo" | "kilocode" => "kilo",
        "antigravity" | "antigravity-acp" | "agy" | "google-antigravity" => "antigravity",
        "mi" | "mi-agent" | "mi-acp" | "miyu" | "miyu-agent" => "mi",
        "custom" => "custom",
        _ => return normalized,
    }
    .to_owned()
}

fn program_in_dir(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    if cfg!(windows) {
        for ext in ["exe", "cmd", "bat", "com"] {
            let candidate = dir.join(format!("{name}.{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    } else {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn program_path_on_path(name: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if let Some(found) = program_in_dir(&dir, name) {
            return Some(found);
        }
    }
    None
}

fn program_on_path(name: &str) -> bool {
    program_path_on_path(name).is_some()
}

fn node_exe_in(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let candidates = if cfg!(windows) {
        vec![dir.join("node.exe")]
    } else {
        vec![dir.join("bin").join("node"), dir.join("node")]
    };
    candidates.into_iter().find(|path| path.is_file())
}

fn npx_cli_in(dir: &std::path::Path) -> Option<std::path::PathBuf> {
    [
        dir.join("node_modules")
            .join("npm")
            .join("bin")
            .join("npx-cli.js"),
        dir.join("lib")
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npx-cli.js"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

/// Finds Node installed through `fnm` (the default alias) when Node/npx is not on PATH.
fn fnm_node_installation() -> Option<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("FNM_DIR").filter(|value| !value.is_empty()) {
        roots.push(std::path::PathBuf::from(dir));
    }
    if let Some(fnm) = program_path_on_path("fnm") {
        if let Some(parent) = fnm.parent() {
            roots.push(parent.to_path_buf());
        }
    }
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        roots.push(std::path::PathBuf::from(home).join(".fnm"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        roots.push(std::path::PathBuf::from(appdata).join("fnm"));
    }
    for root in roots {
        let alias = root.join("aliases").join("default");
        if let Ok(dir) = std::fs::canonicalize(&alias) {
            let dir = strip_verbatim_prefix(dir);
            if node_exe_in(&dir).is_some() && npx_cli_in(&dir).is_some() {
                return Some(dir);
            }
        }
    }
    None
}

/// `canonicalize` returns `\\?\D:\...` on Windows, which is invalid inside `PATH`.
pub(super) fn strip_verbatim_prefix(path: std::path::PathBuf) -> std::path::PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    path
}

fn resolve_npx_prefix() -> Option<String> {
    // Prefer fnm's configured default Node even when another npx is on PATH (for example a
    // parent shell's fnm multishell at an older version); pi and other npm agents are installed
    // under the default version.
    if let Some(dir) = fnm_node_installation() {
        if let (Some(node), Some(cli)) = (node_exe_in(&dir), npx_cli_in(&dir)) {
            return Some(format!(
                "\"{}\" \"{}\"",
                node.to_string_lossy(),
                cli.to_string_lossy()
            ));
        }
    }
    if program_on_path("npx") {
        return Some("npx".to_owned());
    }
    None
}

pub(super) fn acp_preset_command_with(
    preset: &str,
    has_program: &dyn Fn(&str) -> bool,
    npx: &dyn Fn(&str) -> String,
) -> Option<String> {
    let choose = |local_program: &str, local: &str, args: &str| -> String {
        if has_program(local_program) {
            local.to_owned()
        } else {
            npx(args)
        }
    };
    let command = match preset {
        "claude" => npx("@agentclientprotocol/claude-agent-acp"),
        "codex" => npx("@agentclientprotocol/codex-acp"),
        "gemini" => choose("gemini", "gemini --acp", "@google/gemini-cli --acp"),
        "copilot" => choose("copilot", "copilot --acp", "@github/copilot --acp"),
        "cursor" => "cursor-agent acp".to_owned(),
        "opencode" => choose("opencode", "opencode acp", "opencode-ai acp"),
        "pi" => choose("pi-acp", "pi-acp", "pi-acp"),
        "cline" => choose("cline", "cline --acp", "cline --acp"),
        "qwen" => choose("qwen", "qwen --acp", "@qwen-code/qwen-code --acp"),
        "kimi" => choose("kimi", "kimi acp", "@moonshot-ai/kimi-code acp"),
        "goose" => "goose acp".to_owned(),
        "amp" => "amp-acp".to_owned(),
        "auggie" => choose("auggie", "auggie --acp", "@augmentcode/auggie --acp"),
        "kilo" => choose("kilo", "kilo acp", "@kilocode/cli acp"),
        "antigravity" => "agy acp --process-per-session".to_owned(),
        "mi" => "mi acp".to_owned(),
        _ => return None,
    };
    Some(command)
}

#[cfg(test)]
pub(super) fn acp_preset_command_for(preset: &str, has_program: &dyn Fn(&str) -> bool) -> Option<String> {
    acp_preset_command_with(preset, has_program, &|args| format!("npx -y {args}"))
}

/// Built-in ACP agent presets. Prefers an installed CLI on `PATH` when one exists, and can
/// launch npm packages through a local Node installation (e.g. fnm) when `npx` is not on PATH.
pub fn acp_preset_command(preset: &str) -> Option<String> {
    let prefix = resolve_npx_prefix().unwrap_or_else(|| "npx".to_owned());
    acp_preset_command_with(preset, &program_on_path, &|args| {
        format!("{prefix} -y {args}")
    })
}

fn acp_init_needs_fnm_env(init: &str) -> bool {
    let lower = init.to_ascii_lowercase();
    (lower.contains("fnm use") || lower.contains("fnm.exe use"))
        && !lower.contains("fnm env")
        && !lower.contains("fnm exec")
}

impl PluginConfig {
    /// Command line used to start the external ACP agent, or `None` when not configured.
    pub fn acp_command_line(&self) -> Option<String> {
        if self.acp_agent == "custom" {
            let command = self.acp_command.trim();
            (!command.is_empty()).then(|| command.to_owned())
        } else if !self.acp_init_command.trim().is_empty() {
            // Let the user's init command choose Node/npx from PATH.
            acp_preset_command_with(&self.acp_agent, &program_on_path, &|args| {
                format!("npx -y {args}")
            })
        } else {
            acp_preset_command(&self.acp_agent)
        }
    }

    /// Effective shell line combining `acp_init_command` with the agent command.
    pub fn acp_launch_line(&self, command: &str) -> Option<String> {
        let init = self.acp_init_command.trim();
        if init.is_empty() {
            return None;
        }
        let joined = init
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" && ");
        let mut line = String::new();
        if acp_init_needs_fnm_env(&joined) {
            if cfg!(windows) {
                line.push_str(r#"(for /f "delims=" %i in ('fnm env --shell cmd') do @%i) && "#);
            } else {
                line.push_str(r#"eval "$(fnm env --shell bash)" && "#);
            }
        }
        if joined.contains("{command}") {
            line.push_str(&joined.replace("{command}", command));
        } else {
            line.push_str(&joined);
            line.push_str(" && ");
            line.push_str(command);
        }
        Some(line)
    }

    /// Environment used when launching preset ACP agents: Node's directory from fnm is
    /// prepended so npm `.cmd` shims and nested `node` calls use the same default Node, and
    /// pi-acp gets the resolved pi executable.
    pub fn acp_environment(&self) -> Vec<(String, String)> {
        if self.acp_agent == "custom" {
            return Vec::new();
        }
        let mut env = Vec::new();
        let node_dir = fnm_node_installation();
        if let Some(node_dir) = &node_dir {
            if let Some(path) = std::env::var_os("PATH") {
                let joined: Result<std::ffi::OsString, _> = std::env::join_paths(
                    std::iter::once(node_dir.clone()).chain(std::env::split_paths(&path)),
                );
                if let Ok(joined) = joined {
                    env.push(("PATH".to_owned(), joined.to_string_lossy().into_owned()));
                }
            }
        }
        if self.acp_agent == "pi" {
            let pi = node_dir
                .as_deref()
                .and_then(|dir| program_in_dir(dir, "pi"))
                .or_else(|| program_path_on_path("pi"));
            if let Some(pi) = pi {
                env.push((
                    "PI_ACP_PI_COMMAND".to_owned(),
                    pi.to_string_lossy().into_owned(),
                ));
            }
        }
        env
    }

    /// Builds the interactive terminal launch for a terminal-based ACP sign-in method.
    /// Extra arguments are appended to the configured agent invocation and extra environment
    /// variables override the base launch environment. `PATH`/`HOME`/`USERPROFILE` are omitted
    /// because Winc terminals inherit them and reject overrides.
    pub fn acp_terminal_auth_launch(
        &self,
        extra_args: &[String],
        extra_env: &[(String, String)],
    ) -> Result<crate::acp::TerminalLaunch, String> {
        let command = self
            .acp_command_line()
            .ok_or_else(|| "ACP agent command is not configured".to_owned())?;
        let with_args = crate::acp::append_command_args(&command, extra_args);
        let mut merged = std::collections::BTreeMap::new();
        for (name, value) in self
            .acp_environment()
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
        if let Some(line) = self.acp_launch_line(&with_args) {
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
        let launch = crate::acp::launch_for_command(&with_args)?;
        let mut argv = vec![launch.program];
        argv.extend(launch.args);
        Ok(crate::acp::TerminalLaunch {
            argv,
            env,
            display: with_args,
        })
    }

    /// Short label shown in the chat header for the ACP backend.
    pub fn acp_label(&self) -> String {
        if self.acp_agent == "custom" {
            self.acp_command
                .split_whitespace()
                .next()
                .map(|program| {
                    std::path::Path::new(program)
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .unwrap_or(program)
                        .to_owned()
                })
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| "custom".to_owned())
        } else {
            self.acp_agent.clone()
        }
    }
}
