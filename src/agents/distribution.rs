use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::registry::RegistryAgent;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Distribution {
    #[serde(default)]
    pub binary: BTreeMap<String, BinaryDistribution>,
    #[serde(default)]
    pub npx: Option<NpxDistribution>,
    #[serde(default)]
    pub uvx: Option<UvxDistribution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BinaryDistribution {
    pub archive: String,
    pub cmd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

impl BinaryDistribution {
    pub fn checksum(&self) -> Option<&str> {
        self.sha256.as_deref().filter(|hash| valid_sha256(hash))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NpxDistribution {
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UvxDistribution {
    pub package: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Unknown,
    Binary { folder: String, command: String },
    Npm { folder: String, package: String },
    Custom { command: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub os: String,
    pub arch: String,
    pub musl: bool,
}

impl Target {
    pub fn current() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            other => other,
        }
        .to_owned();
        Self {
            os,
            arch: std::env::consts::ARCH.to_owned(),
            musl: is_musl(),
        }
    }

    pub fn binary<'a>(&self, distribution: &'a Distribution) -> Option<&'a BinaryDistribution> {
        binary_for(&distribution.binary, &self.os, &self.arch, self.musl)
    }
}

pub fn binary_for<'a>(
    binaries: &'a BTreeMap<String, BinaryDistribution>,
    os: &str,
    arch: &str,
    musl: bool,
) -> Option<&'a BinaryDistribution> {
    let key = format!("{os}-{arch}");
    if musl {
        binaries.get(&format!("{key}-musl"))
    } else {
        binaries.get(&key)
    }
}

pub fn source_for(agent: &RegistryAgent, target: &Target) -> Source {
    let folder = folder_label(&agent.id, &agent.version);
    if let Some(binary) = target.binary(&agent.distribution) {
        if binary.checksum().is_some() || agent.distribution.npx.is_none() {
            return Source::Binary {
                folder,
                command: binary.cmd.clone(),
            };
        }
    }
    if let Some(npx) = &agent.distribution.npx {
        return Source::Npm {
            folder,
            package: npx.package.clone(),
        };
    }
    Source::Unknown
}

pub fn folder_label(id: &str, version: &str) -> String {
    let safe = |text: &str| {
        text.chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || "._-".contains(ch) {
                    ch
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    let mut label = format!("{}-{}", safe(id), safe(version));
    if label.chars().all(|ch| ch != '.') {
        return label;
    }
    if label.starts_with('.') || label.ends_with('.') {
        label = label.trim_matches('.').to_owned();
    }
    if label.is_empty() {
        label = format!("agent-{:016x}", stable_hash(&format!("{id}\0{version}")));
    }
    label
}

pub fn stable_hash(text: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn valid_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.chars().all(|ch| ch.is_ascii_hexdigit())
}

pub fn safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.contains('\0') || path.starts_with('/') || path.starts_with('\\') {
        return false;
    }
    let normalized = path.replace('\\', "/");
    let mut parts = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".");
    if parts.clone().next().is_some_and(|part| part.ends_with(':')) {
        return false;
    }
    parts.all(|part| part != ".." && part != ".")
}

pub fn command_path(folder: &Path, command: &str) -> Option<PathBuf> {
    safe_relative_path(command).then(|| folder.join(command.replace('\\', "/")))
}

pub fn program_name<'a>(id: &str, command: &'a str) -> &'a str {
    if id == "antigravity-acp" {
        return "agy";
    }
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let name = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .unwrap_or(name);
    ["-darwin-", "-linux-", "-windows-"]
        .iter()
        .find_map(|marker| name.split_once(marker))
        .map_or(name, |(prefix, _)| prefix)
}

pub fn package_name(spec: &str) -> &str {
    match spec.get(1..).and_then(|rest| rest.find('@')) {
        Some(index) => &spec[..index + 1],
        None => spec,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedPackage {
    pub name: String,
    pub version: String,
    pub spec: String,
}

pub fn pin_package(package: &str, agent_version: &str) -> Result<PinnedPackage, String> {
    let package = package.trim();
    if package.is_empty() || package.chars().any(char::is_whitespace) {
        return Err("npm package is empty or contains whitespace".to_owned());
    }
    let name = package_name(package);
    if !valid_package_name(name) {
        return Err(format!("invalid npm package: {package}"));
    }
    let supplied = package
        .get(name.len()..)
        .and_then(|rest| rest.strip_prefix('@'));
    let version = match supplied {
        Some(version) if !version.is_empty() => version,
        Some(_) => return Err("npm package has an empty version".to_owned()),
        None => agent_version,
    };
    if !valid_exact_version(version) {
        return Err(format!("npm package version is not exact: {version}"));
    }
    Ok(PinnedPackage {
        name: name.to_owned(),
        version: version.to_owned(),
        spec: format!("{name}@{version}"),
    })
}

fn valid_package_name(name: &str) -> bool {
    let scoped = name.starts_with('@');
    let name = name.strip_prefix('@').unwrap_or(name);
    let mut parts = name.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    let valid_part = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch))
    };
    valid_part(first)
        && match parts.next() {
            None => !scoped,
            Some(second) => scoped && parts.next().is_none() && valid_part(second),
        }
}

