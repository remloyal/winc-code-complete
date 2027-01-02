//! Cross-platform "move file to OS trash/recycle bin" helper used by `delete_file` and
//! `apply_patch` delete actions. No extra crate dependencies.

use std::fs;
use std::path::Path;

/// Moves `path` (an existing regular file) to the platform trash/recycle bin.
/// The original path no longer exists after `Ok(())`.
pub fn delete_to_trash(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|err| format!("cannot inspect {}: {err}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err("refusing to trash a symlink".to_owned());
    }
    if meta.is_dir() {
        return Err("only files can be moved to trash".to_owned());
    }
    if !meta.is_file() {
        return Err("not a regular file".to_owned());
    }

    #[cfg(windows)]
    {
        delete_to_trash_windows(path)
    }
    #[cfg(target_os = "macos")]
    {
        delete_to_trash_macos(path)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        delete_to_trash_freedesktop(path)
    }
    #[cfg(not(any(windows, unix)))]
    {
        Err("trash is not supported on this platform".to_owned())
    }
}

/// Windows: invoke PowerShell's VisualBasic FileSystem API hidden, passing the path only
/// through an environment variable so it can never be interpolated into the script.
#[cfg(windows)]
fn windows_path_text(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
    {
        if let Some(unc) = rest
            .strip_prefix(r"UNC\")
            .or_else(|| rest.strip_prefix("UNC/"))
        {
            return format!(r"\\{unc}");
        }
        return rest.to_owned();
    }
    raw.into_owned()
}

#[cfg(windows)]
fn delete_to_trash_windows(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let script = "Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($env:WINC_TRASH_PATH,'OnlyErrorDialogs','SendToRecycleBin')";
    let output = std::process::Command::new("powershell")
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("WINC_TRASH_PATH", windows_path_text(path))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|err| format!("failed to start PowerShell: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let detail = if !stderr.trim().is_empty() {
            stderr.trim().to_owned()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_owned()
        } else {
            format!("PowerShell exited with {}", output.status)
        };
        return Err(detail);
    }
    if fs::symlink_metadata(path).is_ok() {
        return Err("PowerShell reported success but the file still exists".to_owned());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn delete_to_trash_macos(path: &Path) -> Result<(), String> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| "cannot determine home directory for Trash".to_owned())?;
    let trash_dir = home.join("Trash");
    fs::create_dir_all(&trash_dir)
        .map_err(|err| format!("cannot create Trash directory: {err}"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "file name is not valid UTF-8".to_owned())?;
    let dest = unique_destination(&trash_dir, name);
    move_file_to_trash(path, &dest)
}

/// Linux/other Unix: freedesktop.org trash layout under `$XDG_DATA_HOME/Trash` (or
/// `~/.local/share/Trash`) with `files/` and `info/*.trashinfo`.
#[cfg(all(unix, not(target_os = "macos")))]
fn delete_to_trash_freedesktop(path: &Path) -> Result<(), String> {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join(".local").join("share"))
        })
        .ok_or_else(|| "cannot determine trash directory (XDG_DATA_HOME/HOME unset)".to_owned())?;
    let trash_root = data_home.join("Trash");
    let files_dir = trash_root.join("files");
    let info_dir = trash_root.join("info");
    fs::create_dir_all(&files_dir)
        .map_err(|err| format!("cannot create trash files directory: {err}"))?;
    fs::create_dir_all(&info_dir)
        .map_err(|err| format!("cannot create trash info directory: {err}"))?;

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "file name is not valid UTF-8".to_owned())?;
    let original = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let contents = trashinfo_contents(&original, std::time::SystemTime::now());

    let mut chosen_name: Option<String> = None;
    for candidate in candidate_names(name) {
        let in_files = files_dir.join(&candidate);
        let in_info = info_dir.join(format!("{candidate}.trashinfo"));
        if !in_files.exists() && !in_info.exists() {
            chosen_name = Some(candidate);
            break;
        }
    }
    let chosen_name = chosen_name.ok_or_else(|| "too many trash name collisions".to_owned())?;
    let dest = files_dir.join(&chosen_name);
    move_file_to_trash(path, &dest)?;

    let info_path = info_dir.join(format!("{chosen_name}.trashinfo"));
    if let Err(err) = fs::write(&info_path, contents) {
        let _ = fs::remove_file(&info_path);
        // Best effort: put the file back so a failed trash operation never loses it.
        let restored = fs::rename(&dest, path)
            .or_else(|_| fs::copy(&dest, path).map(|_| ()))
            .is_ok();
        if restored {
            let _ = fs::remove_file(&dest);
        }
        return Err(format!("cannot write trash info: {err}"));
    }
    Ok(())
}

