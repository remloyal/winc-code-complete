use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::distribution::{safe_relative_path, valid_sha256, Distribution, Target};
use super::http::HttpTransport;
use super::{
    CancelCallback, PrepareError, Progress, ProgressCallback, REGISTRY_MAX_BYTES, REGISTRY_TTL,
};

pub const REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Registry {
    pub version: String,
    pub agents: Vec<RegistryAgent>,
    #[serde(default)]
    pub extensions: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryAgent {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repository: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub license_url: String,
    #[serde(default)]
    pub icon: String,
    pub distribution: Distribution,
}

impl Registry {
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() as u64 > REGISTRY_MAX_BYTES {
            return Err(format!(
                "registry exceeds the {} byte limit",
                REGISTRY_MAX_BYTES
            ));
        }
        let registry: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        registry.validate()?;
        Ok(registry)
    }

    pub fn from_value(value: serde_json::Value) -> Result<Self, String> {
        let registry: Self = serde_json::from_value(value).map_err(|error| error.to_string())?;
        registry.validate()?;
        Ok(registry)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("registry version is empty".to_owned());
        }
        let mut ids = BTreeSet::new();
        for (index, agent) in self.agents.iter().enumerate() {
            validate_agent(agent).map_err(|error| format!("agent {}: {error}", index + 1))?;
            if !ids.insert(agent.id.as_str()) {
                return Err(format!("duplicate agent id: {}", agent.id));
            }
        }
        Ok(())
    }

    pub fn agent(&self, id: &str) -> Option<&RegistryAgent> {
        self.agents.iter().find(|agent| agent.id == id)
    }

    pub fn agent_infos(&self, target: &Target) -> Vec<super::AgentInfo> {
        self.agents
            .iter()
            .filter(|agent| {
                !super::is_custom_id(&agent.id)
                    && !agent.name.to_ascii_lowercase().contains("legacy")
                    && (!agent.distribution.binary.is_empty()
                        || agent.distribution.npx.is_some()
                        || agent.distribution.uvx.is_some())
            })
            .map(|agent| super::AgentInfo::from_registry_agent(agent, target))
            .collect()
    }
}

fn validate_agent(agent: &RegistryAgent) -> Result<(), String> {
    if !valid_id(&agent.id) {
        return Err(format!("invalid id: {}", agent.id));
    }
    if agent.name.trim().is_empty() {
        return Err(format!("{} has an empty name", agent.id));
    }
    if agent.version.trim().is_empty() {
        return Err(format!("{} has an empty version", agent.id));
    }
    if !agent.icon.is_empty() {
        validate_https_url(&agent.icon).map_err(|error| format!("{} icon: {error}", agent.id))?;
    }
    for url in [&agent.repository, &agent.website, &agent.license_url] {
        if !url.is_empty() {
            validate_https_url(url).map_err(|error| format!("{} url: {error}", agent.id))?;
        }
    }
    if agent.distribution.binary.is_empty()
        && agent.distribution.npx.is_none()
        && agent.distribution.uvx.is_none()
    {
        return Err(format!("{} has no distribution", agent.id));
    }
    for (platform, binary) in &agent.distribution.binary {
        if !valid_platform(platform) {
            return Err(format!(
                "{} has invalid binary platform: {platform}",
                agent.id
            ));
        }
        validate_https_url(&binary.archive)
            .map_err(|error| format!("{} {platform}: {error}", agent.id))?;
        if !safe_relative_path(&binary.cmd) {
            return Err(format!("{} {platform} has an unsafe command", agent.id));
        }
        if let Some(hash) = &binary.sha256 {
            if !valid_sha256(hash) {
                return Err(format!("{} {platform} has an invalid sha256", agent.id));
            }
        }
        validate_args(&binary.args).map_err(|error| format!("{} {platform}: {error}", agent.id))?;
        validate_env(&binary.env).map_err(|error| format!("{} {platform}: {error}", agent.id))?;
    }
    if let Some(npx) = &agent.distribution.npx {
        super::distribution::pin_package(&npx.package, &agent.version)
            .map_err(|error| format!("{} npx: {error}", agent.id))?;
        validate_args(&npx.args).map_err(|error| format!("{} npx: {error}", agent.id))?;
        validate_env(&npx.env).map_err(|error| format!("{} npx: {error}", agent.id))?;
    }
    if let Some(uvx) = &agent.distribution.uvx {
        if uvx.package.trim().is_empty() {
            return Err(format!("{} uvx package is empty", agent.id));
        }
        validate_args(&uvx.args).map_err(|error| format!("{} uvx: {error}", agent.id))?;
        validate_env(&uvx.env).map_err(|error| format!("{} uvx: {error}", agent.id))?;
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
}

fn valid_platform(platform: &str) -> bool {
    let mut parts = platform.split('-');
    let os = parts.next().unwrap_or_default();
    let arch = parts.next().unwrap_or_default();
    let suffix = parts.next();
    !os.is_empty()
        && !arch.is_empty()
        && os
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        && arch
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        && (suffix.is_none() || suffix == Some("musl"))
}

fn validate_https_url(url: &str) -> Result<(), String> {
    let parsed = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(format!("URL must use HTTPS: {url}"));
    }
    Ok(())
}

