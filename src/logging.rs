//! Plugin logging: stderr is controlled by `WINC_COMPLETE_LOG` (`error` | `warn` | `debug`);
//! every level is also appended to a persistent log file for viewing in the panel.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Error = 0,
    Warn = 1,
    Debug = 2,
}

impl LogLevel {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "error" | "off" | "none" | "0" => Self::Error,
            "warn" | "warning" => Self::Warn,
            "debug" | "trace" | "1" | "true" => Self::Debug,
            _ => Self::Warn,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Debug => "DEBUG",
        }
    }
}

fn current_level() -> LogLevel {
    static LEVEL: OnceLock<LogLevel> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        std::env::var("WINC_COMPLETE_LOG")
            .map(|v| LogLevel::parse(&v))
            .unwrap_or(LogLevel::Warn)
    })
}

#[inline]
pub fn enabled(level: LogLevel) -> bool {
    level <= current_level()
}

/// Path of the persistent log file. Uses `WINC_COMPLETE_LOG_FILE` when set, otherwise
/// `<panel-settings dir>/logs/winc-complete.log` (`%APPDATA%\winc-complete\logs\...` on Windows).
pub fn log_file_path() -> PathBuf {
    if let Some(custom) = std::env::var_os("WINC_COMPLETE_LOG_FILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(custom);
    }
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("winc-complete-unit-{}.log", std::process::id()))
    }
    #[cfg(not(test))]
    {
        let base = if let Some(custom) =
            std::env::var_os("WINC_COMPLETE_PANEL_SETTINGS").filter(|v| !v.is_empty())
        {
            PathBuf::from(custom)
        } else if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            PathBuf::from(appdata)
                .join("winc-complete")
                .join("panel-settings.json")
        } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(home)
                .join(".config")
                .join("winc-complete")
                .join("panel-settings.json")
        } else {
            std::env::temp_dir()
                .join("winc-complete")
                .join("panel-settings.json")
        };
        let dir = base
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        dir.join("logs").join("winc-complete.log")
    }
}

fn open_log_file(path: &PathBuf) -> Option<File> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::metadata(path)
        .map(|meta| meta.len() > MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let backup = path.with_extension("log.old");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(path, &backup);
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

struct LogFile {
    path: PathBuf,
    file: File,
}

fn lock_file() -> MutexGuard<'static, Option<LogFile>> {
    static FILE: OnceLock<Mutex<Option<LogFile>>> = OnceLock::new();
    FILE.get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn write_file(line: &str) {
    let mut guard = lock_file();
    if guard.is_none() {
        let path = log_file_path();
        if let Some(file) = open_log_file(&path) {
            *guard = Some(LogFile { path, file });
        }
    }
    let Some(state) = guard.as_mut() else {
        return;
    };
    if state
        .file
        .write_all(line.as_bytes())
        .and_then(|()| state.file.flush())
        .is_err()
    {
        if let Some(file) = open_log_file(&state.path) {
            state.file = file;
        }
    }
}

pub fn log_message(level: LogLevel, message: std::fmt::Arguments<'_>) {
    let text = message.to_string();
    if enabled(level) {
        match level {
            LogLevel::Error => eprintln!("[winc-complete] ERROR: {text}"),
            LogLevel::Warn => eprintln!("[winc-complete] WARN: {text}"),
            LogLevel::Debug => eprintln!("[winc-complete] {text}"),
        }
    }
    let line = format!("{} [{}] {}\n", timestamp_utc(), level.label(), text);
    write_file(&line);
}

fn timestamp_utc() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let millis = duration.subsec_millis();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// Days since 1970-01-01 to `(year, month, day)` (Howard Hinnant's civil-from-days algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Reads the log file, returning the last `max_chars` characters when it is larger.
pub fn read_log_tail(max_chars: usize) -> String {
    let path = log_file_path();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return String::new(),
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let count = text.chars().count();
    if count <= max_chars {
        return text;
    }
    let skip = count.saturating_sub(max_chars);
    let tail: String = text.chars().skip(skip).collect();
    format!(
        "… (showing last {max_chars} chars; full log: {})\n{tail}",
        path.display()
    )
}

/// Truncates the log file and returns any filesystem error.
pub fn clear_log_file() -> Result<(), String> {
    let mut guard = lock_file();
    let path = log_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = guard.take();
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)
        .map_err(|err| err.to_string())?;
    if let Some(file) = open_log_file(&path) {
        *guard = Some(LogFile { path, file });
    }
    Ok(())
}

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        $crate::logging::log_message(
            $crate::logging::LogLevel::Debug,
            format_args!($($arg)*)
        )
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        $crate::logging::log_message(
            $crate::logging::LogLevel::Warn,
            format_args!($($arg)*)
        )
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        $crate::logging::log_message(
            $crate::logging::LogLevel::Error,
            format_args!($($arg)*)
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_utc_timestamp_and_civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        let stamp = timestamp_utc();
        assert_eq!(stamp.len(), 24, "{stamp}");
        assert!(stamp.ends_with('Z'), "{stamp}");
        assert!(stamp.contains(' '), "{stamp}");
    }
}
