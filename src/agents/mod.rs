#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use crate::acp::Launch;

pub mod custom;
pub mod distribution;
pub mod http;
pub mod install;
pub mod readiness;
pub mod registry;
mod sha256;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use custom::{CustomAgent, CustomError, CustomStore, CUSTOM_PREFIX};
#[allow(unused_imports)]
pub use distribution::{
    BinaryDistribution, Distribution, NpxDistribution, Source, Target, UvxDistribution,
};
#[allow(unused_imports)]
pub use http::{HttpTransport, ReqwestTransport};
#[allow(unused_imports)]
pub use readiness::NodeTools;
#[allow(unused_imports)]
pub use registry::{
    Registry, RegistryAgent, RegistryClient, RegistryOrigin, RegistrySnapshot, REGISTRY_URL,
};

pub const REGISTRY_MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const REGISTRY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

pub type ProgressCallback = Arc<dyn Fn(Progress) + Send + Sync>;
pub type CancelCallback = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressStage {
    Registry,
    Download,
    Verify,
    Extract,
    NpmInstall,
    Commit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub stage: ProgressStage,
    pub message: String,
    pub downloaded: Option<u64>,
    pub total: Option<u64>,
}

impl Progress {
    pub fn registry(message: impl Into<String>) -> Self {
        Self {
            stage: ProgressStage::Registry,
            message: message.into(),
            downloaded: None,
            total: None,
        }
    }

