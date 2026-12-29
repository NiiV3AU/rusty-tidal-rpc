use std::{
    env,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;

use crate::{
    artwork::{ArtworkCache, ArtworkWorker, CacheLookup},
    config::{self, AppConfig, ArtworkProvider, PauseBehavior},
    discord::DiscordPresence,
    media::{MediaSource, TidalMedia, WinRtGuard},
    model::{
        AppEvent, ArtworkRequest, ArtworkResult, ArtworkStatus, DiscordConnectionState,
        MediaSnapshot, PlaybackState, Track, TrackKey, UiNotifier, UiStatusSnapshot, unix_now_ms,
    },
    platform::{branding::DEFAULT_DISCORD_APP_ID, diagnostics},
};

const RESYNC_INTERVAL: Duration = Duration::from_secs(15);
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(15);
const TRANSITION_GRACE_PERIOD: Duration = Duration::from_millis(1_800);
const TIMELINE_JITTER_TOLERANCE_MS: u64 = 1_500;
const ARTWORK_CACHE_SAVE_INTERVAL: Duration = Duration::from_secs(60);

fn stabilize_track_timeline(prev: Option<&Track>, track: &mut Track, now_ms: i64) {
    if track.state != PlaybackState::Playing {
        return;
    }

    if let Some(previous) = prev
        && previous.key() == track.key()
    {
        if previous.state == PlaybackState::Paused {
            let stale_resume_timestamp = track.timeline_updated_unix_ms <= 0
                || (track.position_ms == previous.position_ms
                    && track.timeline_updated_unix_ms <= previous.timeline_updated_unix_ms)
                || (track
                    .effective_position_ms(now_ms)
                    .abs_diff(previous.position_ms)
                    >= TIMELINE_JITTER_TOLERANCE_MS
                    && track.timeline_updated_unix_ms <= previous.timeline_updated_unix_ms);
            if stale_resume_timestamp {
                track.timeline_updated_unix_ms = now_ms;
            }
            return;
        }

        if track.timeline_updated_unix_ms <= 0 {
            let predicted = previous.effective_position_ms(now_ms);
            if predicted.abs_diff(track.position_ms) < TIMELINE_JITTER_TOLERANCE_MS {
                track.position_ms = previous.position_ms;
                track.timeline_updated_unix_ms = previous.timeline_updated_unix_ms;
            } else {
                track.timeline_updated_unix_ms = now_ms;
            }
            return;
        }

        let predicted = previous.effective_position_ms(now_ms);
        let incoming_eff = track.effective_position_ms(now_ms);
        if predicted.abs_diff(incoming_eff) < TIMELINE_JITTER_TOLERANCE_MS {
            track.position_ms = previous.position_ms;
            track.timeline_updated_unix_ms = previous.timeline_updated_unix_ms;
        }
        return;
    }

    if track.timeline_updated_unix_ms <= 0 {
        track.timeline_updated_unix_ms = now_ms;
    }
}

fn log_presence_transition(
    from: DiscordConnectionState,
    to: DiscordConnectionState,
    note: Option<&str>,
) {
    let suffix = note.map_or_else(String::new, |n| format!(" ({n})"));
    diagnostics::log_info(
        "discord",
        &format!("Presence state: {from:?} -> {to:?}{suffix}"),
    );
}

fn write_status_snapshot(snapshot_lock: &RwLock<UiStatusSnapshot>, next: UiStatusSnapshot) -> bool {
    let next_note = next.status_note.clone();
    let mut transition: Option<(DiscordConnectionState, DiscordConnectionState)> = None;
    let changed = snapshot_lock.write().is_ok_and(|mut snap| {
        if *snap == next {
            false
        } else {
            if snap.discord_state != next.discord_state {
                transition = Some((snap.discord_state, next.discord_state));
            }
            *snap = next;
            true
        }
    });
    if let Some((from, to)) = transition {
        log_presence_transition(from, to, next_note.as_deref());
    }
    changed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PauseDelayState {
    NotApplicable,
    Remaining(Duration),
    Expired,
}

fn compute_pause_delay_state(
    paused_since: Option<Instant>,
    track: Option<&Track>,
    config: &AppConfig,
) -> PauseDelayState {
    if !config.presence_enabled {
        return PauseDelayState::NotApplicable;
    }
    let PauseBehavior::ClearAfterDelay(delay_secs) = config.pause_behavior else {
        return PauseDelayState::NotApplicable;
    };
    let Some(track) = track else {
        return PauseDelayState::NotApplicable;
    };
    if track.state != PlaybackState::Paused {
        return PauseDelayState::NotApplicable;
    }
    let Some(since) = paused_since else {
        return PauseDelayState::Remaining(Duration::from_secs(u64::from(delay_secs)));
    };
    let delay = Duration::from_secs(u64::from(delay_secs));
    delay
        .checked_sub(since.elapsed())
        .filter(|remaining| !remaining.is_zero())
        .map_or(PauseDelayState::Expired, PauseDelayState::Remaining)
}

fn compute_artwork_status(
    track: Option<&Track>,
    current_provider: Option<ArtworkProvider>,
    inflight_artwork: Option<&TrackKey>,
    last_artwork_error: Option<&TrackKey>,
    config: &AppConfig,
) -> ArtworkStatus {
    let Some(track) = track else {
        return ArtworkStatus::Idle;
    };
    if !config.presence_enabled {
        return ArtworkStatus::Idle;
    }
    if let Some(provider) = current_provider {
        return ArtworkStatus::Resolved(provider);
    }
    if config.usable_providers().is_empty() {
        return ArtworkStatus::NoProvidersEnabled;
    }
    if inflight_artwork.is_some() {
        return ArtworkStatus::Searching;
    }
    if last_artwork_error.is_some_and(|err_key| *err_key == track.key()) {
        return ArtworkStatus::Error;
    }
    ArtworkStatus::NotFound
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
            Ok(AppEvent::TogglePresence) => {
                config.presence_enabled = !config.presence_enabled;
                if let Err(err) = config::save_config(config) {
                    diagnostics::log_warn("config", &format!("Failed to save config: {err:#}"));
                }
            }
            Ok(AppEvent::ToggleAutostart) => {
                let next = !config::is_autostart_enabled();
                if let Err(err) = config::set_autostart(next) {
                    diagnostics::log_warn(
                        "config",
                        &format!("Failed to update autostart: {err:#}"),
                    );
                }
            }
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
                diagnostics::log_warn(
                    "media",
                    &format!("TIDAL media connection attempt failed: {error:#}"),
                );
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
                diagnostics::log_warn(
                    "artwork",
                    &format!("Artwork worker spawn attempt failed: {error:#}"),
                );
                if !wait_for_retry_or_shutdown(running, event_rx, config, backoff) {
                    return None;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
            }
        }
    }
}

