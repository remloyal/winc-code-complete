use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::distribution::{
    command_file, command_name, command_path, npm_program, package_name, package_programs,
    pick_bin, program_name, Source, Target,
};
use super::{AgentInfo, Readiness};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeTools {
    pub node: Option<PathBuf>,
    pub npm: Option<PathBuf>,
    pub npm_cli: Option<PathBuf>,
    pub fnm_dir: Option<PathBuf>,
}

impl NodeTools {
    pub fn detect() -> Self {
        let path_dirs = path_folders();
        let mut roots = Vec::new();
        if let Some(dir) = std::env::var_os("FNM_DIR").filter(|value| !value.is_empty()) {
            roots.push(PathBuf::from(dir));
        }
        if let Some(fnm) = find_program_in_dirs("fnm", &path_dirs) {
            if let Some(parent) = fnm.parent() {
                roots.push(parent.to_path_buf());
            }
        }
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|value| !value.is_empty())
        {
            roots.push(PathBuf::from(home).join(".fnm"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|value| !value.is_empty()) {
            roots.push(PathBuf::from(appdata).join("fnm"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|value| !value.is_empty()) {
            roots.push(PathBuf::from(local).join("fnm"));
        }
        let mut tools = Self {
            node: find_program_in_dirs("node", &path_dirs),
            npm: find_program_in_dirs("npm", &path_dirs),
            npm_cli: None,
            fnm_dir: None,
        };
        if let Some((dir, node, cli)) = find_fnm_default(&roots) {
            let npm = find_npm_shim(&dir);
            tools.node = Some(node);
            tools.npm = npm.or(tools.npm);
            tools.npm_cli = Some(cli);
            tools.fnm_dir = Some(dir);
        }
        tools
    }

    pub fn available(&self) -> bool {
        self.npm.is_some() || (self.node.is_some() && self.npm_cli.is_some())
    }

    pub fn npm_command(&self) -> Option<(PathBuf, Vec<OsString>)> {
        if let (Some(node), Some(cli)) = (&self.node, &self.npm_cli) {
            if cli.is_file() && node.is_file() {
                return Some((node.clone(), vec![cli.as_os_str().to_owned()]));
            }
        }
        self.npm
            .as_ref()
            .filter(|path| path.is_file())
            .map(|path| (path.clone(), Vec::new()))
    }

    pub fn from_path_dirs(path_dirs: &[PathBuf]) -> Self {
        Self {
            node: find_program_in_dirs("node", path_dirs),
            npm: find_program_in_dirs("npm", path_dirs),
            npm_cli: None,
            fnm_dir: None,
        }
    }
}

pub fn path_folders() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .collect()
        })
        .unwrap_or_default()
}

pub fn program_in_dir(dir: &Path, name: &str) -> Option<PathBuf> {
    if cfg!(windows) {
        for extension in ["exe", "cmd", "bat", "com"] {
            let candidate = dir.join(format!("{name}.{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    } else {
        let candidate = dir.join(name);
        candidate.is_file().then_some(candidate)
    }
}

pub fn find_program_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| program_in_dir(dir, name))
}

fn find_fnm_default(roots: &[PathBuf]) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let mut seen = BTreeSet::new();
    for root in roots {
        if !seen.insert(root.clone()) {
            continue;
        }
        let alias = root.join("aliases").join("default");
        let Ok(dir) = std::fs::canonicalize(&alias) else {
            continue;
        };
        let dir = strip_verbatim_prefix(dir);
        let node = node_in(&dir);
        let cli = npm_cli_in(&dir);
        if let (Some(node), Some(cli)) = (node, cli) {
            return Some((dir, node, cli));
        }
    }
    None
}

fn node_in(dir: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        let candidate = dir.join("node.exe");
        return candidate.is_file().then_some(candidate);
    }
    [dir.join("bin").join("node"), dir.join("node")]
        .into_iter()
        .find(|path| path.is_file())
}