    pub fn download(downloaded: u64, total: Option<u64>) -> Self {
        Self {
            stage: ProgressStage::Download,
            message: "Downloading".to_owned(),
            downloaded: Some(downloaded),
            total,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Cached,
    OnPath,
    Downloads,
    NeedsNode,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub version: String,
    pub source: Source,
    pub distribution: Distribution,
}

impl AgentInfo {
    pub fn from_registry_agent(agent: &RegistryAgent, target: &Target) -> Self {
        let name = agent
            .name
            .strip_suffix(" Agent")
            .unwrap_or(&agent.name)
            .to_owned();
        Self {
            id: agent.id.clone(),
            name,
            description: agent.description.clone(),
            icon: agent.icon.clone(),
            version: agent.version.clone(),
            source: distribution::source_for(agent, target),
            distribution: agent.distribution.clone(),
        }
    }

    pub fn from_custom(agent: &CustomAgent) -> Self {
        Self {
            id: agent.id.clone(),
            name: agent.label(),
            description: String::new(),
            icon: String::new(),
            version: String::new(),
            source: Source::Custom {
                command: agent.command.clone(),
            },
            distribution: Distribution::default(),
        }
    }

    pub fn needs_install(&self) -> bool {
        matches!(
            self.readiness(),
            Readiness::Downloads | Readiness::NeedsNode
        )
    }
}

pub fn is_custom_id(id: &str) -> bool {
    custom::is_custom_id(id)
}

pub fn find_agent<'a>(agents: &'a [AgentInfo], id: &str) -> Option<&'a AgentInfo> {
    agents.iter().find(|agent| agent.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareError {
    NeedsInstall,
    Cancelled,
    Failed(String),
}

impl fmt::Display for PrepareError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NeedsInstall => formatter.write_str("agent installation is required"),
            Self::Cancelled => formatter.write_str("cancelled"),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PrepareError {}

#[derive(Debug, Clone, Default)]
pub struct PrepareSettings {
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub struct PrepareContext {
    pub settings: PrepareSettings,
    pub workspace: Option<PathBuf>,
}

impl PrepareContext {
    pub fn new(settings: PrepareSettings, workspace: Option<PathBuf>) -> Self {
        Self {
            settings,
            workspace,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AgentPaths {
    root: PathBuf,
}

impl AgentPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn registry_cache_path(&self) -> PathBuf {
        self.root.join("agents").join("registry.json")
    }

    pub fn install_root(&self) -> PathBuf {
        self.root.join("agents").join("installed")
    }

    pub fn custom_store_path(&self) -> PathBuf {
        self.root.join("agents").join("custom-agents.json")
    }
}

impl Default for AgentPaths {
    fn default() -> Self {
        Self::new(default_data_dir())
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Some(custom) =
        std::env::var_os("WINC_COMPLETE_AGENT_DATA").filter(|value| !value.is_empty())
    {
        return PathBuf::from(custom);
    }
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("winc-complete")
}

pub struct Agents {
    paths: AgentPaths,
    registry: RegistryClient,
    customs: CustomStore,
    transport: Arc<dyn HttpTransport>,
    install_lock: Mutex<()>,
}

impl Agents {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::from_paths(
            AgentPaths::new(data_dir),
            Arc::new(ReqwestTransport::default()),
        )
    }

    pub fn from_paths(paths: AgentPaths, transport: Arc<dyn HttpTransport>) -> Self {
        let registry = RegistryClient::new(paths.registry_cache_path(), transport.clone());
        let customs = CustomStore::new(paths.custom_store_path());
        Self {
            paths,
            registry,
            customs,
            transport,
            install_lock: Mutex::new(()),
        }
    }

    pub fn paths(&self) -> &AgentPaths {
        &self.paths
    }

    pub fn registry_client(&self) -> &RegistryClient {
        &self.registry
    }

    pub fn custom_store(&self) -> &CustomStore {
        &self.customs
    }

    pub fn cached_registry(&self) -> Option<Registry> {
        self.registry.cached()
    }

    pub fn cached_list(&self) -> Vec<AgentInfo> {
        let target = Target::current();
        let mut agents = self
            .registry
            .cached()
            .map(|registry| registry.agent_infos(&target))
            .unwrap_or_default();
        if let Ok(customs) = self.customs.list() {
            agents.extend(customs.iter().map(AgentInfo::from_custom));
        }
        agents
    }

    pub fn find_cached(&self, id: &str) -> Option<AgentInfo> {
        self.cached_list().into_iter().find(|agent| agent.id == id)
    }

    pub fn readiness(&self, id: &str) -> Readiness {
        self.find_cached(id)
            .map(|agent| self.readiness_for(&agent))
            .unwrap_or(Readiness::Unsupported)
    }

    pub fn readiness_for(&self, agent: &AgentInfo) -> Readiness {
        self.readiness_with_tools(
            agent,
            &Target::current(),
            &NodeTools::detect(),
            &readiness::path_folders(),
        )
    }

    pub fn readiness_with_tools(
        &self,
        agent: &AgentInfo,
        target: &Target,
        node: &NodeTools,
        path_dirs: &[PathBuf],
    ) -> Readiness {
        agent.readiness_with(&self.paths.install_root(), target, node, path_dirs)
    }

    pub async fn registry(&self) -> Result<RegistrySnapshot, PrepareError> {
        self.registry.load().await
    }

    pub async fn load_registry(&self, refresh: bool) -> Result<RegistrySnapshot, PrepareError> {
        self.registry.load_with(refresh, None, None).await
    }

    pub async fn refresh_registry(&self) -> Result<RegistrySnapshot, PrepareError> {
        self.load_registry(true).await
    }

    pub async fn list(&self) -> Result<Vec<AgentInfo>, PrepareError> {
        self.list_with(false, |_| {}, || false).await
    }

    pub async fn list_with<F, C>(
        &self,
        refresh: bool,
        progress: F,
        cancelled: C,
    ) -> Result<Vec<AgentInfo>, PrepareError>
    where
        F: Fn(Progress) + Send + Sync + 'static,
        C: Fn() -> bool + Send + Sync + 'static,
    {
        let progress: ProgressCallback = Arc::new(progress);
        let cancelled: CancelCallback = Arc::new(cancelled);
        self.list_inner(refresh, Some(&progress), Some(&cancelled))
            .await
    }

    pub async fn refresh_registry_with<F, C>(
        &self,
        progress: F,
        cancelled: C,
    ) -> Result<RegistrySnapshot, PrepareError>
    where
        F: Fn(Progress) + Send + Sync + 'static,
        C: Fn() -> bool + Send + Sync + 'static,
    {
        let progress: ProgressCallback = Arc::new(progress);
        let cancelled: CancelCallback = Arc::new(cancelled);
        self.registry
            .load_with(true, Some(&progress), Some(&cancelled))
            .await
    }

    async fn list_inner(
        &self,
        refresh: bool,
        progress: Option<&ProgressCallback>,
        cancelled: Option<&CancelCallback>,
    ) -> Result<Vec<AgentInfo>, PrepareError> {
        let snapshot = self
            .registry
            .load_with(refresh, progress, cancelled)
            .await?;
        let mut agents = snapshot.registry.agent_infos(&Target::current());
        let customs = self.customs.list().map_err(|error| {
            PrepareError::Failed(format!("failed to read custom agents: {error}"))
        })?;
        agents.extend(customs.iter().map(AgentInfo::from_custom));
        Ok(agents)
    }

    pub async fn prepare<F, C>(
        &self,
        agent_id: &str,
        context: &PrepareContext,
        allow_install: bool,
        progress: F,
        cancelled: C,
    ) -> Result<Launch, PrepareError>
    where
        F: Fn(Progress) + Send + Sync + 'static,
        C: Fn() -> bool + Send + Sync + 'static,
    {
        let progress: ProgressCallback = Arc::new(progress);
        let cancelled: CancelCallback = Arc::new(cancelled);
        self.prepare_inner(
            agent_id,
            context,
            allow_install,
            Some(&progress),
            Some(&cancelled),
        )
        .await
    }

    /// Prepares a custom or cached registry agent without network access or installation.
    /// Used by the synchronous ACP launch path after the cached catalog has been loaded.
    pub fn prepare_cached(
        &self,
        agent_id: &str,
        context: &PrepareContext,
    ) -> Result<Launch, PrepareError> {
        let mut launch = if is_custom_id(agent_id) {
            let custom = self
                .customs
                .get(agent_id)
                .map_err(|error| PrepareError::Failed(error.to_string()))?
                .ok_or_else(|| {
                    PrepareError::Failed(format!("custom agent not found: {agent_id}"))
                })?;
            let mut launch = custom.to_launch();
            launch.program = resolve_command(&launch.program);
            launch
        } else {
            let registry = self.registry.cached().ok_or_else(|| {
                PrepareError::Failed(
                    "agent registry cache is unavailable; refresh agents in Settings → Agent & context"
                        .to_owned(),
                )
            })?;
            let agent = registry.agent(agent_id).ok_or_else(|| {
                PrepareError::Failed(format!(
                    "agent not found in registry cache: {agent_id} (refresh agents in settings)"
                ))
            })?;
            self.prepare_cached_registry_agent(agent)?
        };
        merge_settings_env(&mut launch, &context.settings)?;
        Ok(launch)
    }

    fn prepare_cached_registry_agent(
        &self,
        agent: &RegistryAgent,
    ) -> Result<Launch, PrepareError> {
        let target = Target::current();
        let install_root = self.paths.install_root();
        match distribution::source_for(agent, &target) {
            Source::Binary { folder, .. } => {
                let binary = target.binary(&agent.distribution).ok_or_else(|| {
                    PrepareError::Failed(format!(
                        "{} has no binary for {}-{}",
                        agent.name, target.os, target.arch
                    ))
                })?;
                if let Some(launch) = install::binary_launch(&install_root.join(&folder), binary) {
                    return Ok(launch);
                }
                if let Some(program) = readiness::find_program_in_dirs(
                    distribution::program_name(&agent.id, &binary.cmd),
                    &readiness::path_folders(),
                ) {
                    return Ok(Launch {
                        program: program.to_string_lossy().into_owned(),
                        args: binary.args.clone(),
                        env: binary
                            .env
                            .iter()
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect(),
                        raw_args: Vec::new(),
                    });
                }
                if binary.checksum().is_none() && agent.distribution.npx.is_none() {
                    return Err(PrepareError::Failed(format!(
                        "{} has no valid sha256 checksum",
                        agent.name
                    )));
                }
                Err(PrepareError::NeedsInstall)
            }
            Source::Npm { folder, .. } => {
                let npx = agent.distribution.npx.as_ref().ok_or_else(|| {
                    PrepareError::Failed(format!("{} has no npm distribution", agent.name))
                })?;
                let pinned = distribution::pin_package(&npx.package, &agent.version)
                    .map_err(PrepareError::Failed)?;
                if let Some(launch) =
                    install::npm_launch(&install_root.join(&folder), &pinned.name, npx)
                {
                    return Ok(launch);
                }
                if let Some(program) =
                    readiness::installed_npm_program(&pinned.spec, &readiness::path_folders())
                {
                    return Ok(Launch {
                        program: program.to_string_lossy().into_owned(),
                        args: npx.args.clone(),
                        env: npx
                            .env
                            .iter()
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect(),
                        raw_args: Vec::new(),
                    });
                }
                if NodeTools::detect().available() {
                    Err(PrepareError::NeedsInstall)
                } else {
                    Err(PrepareError::Failed(format!(
                        "{} requires Node.js and npm; install Node or add it to PATH",
                        agent.name
                    )))
                }
            }
            Source::Unknown if agent.distribution.uvx.is_some() => Err(PrepareError::Failed(
                format!("{} uses uvx, which is not supported", agent.name),
            )),
            Source::Unknown => Err(PrepareError::Failed(format!(
                "{} has no supported distribution for {}-{}",
                agent.name, target.os, target.arch
            ))),
            Source::Custom { .. } => Err(PrepareError::Failed(format!(
                "{} has an invalid custom source",
                agent.name
            ))),
        }
    }

    async fn prepare_inner(
        &self,
        agent_id: &str,
        context: &PrepareContext,
        allow_install: bool,
        progress: Option<&ProgressCallback>,
        cancelled: Option<&CancelCallback>,
    ) -> Result<Launch, PrepareError> {
        registry::check_cancelled(cancelled)?;
        let _ = &context.workspace;
        let mut launch = if is_custom_id(agent_id) {
            let custom = self
                .customs
                .get(agent_id)
                .map_err(|error| PrepareError::Failed(error.to_string()))?
                .ok_or_else(|| {
                    PrepareError::Failed(format!("custom agent not found: {agent_id}"))
                })?;
            let mut launch = custom.to_launch();
            launch.program = resolve_command(&launch.program);
            launch
        } else {
            let snapshot = self.registry.load_with(false, progress, cancelled).await?;
            let agent = snapshot.registry.agent(agent_id).ok_or_else(|| {
                PrepareError::Failed(format!("agent not found in registry: {agent_id}"))
            })?;
            self.prepare_registry_agent(
                agent,
                allow_install,
                progress
                    .cloned()
                    .unwrap_or_else(|| Arc::new(registry::noop_progress)),
                cancelled
                    .cloned()
                    .unwrap_or_else(|| Arc::new(registry::never_cancelled)),
            )
            .await?
        };
        merge_settings_env(&mut launch, &context.settings)?;
        Ok(launch)
    }

    async fn prepare_registry_agent(
        &self,
        agent: &RegistryAgent,
        allow_install: bool,
        progress: ProgressCallback,
        cancelled: CancelCallback,
    ) -> Result<Launch, PrepareError> {
        let target = Target::current();
        match distribution::source_for(agent, &target) {
            Source::Binary { .. } => {
                let binary = target.binary(&agent.distribution).ok_or_else(|| {
                    PrepareError::Failed(format!(
                        "{} has no binary for {}-{}",
                        agent.name, target.os, target.arch
                    ))
                })?;
                let _guard = self.install_lock.lock().await;
                install::install_binary(
                    self.transport.as_ref(),
                    &self.paths.install_root(),
                    &agent.id,
                    &agent.version,
                    &agent.name,
                    binary,
                    allow_install,
                    progress,
                    cancelled,
                )
                .await
            }
            Source::Npm { .. } => {
                let npx = agent.distribution.npx.as_ref().ok_or_else(|| {
                    PrepareError::Failed(format!("{} has no npm distribution", agent.name))
                })?;
                let package = distribution::pin_package(&npx.package, &agent.version)
                    .map_err(PrepareError::Failed)?;
                let node = NodeTools::detect();
                let _guard = self.install_lock.lock().await;
                install::install_npm(
                    &self.paths.install_root(),
                    &agent.id,
                    &agent.version,
                    &agent.name,
                    &package,
                    npx,
                    &node,
                    allow_install,
                    progress,
                    cancelled,
                )
                .await
            }
            Source::Unknown if agent.distribution.uvx.is_some() => Err(PrepareError::Failed(
                format!("{} uses uvx, which is not supported", agent.name),
            )),
            Source::Unknown => Err(PrepareError::Failed(format!(
                "{} has no supported distribution for {}-{}",
                agent.name, target.os, target.arch
            ))),
            Source::Custom { .. } => Err(PrepareError::Failed(format!(
                "{} has an invalid custom source",
                agent.name
            ))),
        }
    }
}

impl Default for Agents {
    fn default() -> Self {
        Self::from_paths(AgentPaths::default(), Arc::new(ReqwestTransport::default()))
    }
}

fn resolve_command(program: &str) -> String {
    let program = program.trim();
    if program.contains(['/', '\\']) || Path::new(program).is_absolute() {
        return program.to_owned();
    }
    readiness::find_program_in_dirs(program, &readiness::path_folders())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.to_owned())
}

fn merge_settings_env(launch: &mut Launch, settings: &PrepareSettings) -> Result<(), PrepareError> {
    if settings.env.is_empty() {
        return Ok(());
    }
    let mut keys = BTreeSet::new();
    for (name, value) in &settings.env {
        let mut chars = name.chars();
        let valid_start = chars
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
        if !valid_start
            || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            || value.contains('\0')
        {
            return Err(PrepareError::Failed(format!(
                "invalid environment setting: {name}"
            )));
        }
        keys.insert(name.clone());
    }
    launch.env.retain(|(name, _)| !keys.contains(name));
    launch.env.extend(
        settings
            .env
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    Ok(())
}