struct CoordinatorState<N: UiNotifier> {
    status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    notifier: N,
    config: AppConfig,
    config_generation: u64,
    media_dirty: Arc<AtomicBool>,
    artwork_cache: ArtworkCache,
    artwork_cache_path: Option<PathBuf>,
    last_cache_flush: Instant,
    artwork_worker: ArtworkWorker,
    discord: DiscordPresence,
    current_track: Option<Track>,
    current_provider: Option<ArtworkProvider>,
    inflight_artwork: Option<TrackKey>,
    last_artwork_error: Option<TrackKey>,
    last_artwork_error_message: String,
    holdover_since: Option<Instant>,
    paused_since: Option<Instant>,
    consecutive_media_errors: u32,
}

impl<N: UiNotifier> CoordinatorState<N> {
    fn pause_delay_state(&self) -> PauseDelayState {
        compute_pause_delay_state(self.paused_since, self.current_track.as_ref(), &self.config)
    }

    fn sync_paused_timer(&mut self) {
        let should_track = self.config.presence_enabled
            && matches!(
                self.config.pause_behavior,
                PauseBehavior::ClearAfterDelay(_)
            )
            && self
                .current_track
                .as_ref()
                .is_some_and(|track| track.state == PlaybackState::Paused);
        if should_track {
            self.paused_since.get_or_insert_with(Instant::now);
        } else {
            self.paused_since = None;
        }
    }

    fn clear_track_state(&mut self) {
        if self.current_track.is_some() {
            diagnostics::log_info("media", "SMTC cleared active track");
        }
        self.discord.clear();
        self.artwork_worker.cancel_inflight();
        self.current_track = None;
        self.current_provider = None;
        self.inflight_artwork = None;
        self.last_artwork_error = None;
        self.holdover_since = None;
        self.paused_since = None;
    }

    fn apply_transient_holdover(&mut self) {
        if self.current_track.is_some() {
            let started = self.holdover_since.get_or_insert_with(Instant::now);
            if started.elapsed() >= TRANSITION_GRACE_PERIOD {
                self.clear_track_state();
            }
        } else {
            self.holdover_since = None;
        }
    }