fn npm_cli_in(dir: &Path) -> Option<PathBuf> {
    [
        dir.join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js"),
        dir.join("lib")
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

fn find_npm_shim(dir: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        [dir.join("npm.cmd"), dir.join("npm.exe"), dir.join("npm")]
            .into_iter()
            .find(|path| path.is_file())
    } else {
        [dir.join("bin").join("npm"), dir.join("npm")]
            .into_iter()
            .find(|path| path.is_file())
    }
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

pub fn installed_npm_program(package: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    let package = package_name(package);
    for dir in path_dirs {
        let modules = if cfg!(windows) {
            dir.join("node_modules")
        } else {
            let Some(parent) = dir.parent() else {
                continue;
            };
            parent.join("lib").join("node_modules")
        };
        if let Some(program) = package_program(&modules, dir, package) {
            return Some(program);
        }
    }
    package_programs(package)
        .into_iter()
        .find_map(|program| find_program_in_dirs(program, path_dirs))
}

fn package_program(modules: &Path, bins: &Path, package: &str) -> Option<PathBuf> {
    let manifest = std::fs::read(modules.join(package).join("package.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_slice(&manifest).ok()?;
    let bin = pick_bin(&manifest["bin"], package)?;
    let program = bins.join(command_file(&bin));
    program.is_file().then_some(program)
}

impl AgentInfo {
    pub fn readiness(&self) -> Readiness {
        self.readiness_with(
            &super::AgentPaths::default().install_root(),
            &Target::current(),
            &NodeTools::detect(),
            &path_folders(),
        )
    }

    pub fn readiness_with(
        &self,
        install_root: &Path,
        target: &Target,
        node: &NodeTools,
        path_dirs: &[PathBuf],
    ) -> Readiness {
        match &self.source {
            Source::Binary { folder, command } => {
                let installed = command_path(&install_root.join(folder), command);
                if installed.is_some_and(|path| path.is_file()) {
                    return Readiness::Cached;
                }
                if find_program_in_dirs(program_name(&self.id, command), path_dirs).is_some() {
                    return Readiness::OnPath;
                }
                let checksum = target
                    .binary(&self.distribution)
                    .and_then(|binary| binary.checksum());
                if checksum.is_some() {
                    Readiness::Downloads
                } else {
                    Readiness::Unsupported
                }
            }
            Source::Npm { folder, package } => {
                if npm_program(&install_root.join(folder), package_name(package)).is_some() {
                    return Readiness::Cached;
                }
                if installed_npm_program(package, path_dirs).is_some() {
                    return Readiness::OnPath;
                }
                if node.available() {
                    Readiness::Downloads
                } else {
                    Readiness::NeedsNode
                }
            }
            Source::Custom { command } => {
                let command = command.trim();
                let found = if command.contains(['/', '\\']) || Path::new(command).is_absolute() {
                    Path::new(command).is_file()
                } else {
                    find_program_in_dirs(command, path_dirs).is_some()
                };
                if found {
                    Readiness::OnPath
                } else {
                    Readiness::Unsupported
                }
            }
            Source::Unknown => Readiness::Unsupported,
        }
    }
}

pub fn command_program(id: &str, command: &str) -> String {
    let name = program_name(id, command);
    if cfg!(windows) {
        command_file(name)
    } else {
        command_name(name)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::TempDir;
    use super::super::{AgentInfo, Distribution, Source};
    use super::*;
    use crate::agents::distribution::BinaryDistribution;
    use std::collections::BTreeMap;

    fn binary_info(_temp: &TempDir, folder: &str, checksum: Option<String>) -> AgentInfo {
        let mut binaries = BTreeMap::new();
        binaries.insert(
            "linux-x86_64".to_owned(),
            BinaryDistribution {
                archive: "https://example.test/demo".to_owned(),
                cmd: "./demo".to_owned(),
                args: Vec::new(),
                env: BTreeMap::new(),
                sha256: checksum,
            },
        );
        AgentInfo {
            id: "demo".to_owned(),
            name: "Demo".to_owned(),
            description: String::new(),
            icon: String::new(),
            version: "1.0.0".to_owned(),
            source: Source::Binary {
                folder: folder.to_owned(),
                command: "./demo".to_owned(),
            },
            distribution: Distribution {
                binary: binaries,
                npx: None,
                uvx: None,
            },
        }
    }

    fn target() -> Target {
        Target {
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            musl: false,
        }
    }

    #[test]
    fn binary_readiness_distinguishes_cache_path_download_and_unsupported() {
        let temp = TempDir::new("readiness-binary");
        let folder = "demo-1.0.0";
        let hash = Some("a".repeat(64));
        let info = binary_info(&temp, folder, hash);

        assert_eq!(
            info.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::Downloads
        );

        let installed = temp.path().join(folder);
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::write(installed.join("demo"), b"bin").unwrap();
        assert_eq!(
            info.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::Cached
        );

        let path_dir = temp.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::write(
            path_dir.join(if cfg!(windows) { "demo.exe" } else { "demo" }),
            b"bin",
        )
        .unwrap();
        let on_path = binary_info(&temp, "other-1.0.0", Some("a".repeat(64)));
        assert_eq!(
            on_path.readiness_with(temp.path(), &target(), &NodeTools::default(), &[path_dir]),
            Readiness::OnPath
        );

        let missing_hash = binary_info(&temp, "missing-1.0.0", None);
        assert_eq!(
            missing_hash.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::Unsupported
        );
    }

    #[test]
    fn npm_readiness_distinguishes_cache_path_node_and_unsupported() {
        let temp = TempDir::new("readiness-npm");
        let folder = "demo-1.0.0";
        let package = "@scope/demo-cli";
        let info = AgentInfo {
            id: "demo".to_owned(),
            name: "Demo".to_owned(),
            description: String::new(),
            icon: String::new(),
            version: "1.0.0".to_owned(),
            source: Source::Npm {
                folder: folder.to_owned(),
                package: package.to_owned(),
            },
            distribution: Distribution::default(),
        };

        assert_eq!(
            info.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::NeedsNode
        );
        let node = NodeTools {
            npm: Some(temp.path().join("npm")),
            ..NodeTools::default()
        };
        assert_eq!(
            info.readiness_with(temp.path(), &target(), &node, &[]),
            Readiness::Downloads
        );

        let path_dir = temp.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        let program = if cfg!(windows) { "demo.cmd" } else { "demo" };
        std::fs::write(path_dir.join(program), b"bin").unwrap();
        assert_eq!(
            info.readiness_with(temp.path(), &target(), &NodeTools::default(), &[path_dir]),
            Readiness::OnPath
        );

        let installed = temp.path().join(folder);
        std::fs::create_dir_all(installed.join("node_modules").join(package)).unwrap();
        std::fs::write(
            installed
                .join("node_modules")
                .join(package)
                .join("package.json"),
            r#"{"bin":{"demo":"bin/demo.js"}}"#,
        )
        .unwrap();
        let bins = installed.join("node_modules").join(".bin");
        std::fs::create_dir_all(&bins).unwrap();
        std::fs::write(
            bins.join(if cfg!(windows) { "demo.cmd" } else { "demo" }),
            b"shim",
        )
        .unwrap();
        assert_eq!(
            info.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::Cached
        );
    }

    #[test]
    fn custom_and_unknown_readiness() {
        let temp = TempDir::new("readiness-custom");
        let command = temp
            .path()
            .join(if cfg!(windows) { "agent.exe" } else { "agent" });
        std::fs::write(&command, b"bin").unwrap();
        let custom = AgentInfo {
            id: "custom:demo".to_owned(),
            name: "Demo".to_owned(),
            description: String::new(),
            icon: String::new(),
            version: String::new(),
            source: Source::Custom {
                command: command.to_string_lossy().into_owned(),
            },
            distribution: Distribution::default(),
        };
        assert_eq!(
            custom.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::OnPath
        );
        let unknown = AgentInfo {
            source: Source::Unknown,
            ..custom
        };
        assert_eq!(
            unknown.readiness_with(temp.path(), &target(), &NodeTools::default(), &[]),
            Readiness::Unsupported
        );
    }
}
