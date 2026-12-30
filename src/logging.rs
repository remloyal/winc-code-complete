//! Logging controlled by `WINC_COMPLETE_LOG` (`error` | `warn` | `debug`), written to stderr.

use std::sync::OnceLock;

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

#[macro_export]
macro_rules! log_debug {
    ($($arg:tt)*) => {
        if $crate::logging::enabled($crate::logging::LogLevel::Debug) {
            eprintln!("[winc-complete] {}", format_args!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! log_warn {
    ($($arg:tt)*) => {
        if $crate::logging::enabled($crate::logging::LogLevel::Warn) {
            eprintln!("[winc-complete] WARN: {}", format_args!($($arg)*));
        }
    };
}

#[macro_export]
macro_rules! log_error {
    ($($arg:tt)*) => {
        if $crate::logging::enabled($crate::logging::LogLevel::Error) {
            eprintln!("[winc-complete] ERROR: {}", format_args!($($arg)*));
        }
    };
}