    fn resolve_artwork(
        &mut self,
        track: &mut Track,
        preserve_on_miss: Option<(Option<String>, Option<String>)>,
    ) {
        let key = track.key();
        match self.artwork_cache.get_cached_with_album(&key, true) {
            CacheLookup::Hit {
                url,
                track_url,
                provider,
            } => {
                track.artwork_url.clone_from(&url);
                if track_url.is_some() {
                    track.listen_url = track_url;
                }
                self.current_provider = provider;
                self.inflight_artwork = None;
                if url.is_some() && self.last_artwork_error.as_ref() == Some(&key) {
                    self.last_artwork_error = None;
                }
            }
            CacheLookup::Miss => {
                let providers = self.config.usable_providers();
                if providers.is_empty() {
                    self.artwork_worker.cancel_inflight();
                    track.artwork_url = None;
                    track.listen_url = None;
                    self.current_provider = None;
                    self.inflight_artwork = None;
                    self.last_artwork_error = None;
                    return;
                }

                if let Some((existing_url, existing_listen_url)) = preserve_on_miss {
                    track.artwork_url = existing_url;
                    track.listen_url = existing_listen_url;
                } else {
                    track.artwork_url = None;
                    track.listen_url = None;
                    self.current_provider = None;
                }

                if self.inflight_artwork.as_ref() != Some(&key) {
                    let sent = self.artwork_worker.request(ArtworkRequest {
                        key: key.clone(),
                        title: track.title.clone(),
                        artist: track.artist.clone(),
                        album: track.album.clone(),
                        generation: self.config_generation,
                        country_code: self.config.custom_country_code.clone(),
                        providers,
                        tidal_credentials: self.config.tidal_credentials(),
                    });
                    if sent {
                        diagnostics::log_info(
                            "artwork",
                            &format!(
                                "Searching artwork for \"{} — {}\"",
                                track.artist, track.title
                            ),
                        );
                        self.inflight_artwork = Some(key);
                    }
                }
            }
        }
    }

    fn refresh_current_track<M: MediaSource>(&mut self, media: &mut M) {
        self.media_dirty.store(false, Ordering::Release);
        match media.current() {
            Ok(MediaSnapshot::Track(mut track)) => {
                self.holdover_since = None;
                self.consecutive_media_errors = 0;
                stabilize_track_timeline(self.current_track.as_ref(), &mut track, unix_now_ms());
                let track_or_state_changed = self
                    .current_track
                    .as_ref()
                    .map(|prev| (prev.key(), prev.state))
                    != Some((track.key(), track.state));
                if track_or_state_changed {
                    diagnostics::log_info(
                        "media",
                        &format!(
                            "SMTC {:?}: {} — {} ({}ms)",
                            track.state, track.artist, track.title, track.duration_ms
                        ),
                    );
                }
                if self.config.presence_enabled {
                    let preserve_existing = self
                        .current_track
                        .as_ref()
                        .filter(|prev| prev.key() == track.key())
                        .map(|prev| (prev.artwork_url.clone(), prev.listen_url.clone()));
                    if preserve_existing.is_none() {
                        self.last_artwork_error = None;
                    }
                    self.resolve_artwork(&mut track, preserve_existing);
                } else {
                    self.discord.clear();
                    self.artwork_worker.cancel_inflight();
                    self.current_provider = None;
                    self.inflight_artwork = None;
                    self.last_artwork_error = None;
                }
                self.current_track = Some(track);
                self.sync_paused_timer();
            }
            Ok(MediaSnapshot::Changing | MediaSnapshot::Idle) => {
                self.consecutive_media_errors = 0;
                self.apply_transient_holdover();
            }
            Err(error) => {
                self.consecutive_media_errors = self.consecutive_media_errors.saturating_add(1);
                diagnostics::log_warn("media", &format!("TIDAL media read failed: {error:#}"));
                if self.consecutive_media_errors >= 3 {
                    self.clear_track_state();
                } else {
                    self.apply_transient_holdover();
                }
            }
        }
    }

