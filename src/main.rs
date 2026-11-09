#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod artwork;
mod config;
mod discord;
mod instance;
mod media;
mod ui;

use std::{
    env,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use artwork::{ArtworkCache, ArtworkRequest, ArtworkResult, ArtworkWorker, CacheLookup};
use config::{AppConfig, ArtworkProvider};
use discord::DiscordPresence;
use media::{MediaEvent, PlaybackState, TidalMedia, Track, TrackKey};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use ui::UiStatusSnapshot;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, TranslateMessage,
};

const DEFAULT_DISCORD_APP_ID: &str = "584458858731405315";
const RESYNC_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone, Debug)]
pub(crate) enum AppEvent {
    Media(MediaEvent),
    ArtworkResolved(ArtworkResult),
    ConfigUpdated(AppConfig),
    Shutdown,
}

fn main() -> Result<()> {
    let Some(_instance) = instance::SingleInstanceGuard::acquire(windows::core::w!(
        "Local\\tidal-discord-rpc-single-instance"
    )) else {
        eprintln!("tidal-discord-rpc is already running; exiting duplicate instance.");
        return Ok(());
    };

    let running = Arc::new(AtomicBool::new(true));
    let initial_config = config::load_config();
    let status_snapshot = Arc::new(RwLock::new(UiStatusSnapshot::default()));

    let (event_tx, event_rx) = sync_channel::<AppEvent>(64);

    let flyout = ui::FlyoutWindow::new(
        initial_config.clone(),
        Arc::clone(&status_snapshot),
        event_tx.clone(),
        Arc::clone(&running),
    )?;
    let flyout_hwnd_raw = flyout.hwnd_raw();

    let worker_running = Arc::clone(&running);
    let worker_snapshot = Arc::clone(&status_snapshot);
    let worker_tx = event_tx.clone();
    let worker_config = initial_config;
    let worker = thread::spawn(move || {
        if let Err(error) = run_rpc(
            worker_running,
            worker_snapshot,
            flyout_hwnd_raw,
            event_rx,
            worker_tx,
            worker_config,
        ) {
            eprintln!("TIDAL RPC stopped: {error:#}");
        }
    });

    let tray = TrayIconBuilder::new()
        .with_tooltip("TIDAL Discord RPC")
        .with_icon(tidal_icon()?)
        .build()?;

    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left | MouseButton::Right,
            button_state: MouseButtonState::Up,
            rect,
            ..
        } = event
        {
            let x = rect.position.x.round() as i32;
            let y = rect.position.y.round() as i32;
            let w = rect.size.width as i32;
            let h = rect.size.height as i32;
            ui::notify_tray_click(flyout_hwnd_raw, x, y, w, h);
        }
    }));

    run_message_loop();
    TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
    drop(flyout);
    drop(tray);
    running.store(false, Ordering::SeqCst);
    let _ = event_tx.try_send(AppEvent::Shutdown);
    drop(event_tx);
    let _ = worker.join();
    Ok(())
}

fn update_ui_status(
    status_snapshot: &RwLock<UiStatusSnapshot>,
    flyout_hwnd: isize,
    track: Option<&Track>,
    provider: Option<ArtworkProvider>,
    discord_connected: bool,
) {
    if let Ok(mut snap) = status_snapshot.write() {
        *snap = UiStatusSnapshot {
            track_title: track.map(|t| t.title.clone()),
            artist: track.map_or_else(String::new, |t| t.artist.clone()),
            album: track.map_or_else(String::new, |t| t.album.clone()),
            state: track.map(|t| t.state),
            artwork_provider: provider,
            discord_connected,
        };
    }
    ui::notify_state_changed(flyout_hwnd);
}

