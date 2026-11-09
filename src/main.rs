#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod artwork;
mod config;
mod discord;
mod instance;
mod media;

use std::{
    cell::RefCell,
    env,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use artwork::{ArtworkCache, ArtworkRequest, ArtworkResult, ArtworkWorker, CacheLookup};
use discord::DiscordPresence;
use media::{MediaEvent, PlaybackState, TidalMedia, Track, TrackKey};
use tray_icon::{
    Icon, TrayIconBuilder,
    menu::{CheckMenuItem, Menu, MenuEvent, MenuItem},
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostQuitMessage, TranslateMessage,
};

const DEFAULT_DISCORD_APP_ID: &str = "584458858731405315";
const RESYNC_INTERVAL: Duration = Duration::from_secs(15);

thread_local! {
    static ENABLED_ITEM: RefCell<Option<CheckMenuItem>> = const { RefCell::new(None) };
    static AUTOSTART_ITEM: RefCell<Option<CheckMenuItem>> = const { RefCell::new(None) };
}

#[derive(Debug)]
pub(crate) enum AppEvent {
    Media(MediaEvent),
    ArtworkResolved(ArtworkResult),
    PresenceToggled(bool),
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
    let initial_enabled = config::load_presence_enabled();
    let enabled = Arc::new(AtomicBool::new(initial_enabled));

    let (event_tx, event_rx) = sync_channel::<AppEvent>(64);

    let worker_running = Arc::clone(&running);
    let worker_enabled = Arc::clone(&enabled);
    let worker_tx = event_tx.clone();
    let worker = thread::spawn(move || {
        if let Err(error) = run_rpc(worker_running, worker_enabled, event_rx, worker_tx) {
            eprintln!("TIDAL RPC stopped: {error:#}");
        }
    });

    let enabled_item = CheckMenuItem::with_id(
        "presence-enabled",
        "Discord presence enabled",
        true,
        initial_enabled,
        None,
    );
    ENABLED_ITEM.with(|cell| *cell.borrow_mut() = Some(enabled_item.clone()));

    let autostart_enabled = config::is_autostart_enabled();
    let autostart_item = CheckMenuItem::with_id(
        "autostart",
        "Start with Windows",
        true,
        autostart_enabled,
        None,
    );
    AUTOSTART_ITEM.with(|cell| *cell.borrow_mut() = Some(autostart_item.clone()));

    let exit_item = MenuItem::with_id("exit", "Exit", true, None);
    let menu = Menu::with_items(&[&enabled_item, &autostart_item, &exit_item])?;
    let tray = TrayIconBuilder::new()
        .with_tooltip("TIDAL Discord RPC")
        .with_icon(tidal_icon()?)
        .with_menu(Box::new(menu))
        .build()?;

    let menu_running = Arc::clone(&running);
    let menu_enabled = Arc::clone(&enabled);
    let menu_tx = event_tx.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| match event.id.0.as_str() {
        "presence-enabled" => {
            let next = menu_enabled.fetch_xor(true, Ordering::SeqCst) ^ true;
            ENABLED_ITEM.with(|cell| {
                if let Some(item) = cell.borrow().as_ref() {
                    item.set_checked(next);
                }
            });
            if let Err(err) = config::save_presence_enabled(next) {
                eprintln!("Failed to save presence enabled setting: {err:#}");
            }
            let _ = menu_tx.try_send(AppEvent::PresenceToggled(next));
        }
        "autostart" => {
            let next = !config::is_autostart_enabled();
            let actual = match config::set_autostart(next) {
                Ok(()) => next,
                Err(err) => {
                    eprintln!("Failed to update autostart setting: {err:#}");
                    !next
                }
            };
            AUTOSTART_ITEM.with(|cell| {
                if let Some(item) = cell.borrow().as_ref() {
                    item.set_checked(actual);
                }
            });
        }
        "exit" => {
            menu_running.store(false, Ordering::SeqCst);
            let _ = menu_tx.try_send(AppEvent::Shutdown);
            unsafe { PostQuitMessage(0) };
        }
        _ => {}
    }));

    run_message_loop();
    MenuEvent::set_event_handler::<fn(MenuEvent)>(None);
    drop(tray);
    running.store(false, Ordering::SeqCst);
    let _ = event_tx.try_send(AppEvent::Shutdown);
    drop(event_tx);
    let _ = worker.join();
    Ok(())
}

#[allow(clippy::needless_pass_by_value)]
fn run_rpc(
    running: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    event_rx: Receiver<AppEvent>,
    event_tx: SyncSender<AppEvent>,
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

    let mut is_enabled = enabled.load(Ordering::Relaxed);
    let mut current_track: Option<Track> = None;
    let mut inflight_artwork: Option<TrackKey> = None;

    if is_enabled {
        match media.current() {
            Ok(Some(mut track)) => {
                resolve_artwork(
                    &mut track,
                    &mut artwork_cache,
                    &artwork_worker,
                    &mut inflight_artwork,
                );
                discord.publish(&track);
                current_track = Some(track);
            }
            Ok(None) => {}
            Err(error) => eprintln!("TIDAL initial media read failed: {error:#}"),
        }
    }

    while running.load(Ordering::Relaxed) {
        let timeout = match (&current_track, is_enabled) {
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
                AppEvent::PresenceToggled(new_state) => {
                    is_enabled = new_state;
                    if !is_enabled {
                        discord.clear();
                        current_track = None;
                        inflight_artwork = None;
                    } else {
                        need_media_refresh = true;
                    }
                }
                AppEvent::Media(event) => {
                    let _ = event;
                    if is_enabled {
                        need_media_refresh = true;
                    }
                }
                AppEvent::ArtworkResolved(result) => {
                    artwork_cache.insert_cached(result.key.clone(), result.url.clone());
                    if inflight_artwork.as_ref() == Some(&result.key) {
                        inflight_artwork = None;
                    }
                    if let Some(ref mut track) = current_track
                        && track.key() == result.key
                    {
                        track.artwork_url = result.url;
                        if is_enabled {
                            discord.publish(track);
                        }
                    }
                }
            }
        }

        if !is_enabled {
            continue;
        }

        if need_media_refresh {
            match media.current() {
                Ok(Some(mut track)) => {
                    resolve_artwork(
                        &mut track,
                        &mut artwork_cache,
                        &artwork_worker,
                        &mut inflight_artwork,
                    );
                    discord.publish(&track);
                    current_track = Some(track);
                }
                Ok(None) => {
                    discord.clear();
                    current_track = None;
                    inflight_artwork = None;
                }
                Err(error) => {
                    eprintln!("TIDAL media read failed: {error:#}");
                    discord.clear();
                    current_track = None;
                    inflight_artwork = None;
                }
            }
        } else if let Some(ref track) = current_track {
            discord.publish(track);
        }
    }

    discord.clear();
    Ok(())
}

fn resolve_artwork(
    track: &mut Track,
    cache: &mut ArtworkCache,
    worker: &ArtworkWorker,
    inflight: &mut Option<TrackKey>,
) {
    let key = track.key();
    match cache.get_cached(&key) {
        CacheLookup::Hit(cached_url) => {
            track.artwork_url = cached_url;
            *inflight = None;
        }
        CacheLookup::Miss => {
            track.artwork_url = None;
            if inflight.as_ref() != Some(&key) {
                let sent = worker.request(ArtworkRequest {
                    key: key.clone(),
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    album: track.album.clone(),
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

struct WinRtGuard;

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
    }
}