#[cfg(unix)]
fn move_file_to_trash(src: &Path, dest: &Path) -> Result<(), String> {
    fs::rename(src, dest)
        .or_else(|_| {
            fs::copy(src, dest)
                .map(|_| ())
                .and_then(|_| fs::remove_file(src))
        })
        .map_err(|err| format!("cannot move file: {err}"))
}

/// Generates `name`, `stem.2.ext`, `stem.3.ext`, ... for collision-free trash names.
#[cfg(any(target_os = "macos", all(unix, not(target_os = "macos"))))]
fn candidate_names(name: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    std::iter::once(name.to_owned()).chain((2..10_000).map(move |counter| match ext {
        Some(ext) => format!("{stem}.{counter}.{ext}"),
        None => format!("{stem}.{counter}"),
    }))
}

#[cfg(target_os = "macos")]
fn unique_destination(dir: &Path, name: &str) -> std::path::PathBuf {
    for candidate in candidate_names(name) {
        let path = dir.join(candidate);
        if !path.exists() {
            return path;
        }
    }
    dir.join(format!("{name}.{}", std::process::id()))
}

/// Formats the freedesktop `.trashinfo` body for a file deleted at `now`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn trashinfo_contents(original: &Path, now: std::time::SystemTime) -> String {
    format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        url_encode_path(&original.to_string_lossy()),
        format_trash_timestamp(now)
    )
}

/// Percent-encodes the bytes of an absolute path, keeping `/` as a separator.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn url_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(*byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// UTC timestamp in `YYYY-MM-DDTHH:MM:SS` form without external date crates.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn format_trash_timestamp(now: std::time::SystemTime) -> String {
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

/// Howard Hinnant's `civil_from_days` algorithm: days since 1970-01-01 -> (y, m, d).
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn rejects_missing_paths_and_directories() {
        let missing = std::env::temp_dir().join(format!(
            "winc_complete_trash_missing_{}.txt",
            std::process::id()
        ));
        let _ = fs::remove_file(&missing);
        assert!(delete_to_trash(&missing).is_err());

        let dir =
            std::env::temp_dir().join(format!("winc_complete_trash_dir_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let err = delete_to_trash(&dir).unwrap_err();
        assert!(err.contains("only files"), "{err}");
        assert!(dir.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_freedesktop_trash_info_and_encodes_paths() {
        let info = trashinfo_contents(
            Path::new("/home/user/My File #1.txt"),
            SystemTime::UNIX_EPOCH,
        );
        assert_eq!(
            info,
            "[Trash Info]\nPath=/home/user/My%20File%20%231.txt\nDeletionDate=1970-01-01T00:00:00\n"
        );
        assert_eq!(
            format_trash_timestamp(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            "2023-11-14T22:13:20"
        );
        assert_eq!(
            format_trash_timestamp(SystemTime::UNIX_EPOCH + Duration::from_secs(0)),
            "1970-01-01T00:00:00"
        );
    }

    #[test]
    fn url_encode_keeps_slashes_and_unreserved_chars() {
        assert_eq!(
            url_encode_path("/tmp/a-b_c.d~e/f.txt"),
            "/tmp/a-b_c.d~e/f.txt"
        );
        assert_eq!(url_encode_path("/tmp/100% ok?"), "/tmp/100%25%20ok%3F");
    }

    #[cfg(any(target_os = "macos", all(unix, not(target_os = "macos"))))]
    #[test]
    fn candidate_names_use_extension_suffix() {
        let names: Vec<String> = candidate_names("report.tar.gz").take(3).collect();
        assert_eq!(
            names,
            vec!["report.tar.gz", "report.tar.2.gz", "report.tar.3.gz"]
        );
        let names: Vec<String> = candidate_names("notes").take(2).collect();
        assert_eq!(names, vec!["notes", "notes.2"]);
    }

    #[cfg(windows)]
    #[test]
    fn moves_file_to_recycle_bin_on_windows() {
        let file = std::env::temp_dir().join(format!(
            "winc_complete_recycle_test_{}_{}.txt",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::write(&file, "recycle me\n").unwrap();
        let canonical = file.canonicalize().unwrap();
        delete_to_trash(&canonical).unwrap();
        assert!(
            !file.exists(),
            "file should have been removed from its original path"
        );
    }
}
