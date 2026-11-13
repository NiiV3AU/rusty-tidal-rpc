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
        mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use artwork::{ArtworkCache, ArtworkRequest, ArtworkResult, ArtworkWorker, CacheLookup};
use config::{AppConfig, ArtworkProvider, PauseBehavior};
use discord::DiscordPresence;
use media::{PlaybackState, TidalMedia, Track, TrackKey};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use ui::UiStatusSnapshot;
use windows::Win32::UI::{
    HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
    WindowsAndMessaging::{DispatchMessageW, GetMessageW, MSG, TranslateMessage},
};

const DEFAULT_DISCORD_APP_ID: &str = "584458858731405315";
const RESYNC_INTERVAL: Duration = Duration::from_secs(15);
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(15);
const SHUTDOWN_CLEAR_TIMEOUT: Duration = Duration::from_millis(300);
const LOGO_TRAY_DARK_TASKBAR_SVG: &str = include_str!("../assets/logo-tray.svg");
const LOGO_TRAY_LIGHT_TASKBAR_SVG: &str = include_str!("../assets/logo-tray-light.svg");

#[derive(Clone, Debug)]
pub(crate) enum AppEvent {
    MediaChanged,
    ArtworkResolved(ArtworkResult),
    ConfigUpdated(AppConfig),
    Shutdown,
}

fn main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let Some(instance) = instance::SingleInstanceGuard::acquire(windows::core::w!(
        "Local\\tidal-discord-rpc-single-instance"
    )) else {
        eprintln!("tidal-discord-rpc is already running; exiting duplicate instance.");
        return Ok(());
    };

    let running = Arc::new(AtomicBool::new(true));
    let initial_config = config::load_config();
    let status_snapshot = Arc::new(RwLock::new(UiStatusSnapshot::default()));

    let (event_tx, event_rx) = channel::<AppEvent>();
    let (shutdown_tx, shutdown_rx) = sync_channel::<()>(1);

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
            shutdown_tx,
            worker_config,
        ) {
            eprintln!("TIDAL RPC stopped: {error:#}");
        }
    });

    let initial_light_theme = config::is_system_light_theme();
    let tray = TrayIconBuilder::new()
        .with_tooltip("TIDAL Discord RPC")
        .with_icon(tray_icon_for_theme(initial_light_theme)?)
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

    run_message_loop(&tray, initial_light_theme);
    TrayIconEvent::set_event_handler::<fn(TrayIconEvent)>(None);
    drop(flyout);
    drop(tray);
    running.store(false, Ordering::SeqCst);
    let _ = event_tx.send(AppEvent::Shutdown);
    drop(event_tx);
    let _ = shutdown_rx.recv_timeout(SHUTDOWN_CLEAR_TIMEOUT);
    drop(instance);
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
    let next = UiStatusSnapshot {
        track_title: track.map(|t| t.title.clone()),
        artist: track.map_or_else(String::new, |t| t.artist.clone()),
        album: track.map_or_else(String::new, |t| t.album.clone()),
        state: track.map(|t| t.state),
        artwork_provider: provider,
        discord_connected,
    };
    let changed = status_snapshot.write().is_ok_and(|mut snap| {
        if *snap == next {
            false
        } else {
            *snap = next;
            true
        }
    });
    if changed {
        ui::notify_state_changed(flyout_hwnd);
    }
}

fn wait_for_retry_or_shutdown(
    running: &AtomicBool,
    event_rx: &Receiver<AppEvent>,
    config: &mut AppConfig,
    backoff: Duration,
) -> bool {
    let deadline = Instant::now() + backoff;
    while running.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        match event_rx.recv_timeout(remaining) {
            Ok(AppEvent::Shutdown) | Err(RecvTimeoutError::Disconnected) => return false,
            Ok(AppEvent::ConfigUpdated(new_config)) => *config = new_config,
            Ok(AppEvent::MediaChanged | AppEvent::ArtworkResolved(_)) => {}
            Err(RecvTimeoutError::Timeout) => return true,
        }
    }
    false
}