    fn publish_and_sync_ui(&mut self) {
        let pause_delay = self.pause_delay_state();
        let artwork_status = compute_artwork_status(
            self.current_track.as_ref(),
            self.current_provider,
            self.inflight_artwork.as_ref(),
            self.last_artwork_error.as_ref(),
            &self.config,
        );

        let (discord_state, status_note) = if !self.config.presence_enabled {
            self.discord.clear();
            (
                DiscordConnectionState::Disabled,
                Some("Presence paused by user".to_owned()),
            )
        } else if let Some(track) = &self.current_track {
            if track.state == PlaybackState::Paused
                && self.config.pause_behavior == PauseBehavior::ClearOnPause
            {
                self.discord.clear();
                (
                    DiscordConnectionState::PausedCleared,
                    Some("Discord activity cleared while paused".to_owned()),
                )
            } else if pause_delay == PauseDelayState::Expired {
                self.discord.clear();
                (
                    DiscordConnectionState::PausedCleared,
                    Some("Discord activity cleared after pause delay".to_owned()),
                )
            } else {
                self.discord.publish(track, &self.config);
                if self.discord.is_connected() {
                    let note = (artwork_status == ArtworkStatus::Error)
                        .then(|| self.last_artwork_error_message.clone());
                    (DiscordConnectionState::Connected, note)
                } else {
                    (
                        DiscordConnectionState::Disconnected,
                        Some("Waiting for the Discord desktop app".to_owned()),
                    )
                }
            }
        } else {
            self.discord.clear();
            (
                DiscordConnectionState::IdleCleared,
                Some("Waiting for TIDAL playback".to_owned()),
            )
        };

        let now_ms = unix_now_ms();
        let (position_ms, duration_ms, timeline_updated_unix_ms) =
            self.current_track.as_ref().map_or((0, 0, 0), |t| {
                let dur = t.duration_ms.max(0);
                if t.timeline_updated_unix_ms > 0 {
                    (t.position_ms.clamp(0, dur), dur, t.timeline_updated_unix_ms)
                } else {
                    let updated = if t.state == PlaybackState::Playing {
                        now_ms
                    } else {
                        0
                    };
                    (t.effective_position_ms(now_ms), dur, updated)
                }
            });
        let next = UiStatusSnapshot {
            track_title: self.current_track.as_ref().map(|t| t.title.clone()),
            artist: self
                .current_track
                .as_ref()
                .map_or_else(String::new, |t| t.artist.clone()),
            album: self
                .current_track
                .as_ref()
                .map_or_else(String::new, |t| t.album.clone()),
            state: self.current_track.as_ref().map(|t| t.state),
            position_ms,
            duration_ms,
            timeline_updated_unix_ms,
            artwork_provider: self.current_provider,
            artwork_status,
            discord_connected: self.discord.is_connected(),
            discord_state,
            status_note,
        };

        if write_status_snapshot(&self.status_snapshot, next) {
            self.notifier.notify_state_changed();
        }
    }

    fn apply_config_update(
        &mut self,
        new_config: AppConfig,
        need_media_refresh: &mut bool,
        need_publish_and_ui: &mut bool,
    ) {
        diagnostics::set_file_logging_enabled(new_config.diagnostic_logging);
        if new_config != self.config {
            diagnostics::log_info(
                "config",
                &format!(
                    "Config updated (presence={}, pause={:?}, links={:?}, status={:?}, country={}, custom_app_id={}, tidal_credentials={}, diag={})",
                    new_config.presence_enabled,
                    new_config.pause_behavior,
                    new_config.track_link_mode(),
                    new_config.status_display,
                    new_config.custom_country_code.as_deref().unwrap_or("auto"),
                    new_config.discord_app_id.is_some(),
                    new_config.has_tidal_credentials(),
                    new_config.diagnostic_logging,
                ),
            );
        }
        let artwork_settings_changed = self.config.custom_country_code
            != new_config.custom_country_code
            || self.config.artwork_providers != new_config.artwork_providers
            || self.config.tidal_credentials() != new_config.tidal_credentials();
        let presence_toggled_on = !self.config.presence_enabled && new_config.presence_enabled;

        self.config = new_config;
        if artwork_settings_changed {
            self.config_generation = self.config_generation.wrapping_add(1);
        }
        self.sync_paused_timer();

        if !self.config.presence_enabled {
            self.discord.clear();
            self.artwork_worker.cancel_inflight();
            self.inflight_artwork = None;
            self.last_artwork_error = None;
            *need_publish_and_ui = true;
            return;
        }

        if artwork_settings_changed {
            self.artwork_cache.clear();
            self.artwork_worker.cancel_inflight();
            self.inflight_artwork = None;
            self.last_artwork_error = None;
            if let Some(mut track) = self.current_track.take() {
                let preserve = if self.config.usable_providers().is_empty() {
                    self.current_provider = None;
                    None
                } else {
                    Some((track.artwork_url.clone(), track.listen_url.clone()))
                };
                self.resolve_artwork(&mut track, preserve);
                self.current_track = Some(track);
            }
            if presence_toggled_on {
                *need_media_refresh = true;
            }
        } else if presence_toggled_on {
            self.last_artwork_error = None;
            *need_media_refresh = true;
        }
        *need_publish_and_ui = true;
    }

