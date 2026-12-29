//! Decides what a second start does while another instance is already running.

use std::{
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, WPARAM},
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MB_ICONINFORMATION,
            MB_OK, MessageBoxW, PostMessageW, WM_APP, WM_CLOSE,
        },
    },
    core::{PCWSTR, PWSTR, w},
};

use super::{branding::TRAY_HOST_WINDOW_CLASS, instance::SingleInstanceGuard};

/// Asks the tray host window to open the settings flyout.
pub(crate) const WM_APP_SHOW_FLYOUT: u32 = WM_APP + 12;

/// Longer than the shutdown of the other instance may take.
const HANDOVER_TIMEOUT: Duration = Duration::from_secs(6);
const POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_PATH_LEN: usize = 32_768;

/// Acquires the instance lock, or returns `None` if this process should exit.
///
/// Starting the same executable again opens the settings of the running instance. A different
/// executable, for example a newer version, replaces it.
pub(crate) fn acquire_or_hand_over(mutex_name: PCWSTR) -> Option<SingleInstanceGuard> {
    let deadline = Instant::now() + HANDOVER_TIMEOUT;
    let mut asked_to_quit = false;
    loop {
        if let Some(guard) = SingleInstanceGuard::acquire(mutex_name) {
            return Some(guard);
        }
        if !asked_to_quit && let Some(running) = RunningInstance::find() {
            if running.is_this_executable() && running.show_settings() {
                return None;
            }
            asked_to_quit = running.request_quit();
        }
        if Instant::now() >= deadline {
            explain_blocked_start();
            return None;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

struct RunningInstance {
    tray_host: HWND,
    process_id: u32,
}

impl RunningInstance {
    fn find() -> Option<Self> {
        let tray_host = unsafe { FindWindowW(TRAY_HOST_WINDOW_CLASS, PCWSTR::null()) }.ok()?;
        let mut process_id = 0;
        unsafe { GetWindowThreadProcessId(tray_host, Some(&raw mut process_id)) };
        (process_id != 0).then_some(Self {
            tray_host,
            process_id,
        })
    }

    fn is_this_executable(&self) -> bool {
        match (executable_of(self.process_id), std::env::current_exe()) {
            (Some(running), Ok(current)) => is_same_path(&running, &current),
            _ => true,
        }
    }

    fn show_settings(&self) -> bool {
        // Windows only lets the process the user just started pass on the right to take focus.
        unsafe {
            let _ = AllowSetForegroundWindow(self.process_id);
        }
        self.post(WM_APP_SHOW_FLYOUT)
    }

    fn request_quit(&self) -> bool {
        self.post(WM_CLOSE)
    }

    fn post(&self, message: u32) -> bool {
        unsafe { PostMessageW(Some(self.tray_host), message, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

fn executable_of(process_id: u32) -> Option<PathBuf> {
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let mut buffer = vec![0_u16; MAX_PATH_LEN];
    let mut len = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &raw mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(process);
    }
    result.ok()?;
    String::from_utf16(buffer.get(..len as usize)?)
        .ok()
        .map(PathBuf::from)
}

fn is_same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn explain_blocked_start() {
    unsafe {
        MessageBoxW(
            None,
            w!(
                "Rusty TIDAL RPC is already running and could not be replaced.\n\nRight-click its tray icon, choose Quit, then start it again."
            ),
            w!("Rusty TIDAL RPC"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_of_finds_the_current_process() {
        let current = std::env::current_exe().expect("current exe");
        let found = executable_of(std::process::id()).expect("own image path");
        assert!(is_same_path(&found, &current));
    }

    #[test]
    fn paths_match_regardless_of_case() {
        let installed = Path::new(r"C:\Tools\Rusty-Tidal-RPC.exe");
        assert!(is_same_path(
            installed,
            Path::new(r"c:\tools\rusty-tidal-rpc.exe")
        ));
        assert!(!is_same_path(
            installed,
            Path::new(r"C:\Downloads\rusty-tidal-rpc.exe")
        ));
    }

    #[test]
    fn free_lock_is_acquired_without_handover() {
        let name = w!("Local\\rusty-tidal-rpc-test-handover-lock");
        assert!(acquire_or_hand_over(name).is_some());
    }
}
