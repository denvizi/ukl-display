//! Minimal zero-dependency thread-safe file + stderr logger.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static LOG_FILE: OnceLock<Mutex<Option<File>>> = OnceLock::new();

pub fn init(log_path: &Path) {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log_path)
        .ok();
    let _ = LOG_FILE.set(Mutex::new(file));
}

pub fn write_log(level: &str, target: &str, msg: &str) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let line = format!("[{ts}] [{level}] [{target}] {msg}\n");
    #[cfg(debug_assertions)]
    {
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
    if let Some(mtx) = LOG_FILE.get()
        && let Ok(mut guard) = mtx.lock()
        && let Some(ref mut f) = *guard
    {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
}

#[macro_export]
macro_rules! log_info {
    ($target:expr, $($arg:tt)*) => {
        $crate::logging::write_log("INFO", $target, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($target:expr, $($arg:tt)*) => {
        $crate::logging::write_log("WARN", $target, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_err {
    ($target:expr, $($arg:tt)*) => {
        $crate::logging::write_log("ERROR", $target, &format!($($arg)*))
    };
}
