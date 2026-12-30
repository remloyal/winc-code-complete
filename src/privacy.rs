//! Basic sensitive-file protection: documents matching these rules never trigger completions,
//! so their content is never sent to a model provider.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

const BLOCKED_DIRS: &[&str] = &[
    ".git",
    ".ssh",
    ".aws",
    ".gnupg",
    "node_modules",
    "target",
    ".venv",
    "venv",
];

const SENSITIVE_EXTENSIONS: &[&str] = &[
    "pem", "key", "p8", "p12", "pfx", "jks", "keystore", "kdbx", "crt", "der",
];

const CONFIG_OR_SCRIPT_EXTENSIONS: &[&str] = &[
    "json",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "env",
    "properties",
    "txt",
    "sh",
    "bash",
    "zsh",
    "ps1",
    "bat",
    "cmd",
];

const KEYWORDS: &[&str] = &[
    "secret",
    "credential",
    "private_key",
    "privatekey",
    "passwd",
    "password",
];

pub fn is_sensitive_path(path: Option<&Path>, name: &str) -> bool {
    if let Some(path) = path {
        for component in path.components() {
            if let Some(text) = component.as_os_str().to_str() {
                if BLOCKED_DIRS.iter().any(|d| text.eq_ignore_ascii_case(d)) {
                    return true;
                }
            }
        }
    }

    let file_name = path
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or(name)
        .to_ascii_lowercase();

    if file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".env")
        || matches!(
            file_name.as_str(),
            ".envrc" | ".npmrc" | ".netrc" | ".pypirc"
        )
    {
        return true;
    }

    if file_name.starts_with("id_rsa")
        || file_name.starts_with("id_ed25519")
        || file_name.starts_with("id_ecdsa")
        || file_name.starts_with("id_dsa")
    {
        return true;
    }

    let extension = file_name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    if SENSITIVE_EXTENSIONS.contains(&extension) {
        return true;
    }

    // Only block keyword-named config/data/script files; source files such as
    // `src/secret_manager.rs` stay enabled.
    CONFIG_OR_SCRIPT_EXTENSIONS.contains(&extension)
        && KEYWORDS.iter().any(|k| file_name.contains(k))
}

/// Built-in sensitive rules plus the workspace `.winc-completeignore` (gitignore syntax).
pub struct SensitiveMatcher {
    workspace_root: Option<PathBuf>,
    ignore: Option<Gitignore>,
    ignore_path: Option<PathBuf>,
    ignore_mtime: Option<SystemTime>,
}

impl Default for SensitiveMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl SensitiveMatcher {
    pub fn new() -> Self {
        Self {
            workspace_root: None,
            ignore: None,
            ignore_path: None,
            ignore_mtime: None,
        }
    }

    pub fn set_workspace_root(&mut self, root: Option<PathBuf>) {
        self.workspace_root = root;
        self.ignore = None;
        self.ignore_path = None;
        self.ignore_mtime = None;
        self.refresh();
    }

    /// Re-reads `.winc-completeignore` when it was created, removed or modified.
    pub fn refresh(&mut self) {
        let Some(root) = self.workspace_root.clone() else {
            self.ignore = None;
            self.ignore_path = None;
            self.ignore_mtime = None;
            return;
        };
        let path = root.join(".winc-completeignore");
        let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
        if self.ignore_path.as_ref() == Some(&path) && self.ignore_mtime == mtime {
            return;
        }
        self.ignore_path = Some(path.clone());
        self.ignore_mtime = mtime;
        if mtime.is_none() {
            self.ignore = None;
            return;
        }
        let mut builder = GitignoreBuilder::new(&root);
        if let Some(error) = builder.add(&path) {
            crate::log_warn!("ignore file {}: {}", path.display(), error);
        }
        self.ignore = builder.build().ok();
    }

    pub fn is_sensitive(&self, path: Option<&Path>, name: &str) -> bool {
        if is_sensitive_path(path, name) {
            return true;
        }
        let (Some(path), Some(ignore)) = (path, &self.ignore) else {
            return false;
        };
        let Some(root) = &self.workspace_root else {
            return false;
        };
        if !path.starts_with(root) {
            return false;
        }
        ignore
            .matched_path_or_any_parents(path, path.is_dir())
            .is_ignore()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_common_sensitive_paths() {
        assert!(is_sensitive_path(Some(Path::new("proj/.env")), ".env"));
        assert!(is_sensitive_path(
            Some(Path::new("proj/.env.local")),
            ".env.local"
        ));
        assert!(is_sensitive_path(
            Some(Path::new("proj/certs/server.pem")),
            "server.pem"
        ));
        assert!(is_sensitive_path(
            Some(Path::new("proj/node_modules/foo.js")),
            "foo.js"
        ));
        assert!(is_sensitive_path(
            Some(Path::new("proj/credentials.json")),
            "credentials.json"
        ));
        assert!(is_sensitive_path(
            Some(Path::new("proj/secret.yaml")),
            "secret.yaml"
        ));
    }

    #[test]
    fn keeps_regular_source_files_enabled() {
        assert!(!is_sensitive_path(
            Some(Path::new("proj/src/main.rs")),
            "main.rs"
        ));
        assert!(!is_sensitive_path(
            Some(Path::new("proj/src/secret_manager.rs")),
            "secret_manager.rs"
        ));
        assert!(!is_sensitive_path(
            Some(Path::new("proj/README.md")),
            "README.md"
        ));
        assert!(!is_sensitive_path(None, "Untitled-1"));
    }

    #[test]
    fn applies_winc_complete_ignore_file() {
        let root =
            std::env::temp_dir().join(format!("winc_complete_ignore_{}", std::process::id()));
        let _ = fs::create_dir_all(root.join("config/prod"));
        fs::write(
            root.join(".winc-completeignore"),
            "*.internal.ts\nconfig/prod/\n",
        )
        .unwrap();
        let mut matcher = SensitiveMatcher::new();
        matcher.set_workspace_root(Some(root.clone()));
        assert!(matcher.is_sensitive(Some(&root.join("src/foo.internal.ts")), "foo.internal.ts"));
        assert!(matcher.is_sensitive(Some(&root.join("config/prod/app.ts")), "app.ts"));
        assert!(!matcher.is_sensitive(Some(&root.join("src/main.ts")), "main.ts"));
        // Built-in rules still apply.
        assert!(matcher.is_sensitive(Some(&root.join(".env")), ".env"));
        let _ = fs::remove_dir_all(&root);
    }
}