#[allow(clippy::needless_pass_by_value)]
fn run_rpc(
    running: Arc<AtomicBool>,
    status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    flyout_hwnd: isize,
    event_rx: Receiver<AppEvent>,
    event_tx: SyncSender<AppEvent>,
    initial_config: AppConfig,
) -> Result<()> {
    unsafe {
        windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        )
    }
    .context("could not initialize the Windows Runtime")?;
    let _winrt = WinRtGuard;

    let app_id =
        env::var("TIDAL_RPC_DISCORD_APP_ID").unwrap_or_else(|_| DEFAULT_DISCORD_APP_ID.to_owned());

    let media_tx = event_tx.clone();
    let mut media = TidalMedia::connect(move |event| {
        let _ = media_tx.try_send(AppEvent::Media(event));
    })
    .context("could not access Windows media sessions")?;

    let artwork_tx = event_tx;
    let artwork_worker = ArtworkWorker::spawn(Arc::clone(&running), move |result| {
        let _ = artwork_tx.try_send(AppEvent::ArtworkResolved(result));
    })
    .context("could not spawn artwork resolver worker")?;

    let mut artwork_cache = ArtworkCache::new();
    let mut discord = DiscordPresence::new(app_id);

    let mut config = initial_config;
    let mut config_generation: u64 = 0;
    let mut current_track: Option<Track> = None;
    let mut current_provider: Option<ArtworkProvider> = None;
    let mut inflight_artwork: Option<TrackKey> = None;

    if config.presence_enabled {
        match media.current() {
            Ok(Some(mut track)) => {
                resolve_artwork(
                    &mut track,
                    &mut current_provider,
                    &mut artwork_cache,
                    &artwork_worker,
                    &mut inflight_artwork,
                    &config,
                    config_generation,
                );
                discord.publish(&track, &config);
                update_ui_status(
                    &status_snapshot,
                    flyout_hwnd,
                    Some(&track),
                    current_provider,
                    discord.is_connected(),
                );
                current_track = Some(track);
            }
            Ok(None) => {
                update_ui_status(
                    &status_snapshot,
                    flyout_hwnd,
                    None,
                    None,
                    discord.is_connected(),
                );
            }
            Err(error) => eprintln!("TIDAL initial media read failed: {error:#}"),
        }
    } else {
        update_ui_status(
            &status_snapshot,
            flyout_hwnd,
            None,
            None,
            discord.is_connected(),
        );
    }

    while running.load(Ordering::Relaxed) {
        let timeout = match (&current_track, config.presence_enabled) {
            (Some(track), true) if track.state == PlaybackState::Playing => Some(RESYNC_INTERVAL),
            _ => None,
        };

        let first_event = match timeout {
            Some(dur) => match event_rx.recv_timeout(dur) {
                Ok(evt) => Some(evt),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match event_rx.recv() {
                Ok(evt) => Some(evt),
                Err(_) => break,
            },
        };

        let mut events = Vec::new();
        if let Some(evt) = first_event {
            if matches!(evt, AppEvent::Media(_)) {
                thread::sleep(Duration::from_millis(100));
            }
            events.push(evt);
        }
        while let Ok(extra) = event_rx.try_recv() {
            events.push(extra);
        }

        let mut need_media_refresh = false;

        for evt in events {
            match evt {
                AppEvent::Shutdown => {
                    discord.clear();
                    return Ok(());
                }
                AppEvent::ConfigUpdated(new_config) => {
                    let artwork_settings_changed = config.custom_country_code
                        != new_config.custom_country_code
                        || config.artwork_providers != new_config.artwork_providers;
                    let presence_toggled_on =
                        !config.presence_enabled && new_config.presence_enabled;

                    config = new_config;
                    config_generation = config_generation.wrapping_add(1);

                    if !config.presence_enabled {
                        discord.clear();
                        current_track = None;
                        current_provider = None;
                        inflight_artwork = None;
                        update_ui_status(
                            &status_snapshot,
                            flyout_hwnd,
                            None,
                            None,
                            discord.is_connected(),
                        );
                    } else if artwork_settings_changed {
                        artwork_cache.clear();
                        inflight_artwork = None;
                        if let Some(ref mut track) = current_track {
                            resolve_artwork(
                                track,
                                &mut current_provider,
                                &mut artwork_cache,
                                &artwork_worker,
                                &mut inflight_artwork,
                                &config,
                                config_generation,
                            );
                            discord.publish(track, &config);
                            update_ui_status(
                                &status_snapshot,
                                flyout_hwnd,
                                Some(track),
                                current_provider,
                                discord.is_connected(),
                            );
                        }
                    } else if presence_toggled_on {
                        need_media_refresh = true;
                    } else if let Some(ref track) = current_track {
                        discord.publish(track, &config);
                        update_ui_status(
                            &status_snapshot,
                            flyout_hwnd,
                            Some(track),
                            current_provider,
                            discord.is_connected(),
                        );
                    }
                }
                AppEvent::Media(event) => {
                    let _ = event;
                    if config.presence_enabled {
                        need_media_refresh = true;
                    }
                }
                AppEvent::ArtworkResolved(result) => {
                    if result.generation != config_generation {
                        continue;
                    }
                    artwork_cache.insert_cached(
                        result.key.clone(),
                        result.url.clone(),
                        result.provider,
                    );
                    if inflight_artwork.as_ref() == Some(&result.key) {
                        inflight_artwork = None;
                    }
                    if let Some(ref mut track) = current_track
                        && track.key() == result.key
                    {
                        track.artwork_url = result.url;
                        current_provider = result.provider;
                        if config.presence_enabled {
                            discord.publish(track, &config);
                        }
                        update_ui_status(
                            &status_snapshot,
                            flyout_hwnd,
                            Some(track),
                            current_provider,
                            discord.is_connected(),
                        );
                    }
                }
            }
        }

        if !config.presence_enabled {
            continue;
        }

        if need_media_refresh {
            match media.current() {
                Ok(Some(mut track)) => {
                    resolve_artwork(
                        &mut track,
                        &mut current_provider,
                        &mut artwork_cache,
                        &artwork_worker,
                        &mut inflight_artwork,
                        &config,
                        config_generation,
                    );
                    discord.publish(&track, &config);
                    update_ui_status(
                        &status_snapshot,
                        flyout_hwnd,
                        Some(&track),
                        current_provider,
                        discord.is_connected(),
                    );
                    current_track = Some(track);
                }
                Ok(None) => {
                    discord.clear();
                    current_track = None;
                    current_provider = None;
                    inflight_artwork = None;
                    update_ui_status(
                        &status_snapshot,
                        flyout_hwnd,
                        None,
                        None,
                        discord.is_connected(),
                    );
                }
                Err(error) => {
                    eprintln!("TIDAL media read failed: {error:#}");
                    discord.clear();
                    current_track = None;
                    current_provider = None;
                    inflight_artwork = None;
                    update_ui_status(
                        &status_snapshot,
                        flyout_hwnd,
                        None,
                        None,
                        discord.is_connected(),
                    );
                }
            }
        } else if let Some(ref track) = current_track {
            discord.publish(track, &config);
            update_ui_status(
                &status_snapshot,
                flyout_hwnd,
                Some(track),
                current_provider,
                discord.is_connected(),
            );
        }
    }

    discord.clear();
    Ok(())
}

