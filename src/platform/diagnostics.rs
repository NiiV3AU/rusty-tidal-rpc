use std::{
    collections::VecDeque,
    env,
    fs::{self, OpenOptions},
    io::Write,
    panic,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

use super::branding::DIAGNOSTICS_DIR_NAME;

const RING_CAPACITY: usize = 200;
const MAX_LOG_FILE_BYTES: u64 = 256 * 1024;

static DIAGNOSTIC_STATE: OnceLock<Mutex<DiagnosticState>> = OnceLock::new();
static FILE_WRITE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug)]
struct DiagnosticState {
    enabled: bool,
    entries: VecDeque<(u64, String)>,
    next_seq: u64,
    flushed_seq: u64,
}

impl Default for DiagnosticState {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagnosticState {
    fn new() -> Self {
        Self {
            enabled: false,
            entries: VecDeque::with_capacity(RING_CAPACITY),
            next_seq: 1,
            flushed_seq: 0,
        }
    }

    fn push_entry(&mut self, line: String) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if self.entries.len() >= RING_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((seq, line));
        seq
    }

    fn log_line(&mut self, line: String) -> Option<String> {
        let seq = self.push_entry(line.clone());
        if self.enabled {
            self.flushed_seq = seq;
            Some(line)
        } else {
            None
        }
    }

    fn set_enabled(&mut self, enabled: bool, timestamp_secs: u64) -> Vec<String> {
        if self.enabled == enabled {
            return Vec::new();
        }

        if enabled {
            self.enabled = true;
            let marker = format_log_line(
                LogLevel::Info,
                "diagnostics",
                "Diagnostic file logging enabled",
                timestamp_secs,
            );
            let latest_seq = self.push_entry(marker);
            let pending = self
                .entries
                .iter()
                .filter(|(seq, _)| *seq > self.flushed_seq)
                .map(|(_, line)| line.clone())
                .collect();
            self.flushed_seq = latest_seq;
            pending
        } else {
            let marker = format_log_line(
                LogLevel::Info,
                "diagnostics",
                "Diagnostic file logging disabled",
                timestamp_secs,
            );
            let seq = self.push_entry(marker.clone());
            self.flushed_seq = seq;
            self.enabled = false;
            vec![marker]
        }
    }
}

fn state() -> &'static Mutex<DiagnosticState> {
    DIAGNOSTIC_STATE.get_or_init(|| Mutex::new(DiagnosticState::new()))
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

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn format_utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn format_log_line(level: LogLevel, target: &str, message: &str, timestamp_secs: u64) -> String {
    let ts = format_utc_timestamp(timestamp_secs);
    format!("[{ts}] [{}] [{target}] {message}", level.as_str())
}

pub(crate) fn set_file_logging_enabled(enabled: bool) {
    let pending = state().lock().map_or_else(
        |_| Vec::new(),
        |mut s| s.set_enabled(enabled, unix_now_secs()),
    );
    if !pending.is_empty()
        && let Some(path) = log_file_path()
    {
        append_log_lines_at(&path, &pending);
    }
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
    let line = format_log_line(level, target, message, unix_now_secs());

    if cfg!(debug_assertions) {
        eprintln!("{line}");
    }

    let line_to_write = state().lock().ok().and_then(|mut s| s.log_line(line));

    if let Some(line) = line_to_write
        && let Some(path) = log_file_path()
    {
        append_log_lines_at(&path, &[line]);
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
    state().lock().map_or_else(
        |_| Vec::new(),
        |s| s.entries.iter().map(|(_, line)| line.clone()).collect(),
    )
}

pub(crate) fn log_file_path() -> Option<PathBuf> {
    env::var_os("LOCALAPPDATA").map(|base| {
        PathBuf::from(base)
            .join(DIAGNOSTICS_DIR_NAME)
            .join("diagnostics.log")
    })
}

fn append_log_lines_at(path: &Path, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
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
        for line in lines {
            let _ = writeln!(file, "{line}");
        }
    }
}

#[cfg(test)]
fn append_log_line_at(path: &Path, line: &str) {
    append_log_lines_at(path, &[line.to_owned()]);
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
        let dir = env::temp_dir().join(format!("rusty-tidal-rpc-diag-{}", std::process::id()));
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

    #[test]
    fn utc_timestamp_formats_known_epoch_accurately() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_timestamp(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn enabling_file_logging_flushes_buffered_entries_and_creates_file_without_duplicates() {
        let dir =
            env::temp_dir().join(format!("rusty-tidal-rpc-diag-flush-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("diagnostics.log");

        let mut state = DiagnosticState::default();
        assert!(
            state
                .log_line(format_log_line(
                    LogLevel::Info,
                    "app",
                    "before-enable",
                    1_700_000_000,
                ))
                .is_none()
        );
        assert!(!path.exists());

        let initial_flush = state.set_enabled(true, 1_700_000_001);
        append_log_lines_at(&path, &initial_flush);
        assert!(path.is_file());

        // Idempotent re-enable produces nothing.
        assert_eq!(state.set_enabled(true, 1_700_000_002), Vec::<String>::new());

        let live_line = state
            .log_line(format_log_line(
                LogLevel::Info,
                "discord",
                "while-enabled",
                1_700_000_003,
            ))
            .expect("enabled logger should emit line");
        append_log_lines_at(&path, &[live_line]);

        let disable_flush = state.set_enabled(false, 1_700_000_004);
        append_log_lines_at(&path, &disable_flush);

        assert!(
            state
                .log_line(format_log_line(
                    LogLevel::Warn,
                    "media",
                    "while-disabled",
                    1_700_000_005,
                ))
                .is_none()
        );

        let reenable_flush = state.set_enabled(true, 1_700_000_006);
        append_log_lines_at(&path, &reenable_flush);

        let contents = fs::read_to_string(&path).expect("log file should exist");
        assert_eq!(contents.matches("before-enable").count(), 1);
        assert_eq!(
            contents.matches("Diagnostic file logging enabled").count(),
            2
        );
        assert_eq!(contents.matches("while-enabled").count(), 1);
        assert_eq!(
            contents.matches("Diagnostic file logging disabled").count(),
            1
        );
        assert_eq!(contents.matches("while-disabled").count(), 1);
        assert!(contents.contains("2023-11-14T22:13:20Z"));

        let _ = fs::remove_dir_all(&dir);
    }
}