fn validate_args(args: &[String]) -> Result<(), String> {
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err("argument contains NUL".to_owned());
    }
    Ok(())
}

fn validate_env(env: &BTreeMap<String, String>) -> Result<(), String> {
    for (name, value) in env {
        let mut chars = name.chars();
        let valid_start = chars
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
        if !valid_start
            || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            || value.contains('\0')
        {
            return Err(format!("invalid environment entry: {name}"));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryOrigin {
    Cache,
    Network,
}

#[derive(Debug, Clone)]
pub struct RegistrySnapshot {
    pub registry: Registry,
    pub origin: RegistryOrigin,
}

impl RegistrySnapshot {
    pub fn is_from_cache(&self) -> bool {
        self.origin == RegistryOrigin::Cache
    }
}

pub struct RegistryClient {
    path: PathBuf,
    transport: Arc<dyn HttpTransport>,
    lock: Mutex<()>,
}

impl RegistryClient {
    pub fn new(path: PathBuf, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            path,
            transport,
            lock: Mutex::new(()),
        }
    }

    pub fn cache_path(&self) -> &Path {
        &self.path
    }

    pub fn cached(&self) -> Option<Registry> {
        read_cache(&self.path)
    }

    pub async fn load(&self) -> Result<RegistrySnapshot, PrepareError> {
        self.load_with(false, None, None).await
    }

    pub async fn load_with(
        &self,
        force: bool,
        progress: Option<&ProgressCallback>,
        cancelled: Option<&CancelCallback>,
    ) -> Result<RegistrySnapshot, PrepareError> {
        let _guard = self.lock.lock().await;
        check_cancelled(cancelled)?;
        if !force {
            if let Some(registry) = self.cached() {
                if registry_is_fresh(&self.path, SystemTime::now(), REGISTRY_TTL) {
                    return Ok(RegistrySnapshot {
                        registry,
                        origin: RegistryOrigin::Cache,
                    });
                }
            }
        }
        let cached = self.cached();
        let result = self.fetch(progress, cancelled).await;
        match result {
            Ok(registry) => Ok(RegistrySnapshot {
                registry,
                origin: RegistryOrigin::Network,
            }),
            Err(error) => {
                if matches!(error, PrepareError::Cancelled) {
                    return Err(error);
                }
                if let Some(registry) = cached {
                    if let Some(progress) = progress {
                        progress(Progress::registry("using cached registry"));
                    }
                    Ok(RegistrySnapshot {
                        registry,
                        origin: RegistryOrigin::Cache,
                    })
                } else {
                    Err(error)
                }
            }
        }
    }

    async fn fetch(
        &self,
        progress: Option<&ProgressCallback>,
        cancelled: Option<&CancelCallback>,
    ) -> Result<Registry, PrepareError> {
        let progress = progress.cloned().unwrap_or_else(|| Arc::new(noop_progress));
        let cancelled = cancelled
            .cloned()
            .unwrap_or_else(|| Arc::new(never_cancelled));
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| PrepareError::Failed(error.to_string()))?;
        }
        let partial = self.path.with_file_name(format!(
            "{}.{}.partial",
            self.path.file_name().unwrap_or_default().to_string_lossy(),
            super::install::temp_suffix()
        ));
        let _cleanup = PartialFile::new(&partial);
        progress(Progress::registry("downloading registry"));
        self.transport
            .download_to(
                REGISTRY_URL,
                &partial,
                REGISTRY_MAX_BYTES,
                &progress,
                &cancelled,
            )
            .await
            .map_err(map_transport_error)?;
        check_cancelled(Some(&cancelled))?;
        let metadata =
            fs::metadata(&partial).map_err(|error| PrepareError::Failed(error.to_string()))?;
        if metadata.len() > REGISTRY_MAX_BYTES {
            return Err(PrepareError::Failed(format!(
                "registry exceeds the {} byte limit",
                REGISTRY_MAX_BYTES
            )));
        }
        let bytes = fs::read(&partial).map_err(|error| PrepareError::Failed(error.to_string()))?;
        let registry = Registry::from_json_bytes(&bytes).map_err(PrepareError::Failed)?;
        super::install::atomic_replace_file(&partial, &self.path).map_err(PrepareError::Failed)?;
        Ok(registry)
    }
}

