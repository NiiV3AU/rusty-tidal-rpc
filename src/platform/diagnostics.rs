use std::{
    collections::VecDeque,
    env,
    fs::{self, OpenOptions},
    io::Write,
    panic,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use super::branding::DIAGNOSTICS_DIR_NAME;

const RING_CAPACITY: usize = 200;
const MAX_LOG_FILE_BYTES: u64 = 256 * 1024;

static FILE_LOGGING_ENABLED: AtomicBool = AtomicBool::new(false);
static RING_BUFFER: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
static FILE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn ring() -> &'static Mutex<VecDeque<String>> {
    RING_BUFFER.get_or_init(|| Mutex::new(VecDeque::with_capacity(RING_CAPACITY)))
}

fn file_lock() -> &'static Mutex<()> {
    FILE_WRITE_LOCK.get_or_init(|| Mutex::new(()))
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

pub(crate) fn set_file_logging_enabled(enabled: bool) {
    FILE_LOGGING_ENABLED.store(enabled, Ordering::Release);
}

pub(crate) fn install_panic_hook() {
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let location = info.location().map_or_else(
            || "unknown".to_owned(),
            |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
        );
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        log_event(
            LogLevel::Error,
            "panic",
            &format!("at {location}: {payload}"),
        );
        default_hook(info);
    }));
}

pub(crate) fn log_event(level: LogLevel, target: &str, message: &str) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let line = format!("[{secs}] [{}] [{target}] {message}", level.as_str());

    if cfg!(debug_assertions) {
        eprintln!("{line}");
    }

    if let Ok(mut buf) = ring().lock() {
        if buf.len() >= RING_CAPACITY {
            buf.pop_front();
        }
        buf.push_back(line.clone());
    }

    if FILE_LOGGING_ENABLED.load(Ordering::Acquire) {
        append_log_line(&line);
    }
}

pub(crate) fn log_info(target: &str, message: &str) {
    log_event(LogLevel::Info, target, message);
}

pub(crate) fn log_warn(target: &str, message: &str) {
    log_event(LogLevel::Warn, target, message);
}

pub(crate) fn log_error(target: &str, message: &str) {
    log_event(LogLevel::Error, target, message);
}

#[cfg(test)]
pub(crate) fn recent_entries() -> Vec<String> {
    ring()
        .lock()
        .map_or_else(|_| Vec::new(), |buf| buf.iter().cloned().collect())
}

pub(crate) fn log_file_path() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA").map(|base| {
        PathBuf::from(base)
            .join(DIAGNOSTICS_DIR_NAME)
            .join("diagnostics.log")
    })
}

fn append_log_line(line: &str) {
    let Some(path) = log_file_path() else {
        return;
    };
    append_log_line_at(&path, line);
}

fn append_log_line_at(path: &Path, line: &str) {
    let Ok(_guard) = file_lock().lock() else {
        return;
    };
    if let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return;
    }

    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= MAX_LOG_FILE_BYTES
    {
        let rotated = path.with_extension("log.1");
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, &rotated);
    }

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_capacity() {
        for idx in 0..(RING_CAPACITY + 25) {
            log_info("test", &format!("entry-{idx}"));
        }
        let entries = recent_entries();
        assert!(entries.len() <= RING_CAPACITY);
        assert!(
            entries
                .last()
                .is_some_and(|e| e.contains(&format!("entry-{}", RING_CAPACITY + 24)))
        );
    }

    #[test]
    fn append_log_rotates_past_limit() {
        let dir = env::temp_dir().join(format!("tidal-rpc-rust-diag-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("diagnostics.log");

        let filler = "x".repeat(MAX_LOG_FILE_BYTES as usize);
        append_log_line_at(&path, &filler);
        append_log_line_at(&path, "after-rotate");

        assert!(path.with_extension("log.1").is_file());
        let current = fs::read_to_string(&path).unwrap_or_default();
        assert!(current.contains("after-rotate"));

        let _ = fs::remove_dir_all(&dir);
    }
}