    fn handle_artwork_resolved(&mut self, result: ArtworkResult, need_publish_and_ui: &mut bool) {
        if result.generation != self.config_generation {
            return;
        }
        if result.url.is_none() && result.error.is_some() {
            self.artwork_cache.insert_failure(result.key.clone());
        } else {
            self.artwork_cache.insert_cached(
                result.key.clone(),
                result.url.clone(),
                result.track_url.clone(),
                result.provider,
            );
        }
        if self.inflight_artwork.as_ref() == Some(&result.key) {
            self.inflight_artwork = None;
        }
        if result.url.is_none() && result.error.is_some() {
            self.last_artwork_error = Some(result.key.clone());
            self.last_artwork_error_message = result.error.unwrap_or_default();
        } else {
            if let Some(provider) = result.provider
                && result.url.is_some()
            {
                diagnostics::log_info(
                    "artwork",
                    &format!(
                        "Resolved cover for \"{}\" via {} (listen_url={})",
                        result.key.title,
                        provider.short_badge(),
                        result.track_url.is_some()
                    ),
                );
            } else if result.url.is_none() {
                diagnostics::log_info(
                    "artwork",
                    &format!("No artwork match for \"{}\"", result.key.title),
                );
            }
            if self.last_artwork_error.as_ref() == Some(&result.key) {
                self.last_artwork_error = None;
            }
        }

        if let Some(ref mut track) = self.current_track
            && track.key() == result.key
        {
            track.artwork_url = result.url;
            track.listen_url = result.track_url;
            self.current_provider = result.provider;
            *need_publish_and_ui = true;
        }
    }

    fn next_loop_timeout(&self) -> Option<Duration> {
        let mut min_timeout: Option<Duration> = None;
        let mut push = |duration: Duration| {
            min_timeout = Some(match min_timeout {
                Some(existing) => existing.min(duration),
                None => duration,
            });
        };

        if let Some(since) = self.holdover_since {
            push(
                TRANSITION_GRACE_PERIOD
                    .saturating_sub(since.elapsed())
                    .clamp(Duration::from_millis(50), Duration::from_millis(250)),
            );
        }

        if let Some(delay) = self.discord.deferred_publish_delay() {
            push(delay.max(Duration::from_millis(20)));
        }

        if let PauseDelayState::Remaining(remaining) = self.pause_delay_state() {
            push(remaining.max(Duration::from_millis(50)));
        }

        if self.config.presence_enabled && self.current_track.is_some() {
            let pause_suppressed = matches!(self.pause_delay_state(), PauseDelayState::Expired)
                || (self
                    .current_track
                    .as_ref()
                    .is_some_and(|t| t.state == PlaybackState::Paused)
                    && self.config.pause_behavior == PauseBehavior::ClearOnPause);
            if !pause_suppressed {
                if self.discord.is_connected() {
                    push(RESYNC_INTERVAL);
                } else {
                    push(
                        self.discord
                            .reconnect_delay()
                            .max(Duration::from_millis(50)),
                    );
                }
            }
        }

        if self.artwork_cache.is_dirty() && self.artwork_cache_path.is_some() {
            let remaining_save = ARTWORK_CACHE_SAVE_INTERVAL
                .saturating_sub(self.last_cache_flush.elapsed())
                .max(Duration::from_secs(1));
            push(remaining_save);
        }

        min_timeout
    }

    fn flush_artwork_cache(&mut self, force: bool) {
        if !self.artwork_cache.is_dirty() {
            return;
        }
        if !force && self.last_cache_flush.elapsed() < ARTWORK_CACHE_SAVE_INTERVAL {
            return;
        }
        let Some(ref path) = self.artwork_cache_path else {
            return;
        };
        if let Err(err) = self.artwork_cache.save_to_path(path) {
            diagnostics::log_warn("artwork", &format!("Failed to save artwork cache: {err:#}"));
        }
        self.last_cache_flush = Instant::now();
    }
}

fn load_disk_cache(cache: &mut ArtworkCache, cache_path: Option<&Path>) {
    let Some(path) = cache_path else {
        return;
    };
    if let Err(err) = cache.load_from_path(path) {
        diagnostics::log_warn("artwork", &format!("Failed to load artwork cache: {err:#}"));
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "worker thread entrypoint takes ownership of its channels and shared state"
)]
pub(crate) fn run_rpc<N: UiNotifier>(
    running: Arc<AtomicBool>,
    status_snapshot: Arc<RwLock<UiStatusSnapshot>>,
    notifier: N,
    event_rx: Receiver<AppEvent>,
    event_tx: Sender<AppEvent>,
    initial_config: AppConfig,
) -> Result<()> {
    use anyhow::Context;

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
        return Ok(());
    };

    let Some(artwork_worker) =
        spawn_artwork_with_retry(&running, &event_rx, &event_tx, &mut config)
    else {
        return Ok(());
    };

    let default_app_id = env::var("TIDAL_RPC_DISCORD_APP_ID")
        .ok()
        .map(|val| val.trim().to_owned())
        .filter(|val| !val.is_empty())
        .unwrap_or_else(|| DEFAULT_DISCORD_APP_ID.to_owned());

    let mut artwork_cache = ArtworkCache::new();
    let artwork_cache_path = ArtworkCache::default_cache_path();
    load_disk_cache(&mut artwork_cache, artwork_cache_path.as_deref());

    let mut state = CoordinatorState {
        status_snapshot,
        notifier,
        config,
        config_generation: 0,
        media_dirty,
        artwork_cache,
        artwork_cache_path,
        last_cache_flush: Instant::now(),
        artwork_worker,
        discord: DiscordPresence::new(default_app_id),
        current_track: None,
        current_provider: None,
        inflight_artwork: None,
        last_artwork_error: None,
        last_artwork_error_message: String::new(),
        holdover_since: None,
        paused_since: None,
        consecutive_media_errors: 0,
    };

    state.refresh_current_track(&mut media);
    state.publish_and_sync_ui();

    run_event_loop(&mut state, media, &running, &event_rx, &event_tx);

    state.discord.clear();
    state.flush_artwork_cache(true);
    Ok(())
}

