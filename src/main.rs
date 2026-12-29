#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

mod app;
mod artwork;
mod config;
mod discord;
mod media;
mod model;
mod platform;
mod tray;
mod ui;

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use anyhow::Result;
use model::{AppEvent, DiscordConnectionState, PlaybackState, UiNotifier, UiStatusSnapshot};
use platform::{
    branding::{APP_DISPLAY_NAME, SINGLE_INSTANCE_MUTEX},
    diagnostics, handover,
};
use tray::{NativeTray, TrayAction, TrayStatus, WM_APP_TRAY_MENU_CLOSED};
use ui::Win32UiNotifier;
use windows::Win32::UI::{
    HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
    WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, PostQuitMessage, TranslateMessage},
};

/// Longest time to wait for clearing the Discord activity and saving the cache on exit.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(4);

struct CoordinatorThread {
    handle: JoinHandle<()>,
    finished: Receiver<()>,
}

impl CoordinatorThread {
    fn spawn(
        running: Arc<AtomicBool>,
        status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
        notifier: Win32UiNotifier,
        event_rx: Receiver<AppEvent>,
        event_tx: Sender<AppEvent>,
        config: config::AppConfig,
    ) -> Self {
        let (finished_tx, finished) = channel();
        let handle = thread::spawn(move || {
            // Dropped when the thread ends for any reason, which disconnects `finished`.
            let _finished_tx = finished_tx;
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                app::coordinator::run_rpc(
                    Arc::clone(&running),
                    Arc::clone(&status_snapshot),
                    notifier,
                    event_rx,
                    event_tx,
                    config,
                )
            }));
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    diagnostics::log_error("app", &format!("TIDAL RPC stopped: {error:#}"));
                }
                Err(_) => diagnostics::log_error("app", "TIDAL RPC stopped after a panic"),
            }
            if running.load(Ordering::SeqCst) {
                mark_coordinator_stopped(&status_snapshot);
                notifier.notify_state_changed();
            }
        });
        Self { handle, finished }
    }

    fn join_within(self, timeout: Duration) {
        if self.finished.recv_timeout(timeout) == Err(RecvTimeoutError::Timeout) {
            diagnostics::log_warn("app", "Coordinator did not stop in time; exiting anyway");
            return;
        }
        let _ = self.handle.join();
    }
}

fn mark_coordinator_stopped(status_snapshot: &RwLock<UiStatusSnapshot>) {
    status_snapshot.clear_poison();
    let mut snapshot = status_snapshot
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    *snapshot = UiStatusSnapshot {
        discord_state: DiscordConnectionState::Stopped,
        status_note: Some("Background worker stopped. Quit and restart the app.".to_owned()),
        ..UiStatusSnapshot::default()
    };
}

const fn compute_tray_status(snapshot: &UiStatusSnapshot, presence_enabled: bool) -> TrayStatus {
    if matches!(snapshot.discord_state, DiscordConnectionState::Stopped) {
        return TrayStatus::Disconnected;
    }
    if !presence_enabled || matches!(snapshot.discord_state, DiscordConnectionState::Disabled) {
        return TrayStatus::Disabled;
    }
    match snapshot.state {
        Some(PlaybackState::Playing) => {
            if snapshot.discord_connected {
                TrayStatus::Playing
            } else {
                TrayStatus::Disconnected
            }
        }
        Some(PlaybackState::Paused) => {
            if snapshot.discord_connected
                || matches!(
                    snapshot.discord_state,
                    DiscordConnectionState::PausedCleared
                )
            {
                TrayStatus::Paused
            } else {
                TrayStatus::Disconnected
            }
        }
        None => TrayStatus::Idle,
    }
}

fn tray_tooltip(snapshot: &UiStatusSnapshot, status: TrayStatus) -> String {
    let track = snapshot.track_title.as_deref().unwrap_or_default();
    let artist = &snapshot.artist;
    let detail = match status {
        _ if snapshot.discord_state == DiscordConnectionState::Stopped => {
            "Stopped. Quit and start the app again.".to_owned()
        }
        TrayStatus::Playing => format!("{track} – {artist}"),
        TrayStatus::Paused => format!("Paused: {track} – {artist}"),
        TrayStatus::Disconnected => "Waiting for Discord".to_owned(),
        TrayStatus::Disabled => "Discord Presence is off".to_owned(),
        TrayStatus::Idle => "Nothing playing in TIDAL".to_owned(),
    };
    format!("{APP_DISPLAY_NAME}\n{detail}")
}

