use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{json, Value};

use super::test_support::{MockTransport, TempDir};
use super::*;
use crate::agents::distribution::folder_label;
use crate::agents::sha256::sha256_hex;

fn target_key() -> String {
    let target = Target::current();
    let base = format!("{}-{}", target.os, target.arch);
    if target.musl {
        format!("{base}-musl")
    } else {
        base
    }
}

fn registry_bytes(agents: Vec<Value>) -> Vec<u8> {
    json!({
        "version": "1.0.0",
        "agents": agents,
    })
    .to_string()
    .into_bytes()
}

fn binary_agent(id: &str, version: &str, cmd: &str, archive: &str, sha256: &str) -> Value {
    json!({
        "id": id,
        "name": "Demo Binary",
        "version": version,
        "description": "demo binary agent",
        "icon": "https://example.test/icon.svg",
        "distribution": {
            "binary": {
                target_key(): {
                    "archive": archive,
                    "cmd": cmd,
                    "args": ["acp"],
                    "env": {"DEMO_ENV": "1"},
                    "sha256": sha256
                }
            }
        }
    })
}

fn npx_agent(id: &str, version: &str, package: &str) -> Value {
    json!({
        "id": id,
        "name": "Demo NPM",
        "version": version,
        "description": "demo npm agent",
        "distribution": {
            "npx": {
                "package": package,
                "args": ["--acp"],
                "env": {"NPM_ENV": "1"}
            }
        }
    })
}

fn uvx_agent(id: &str, version: &str) -> Value {
    json!({
        "id": id,
        "name": "Demo UVX",
        "version": version,
        "distribution": {
            "uvx": {
                "package": "demo-uvx==1.0.0",
                "args": ["-x"]
            }
        }
    })
}

fn write_registry(paths: &AgentPaths, bytes: &[u8]) {
    let registry = Registry::from_json_bytes(bytes).unwrap();
    registry::write_cache(&paths.registry_cache_path(), &registry).unwrap();
}

#[tokio::test]
async fn registry_downloads_validates_caches_and_falls_back_offline() {
    let temp = TempDir::new("registry-cache");
    let paths = AgentPaths::new(temp.path());
    let transport = Arc::new(MockTransport::bytes(registry_bytes(vec![npx_agent(
        "npm-demo",
        "1.0.0",
        "@scope/demo@1.0.0",
    )])));
    let agents = Agents::from_paths(paths.clone(), transport.clone());

    let first = agents.list().await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].id, "npm-demo");
    assert_eq!(transport.calls(), 1);
    assert!(paths.registry_cache_path().is_file());

    let second = agents.list().await.unwrap();
    assert_eq!(second, first);
    assert_eq!(transport.calls(), 1);

    let refreshed = agents.refresh_registry().await.unwrap();
    assert_eq!(refreshed.origin, RegistryOrigin::Network);
    assert_eq!(transport.calls(), 2);

    transport.set_error("offline");
    let fallback = agents.refresh_registry().await.unwrap();
    assert_eq!(fallback.origin, RegistryOrigin::Cache);
    assert_eq!(fallback.registry.agents.len(), 1);
    assert_eq!(transport.calls(), 3);

    transport.set_bytes(b"not json");
    let fallback = agents.refresh_registry().await.unwrap();
    assert_eq!(fallback.origin, RegistryOrigin::Cache);
    assert!(paths.registry_cache_path().is_file());
    assert_eq!(agents.cached_registry().unwrap().agents[0].id, "npm-demo");
}

#[tokio::test]
async fn invalid_registry_is_not_cached() {
    let temp = TempDir::new("registry-invalid");
    let paths = AgentPaths::new(temp.path());
    let transport = Arc::new(MockTransport::bytes(b"not json".to_vec()));
    let agents = Agents::from_paths(paths.clone(), transport);

    assert!(agents.list().await.is_err());
    assert!(!paths.registry_cache_path().exists());
    let leftovers: Vec<_> = std::fs::read_dir(paths.registry_cache_path().parent().unwrap())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".partial"))
        .collect();
    assert!(leftovers.is_empty());
}

