use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::acp::Launch;

pub const CUSTOM_PREFIX: &str = "custom";
const MAX_CUSTOM_FILE_BYTES: u64 = 4 * 1024 * 1024;
static CUSTOM_LOCK: Mutex<()> = Mutex::new(());
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAgent {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl CustomAgent {
    pub fn new(
        name: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    ) -> Self {
        Self {
            id: String::new(),
            name: name.into(),
            command: command.into(),
            args,
            env,
        }
    }

    pub fn label(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_owned();
        }
        let command = self.command.trim();
        command
            .rsplit(['/', '\\'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(command)
            .to_owned()
    }

    pub fn to_launch(&self) -> Launch {
        Launch {
            program: self.command.trim().to_owned(),
            args: self.args.clone(),
            env: self
                .env
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
            raw_args: Vec::new(),
        }
    }
}

impl From<&CustomAgent> for Launch {
    fn from(agent: &CustomAgent) -> Self {
        agent.to_launch()
    }
}

pub fn is_custom_id(id: &str) -> bool {
    id == CUSTOM_PREFIX
        || id
            .strip_prefix(CUSTOM_PREFIX)
            .is_some_and(|rest| rest.starts_with(':'))
}

pub fn validate_custom_id(id: &str) -> Result<(), CustomError> {
    let Some(suffix) = id.strip_prefix("custom:") else {
        return Err(CustomError::Invalid(
            "custom agent id must start with custom:".to_owned(),
        ));
    };
    if suffix.is_empty()
        || suffix == "."
        || suffix == ".."
        || !suffix
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
    {
        return Err(CustomError::Invalid(format!(
            "invalid custom agent id: {id}"
        )));
    }
    Ok(())
}

pub fn validate_custom(agent: &CustomAgent) -> Result<(), CustomError> {
    validate_custom_id(&agent.id)?;
    if agent.name.trim().is_empty() {
        return Err(CustomError::Invalid(
            "custom agent name is empty".to_owned(),
        ));
    }
    if agent.command.trim().is_empty() {
        return Err(CustomError::Invalid(
            "custom agent command is empty".to_owned(),
        ));
    }
    if agent.command.contains('\0') || agent.args.iter().any(|arg| arg.contains('\0')) {
        return Err(CustomError::Invalid(
            "custom agent command or argument contains NUL".to_owned(),
        ));
    }
    for (name, value) in &agent.env {
        let mut chars = name.chars();
        let valid_start = chars
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_');
        if !valid_start
            || !chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            || value.contains('\0')
        {
            return Err(CustomError::Invalid(format!(
                "invalid custom agent environment entry: {name}"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustomError {
    Invalid(String),
    Io(String),
    NotFound(String),
    Conflict(String),
}

impl fmt::Display for CustomError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message)
            | Self::Io(message)
            | Self::NotFound(message)
            | Self::Conflict(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for CustomError {}

pub struct CustomStore {
    path: PathBuf,
}

impl CustomStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list(&self) -> Result<Vec<CustomAgent>, CustomError> {
        let _guard = CUSTOM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        self.load_locked()
    }

    pub fn get(&self, id: &str) -> Result<Option<CustomAgent>, CustomError> {
        if validate_custom_id(id).is_err() {
            return Ok(None);
        }
        Ok(self.list()?.into_iter().find(|agent| agent.id == id))
    }

    pub fn create(&self, agent: CustomAgent) -> Result<CustomAgent, CustomError> {
        let _guard = CUSTOM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut agents = self.load_locked()?;
        let mut agent = agent;
        if agent.id.is_empty() {
            loop {
                let candidate = new_custom_id();
                if !agents.iter().any(|known| known.id == candidate) {
                    agent.id = candidate;
                    break;
                }
            }
        }
        validate_custom(&agent)?;
        if agents.iter().any(|known| known.id == agent.id) {
            return Err(CustomError::Conflict(format!(
                "custom agent already exists: {}",
                agent.id
            )));
        }
        agents.push(agent.clone());
        self.save_locked(&agents)?;
        Ok(agent)
    }

    pub fn update(&self, id: &str, mut agent: CustomAgent) -> Result<CustomAgent, CustomError> {
        let _guard = CUSTOM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        validate_custom_id(id)?;
        agent.id = id.to_owned();
        validate_custom(&agent)?;
        let mut agents = self.load_locked()?;
        let Some(index) = agents.iter().position(|known| known.id == id) else {
            return Err(CustomError::NotFound(format!(
                "custom agent not found: {id}"
            )));
        };
        agents[index] = agent.clone();
        self.save_locked(&agents)?;
        Ok(agent)
    }

    pub fn delete(&self, id: &str) -> Result<bool, CustomError> {
        let _guard = CUSTOM_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        validate_custom_id(id)?;
        let mut agents = self.load_locked()?;
        let before = agents.len();
        agents.retain(|agent| agent.id != id);
        if agents.len() == before {
            return Ok(false);
        }
        self.save_locked(&agents)?;
        Ok(true)
    }

    fn load_locked(&self) -> Result<Vec<CustomAgent>, CustomError> {
        let metadata = match fs::metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(CustomError::Io(error.to_string())),
        };
        if !metadata.is_file() || metadata.len() > MAX_CUSTOM_FILE_BYTES {
            return Err(CustomError::Invalid(format!(
                "custom agent file is invalid or too large: {}",
                self.path.display()
            )));
        }
        let bytes = fs::read(&self.path).map_err(|error| CustomError::Io(error.to_string()))?;
        let value: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| CustomError::Invalid(error.to_string()))?;
        let customs = value["customs"].as_array().ok_or_else(|| {
            CustomError::Invalid("custom agent file has no customs list".to_owned())
        })?;
        let mut agents = Vec::with_capacity(customs.len());
        for value in customs {
            let agent: CustomAgent = serde_json::from_value(value.clone())
                .map_err(|error| CustomError::Invalid(error.to_string()))?;
            validate_custom(&agent)?;
            if agents
                .iter()
                .any(|known: &CustomAgent| known.id == agent.id)
            {
                return Err(CustomError::Invalid(format!(
                    "duplicate custom agent id: {}",
                    agent.id
                )));
            }
            agents.push(agent);
        }
        Ok(agents)
    }

    fn save_locked(&self, agents: &[CustomAgent]) -> Result<(), CustomError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|error| CustomError::Io(error.to_string()))?;
        }
        let value = serde_json::json!({
            "version": 1,
            "customs": agents,
        });
        let bytes = serde_json::to_vec_pretty(&value)
            .map_err(|error| CustomError::Io(error.to_string()))?;
        let partial = self.path.with_file_name(format!(
            "{}.{}.partial",
            self.path.file_name().unwrap_or_default().to_string_lossy(),
            super::install::temp_suffix()
        ));
        fs::write(&partial, bytes).map_err(|error| CustomError::Io(error.to_string()))?;
        let result =
            super::install::atomic_replace_file(&partial, &self.path).map_err(CustomError::Io);
        if result.is_err() {
            let _ = fs::remove_file(&partial);
        }
        result
    }
}

fn new_custom_id() -> String {
    let sequence = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("custom:{:x}{:x}", nanos, sequence)
}

#[cfg(test)]
mod tests {
    use super::super::test_support::TempDir;
    use super::*;

    fn sample() -> CustomAgent {
        CustomAgent {
            id: "custom:demo".to_owned(),
            name: "Demo".to_owned(),
            command: "demo-agent".to_owned(),
            args: vec!["--acp".to_owned(), "--verbose".to_owned()],
            env: BTreeMap::from([("DEMO_KEY".to_owned(), "1".to_owned())]),
        }
    }

    #[test]
    fn custom_crud_persists_and_reloads() {
        let temp = TempDir::new("custom");
        let store = CustomStore::new(temp.path().join("custom-agents.json"));

        let created = store.create(sample()).unwrap();
        assert_eq!(created.id, "custom:demo");
        assert_eq!(store.list().unwrap(), vec![created.clone()]);

        let mut changed = created.clone();
        changed.name = "Updated".to_owned();
        changed.args.push("--new".to_owned());
        let updated = store.update("custom:demo", changed).unwrap();
        assert_eq!(updated.name, "Updated");

        let reloaded = CustomStore::new(temp.path().join("custom-agents.json"));
        assert_eq!(reloaded.get("custom:demo").unwrap().unwrap(), updated);
        assert!(reloaded.delete("custom:demo").unwrap());
        assert!(!reloaded.delete("custom:demo").unwrap());
        assert!(reloaded.list().unwrap().is_empty());
    }

    #[test]
    fn custom_create_generates_valid_id_and_rejects_invalid_values() {
        let temp = TempDir::new("custom-invalid");
        let store = CustomStore::new(temp.path().join("custom-agents.json"));

        let mut input = sample();
        input.id.clear();
        let created = store.create(input).unwrap();
        assert!(created.id.starts_with("custom:"));
        validate_custom_id(&created.id).unwrap();

        let mut bad = sample();
        bad.id = "custom:../bad".to_owned();
        assert!(matches!(store.create(bad), Err(CustomError::Invalid(_))));

        let mut bad = sample();
        bad.id = "custom:empty".to_owned();
        bad.command = "  ".to_owned();
        assert!(matches!(store.create(bad), Err(CustomError::Invalid(_))));

        assert_eq!(store.create(sample()).unwrap().id, "custom:demo");
        assert!(matches!(
            store.create(sample()),
            Err(CustomError::Conflict(_))
        ));
    }

    #[test]
    fn custom_converts_to_acp_launch() {
        let agent = sample();
        let launch = agent.to_launch();
        assert_eq!(launch.program, "demo-agent");
        assert_eq!(launch.args, vec!["--acp", "--verbose"]);
        assert_eq!(launch.env, vec![("DEMO_KEY".to_owned(), "1".to_owned())]);
        assert!(launch.raw_args.is_empty());
        assert_eq!(Launch::from(&agent), launch);
    }
}