fn valid_exact_version(version: &str) -> bool {
    version.chars().next().is_some_and(|ch| ch.is_ascii_digit())
        && version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ".-+_".contains(ch))
        && !version.contains(['^', '~', '*', '|', '<', '>', '='])
}

pub fn npm_install_args(prefix: &Path, spec: &str) -> Vec<OsString> {
    ["install", "--prefix"]
        .into_iter()
        .map(OsString::from)
        .chain([prefix.as_os_str().to_owned()])
        .chain(["--no-audit", "--no-fund", "--no-save"].map(OsString::from))
        .chain([OsString::from(spec)])
        .collect()
}

pub fn package_programs(package: &str) -> Vec<&str> {
    let last = package.rsplit('/').next().unwrap_or(package);
    let short = last
        .strip_suffix("-cli")
        .or_else(|| last.strip_suffix("-code"));
    std::iter::once(last)
        .filter(|name| *name != "cli")
        .chain(short)
        .collect()
}

pub fn pick_bin(value: &serde_json::Value, package: &str) -> Option<String> {
    let last = package.rsplit('/').next().unwrap_or(package);
    match value {
        serde_json::Value::String(_) => Some(last.to_owned()),
        serde_json::Value::Object(map) => {
            if map.contains_key(last) {
                Some(last.to_owned())
            } else {
                let mut names: Vec<_> = map.keys().collect();
                names.sort();
                names.first().map(|name| (*name).clone())
            }
        }
        _ => None,
    }
}

pub fn npm_program(root: &Path, package: &str) -> Option<PathBuf> {
    let modules = root.join("node_modules");
    let manifest = std::fs::read(modules.join(package).join("package.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).ok()?;
    let bin = pick_bin(&manifest["bin"], package)?;
    let program = modules.join(".bin").join(command_file(&bin));
    program.is_file().then_some(program)
}

pub fn command_file(unix: &str) -> String {
    if cfg!(windows) {
        format!("{unix}.cmd")
    } else {
        unix.to_owned()
    }
}

pub fn command_name(unix: &str) -> String {
    if cfg!(windows) {
        format!("{unix}.exe")
    } else {
        unix.to_owned()
    }
}

fn is_musl() -> bool {
    cfg!(target_os = "linux")
        && std::fs::read_dir("/lib").is_ok_and(|mut entries| {
            entries.any(|entry| {
                entry.is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("ld-musl-"))
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_platform_and_musl_binaries() {
        let mut binaries = BTreeMap::new();
        for key in ["linux-x86_64", "linux-x86_64-musl", "windows-x86_64"] {
            binaries.insert(
                key.to_owned(),
                BinaryDistribution {
                    archive: format!("https://example.test/{key}"),
                    cmd: "./agent".to_owned(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    sha256: Some("a".repeat(64)),
                },
            );
        }
        assert_eq!(
            binary_for(&binaries, "linux", "x86_64", false)
                .unwrap()
                .archive,
            "https://example.test/linux-x86_64"
        );
        assert_eq!(
            binary_for(&binaries, "linux", "x86_64", true)
                .unwrap()
                .archive,
            "https://example.test/linux-x86_64-musl"
        );
        assert!(binary_for(&binaries, "darwin", "aarch64", false).is_none());
    }

    #[test]
    fn pins_scoped_and_unscoped_npm_packages() {
        assert_eq!(
            pin_package("@scope/agent", "1.2.3").unwrap().spec,
            "@scope/agent@1.2.3"
        );
        assert_eq!(
            pin_package("agent-cli", "1.2.3-beta.1").unwrap().spec,
            "agent-cli@1.2.3-beta.1"
        );
        assert_eq!(
            pin_package("agent-cli@2.0.0", "1.2.3").unwrap().spec,
            "agent-cli@2.0.0"
        );
        assert!(pin_package("agent-cli", "latest").is_err());
        assert!(pin_package("agent-cli", "^1.2.3").is_err());
    }

    #[test]
    fn npm_arguments_are_fixed_and_ordered() {
        let args = npm_install_args(Path::new("/tmp/agent.partial"), "@scope/agent@1.2.3");
        let args: Vec<_> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "install",
                "--prefix",
                "/tmp/agent.partial",
                "--no-audit",
                "--no-fund",
                "--no-save",
                "@scope/agent@1.2.3",
            ]
        );
    }

    #[test]
    fn rejects_unsafe_relative_commands() {
        assert!(safe_relative_path("./bin/agent"));
        assert!(safe_relative_path("bin\\agent"));
        assert!(!safe_relative_path("../agent"));
        assert!(!safe_relative_path("/agent"));
        assert!(!safe_relative_path("C:\\agent"));
        assert!(!safe_relative_path("bin/../../agent"));
    }
}