fn run_event_loop<N: UiNotifier>(
    state: &mut CoordinatorState<N>,
    mut media: TidalMedia,
    running: &AtomicBool,
    event_rx: &Receiver<AppEvent>,
    event_tx: &Sender<AppEvent>,
) {
    while running.load(Ordering::Relaxed) {
        let timeout = state.next_loop_timeout();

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

        let timed_out = events.is_empty();
        let mut need_media_refresh = timed_out
            && (state.holdover_since.is_some()
                || (state.config.presence_enabled && state.current_track.is_some()));
        let mut need_publish_and_ui = timed_out;

        for evt in events {
            match evt {
                AppEvent::Shutdown => return,
                AppEvent::ConfigUpdated(new_config) => {
                    state.apply_config_update(
                        new_config,
                        &mut need_media_refresh,
                        &mut need_publish_and_ui,
                    );
                }
                AppEvent::TogglePresence => {
                    let mut next = state.config.clone();
                    next.presence_enabled = !next.presence_enabled;
                    if let Err(err) = config::save_config(&next) {
                        diagnostics::log_warn("config", &format!("Failed to save config: {err:#}"));
                    }
                    state.apply_config_update(
                        next,
                        &mut need_media_refresh,
                        &mut need_publish_and_ui,
                    );
                    state.notifier.notify_state_changed();
                }
                AppEvent::ToggleAutostart => {
                    let next = !config::is_autostart_enabled();
                    if let Err(err) = config::set_autostart(next) {
                        diagnostics::log_warn(
                            "config",
                            &format!("Failed to update autostart: {err:#}"),
                        );
                    }
                    state.notifier.notify_state_changed();
                }
                AppEvent::MediaChanged => {
                    need_media_refresh = true;
                }
                AppEvent::ArtworkResolved(result) => {
                    state.handle_artwork_resolved(result, &mut need_publish_and_ui);
                }
            }
        }

        if need_media_refresh {
            state.refresh_current_track(&mut media);
            if state.consecutive_media_errors >= 3 {
                diagnostics::log_warn(
                    "media",
                    "Reconnecting SMTC manager after consecutive errors",
                );
                drop(media);
                let Some(reconnected) = connect_media_with_retry(
                    running,
                    event_rx,
                    event_tx,
                    &state.media_dirty,
                    &mut state.config,
                ) else {
                    return;
                };
                media = reconnected;
                state.consecutive_media_errors = 0;
                state.refresh_current_track(&mut media);
            }
            need_publish_and_ui = true;
        }

        if need_publish_and_ui {
            state.publish_and_sync_ui();
        }

        state.flush_artwork_cache(false);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;
    use crate::{
        artwork::providers::ArtworkLookupOutcome,
        config::{ProviderRule, Secret},
    };

    fn sample_track(state: PlaybackState) -> Track {
        Track {
            title: "Track".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state,
            position_ms: 1_000,
            duration_ms: 180_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
            listen_url: None,
        }
    }

    struct NoopNotifier;

    impl UiNotifier for NoopNotifier {
        fn notify_state_changed(&self) {}
    }

    struct Harness {
        state: CoordinatorState<NoopNotifier>,
        lookups: Receiver<ArtworkRequest>,
    }

    fn harness() -> Harness {
        let (lookup_tx, lookups) = channel();
        let artwork_worker = ArtworkWorker::spawn_with_lookup(
            Arc::new(AtomicBool::new(true)),
            move |_track, request, _is_cancelled, _cancel| {
                let _ = lookup_tx.send(request.clone());
                ArtworkLookupOutcome::default()
            },
            |_result| {},
        )
        .expect("artwork worker should spawn");
        let state = CoordinatorState {
            status_snapshot: Arc::new(RwLock::new(UiStatusSnapshot::default())),
            notifier: NoopNotifier,
            config: AppConfig::default(),
            config_generation: 0,
            media_dirty: Arc::new(AtomicBool::new(false)),
            artwork_cache: ArtworkCache::new(),
            artwork_cache_path: None,
            last_cache_flush: Instant::now(),
            artwork_worker,
            discord: DiscordPresence::new(DEFAULT_DISCORD_APP_ID.to_owned()),
            current_track: None,
            current_provider: None,
            inflight_artwork: None,
            last_artwork_error: None,
            last_artwork_error_message: String::new(),
            holdover_since: None,
            paused_since: None,
            consecutive_media_errors: 0,
        };
        Harness { state, lookups }
    }

    impl Harness {
        fn start_lookup(&mut self) -> ArtworkRequest {
            let mut track = sample_track(PlaybackState::Playing);
            self.state.resolve_artwork(&mut track, None);
            self.state.current_track = Some(track);
            self.next_lookup()
        }

        fn next_lookup(&self) -> ArtworkRequest {
            self.lookups
                .recv_timeout(Duration::from_secs(2))
                .expect("a lookup should start")
        }

        fn update_config(&mut self, config: AppConfig) {
            self.state
                .apply_config_update(config, &mut false, &mut false);
        }

        fn deliver_cover(&mut self, request: &ArtworkRequest, url: &str) {
            self.state.handle_artwork_resolved(
                ArtworkResult {
                    key: request.key.clone(),
                    url: Some(url.to_owned()),
                    track_url: None,
                    provider: Some(ArtworkProvider::Tidal),
                    generation: request.generation,
                    error: None,
                },
                &mut false,
            );
        }

        fn artwork_url(&self) -> Option<&str> {
            self.state
                .current_track
                .as_ref()
                .and_then(|track| track.artwork_url.as_deref())
        }
    }

    #[test]
    fn unrelated_config_change_keeps_inflight_artwork_result() {
        let mut harness = harness();
        let request = harness.start_lookup();

        let mut config = harness.state.config.clone();
        config.show_timestamps = !config.show_timestamps;
        harness.update_config(config);
        harness.deliver_cover(&request, "https://example.com/cover.jpg");

        assert_eq!(harness.artwork_url(), Some("https://example.com/cover.jpg"));
        assert_eq!(harness.state.inflight_artwork, None);
    }

    #[test]
    fn new_tidal_credentials_restart_the_lookup() {
        let mut harness = harness();
        let first = harness.start_lookup();
        assert!(!first.providers.contains(&ArtworkProvider::Tidal));

        let config = AppConfig {
            tidal_client_id: Some("client-id-1234".to_owned()),
            tidal_client_secret: Some(Secret::new("top-secret-value")),
            ..harness.state.config.clone()
        };
        harness.update_config(config.clone());

        let second = harness.next_lookup();
        assert_eq!(second.providers.first(), Some(&ArtworkProvider::Tidal));
        assert_eq!(second.tidal_credentials, config.tidal_credentials());
    }

    #[test]
    fn failed_lookup_shows_the_reason() {
        let mut harness = harness();
        let request = harness.start_lookup();
        harness.state.handle_artwork_resolved(
            ArtworkResult {
                key: request.key.clone(),
                url: None,
                track_url: None,
                provider: None,
                generation: request.generation,
                error: Some("TIDAL lookup failed".to_owned()),
            },
            &mut false,
        );
        assert_eq!(harness.state.last_artwork_error, Some(request.key));
        assert_eq!(
            harness.state.last_artwork_error_message,
            "TIDAL lookup failed"
        );
    }

    #[test]
    fn country_change_discards_old_result_and_accepts_new_one() {
        let mut harness = harness();
        let stale = harness.start_lookup();

        let config = AppConfig {
            custom_country_code: Some("FR".to_owned()),
            ..harness.state.config.clone()
        };
        harness.update_config(config);
        let fresh = harness.next_lookup();

        harness.deliver_cover(&stale, "https://example.com/stale.jpg");
        assert_eq!(harness.artwork_url(), None);
        assert!(harness.state.inflight_artwork.is_some());

        harness.deliver_cover(&fresh, "https://example.com/fresh.jpg");
        assert_eq!(harness.artwork_url(), Some("https://example.com/fresh.jpg"));
        assert_eq!(harness.state.inflight_artwork, None);
    }

    #[test]
    fn pause_delay_state_tracks_remaining_and_expiry() {
        let track = sample_track(PlaybackState::Paused);
        let cfg = AppConfig {
            pause_behavior: PauseBehavior::ClearAfterDelay(30),
            ..AppConfig::default()
        };

        let active = compute_pause_delay_state(Some(Instant::now()), Some(&track), &cfg);
        assert!(matches!(active, PauseDelayState::Remaining(_)));

        let expired = compute_pause_delay_state(
            Instant::now().checked_sub(Duration::from_secs(31)),
            Some(&track),
            &cfg,
        );
        assert_eq!(expired, PauseDelayState::Expired);
    }

    #[test]
    fn pause_delay_not_applicable_when_playing_or_disabled() {
        let playing = sample_track(PlaybackState::Playing);
        let cfg = AppConfig {
            pause_behavior: PauseBehavior::ClearAfterDelay(30),
            ..AppConfig::default()
        };
        assert_eq!(
            compute_pause_delay_state(Some(Instant::now()), Some(&playing), &cfg),
            PauseDelayState::NotApplicable
        );

        let paused = sample_track(PlaybackState::Paused);
        let disabled_cfg = AppConfig {
            presence_enabled: false,
            ..cfg
        };
        assert_eq!(
            compute_pause_delay_state(Some(Instant::now()), Some(&paused), &disabled_cfg),
            PauseDelayState::NotApplicable
        );
    }

    #[test]
    fn compute_artwork_status_distinguishes_all_states() {
        let track = sample_track(PlaybackState::Playing);
        let key = track.key();
        let cfg = AppConfig::default();

        assert_eq!(
            compute_artwork_status(None, None, None, None, &cfg),
            ArtworkStatus::Idle
        );
        assert_eq!(
            compute_artwork_status(Some(&track), Some(ArtworkProvider::Tidal), None, None, &cfg),
            ArtworkStatus::Resolved(ArtworkProvider::Tidal)
        );
        assert_eq!(
            compute_artwork_status(Some(&track), None, Some(&key), None, &cfg),
            ArtworkStatus::Searching
        );
        assert_eq!(
            compute_artwork_status(Some(&track), None, None, Some(&key), &cfg),
            ArtworkStatus::Error
        );
        assert_eq!(
            compute_artwork_status(Some(&track), None, None, None, &cfg),
            ArtworkStatus::NotFound
        );

        let no_providers = AppConfig {
            artwork_providers: [
                ProviderRule {
                    provider: ArtworkProvider::Tidal,
                    enabled: false,
                },
                ProviderRule {
                    provider: ArtworkProvider::Deezer,
                    enabled: false,
                },
                ProviderRule {
                    provider: ArtworkProvider::Itunes,
                    enabled: false,
                },
            ],
            ..cfg
        };
        assert_eq!(
            compute_artwork_status(Some(&track), None, None, None, &no_providers),
            ArtworkStatus::NoProvidersEnabled
        );
    }

    #[test]
    fn stabilize_track_timeline_prevents_stale_resume_jump_and_jitter() {
        let mut paused = sample_track(PlaybackState::Paused);
        paused.position_ms = 30_000;
        paused.timeline_updated_unix_ms = 1_000_000;

        // Resuming after a 5-minute pause while SMTC still carries the old LastUpdatedTime
        // must re-anchor to `now_ms` instead of leaping +5 minutes ahead.
        let now_resume = 1_300_000;
        let mut resumed = paused.clone();
        resumed.state = PlaybackState::Playing;
        stabilize_track_timeline(Some(&paused), &mut resumed, now_resume);
        assert_eq!(resumed.position_ms, 30_000);
        assert_eq!(resumed.timeline_updated_unix_ms, now_resume);
        assert_eq!(resumed.effective_position_ms(now_resume + 2_000), 32_000);

        // Minor SMTC clock jitter (< 1500ms) during steady playback keeps monotonic clock intact.
        let mut jittered = resumed.clone();
        jittered.position_ms = 32_300;
        jittered.timeline_updated_unix_ms = now_resume + 2_000;
        stabilize_track_timeline(Some(&resumed), &mut jittered, now_resume + 2_000);
        assert_eq!(jittered.position_ms, 30_000);
        assert_eq!(jittered.timeline_updated_unix_ms, now_resume);

        // Genuine user seek (>= 1500ms) adopts the new SMTC position immediately.
        let mut seeked = resumed.clone();
        seeked.position_ms = 120_000;
        seeked.timeline_updated_unix_ms = now_resume + 3_000;
        stabilize_track_timeline(Some(&resumed), &mut seeked, now_resume + 3_000);
        assert_eq!(seeked.position_ms, 120_000);
        assert_eq!(seeked.timeline_updated_unix_ms, now_resume + 3_000);
    }

    #[test]
    fn stabilize_track_timeline_initializes_missing_playing_clock() {
        let mut track = sample_track(PlaybackState::Playing);
        track.position_ms = 12_000;
        track.timeline_updated_unix_ms = 0;

        stabilize_track_timeline(None, &mut track, 2_000_000);
        assert_eq!(track.timeline_updated_unix_ms, 2_000_000);
        assert_eq!(track.effective_position_ms(2_005_000), 17_000);
    }
}
