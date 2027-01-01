use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::distribution::{
    command_path, folder_label, npm_install_args, npm_program, program_name, PinnedPackage,
};
use super::http::HttpTransport;
use super::readiness::{find_program_in_dirs, installed_npm_program, path_folders, NodeTools};
use super::sha256::sha256_file;
use super::{CancelCallback, PrepareError, Progress, ProgressCallback, ProgressStage};
use crate::acp::Launch;

pub(crate) const MAX_BINARY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub(crate) fn temp_suffix() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!("{}.{}.{}", std::process::id(), nanos, sequence)
}

pub(crate) fn atomic_replace_file(partial: &Path, destination: &Path) -> Result<(), String> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
        }
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
        let from: Vec<u16> = partial
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let to: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let moved = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved == 0 {
            Err(std::io::Error::last_os_error().to_string())
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(partial, destination).map_err(|error| error.to_string())
    }
}

pub(crate) fn atomic_commit_dir(partial: &Path, destination: &Path) -> Result<(), String> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    if !destination.exists() {
        return fs::rename(partial, destination).map_err(|error| error.to_string());
    }
    let backup = destination.with_file_name(format!(
        "{}.{}.old",
        destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy(),
        temp_suffix()
    ));
    remove_path(&backup);
    fs::rename(destination, &backup).map_err(|error| error.to_string())?;
    match fs::rename(partial, destination) {
        Ok(()) => {
            remove_path(&backup);
            Ok(())
        }
        Err(error) => {
            let _ = fs::rename(&backup, destination);
            Err(error.to_string())
        }
    }
}