fn map_transport_error(error: String) -> PrepareError {
    if error == PrepareError::Cancelled.to_string() {
        PrepareError::Cancelled
    } else {
        PrepareError::Failed(error)
    }
}

pub fn read_cache(path: &Path) -> Option<Registry> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > REGISTRY_MAX_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Registry::from_json_bytes(&bytes).ok()
}

pub fn write_cache(path: &Path, registry: &Registry) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let partial = path.with_file_name(format!(
        "{}.{}.partial",
        path.file_name().unwrap_or_default().to_string_lossy(),
        super::install::temp_suffix()
    ));
    let bytes = serde_json::to_vec_pretty(registry).map_err(|error| error.to_string())?;
    fs::write(&partial, bytes).map_err(|error| error.to_string())?;
    let result = super::install::atomic_replace_file(&partial, path);
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

pub fn registry_is_fresh(path: &Path, now: SystemTime, max_age: Duration) -> bool {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age < max_age)
}

pub fn cache_is_fresh(modified: SystemTime, now: SystemTime, max_age: Duration) -> bool {
    now.duration_since(modified)
        .map(|age| age < max_age)
        .unwrap_or(false)
}

pub fn noop_progress(_: Progress) {}
pub fn never_cancelled() -> bool {
    false
}

pub fn check_cancelled(cancelled: Option<&CancelCallback>) -> Result<(), PrepareError> {
    if cancelled.is_some_and(|cancelled| cancelled()) {
        Err(PrepareError::Cancelled)
    } else {
        Ok(())
    }
}

struct PartialFile<'a> {
    path: &'a Path,
}

impl<'a> PartialFile<'a> {
    fn new(path: &'a Path) -> Self {
        Self { path }
    }
}

impl Drop for PartialFile<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::UNIX_EPOCH;

    fn registry_value() -> serde_json::Value {
        json!({
            "version": "1.0.0",
            "agents": [{
                "id": "demo",
                "name": "Demo Agent",
                "version": "1.2.3",
                "description": "demo",
                "distribution": {
                    "binary": {
                        "linux-x86_64": {
                            "archive": "https://example.test/demo.tar.gz",
                            "cmd": "./demo",
                            "args": ["acp"],
                            "env": {"DEMO": "1"},
                            "sha256": "a".repeat(64)
                        }
                    },
                    "npx": {
                        "package": "@scope/demo",
                        "args": ["--acp"]
                    }
                }
            }]
        })
    }

    #[test]
    fn parses_and_validates_registry() {
        let registry = Registry::from_value(registry_value()).unwrap();
        assert_eq!(registry.agents[0].id, "demo");
        assert_eq!(
            registry.agents[0].distribution.binary["linux-x86_64"].cmd,
            "./demo"
        );
    }

    #[test]
    fn rejects_duplicate_ids_and_unsafe_commands() {
        let mut value = registry_value();
        let duplicate = value["agents"][0].clone();
        value["agents"].as_array_mut().unwrap().push(duplicate);
        assert!(Registry::from_value(value)
            .unwrap_err()
            .contains("duplicate"));

        let mut value = registry_value();
        value["agents"][0]["distribution"]["binary"]["linux-x86_64"]["cmd"] = json!("../demo");
        assert!(Registry::from_value(value)
            .unwrap_err()
            .contains("unsafe command"));
    }

    #[test]
    fn cache_freshness_uses_a_24_hour_boundary() {
        let now = UNIX_EPOCH + Duration::from_secs(100_000);
        assert!(cache_is_fresh(
            now - Duration::from_secs(REGISTRY_TTL.as_secs() - 1),
            now,
            REGISTRY_TTL
        ));
        assert!(!cache_is_fresh(now - REGISTRY_TTL, now, REGISTRY_TTL));
    }
}