#[tokio::test]
async fn binary_install_is_versioned_verified_and_rolls_back() {
    let temp = TempDir::new("binary-install");
    let paths = AgentPaths::new(temp.path());
    let payload = b"binary-payload-v1".to_vec();
    let checksum = sha256_hex(&payload);
    let registry_v1 = registry_bytes(vec![binary_agent(
        "demo-bin",
        "1.0.0",
        "./demo-bin",
        "https://example.test/demo.bin",
        &checksum,
    )]);
    let transport = Arc::new(MockTransport::bytes(payload));
    let agents = Agents::from_paths(paths.clone(), transport.clone());
    write_registry(&paths, &registry_v1);
    let context = PrepareContext::default();

    let launch = agents
        .prepare("demo-bin", &context, true, |_| {}, || false)
        .await
        .unwrap();
    assert!(std::path::Path::new(&launch.program).is_file());
    assert_eq!(launch.args, vec!["acp"]);
    assert_eq!(launch.env, vec![("DEMO_ENV".to_owned(), "1".to_owned())]);
    assert!(launch.program.contains(&folder_label("demo-bin", "1.0.0")));
    assert_eq!(transport.calls(), 1);

    let again = agents
        .prepare("demo-bin", &context, true, |_| {}, || false)
        .await
        .unwrap();
    assert_eq!(again, launch);
    assert_eq!(transport.calls(), 1);

    let install_root = paths.install_root();
    let leftovers: Vec<_> = std::fs::read_dir(&install_root)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".partial") || name.ends_with(".download"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let bad_checksum = "0".repeat(64);
    let registry_v2 = registry_bytes(vec![binary_agent(
        "demo-bin",
        "2.0.0",
        "./demo-bin",
        "https://example.test/demo-v2.bin",
        &bad_checksum,
    )]);
    write_registry(&paths, &registry_v2);
    transport.set_bytes(b"binary-payload-v2".to_vec());

    let rolled_back = agents
        .prepare("demo-bin", &context, true, |_| {}, || false)
        .await
        .unwrap();
    assert_eq!(rolled_back.program, launch.program);
    assert_eq!(transport.calls(), 2);
    assert!(!install_root
        .join(folder_label("demo-bin", "2.0.0"))
        .exists());
}

#[tokio::test]
async fn checksum_mismatch_without_previous_version_fails_cleanly() {
    let temp = TempDir::new("checksum-fail");
    let paths = AgentPaths::new(temp.path());
    let bad_checksum = "f".repeat(64);
    let registry = registry_bytes(vec![binary_agent(
        "demo-bin",
        "1.0.0",
        "./demo-bin",
        "https://example.test/demo.bin",
        &bad_checksum,
    )]);
    write_registry(&paths, &registry);
    let transport = Arc::new(MockTransport::bytes(b"wrong bytes".to_vec()));
    let agents = Agents::from_paths(paths.clone(), transport);

    let error = agents
        .prepare(
            "demo-bin",
            &PrepareContext::default(),
            true,
            |_| {},
            || false,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, PrepareError::Failed(message) if message.contains("checksum mismatch"))
    );
    assert!(!paths
        .install_root()
        .join(folder_label("demo-bin", "1.0.0"))
        .exists());
    if let Ok(entries) = std::fs::read_dir(paths.install_root()) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(".partial") && !name.ends_with(".download"),
                "{name}"
            );
        }
    }
}

#[tokio::test]
async fn cancelled_prepare_does_not_download_or_install() {
    let temp = TempDir::new("cancel");
    let paths = AgentPaths::new(temp.path());
    let payload = b"binary-payload".to_vec();
    let checksum = sha256_hex(&payload);
    let registry = registry_bytes(vec![binary_agent(
        "demo-bin",
        "1.0.0",
        "./demo-bin",
        "https://example.test/demo.bin",
        &checksum,
    )]);
    write_registry(&paths, &registry);
    let transport = Arc::new(MockTransport::bytes(payload));
    let agents = Agents::from_paths(paths.clone(), transport.clone());

    let error = agents
        .prepare(
            "demo-bin",
            &PrepareContext::default(),
            true,
            |_| {},
            || true,
        )
        .await
        .unwrap_err();
    assert_eq!(error, PrepareError::Cancelled);
    assert_eq!(transport.calls(), 0);
    assert!(!paths.install_root().exists());
}