fn sync_tray_from_state(
    tray: &mut NativeTray,
    status_snapshot: &RwLock<UiStatusSnapshot>,
    light_theme: bool,
    current_status: &mut TrayStatus,
) {
    let cfg = config::load_config();
    let autostart = config::is_autostart_enabled();
    tray.set_menu_state(cfg.presence_enabled, autostart);

    if let Ok(snap) = status_snapshot.read() {
        let next_status = compute_tray_status(&snap, cfg.presence_enabled);
        tray.set_tooltip(&tray_tooltip(&snap, next_status));
        if next_status != *current_status {
            *current_status = next_status;
            if let Err(err) = tray.set_theme_and_status(light_theme, *current_status) {
                diagnostics::log_warn(
                    "tray",
                    &format!("Failed to update tray status icon: {err:#}"),
                );
            }
        }
    }
}

fn main() -> Result<()> {
    diagnostics::install_panic_hook();

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let Some(instance) = handover::acquire_or_hand_over(SINGLE_INSTANCE_MUTEX) else {
        return Ok(());
    };

    let running = Arc::new(AtomicBool::new(true));
    let initial_config = config::load_config();
    diagnostics::set_file_logging_enabled(initial_config.diagnostic_logging);
    log_startup(&initial_config);
    let first_run = prepare_first_run(&initial_config);
    keep_autostart_working();
    let status_snapshot = Arc::new(RwLock::new(UiStatusSnapshot::default()));

    let (event_tx, event_rx) = channel::<AppEvent>();

    let flyout = ui::FlyoutWindow::new(
        initial_config.clone(),
        Arc::clone(&status_snapshot),
        event_tx.clone(),
        Arc::clone(&running),
    )?;
    let flyout_hwnd_raw = flyout.hwnd_raw();

    let coordinator = CoordinatorThread::spawn(
        Arc::clone(&running),
        Arc::clone(&status_snapshot),
        Win32UiNotifier::new(flyout_hwnd_raw),
        event_rx,
        event_tx.clone(),
        initial_config.clone(),
    );

    let initial_light_theme = config::is_system_light_theme();
    let mut initial_tray_status = if initial_config.presence_enabled {
        TrayStatus::Idle
    } else {
        TrayStatus::Disabled
    };
    let tray_tx = event_tx.clone();
    let tray_running = Arc::clone(&running);
    let mut tray = NativeTray::new(
        APP_DISPLAY_NAME,
        initial_light_theme,
        initial_tray_status,
        move |action| match action {
            TrayAction::OpenFlyout {
                tray_rect: (x, y, w, h),
            } => {
                ui::notify_tray_click(flyout_hwnd_raw, x, y, w, h);
            }
            TrayAction::TogglePresence => {
                let _ = tray_tx.send(AppEvent::TogglePresence);
            }
            TrayAction::ToggleAutostart => {
                let _ = tray_tx.send(AppEvent::ToggleAutostart);
            }
            TrayAction::Quit => {
                tray_running.store(false, Ordering::SeqCst);
                let _ = tray_tx.send(AppEvent::Shutdown);
                unsafe {
                    PostQuitMessage(0);
                }
            }
        },
    )?;

    tray.set_menu_state(
        initial_config.presence_enabled,
        config::is_autostart_enabled(),
    );
    sync_tray_from_state(
        &mut tray,
        &status_snapshot,
        initial_light_theme,
        &mut initial_tray_status,
    );

    if first_run {
        tray.request_flyout();
    }

    run_message_loop(
        &mut tray,
        &status_snapshot,
        initial_light_theme,
        initial_tray_status,
    );

    diagnostics::log_info("app", "Shutting down.");
    running.store(false, Ordering::SeqCst);
    let _ = event_tx.send(AppEvent::Shutdown);
    drop(event_tx);
    drop(flyout);
    drop(tray);
    coordinator.join_within(SHUTDOWN_TIMEOUT);
    drop(instance);
    Ok(())
}

/// Saves the initial settings on the very first start and returns whether this is one.
fn prepare_first_run(config: &config::AppConfig) -> bool {
    if config::has_saved_config() {
        return false;
    }
    if let Err(err) = config::save_config(config) {
        diagnostics::log_warn("config", &format!("Failed to save settings: {err:#}"));
    }
    true
}

/// Development builds leave the autostart entry of an installed version alone.
fn keep_autostart_working() {
    if cfg!(debug_assertions) {
        return;
    }
    match config::repoint_autostart() {
        Ok(true) => diagnostics::log_info("app", "Autostart now points to this executable"),
        Ok(false) => {}
        Err(err) => {
            diagnostics::log_warn("app", &format!("Failed to update autostart: {err:#}"));
        }
    }
}