fn resolve_artwork(
    track: &mut Track,
    current_provider: &mut Option<ArtworkProvider>,
    cache: &mut ArtworkCache,
    worker: &ArtworkWorker,
    inflight: &mut Option<TrackKey>,
    config: &AppConfig,
    config_generation: u64,
) {
    let key = track.key();
    match cache.get_cached(&key) {
        CacheLookup::Hit(cached_url, provider) => {
            track.artwork_url = cached_url;
            *current_provider = provider;
            *inflight = None;
        }
        CacheLookup::Miss => {
            track.artwork_url = None;
            *current_provider = None;
            if inflight.as_ref() != Some(&key) {
                let sent = worker.request(ArtworkRequest {
                    key: key.clone(),
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    album: track.album.clone(),
                    generation: config_generation,
                    country_code: config.custom_country_code.clone(),
                    providers: config.enabled_providers(),
                });
                if sent {
                    *inflight = Some(key);
                }
            }
        }
    }
}

fn run_message_loop() {
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn tidal_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    let mut rgba = vec![0_u8; (SIZE * SIZE * 4) as usize];
    for center_y in [10_i32, 20] {
        for center_x in [10_i32, 20] {
            for y in 0..SIZE as i32 {
                for x in 0..SIZE as i32 {
                    if (x - center_x).abs() + (y - center_y).abs() <= 5 {
                        let offset = ((y as u32 * SIZE + x as u32) * 4) as usize;
                        rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                }
            }
        }
    }
    Ok(Icon::from_rgba(rgba, SIZE, SIZE)?)
}

#[derive(Debug)]
struct WinRtGuard;

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
    }
}