#[tokio::test]
async fn npm_agent_without_permission_needs_install() {
    let temp = TempDir::new("npm-needs-install");
    let paths = AgentPaths::new(temp.path());
    let registry = registry_bytes(vec![npx_agent(
        "npm-demo",
        "1.0.0",
        "@winc-test/not-installed-agent",
    )]);
    write_registry(&paths, &registry);
    let transport = Arc::new(MockTransport::bytes(Vec::new()));
    let agents = Agents::from_paths(paths, transport.clone());

    let error = agents
        .prepare(
            "npm-demo",
            &PrepareContext::default(),
            false,
            |_| {},
            || false,
        )
        .await
        .unwrap_err();
    assert_eq!(error, PrepareError::NeedsInstall);
    assert_eq!(transport.calls(), 0);
}

#[tokio::test]
async fn custom_prepare_merges_settings_environment() {
    let temp = TempDir::new("custom-prepare");
    let paths = AgentPaths::new(temp.path());
    let command = temp
        .path()
        .join(if cfg!(windows) { "agent.exe" } else { "agent" });
    std::fs::write(&command, b"bin").unwrap();
    let transport = Arc::new(MockTransport::error("network must not be used"));
    let agents = Agents::from_paths(paths, transport.clone());

    let custom = agents
        .custom_store()
        .create(CustomAgent {
            id: "custom:demo".to_owned(),
            name: "Demo".to_owned(),
            command: command.to_string_lossy().into_owned(),
            args: vec!["--acp".to_owned()],
            env: BTreeMap::from([
                ("CUSTOM_ENV".to_owned(), "yes".to_owned()),
                ("DEMO_ENV".to_owned(), "old".to_owned()),
            ]),
        })
        .unwrap();
    assert_eq!(custom.id, "custom:demo");

    let context = PrepareContext::new(
        PrepareSettings {
            env: BTreeMap::from([
                ("DEMO_ENV".to_owned(), "new".to_owned()),
                ("EXTRA_ENV".to_owned(), "1".to_owned()),
            ]),
        },
        Some(temp.path().to_path_buf()),
    );
    let launch = agents
        .prepare("custom:demo", &context, false, |_| {}, || false)
        .await
        .unwrap();
    assert_eq!(launch.program, command.to_string_lossy());
    assert_eq!(launch.args, vec!["--acp"]);
    let env: BTreeMap<_, _> = launch.env.into_iter().collect();
    assert_eq!(env.get("CUSTOM_ENV").map(String::as_str), Some("yes"));
    assert_eq!(env.get("DEMO_ENV").map(String::as_str), Some("new"));
    assert_eq!(env.get("EXTRA_ENV").map(String::as_str), Some("1"));
    assert_eq!(transport.calls(), 0);
}

#[tokio::test]
async fn list_includes_custom_agents_and_unsupported_uvx() {
    let temp = TempDir::new("list");
    let paths = AgentPaths::new(temp.path());
    let registry = registry_bytes(vec![
        npx_agent("npm-demo", "1.0.0", "@scope/demo@1.0.0"),
        uvx_agent("uvx-demo", "1.0.0"),
    ]);
    write_registry(&paths, &registry);
    let transport = Arc::new(MockTransport::bytes(Vec::new()));
    let agents = Agents::from_paths(paths, transport.clone());

    let command = temp.path().join(if cfg!(windows) {
        "custom.exe"
    } else {
        "custom"
    });
    std::fs::write(&command, b"bin").unwrap();
    agents
        .custom_store()
        .create(CustomAgent {
            id: "custom:local".to_owned(),
            name: "Local".to_owned(),
            command: command.to_string_lossy().into_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        })
        .unwrap();

    let listed = agents.list().await.unwrap();
    assert_eq!(listed.len(), 3);
    assert!(find_agent(&listed, "npm-demo").is_some());
    assert!(find_agent(&listed, "uvx-demo").is_some());
    assert!(find_agent(&listed, "custom:local").is_some());
    assert_eq!(transport.calls(), 0);

    let target = Target::current();
    let node = NodeTools::default();
    let npm = find_agent(&listed, "npm-demo").unwrap();
    assert_eq!(
        agents.readiness_with_tools(npm, &target, &node, &[]),
        Readiness::NeedsNode
    );
    let uvx = find_agent(&listed, "uvx-demo").unwrap();
    assert_eq!(
        agents.readiness_with_tools(uvx, &target, &node, &[]),
        Readiness::Unsupported
    );
    let custom = find_agent(&listed, "custom:local").unwrap();
    assert_eq!(
        agents.readiness_with_tools(custom, &target, &node, &[]),
        Readiness::OnPath
    );
}