fn log_startup(config: &config::AppConfig) {
    let providers: Vec<&str> = config
        .usable_providers()
        .into_iter()
        .map(config::ArtworkProvider::short_badge)
        .collect();
    diagnostics::log_info(
        "app",
        &format!(
            "Started {APP_DISPLAY_NAME} v{} (presence={}, country={}, custom_app_id={}, providers=[{}])",
            env!("CARGO_PKG_VERSION"),
            config.presence_enabled,
            config.custom_country_code.as_deref().unwrap_or("auto"),
            config.discord_app_id.is_some(),
            providers.join(", "),
        ),
    );
}

fn run_message_loop(
    tray: &mut NativeTray,
    status_snapshot: &RwLock<UiStatusSnapshot>,
    mut current_light_theme: bool,
    mut current_status: TrayStatus,
) {
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        let menu_closed = message.message == WM_APP_TRAY_MENU_CLOSED;
        if menu_closed || message.message == ui::WM_APP_THEME_CHANGED {
            let is_light = config::is_system_light_theme();
            if is_light != current_light_theme {
                current_light_theme = is_light;
                if let Err(err) = tray.set_theme_and_status(current_light_theme, current_status) {
                    diagnostics::log_warn(
                        "tray",
                        &format!("Failed to update tray theme icon: {err:#}"),
                    );
                }
            }
        }
        if menu_closed || message.message == ui::WM_APP_STATE_CHANGED {
            sync_tray_from_state(
                tray,
                status_snapshot,
                current_light_theme,
                &mut current_status,
            );
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_tray_status_maps_all_states() {
        let mut snap = UiStatusSnapshot::default();
        assert_eq!(compute_tray_status(&snap, true), TrayStatus::Idle);
        assert_eq!(compute_tray_status(&snap, false), TrayStatus::Disabled);

        snap.state = Some(PlaybackState::Playing);
        snap.discord_connected = false;
        assert_eq!(compute_tray_status(&snap, true), TrayStatus::Disconnected);

        snap.discord_connected = true;
        assert_eq!(compute_tray_status(&snap, true), TrayStatus::Playing);

        snap.state = Some(PlaybackState::Paused);
        snap.discord_connected = false;
        snap.discord_state = DiscordConnectionState::PausedCleared;
        assert_eq!(compute_tray_status(&snap, true), TrayStatus::Paused);

        snap.discord_state = DiscordConnectionState::Disconnected;
        assert_eq!(compute_tray_status(&snap, true), TrayStatus::Disconnected);
    }

    #[test]
    fn tray_tooltip_tells_what_the_app_is_doing() {
        let snap = UiStatusSnapshot {
            track_title: Some("Song".to_owned()),
            artist: "Artist".to_owned(),
            ..UiStatusSnapshot::default()
        };
        for (status, expected) in [
            (TrayStatus::Playing, "Song – Artist"),
            (TrayStatus::Paused, "Paused: Song – Artist"),
            (TrayStatus::Disconnected, "Waiting for Discord"),
            (TrayStatus::Disabled, "Discord Presence is off"),
            (TrayStatus::Idle, "Nothing playing in TIDAL"),
        ] {
            assert_eq!(
                tray_tooltip(&snap, status),
                format!("{APP_DISPLAY_NAME}\n{expected}")
            );
        }
    }

    #[test]
    fn stopped_coordinator_is_visible_even_after_a_poisoned_snapshot() {
        let snapshot = Arc::new(RwLock::new(UiStatusSnapshot::default()));
        let poisoning = Arc::clone(&snapshot);
        let _ = thread::spawn(move || {
            let _guard = poisoning.write();
            panic!("poison the snapshot lock");
        })
        .join();
        assert!(snapshot.is_poisoned());

        mark_coordinator_stopped(&snapshot);

        let snapshot = snapshot.read().expect("lock should be usable again");
        assert_eq!(snapshot.discord_state, DiscordConnectionState::Stopped);
        assert_eq!(
            compute_tray_status(&snapshot, true),
            TrayStatus::Disconnected
        );
        assert_eq!(
            compute_tray_status(&snapshot, false),
            TrayStatus::Disconnected
        );
    }

    #[test]
    fn join_gives_up_on_a_stuck_coordinator() {
        let (finished_tx, finished) = channel();
        let (release_tx, release_rx) = channel::<()>();
        let coordinator = CoordinatorThread {
            handle: thread::spawn(move || {
                let _finished_tx = finished_tx;
                let _ = release_rx.recv();
            }),
            finished,
        };
        coordinator.join_within(Duration::from_millis(20));
        assert!(
            release_tx.send(()).is_ok(),
            "the thread must still be running"
        );
    }
}