fn remove_path(path: &Path) {
    if path.is_dir() {
        let _ = fs::remove_dir_all(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

pub(crate) enum RunError {
    Cancelled,
    Io(std::io::Error),
}

pub(crate) fn run_cancellable(
    command: &mut Command,
    cancelled: &dyn Fn() -> bool,
) -> Result<Output, RunError> {
    if cancelled() {
        return Err(RunError::Cancelled);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(RunError::Io)?;
    let stdout = child.stdout.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    });
    let stderr = child.stderr.take().map(|mut pipe| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if cancelled() => {
                kill_tree(&mut child);
                if let Some(thread) = stdout {
                    let _ = thread.join();
                }
                if let Some(thread) = stderr {
                    let _ = thread.join();
                }
                return Err(RunError::Cancelled);
            }
            Ok(None) => thread::sleep(Duration::from_millis(40)),
            Err(error) => {
                kill_tree(&mut child);
                return Err(RunError::Io(error));
            }
        }
    };
    let stdout = stdout
        .and_then(|thread| thread.join().ok())
        .unwrap_or_default();
    let stderr = stderr
        .and_then(|thread| thread.join().ok())
        .unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        #[link(name = "c")]
        extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        if let Ok(pid) = i32::try_from(child.id()) {
            unsafe {
                kill(-pid, 9);
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .creation_flags(0x0800_0000)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn emit(progress: &ProgressCallback, stage: ProgressStage, message: impl Into<String>) {
    progress(Progress {
        stage,
        message: message.into(),
        downloaded: None,
        total: None,
    });
}

fn is_cancelled(cancelled: &CancelCallback) -> bool {
    cancelled()
}

fn map_transport(error: String) -> PrepareError {
    if error == PrepareError::Cancelled.to_string() {
        PrepareError::Cancelled
    } else {
        PrepareError::Failed(error)
    }
}

pub(crate) fn binary_launch(
    folder: &Path,
    binary: &super::distribution::BinaryDistribution,
) -> Option<Launch> {
    let program = command_path(folder, &binary.cmd)?;
    if !program.is_file() {
        return None;
    }
    Some(Launch {
        program: program.to_string_lossy().into_owned(),
        args: binary.args.clone(),
        env: binary
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        raw_args: Vec::new(),
    })
}

pub(crate) fn npm_launch(
    folder: &Path,
    package: &str,
    npx: &super::distribution::NpxDistribution,
) -> Option<Launch> {
    let program = npm_program(folder, package)?;
    Some(Launch {
        program: program.to_string_lossy().into_owned(),
        args: npx.args.clone(),
        env: npx
            .env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        raw_args: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn install_binary(
    transport: &dyn HttpTransport,
    install_root: &Path,
    id: &str,
    version: &str,
    name: &str,
    binary: &super::distribution::BinaryDistribution,
    allow_install: bool,
    progress: ProgressCallback,
    cancelled: CancelCallback,
) -> Result<Launch, PrepareError> {
    let label = folder_label(id, version);
    let folder = install_root.join(&label);
    let launch = |folder: &Path| binary_launch(folder, binary);
    if let Some(launch) = launch(&folder) {
        return Ok(launch);
    }
    if !allow_install {
        if let Some(program) = find_program_in_dirs(program_name(id, &binary.cmd), &path_folders())
        {
            return Ok(Launch {
                program: program.to_string_lossy().into_owned(),
                args: binary.args.clone(),
                env: binary
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                raw_args: Vec::new(),
            });
        }
        return Err(PrepareError::NeedsInstall);
    }
    let result = install_binary_inner(
        transport,
        install_root,
        &label,
        &folder,
        name,
        binary,
        &progress,
        &cancelled,
    )
    .await;
    settle(install_root, id, &label, result, launch)
}

#[allow(clippy::too_many_arguments)]
async fn install_binary_inner(
    transport: &dyn HttpTransport,
    install_root: &Path,
    label: &str,
    folder: &Path,
    name: &str,
    binary: &super::distribution::BinaryDistribution,
    progress: &ProgressCallback,
    cancelled: &CancelCallback,
) -> Result<Launch, PrepareError> {
    if is_cancelled(cancelled) {
        return Err(PrepareError::Cancelled);
    }
    let expected = binary
        .checksum()
        .ok_or_else(|| PrepareError::Failed(format!("{name} has no valid sha256 checksum")))?
        .to_ascii_lowercase();
    let nonce = temp_suffix();
    let partial = install_root.join(format!("{label}.{nonce}.partial"));
    let archive = install_root.join(format!("{label}.{nonce}.download"));
    let _cleanup = Cleanup::new(&partial, &archive);
    fs::create_dir_all(&partial).map_err(|error| PrepareError::Failed(error.to_string()))?;
    emit(
        progress,
        ProgressStage::Download,
        format!("Downloading {name}"),
    );
    transport
        .download_to(
            &binary.archive,
            &archive,
            MAX_BINARY_BYTES,
            progress,
            cancelled,
        )
        .await
        .map_err(map_transport)?;
    if is_cancelled(cancelled) {
        return Err(PrepareError::Cancelled);
    }
    emit(progress, ProgressStage::Verify, format!("Verifying {name}"));
    let hash_path = archive.clone();
    let cancel_hash = cancelled.clone();
    let actual = tokio::task::spawn_blocking(move || sha256_file(&hash_path, &|| cancel_hash()))
        .await
        .map_err(|error| PrepareError::Failed(error.to_string()))?
        .map_err(|error| {
            if error == PrepareError::Cancelled.to_string() {
                PrepareError::Cancelled
            } else {
                PrepareError::Failed(error)
            }
        })?;
    if actual != expected {
        return Err(PrepareError::Failed(format!(
            "checksum mismatch for {name}: expected {expected}, got {actual}"
        )));
    }
    emit(
        progress,
        ProgressStage::Extract,
        format!("Extracting {name}"),
    );
    let archive_path = archive.clone();
    let partial_path = partial.clone();
    let url = binary.archive.clone();
    let cmd = binary.cmd.clone();
    let cancel_extract = cancelled.clone();
    tokio::task::spawn_blocking(move || {
        unpack(&archive_path, &url, &partial_path, &cmd, &|| {
            cancel_extract()
        })
    })
    .await
    .map_err(|error| PrepareError::Failed(error.to_string()))?
    .map_err(|error| {
        if error == PrepareError::Cancelled.to_string() {
            PrepareError::Cancelled
        } else {
            PrepareError::Failed(error)
        }
    })?;
    let program = command_path(&partial, &binary.cmd)
        .ok_or_else(|| PrepareError::Failed(format!("{name} has an unsafe command path")))?;
    if !program.is_file() {
        return Err(PrepareError::Failed(format!(
            "{name} archive does not contain {}",
            binary.cmd
        )));
    }
    make_executable(&program);
    emit(
        progress,
        ProgressStage::Commit,
        format!("Installing {name}"),
    );
    atomic_commit_dir(&partial, folder).map_err(PrepareError::Failed)?;
    binary_launch(folder, binary)
        .ok_or_else(|| PrepareError::Failed(format!("{name} is missing after install")))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn install_npm(
    install_root: &Path,
    id: &str,
    version: &str,
    name: &str,
    package: &PinnedPackage,
    npx: &super::distribution::NpxDistribution,
    node: &NodeTools,
    allow_install: bool,
    progress: ProgressCallback,
    cancelled: CancelCallback,
) -> Result<Launch, PrepareError> {
    let label = folder_label(id, version);
    let folder = install_root.join(&label);
    let launch = |folder: &Path| npm_launch(folder, &package.name, npx);
    if let Some(launch) = launch(&folder) {
        return Ok(launch);
    }
    if !allow_install {
        if let Some(program) = installed_npm_program(&package.spec, &path_folders()) {
            return Ok(Launch {
                program: program.to_string_lossy().into_owned(),
                args: npx.args.clone(),
                env: npx
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                raw_args: Vec::new(),
            });
        }
        return Err(PrepareError::NeedsInstall);
    }
    let result = install_npm_inner(
        install_root,
        &label,
        &folder,
        name,
        package,
        npx,
        node,
        &progress,
        &cancelled,
    )
    .await;
    settle(install_root, id, &label, result, launch)
}

#[allow(clippy::too_many_arguments)]
async fn install_npm_inner(
    install_root: &Path,
    label: &str,
    folder: &Path,
    name: &str,
    package: &PinnedPackage,
    npx: &super::distribution::NpxDistribution,
    node: &NodeTools,
    progress: &ProgressCallback,
    cancelled: &CancelCallback,
) -> Result<Launch, PrepareError> {
    if is_cancelled(cancelled) {
        return Err(PrepareError::Cancelled);
    }
    let (program, prefix_args) = node.npm_command().ok_or_else(|| {
        PrepareError::Failed(format!("Node.js and npm are required to install {name}"))
    })?;
    let nonce = temp_suffix();
    let partial = install_root.join(format!("{label}.{nonce}.partial"));
    let _cleanup = CleanupDir::new(&partial);
    fs::create_dir_all(&partial).map_err(|error| PrepareError::Failed(error.to_string()))?;
    emit(
        progress,
        ProgressStage::NpmInstall,
        format!("Installing {name} with npm"),
    );
    let mut command = Command::new(&program);
    command.args(prefix_args);
    command.args(npm_install_args(&partial, &package.spec));
    let cancel_process = cancelled.clone();
    let output =
        tokio::task::spawn_blocking(move || run_cancellable(&mut command, &|| cancel_process()))
            .await
            .map_err(|error| PrepareError::Failed(error.to_string()))?
            .map_err(|error| match error {
                RunError::Cancelled => PrepareError::Cancelled,
                RunError::Io(error) => PrepareError::Failed(format!(
                    "failed to run npm ({}): {error}",
                    program.display()
                )),
            })?;
    if is_cancelled(cancelled) {
        return Err(PrepareError::Cancelled);
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(PrepareError::Failed(format!(
            "npm install failed for {name}: {}",
            tail(stderr.trim(), 600)
        )));
    }
    if npm_launch(&partial, &package.name, npx).is_none() {
        return Err(PrepareError::Failed(format!(
            "{name} npm package does not provide a runnable binary"
        )));
    }
    emit(
        progress,
        ProgressStage::Commit,
        format!("Installing {name}"),
    );
    atomic_commit_dir(&partial, folder).map_err(PrepareError::Failed)?;
    npm_launch(folder, &package.name, npx)
        .ok_or_else(|| PrepareError::Failed(format!("{name} is missing after npm install")))
}

fn settle(
    install_root: &Path,
    id: &str,
    label: &str,
    result: Result<Launch, PrepareError>,
    launch: impl Fn(&Path) -> Option<Launch>,
) -> Result<Launch, PrepareError> {
    match result {
        Ok(launch) => Ok(launch),
        Err(PrepareError::Failed(error)) => {
            fallback_launch(install_root, id, label, launch).ok_or(PrepareError::Failed(error))
        }
        Err(other) => Err(other),
    }
}

fn fallback_launch(
    install_root: &Path,
    id: &str,
    current: &str,
    launch: impl Fn(&Path) -> Option<Launch>,
) -> Option<Launch> {
    let prefix = folder_label(id, "");
    let mut candidates: Vec<PathBuf> = fs::read_dir(install_root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == current
                || !name.starts_with(&prefix)
                || name.ends_with(".partial")
                || name.ends_with(".download")
                || name.ends_with(".old")
            {
                return None;
            }
            let path = entry.path();
            path.is_dir().then_some((name, path))
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    candidates.sort_by(|left, right| right.cmp(left));
    candidates.into_iter().find_map(|path| launch(&path))
}

struct Cleanup {
    partial: PathBuf,
    archive: PathBuf,
}

impl Cleanup {
    fn new(partial: &Path, archive: &Path) -> Self {
        Self {
            partial: partial.to_path_buf(),
            archive: archive.to_path_buf(),
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        remove_path(&self.partial);
        let _ = fs::remove_file(&self.archive);
    }
}

struct CleanupDir {
    partial: PathBuf,
}

impl CleanupDir {
    fn new(partial: &Path) -> Self {
        Self {
            partial: partial.to_path_buf(),
        }
    }
}

impl Drop for CleanupDir {
    fn drop(&mut self) {
        remove_path(&self.partial);
    }
}

fn unpack(
    archive: &Path,
    url: &str,
    into: &Path,
    cmd: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let target =
        command_path(into, cmd).ok_or_else(|| "archive command path is unsafe".to_owned())?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let zip = path.ends_with(".zip");
    let packed = zip
        || [
            ".tar.gz", ".tgz", ".tar.bz2", ".tbz2", ".tar.xz", ".txz", ".tar",
        ]
        .iter()
        .any(|suffix| path.ends_with(suffix));
    if !packed {
        fs::copy(archive, &target).map_err(|error| error.to_string())?;
        return Ok(());
    }
    let mut command = Command::new("tar");
    command.arg("-xf").arg(archive).arg("-C").arg(into);
    let tar_failure = match run_cancellable(&mut command, cancelled) {
        Ok(output) if output.status.success() => return Ok(()),
        Ok(output) => format!(
            "failed to extract archive: {}",
            tail(String::from_utf8_lossy(&output.stderr).trim(), 600)
        ),
        Err(RunError::Cancelled) => return Err(PrepareError::Cancelled.to_string()),
        Err(RunError::Io(error)) => error.to_string(),
    };
    if !zip || cfg!(windows) {
        return Err(tar_failure);
    }
    let mut command = Command::new("unzip");
    command.arg("-o").arg(archive).arg("-d").arg(into);
    let output = run_cancellable(&mut command, cancelled).map_err(|error| match error {
        RunError::Cancelled => PrepareError::Cancelled.to_string(),
        RunError::Io(error) => error.to_string(),
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{tar_failure}; unzip fallback failed: {}",
            tail(String::from_utf8_lossy(&output.stderr).trim(), 600)
        ))
    }
}

fn make_executable(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = fs::metadata(path) {
            let mut permissions = metadata.permissions();
            permissions.set_mode(permissions.mode() | 0o111);
            let _ = fs::set_permissions(path, permissions);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

pub(crate) fn tail(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_process_does_not_spawn() {
        let mut command = Command::new("command-that-must-not-run");
        assert!(matches!(
            run_cancellable(&mut command, &|| true),
            Err(RunError::Cancelled)
        ));
    }

    #[test]
    fn tail_respects_utf8_boundaries() {
        assert_eq!(tail("你好世界", 6), "世界");
        assert_eq!(tail("abc", 10), "abc");
    }
}