#[test]
fn cached_prepare_handles_custom_and_registry_without_network() {
    let temp = TempDir::new("cached-prepare");
    let paths = AgentPaths::new(temp.path());
    let transport = Arc::new(MockTransport::error("network should not be called"));
    let agents = Agents::from_paths(paths.clone(), transport.clone());
    let command = temp.path().join(if cfg!(windows) {
        "agent.exe"
    } else {
        "agent"
    });
    std::fs::write(&command, b"bin").unwrap();
    agents
        .custom_store()
        .create(CustomAgent {
            id: "custom:demo".to_owned(),
            name: "Demo".to_owned(),
            command: command.to_string_lossy().into_owned(),
            args: vec!["--acp".to_owned()],
            env: BTreeMap::from([("CUSTOM".to_owned(), "1".to_owned())]),
        })
        .unwrap();
    let context = PrepareContext::new(
        PrepareSettings {
            env: BTreeMap::from([
                ("CUSTOM".to_owned(), "2".to_owned()),
                ("EXTRA".to_owned(), "1".to_owned()),
            ]),
        },
        None,
    );
    let launch = agents.prepare_cached("custom:demo", &context).unwrap();
    assert_eq!(launch.program, command.to_string_lossy());
    assert_eq!(launch.args, vec!["--acp"]);
    let env: BTreeMap<_, _> = launch.env.into_iter().collect();
    assert_eq!(env.get("CUSTOM").map(String::as_str), Some("2"));
    assert_eq!(env.get("EXTRA").map(String::as_str), Some("1"));

    let checksum = "a".repeat(64);
    write_registry(
        &paths,
        &registry_bytes(vec![
            binary_agent(
                "bin-demo",
                "1.0.0",
                "./demo",
                "https://example.test/demo.tar.gz",
                &checksum,
            ),
            uvx_agent("uvx-demo", "1.0.0"),
        ]),
    );
    let plain = PrepareContext::default();
    assert_eq!(
        agents.prepare_cached("bin-demo", &plain).unwrap_err(),
        PrepareError::NeedsInstall
    );
    let error = agents.prepare_cached("uvx-demo", &plain).unwrap_err();
    assert!(matches!(error, PrepareError::Failed(message) if message.contains("uvx")));

    let folder = paths.install_root().join(folder_label("bin-demo", "1.0.0"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("demo"), b"bin").unwrap();
    let launch = agents.prepare_cached("bin-demo", &plain).unwrap();
    assert!(std::path::Path::new(&launch.program).is_file());
    assert_eq!(launch.args, vec!["acp"]);
    assert_eq!(launch.env, vec![("DEMO_ENV".to_owned(), "1".to_owned())]);
    assert_eq!(transport.calls(), 0);
}

#[test]
fn registry_size_limit_is_16_mib() {
    assert_eq!(REGISTRY_MAX_BYTES, 16 * 1024 * 1024);
    let bytes = vec![b' '; (REGISTRY_MAX_BYTES + 1) as usize];
    let error = Registry::from_json_bytes(&bytes).unwrap_err();
    assert!(error.contains("exceeds"));
}