fn connect_media_with_retry(
    running: &AtomicBool,
    event_rx: &Receiver<AppEvent>,
    event_tx: &Sender<AppEvent>,
    media_dirty: &Arc<AtomicBool>,
    config: &mut AppConfig,
) -> Option<TidalMedia> {
    let mut backoff = INITIAL_RETRY_BACKOFF;
    loop {
        let dirty = Arc::clone(media_dirty);
        let tx = event_tx.clone();
        match TidalMedia::connect(move |_event| {
            if !dirty.swap(true, Ordering::AcqRel) {
                let _ = tx.send(AppEvent::MediaChanged);
            }
        }) {
            Ok(media) => return Some(media),
            Err(error) => {
                eprintln!("TIDAL media connection attempt failed: {error:#}");
                if !wait_for_retry_or_shutdown(running, event_rx, config, backoff) {
                    return None;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
            }
        }
    }
}

fn spawn_artwork_with_retry(
    running: &Arc<AtomicBool>,
    event_rx: &Receiver<AppEvent>,
    event_tx: &Sender<AppEvent>,
    config: &mut AppConfig,
) -> Option<ArtworkWorker> {
    let mut backoff = INITIAL_RETRY_BACKOFF;
    loop {
        let tx = event_tx.clone();
        match ArtworkWorker::spawn(Arc::clone(running), move |result| {
            let _ = tx.send(AppEvent::ArtworkResolved(result));
        }) {
            Ok(worker) => return Some(worker),
            Err(error) => {
                eprintln!("Artwork worker spawn attempt failed: {error:#}");
                if !wait_for_retry_or_shutdown(running, event_rx, config, backoff) {
                    return None;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn refresh_current_track(
    media: &mut TidalMedia,
    media_dirty: &AtomicBool,
    current_track: &mut Option<Track>,
    current_provider: &mut Option<ArtworkProvider>,
    artwork_cache: &mut ArtworkCache,
    artwork_worker: &ArtworkWorker,
    inflight_artwork: &mut Option<TrackKey>,
    discord: &mut DiscordPresence,
    config: &AppConfig,
    config_generation: u64,
) {
    media_dirty.store(false, Ordering::Release);
    match media.current() {
        Ok(Some(mut track)) => {
            if config.presence_enabled {
                let preserve_existing = current_track
                    .as_ref()
                    .filter(|prev| prev.key() == track.key())
                    .and_then(|prev| prev.artwork_url.clone());
                resolve_artwork(
                    &mut track,
                    current_provider,
                    artwork_cache,
                    artwork_worker,
                    inflight_artwork,
                    config,
                    config_generation,
                    preserve_existing.as_deref(),
                );
            } else {
                discord.clear();
                *current_provider = None;
                *inflight_artwork = None;
            }
            *current_track = Some(track);
        }
        Ok(None) => {
            discord.clear();
            *current_track = None;
            *current_provider = None;
            *inflight_artwork = None;
        }
        Err(error) => {
            eprintln!("TIDAL media read failed: {error:#}");
            discord.clear();
            *current_track = None;
            *current_provider = None;
            *inflight_artwork = None;
        }
    }
}

fn publish_and_sync_ui(
    discord: &mut DiscordPresence,
    current_track: Option<&Track>,
    current_provider: Option<ArtworkProvider>,
    config: &AppConfig,
    status_snapshot: &RwLock<UiStatusSnapshot>,
    flyout_hwnd: isize,
) {
    if config.presence_enabled {
        if let Some(track) = current_track {
            discord.publish(track, config);
        } else {
            discord.clear();
        }
    } else {
        discord.clear();
    }
    update_ui_status(
        status_snapshot,
        flyout_hwnd,
        current_track,
        current_provider,
        discord.is_connected(),
    );
}

#[allow(clippy::needless_pass_by_value)]
fn run_rpc(
    running: Arc<AtomicBool>,
    status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    flyout_hwnd: isize,
    event_rx: Receiver<AppEvent>,
    event_tx: Sender<AppEvent>,
    shutdown_tx: SyncSender<()>,
    initial_config: AppConfig,
) -> Result<()> {
    unsafe {
        windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        )
    }
    .context("could not initialize the Windows Runtime")?;
    let _winrt = WinRtGuard;

    let mut config = initial_config;
    let media_dirty = Arc::new(AtomicBool::new(false));
    let Some(mut media) =
        connect_media_with_retry(&running, &event_rx, &event_tx, &media_dirty, &mut config)
    else {
        let _ = shutdown_tx.try_send(());
        return Ok(());
    };

    let Some(artwork_worker) =
        spawn_artwork_with_retry(&running, &event_rx, &event_tx, &mut config)
    else {
        let _ = shutdown_tx.try_send(());
        return Ok(());
    };

    let app_id =
        env::var("TIDAL_RPC_DISCORD_APP_ID").unwrap_or_else(|_| DEFAULT_DISCORD_APP_ID.to_owned());

    let mut artwork_cache = ArtworkCache::new();
    let mut discord = DiscordPresence::new(app_id);

    let mut config_generation: u64 = 0;
    let mut current_track: Option<Track> = None;
    let mut current_provider: Option<ArtworkProvider> = None;
    let mut inflight_artwork: Option<TrackKey> = None;

    refresh_current_track(
        &mut media,
        &media_dirty,
        &mut current_track,
        &mut current_provider,
        &mut artwork_cache,
        &artwork_worker,
        &mut inflight_artwork,
        &mut discord,
        &config,
        config_generation,
    );
    publish_and_sync_ui(
        &mut discord,
        current_track.as_ref(),
        current_provider,
        &config,
        &status_snapshot,
        flyout_hwnd,
    );

    while running.load(Ordering::Relaxed) {
        let needs_periodic_wakeup = config.presence_enabled
            && current_track.as_ref().is_some_and(|track| {
                track.state == PlaybackState::Playing
                    || (!discord.is_connected()
                        && config.pause_behavior != PauseBehavior::ClearOnPause)
            });
        let timeout = needs_periodic_wakeup.then_some(RESYNC_INTERVAL);

        let first_event = match timeout {
            Some(dur) => match event_rx.recv_timeout(dur) {
                Ok(evt) => Some(evt),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match event_rx.recv() {
                Ok(evt) => Some(evt),
                Err(_) => break,
            },
        };

        let mut events = Vec::new();
        if let Some(evt) = first_event {
            if matches!(evt, AppEvent::MediaChanged) {
                thread::sleep(Duration::from_millis(100));
            }
            events.push(evt);
        }
        while let Ok(extra) = event_rx.try_recv() {
            events.push(extra);
        }

        let mut need_media_refresh = events.is_empty();
        let mut need_publish_and_ui = false;

        for evt in events {
            match evt {
                AppEvent::Shutdown => {
                    discord.clear();
                    let _ = shutdown_tx.try_send(());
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
                        inflight_artwork = None;
                        need_publish_and_ui = true;
                    } else if artwork_settings_changed {
                        artwork_cache.clear();
                        inflight_artwork = None;
                        if let Some(ref mut track) = current_track {
                            let preserve = if config.enabled_providers().is_empty() {
                                current_provider = None;
                                None
                            } else {
                                track.artwork_url.clone()
                            };
                            resolve_artwork(
                                track,
                                &mut current_provider,
                                &mut artwork_cache,
                                &artwork_worker,
                                &mut inflight_artwork,
                                &config,
                                config_generation,
                                preserve.as_deref(),
                            );
                        }
                        if presence_toggled_on {
                            need_media_refresh = true;
                        }
                        need_publish_and_ui = true;
                    } else if presence_toggled_on {
                        need_media_refresh = true;
                    } else {
                        need_publish_and_ui = true;
                    }
                }
                AppEvent::MediaChanged => {
                    need_media_refresh = true;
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
                        need_publish_and_ui = true;
                    }
                }
            }
        }

        if need_media_refresh {
            refresh_current_track(
                &mut media,
                &media_dirty,
                &mut current_track,
                &mut current_provider,
                &mut artwork_cache,
                &artwork_worker,
                &mut inflight_artwork,
                &mut discord,
                &config,
                config_generation,
            );
            need_publish_and_ui = true;
        }

        if need_publish_and_ui {
            publish_and_sync_ui(
                &mut discord,
                current_track.as_ref(),
                current_provider,
                &config,
                &status_snapshot,
                flyout_hwnd,
            );
        }
    }

    discord.clear();
    let _ = shutdown_tx.try_send(());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn resolve_artwork(
    track: &mut Track,
    current_provider: &mut Option<ArtworkProvider>,
    cache: &mut ArtworkCache,
    worker: &ArtworkWorker,
    inflight: &mut Option<TrackKey>,
    config: &AppConfig,
    config_generation: u64,
    preserve_on_miss: Option<&str>,
) {
    let key = track.key();
    match cache.get_cached(&key) {
        CacheLookup::Hit(cached_url, provider) => {
            track.artwork_url = cached_url;
            *current_provider = provider;
            *inflight = None;
        }
        CacheLookup::Miss => {
            if let Some(existing_url) = preserve_on_miss {
                track.artwork_url = Some(existing_url.to_owned());
            } else {
                track.artwork_url = None;
                *current_provider = None;
            }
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

fn run_message_loop(tray: &TrayIcon, mut current_light_theme: bool) {
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if message.message == ui::WM_APP_THEME_CHANGED {
            let is_light = config::is_system_light_theme();
            if is_light != current_light_theme {
                current_light_theme = is_light;
                if let Ok(icon) = tray_icon_for_theme(is_light) {
                    let _ = tray.set_icon(Some(icon));
                }
            }
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn tray_icon_for_theme(light_theme: bool) -> Result<Icon> {
    let svg = if light_theme {
        LOGO_TRAY_LIGHT_TASKBAR_SVG
    } else {
        LOGO_TRAY_DARK_TASKBAR_SVG
    };
    let rgba = render_tray_svg_rgba(svg)?;
    Ok(Icon::from_rgba(rgba, 32, 32)?)
}

#[derive(Clone, Copy, Debug)]
struct SvgPoint {
    x: f32,
    y: f32,
}

#[derive(Clone, Debug)]
struct SvgPolygon {
    points: Vec<SvgPoint>,
    color: [u8; 3],
}

fn extract_attribute<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let mut remainder = tag;
    while let Some(idx) = remainder.find(attr) {
        let candidate = &remainder[idx + attr.len()..];
        let trimmed = candidate.trim_start();
        if let Some(after_eq) = trimmed.strip_prefix('=') {
            let after_quote = after_eq.trim_start().strip_prefix('"')?;
            let end_quote = after_quote.find('"')?;
            return Some(&after_quote[..end_quote]);
        }
        remainder = &remainder[idx + attr.len()..];
    }
    None
}

fn parse_svg_color(fill: &str) -> Result<[u8; 3]> {
    let trimmed = fill.trim();
    if trimmed.eq_ignore_ascii_case("white") {
        return Ok([255, 255, 255]);
    }
    if let Some(hex) = trimmed.strip_prefix('#')
        && hex.len() == 6
    {
        let r = u8::from_str_radix(&hex[0..2], 16)?;
        let g = u8::from_str_radix(&hex[2..4], 16)?;
        let b = u8::from_str_radix(&hex[4..6], 16)?;
        return Ok([r, g, b]);
    }
    anyhow::bail!("Unsupported SVG fill color: {trimmed}");
}

fn parse_svg_path_d(d: &str) -> Result<Vec<SvgPoint>> {
    let mut points = Vec::new();
    let mut num_buf = String::new();
    let mut coords = Vec::new();

    let flush_num = |buf: &mut String, coords: &mut Vec<f32>| -> Result<()> {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            let val = trimmed.parse::<f32>()?;
            coords.push(val);
            buf.clear();
        }
        Ok(())
    };

    for ch in d.chars() {
        if ch.is_ascii_alphabetic() {
            flush_num(&mut num_buf, &mut coords)?;
            if !coords.is_empty() {
                for &[x, y] in coords.as_chunks::<2>().0 {
                    points.push(SvgPoint { x, y });
                }
                coords.clear();
            }
        } else if ch == '-' && !num_buf.is_empty() && !num_buf.ends_with(['e', 'E']) {
            flush_num(&mut num_buf, &mut coords)?;
            num_buf.push('-');
        } else if ch == ',' || ch.is_whitespace() {
            flush_num(&mut num_buf, &mut coords)?;
        } else {
            num_buf.push(ch);
        }
    }
    flush_num(&mut num_buf, &mut coords)?;
    if !coords.is_empty() {
        for &[x, y] in coords.as_chunks::<2>().0 {
            points.push(SvgPoint { x, y });
        }
    }

    if points.len() > 1
        && let (Some(first), Some(last)) = (points.first(), points.last())
        && (first.x - last.x).abs() < 1e-4
        && (first.y - last.y).abs() < 1e-4
    {
        points.pop();
    }

    Ok(points)
}

fn parse_svg_polygons(svg: &str) -> Result<Vec<SvgPolygon>> {
    let mut polygons = Vec::new();
    let mut remainder = svg;

    while let Some(start_idx) = remainder.find("<path") {
        let after_tag = &remainder[start_idx + 5..];
        let Some(end_idx) = after_tag.find("/>").or_else(|| after_tag.find('>')) else {
            break;
        };
        let tag_content = &after_tag[..end_idx];
        remainder = &after_tag[end_idx..];

        let d_val =
            extract_attribute(tag_content, "d").context("missing 'd' attribute in svg path")?;
        let fill_val = extract_attribute(tag_content, "fill")
            .context("missing 'fill' attribute in svg path")?;

        let points = parse_svg_path_d(d_val)?;
        let color = parse_svg_color(fill_val)?;
        if points.len() >= 3 {
            polygons.push(SvgPolygon { points, color });
        }
    }

    Ok(polygons)
}

fn point_in_polygon(px: f32, py: f32, polygon: &[SvgPoint]) -> bool {
    let mut inside = false;
    let n = polygon.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let pi = &polygon[i];
        let pj = &polygon[j];
        if ((pi.y > py) != (pj.y > py))
            && (px < (pj.x - pi.x).mul_add((py - pi.y) / (pj.y - pi.y), pi.x))
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn render_tray_svg_rgba(svg: &str) -> Result<Vec<u8>> {
    const SIZE: usize = 32;
    const SAMPLES: usize = 8;
    const TOTAL_SAMPLES: usize = SAMPLES * SAMPLES;

    let polygons = parse_svg_polygons(svg)?;
    let mut rgba = vec![0_u8; SIZE * SIZE * 4];

    for y in 0..SIZE {
        let y_f = f32::from(y as u8);
        for x in 0..SIZE {
            let x_f = f32::from(x as u8);
            let mut covered_samples = 0_usize;
            let mut sum_r = 0_u32;
            let mut sum_g = 0_u32;
            let mut sum_b = 0_u32;

            for sy in 0..SAMPLES {
                let py = (f32::from(sy as u8) + 0.5).mul_add(0.125, y_f);
                for sx in 0..SAMPLES {
                    let px = (f32::from(sx as u8) + 0.5).mul_add(0.125, x_f);

                    for poly in polygons.iter().rev() {
                        if point_in_polygon(px, py, &poly.points) {
                            covered_samples += 1;
                            sum_r += u32::from(poly.color[0]);
                            sum_g += u32::from(poly.color[1]);
                            sum_b += u32::from(poly.color[2]);
                            break;
                        }
                    }
                }
            }

            if covered_samples > 0 {
                let cov = covered_samples as u32;
                let r = ((sum_r + (cov / 2)) / cov) as u8;
                let g = ((sum_g + (cov / 2)) / cov) as u8;
                let b = ((sum_b + (cov / 2)) / cov) as u8;
                let a = (((covered_samples * 255) + (TOTAL_SAMPLES / 2)) / TOTAL_SAMPLES) as u8;

                let offset = (y * SIZE + x) * 4;
                rgba[offset..offset + 4].copy_from_slice(&[r, g, b, a]);
            }
        }
    }

    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn get_pixel(rgba: &[u8], x: usize, y: usize) -> [u8; 4] {
        let offset = (y * 32 + x) * 4;
        [
            rgba[offset],
            rgba[offset + 1],
            rgba[offset + 2],
            rgba[offset + 3],
        ]
    }

    #[test]
    fn render_tray_dark_taskbar_svg() {
        let rgba = render_tray_svg_rgba(LOGO_TRAY_DARK_TASKBAR_SVG).expect("render dark tray svg");
        assert_eq!(get_pixel(&rgba, 11, 11), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 21, 11), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 11, 21), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 21, 21), [255, 255, 255, 255]);
        assert_eq!(get_pixel(&rgba, 16, 16), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn render_tray_light_taskbar_svg() {
        let rgba =
            render_tray_svg_rgba(LOGO_TRAY_LIGHT_TASKBAR_SVG).expect("render light tray svg");
        assert_eq!(get_pixel(&rgba, 11, 11), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 21, 11), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 11, 21), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 21, 21), [16, 15, 13, 255]);
        assert_eq!(get_pixel(&rgba, 16, 16), [0, 0, 0, 0]);
        assert_eq!(get_pixel(&rgba, 0, 0), [0, 0, 0, 0]);
    }
}

#[derive(Debug)]
struct WinRtGuard;

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
    }
}
