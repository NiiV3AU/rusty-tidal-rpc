pub(crate) mod ipc;
pub(crate) mod snapshot;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ipc::{
    Activity, ActivityType, Assets, Button, DiscordIpcClient, StatusDisplayType, Timestamps,
};
pub(crate) use snapshot::PresenceSnapshot;

use crate::{
    config::{AppConfig, PauseBehavior, StatusDisplayMode},
    model::{
        PlaybackState, Track, TrackKey, is_valid_artwork_url, is_valid_field_url,
        is_valid_track_url,
    },
    platform::{
        branding::{DEFAULT_DISCORD_APP_ID, UPSTREAM_DISCORD_APP_ID},
        diagnostics,
    },
};

const RESYNC_INTERVAL: Duration = Duration::from_secs(15);
const INITIAL_RECONNECT_DELAY: Duration = Duration::from_secs(2);
const MAX_RECONNECT_DELAY: Duration = Duration::from_secs(15);
const MIN_PUBLISH_INTERVAL: Duration = Duration::from_millis(1_500);
const SEEK_DRIFT_THRESHOLD_MS: u64 = 2_000;
const MAX_FIELD_URL_LEN: usize = 256;
const MAX_BUTTON_URL_LEN: usize = 512;

/// Spaces out connection attempts while Discord is not reachable.
#[derive(Debug)]
struct ReconnectBackoff {
    next_attempt: Option<Instant>,
    delay: Duration,
}

impl ReconnectBackoff {
    const fn new() -> Self {
        Self {
            next_attempt: None,
            delay: INITIAL_RECONNECT_DELAY,
        }
    }

    fn remaining(&self, now: Instant) -> Duration {
        self.next_attempt
            .map_or(Duration::ZERO, |next| next.saturating_duration_since(now))
    }

    fn record_failure(&mut self, now: Instant) {
        self.next_attempt = Some(now + self.delay);
        self.delay = (self.delay * 2).min(MAX_RECONNECT_DELAY);
    }
}

pub(crate) struct DiscordPresence {
    client: DiscordIpcClient,
    reconnect: ReconnectBackoff,
    default_app_id: String,
    active_app_id: String,
    connected: bool,
    last_snapshot: Option<PresenceSnapshot>,
    last_update: Option<Instant>,
    last_start_unix_ms: Option<i64>,
    last_ipc_publish: Option<Instant>,
    last_published_track_key: Option<TrackKey>,
    deferred_publish_deadline: Option<Instant>,
    last_connect_error_logged: Option<String>,
    last_rejection_logged: Option<String>,
}

impl DiscordPresence {
    pub(crate) fn new(app_id: String) -> Self {
        Self {
            client: DiscordIpcClient::new(&app_id),
            reconnect: ReconnectBackoff::new(),
            default_app_id: app_id.clone(),
            active_app_id: app_id,
            connected: false,
            last_snapshot: None,
            last_update: None,
            last_start_unix_ms: None,
            last_ipc_publish: None,
            last_published_track_key: None,
            deferred_publish_deadline: None,
            last_connect_error_logged: None,
            last_rejection_logged: None,
        }
    }

    pub(crate) const fn is_connected(&self) -> bool {
        self.connected
    }

    #[cfg(test)]
    pub(crate) fn active_app_id(&self) -> &str {
        &self.active_app_id
    }

    #[cfg(test)]
    pub(crate) const fn has_pending_deferred_publish(&self) -> bool {
        self.deferred_publish_deadline.is_some()
    }

    pub(crate) fn deferred_publish_delay(&self) -> Option<Duration> {
        self.deferred_publish_delay_at(Instant::now())
    }

    /// Time until the next connection attempt is allowed.
    pub(crate) fn reconnect_delay(&self) -> Duration {
        self.reconnect.remaining(Instant::now())
    }

    fn deferred_publish_delay_at(&self, now: Instant) -> Option<Duration> {
        self.deferred_publish_deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    pub(crate) fn should_update(
        &self,
        snapshot: &PresenceSnapshot,
        now: Instant,
        current_start_unix_ms: Option<i64>,
    ) -> bool {
        if !self.connected {
            return true;
        }
        let state_or_track_changed = self.last_snapshot.as_ref() != Some(snapshot);
        let seek_drifted = match (self.last_start_unix_ms, current_start_unix_ms) {
            (Some(prev), Some(curr)) => prev.abs_diff(curr) > SEEK_DRIFT_THRESHOLD_MS,
            _ => false,
        };
        let needs_resync = snapshot.state == PlaybackState::Playing
            && self
                .last_update
                .is_none_or(|last| now.saturating_duration_since(last) >= RESYNC_INTERVAL);

        state_or_track_changed || seek_drifted || needs_resync
    }

    #[cfg(test)]
    pub(crate) fn set_last_snapshot_for_test(
        &mut self,
        snapshot: PresenceSnapshot,
        update_time: Instant,
        start_unix_ms: Option<i64>,
    ) {
        let track_key = TrackKey {
            title: snapshot.metadata.title.clone(),
            artist: snapshot.metadata.artist.clone(),
            album: snapshot.metadata.album.clone(),
        };
        self.connected = true;
        self.last_snapshot = Some(snapshot);
        self.last_update = Some(update_time);
        self.last_start_unix_ms = start_unix_ms;
        self.last_ipc_publish = Some(update_time);
        self.last_published_track_key = Some(track_key);
        self.deferred_publish_deadline = None;
    }

    /// Publishes or refreshes Discord Rich Presence for the given track and configuration.
    ///
    /// Note on pause behaviors:
    /// - [`PauseBehavior::ClearOnPause`] clears presence immediately here.
    /// - [`PauseBehavior::ShowPausedTimestamp`] and [`PauseBehavior::ClearAfterDelay`]
    ///   keep rendering the paused state; for `ClearAfterDelay`, the coordinator tracks
    ///   elapsed pause duration and calls [`Self::clear`] once the delay expires.
    pub(crate) fn publish(&mut self, track: &Track, config: &AppConfig) {
        self.publish_at(track, config, Instant::now(), unix_ms(SystemTime::now()));
    }

    fn publish_at(&mut self, track: &Track, config: &AppConfig, now_instant: Instant, now_ms: i64) {
        if !config.presence_enabled
            || (track.state == PlaybackState::Paused
                && config.pause_behavior == PauseBehavior::ClearOnPause)
        {
            self.clear();
            return;
        }

        self.sync_app_id(config);

        let snapshot = PresenceSnapshot::from_track(track, now_ms, config);
        let position_ms = track.effective_position_ms(now_ms);
        let current_start_unix_ms = (config.show_timestamps
            && track.state == PlaybackState::Playing
            && track.duration_ms > 0
            && track.timeline_updated_unix_ms > 0)
            .then_some(now_ms - position_ms);

        self.probe_connection(now_instant);
        if !self.should_update(&snapshot, now_instant, current_start_unix_ms) {
            self.deferred_publish_deadline = None;
            return;
        }

        let track_key = track.key();
        if let Some(deadline) = self.track_switch_cooldown_deadline(&track_key, now_instant) {
            self.deferred_publish_deadline = Some(deadline);
            return;
        }

        if !self.ensure_connected(now_instant) {
            self.deferred_publish_deadline = None;
            return;
        }

        let activity = build_activity(track, config, now_ms, position_ms, current_start_unix_ms);

        if let Err(error) = self.client.set_activity(&activity) {
            diagnostics::log_warn("discord", &format!("Discord update failed: {error:#}"));
            self.drop_connection();
            self.reconnect.record_failure(now_instant);
            return;
        }
        self.reconnect = ReconnectBackoff::new();
        self.log_rejection();

        self.last_snapshot = Some(snapshot);
        self.last_update = Some(now_instant);
        self.last_start_unix_ms = current_start_unix_ms;
        self.last_ipc_publish = Some(now_instant);
        self.last_published_track_key = Some(track_key);
        self.deferred_publish_deadline = None;
    }

    pub(crate) fn clear(&mut self) {
        let had_active = self.last_snapshot.is_some();
        if self.connected && had_active && self.client.clear_activity().is_err() {
            self.connected = false;
            self.client.close();
        }
        self.reset_state();
        if had_active {
            diagnostics::log_info("discord", "Cleared Discord activity");
        }
    }

    /// Notices a closed pipe while nothing is published, for example during a long pause.
    fn probe_connection(&mut self, now: Instant) {
        let quiet_for_long = self
            .last_update
            .is_some_and(|last| now.saturating_duration_since(last) >= RESYNC_INTERVAL);
        if !self.connected || !quiet_for_long {
            return;
        }
        match self.client.poll() {
            Ok(()) => self.log_rejection(),
            Err(error) => {
                diagnostics::log_warn("discord", &format!("Discord connection lost: {error:#}"));
                self.drop_connection();
            }
        }
    }

    fn drop_connection(&mut self) {
        self.connected = false;
        self.reset_state();
        self.last_ipc_publish = None;
        self.client.close();
    }

    fn log_rejection(&mut self) {
        if let Some(message) = self.client.take_rejection()
            && self.last_rejection_logged.as_ref() != Some(&message)
        {
            diagnostics::log_warn(
                "discord",
                &format!("Discord rejected the activity: {message}"),
            );
            self.last_rejection_logged = Some(message);
        }
    }

    fn sync_app_id(&mut self, config: &AppConfig) {
        let effective_app_id = config
            .discord_app_id
            .as_deref()
            .unwrap_or(&self.default_app_id)
            .to_owned();
        if effective_app_id == self.active_app_id {
            return;
        }

        if self.connected {
            let _ = self.client.clear_activity();
        }
        self.client.close();

        self.connected = false;
        self.reset_state();
        self.last_ipc_publish = None;
        self.last_connect_error_logged = None;
        self.last_rejection_logged = None;
        self.reconnect = ReconnectBackoff::new();
        self.client = DiscordIpcClient::new(&effective_app_id);
        self.active_app_id = effective_app_id;
    }

    fn reset_state(&mut self) {
        self.last_snapshot = None;
        self.last_update = None;
        self.last_start_unix_ms = None;
        self.last_published_track_key = None;
        self.deferred_publish_deadline = None;
    }

    fn track_switch_cooldown_deadline(
        &self,
        track_key: &TrackKey,
        now: Instant,
    ) -> Option<Instant> {
        if !self.connected {
            return None;
        }
        let last_key = self.last_published_track_key.as_ref()?;
        if last_key == track_key {
            return None;
        }
        let last_publish = self.last_ipc_publish?;
        let deadline = last_publish + MIN_PUBLISH_INTERVAL;
        (now < deadline).then_some(deadline)
    }

    fn ensure_connected(&mut self, now: Instant) -> bool {
        if self.connected {
            return true;
        }
        if !self.reconnect.remaining(now).is_zero() {
            return false;
        }
        let started = Instant::now();
        match self.client.connect() {
            Ok(()) => {
                self.connected = true;
                self.last_connect_error_logged = None;
                let app_kind = if self.active_app_id == self.default_app_id {
                    "default app ID"
                } else {
                    "custom app ID"
                };
                diagnostics::log_info("discord", &format!("Connected to Discord IPC ({app_kind})"));
                true
            }
            Err(err) => {
                let msg = format!("{err:#}");
                if self.last_connect_error_logged.as_deref() != Some(msg.as_str()) {
                    diagnostics::log_warn("discord", &format!("Discord IPC connect failed: {msg}"));
                    self.last_connect_error_logged = Some(msg);
                }
                self.reconnect.record_failure(now + started.elapsed());
                false
            }
        }
    }
}

impl Drop for DiscordPresence {
    fn drop(&mut self) {
        self.clear();
    }
}

fn resolve_url_with_limit(
    track: &Track,
    validator: fn(&str) -> bool,
    max_len: usize,
) -> Option<String> {
    track
        .listen_url
        .as_deref()
        .filter(|url| validator(url))
        .map(str::to_owned)
        .or_else(|| build_tidal_search_url_with_limit(&track.title, &track.artist, max_len))
}

pub(crate) fn resolve_listen_url(track: &Track) -> Option<String> {
    resolve_url_with_limit(track, is_valid_track_url, MAX_BUTTON_URL_LEN)
}

pub(crate) fn resolve_metadata_link_url(track: &Track) -> Option<String> {
    resolve_url_with_limit(track, is_valid_field_url, MAX_FIELD_URL_LEN)
}

fn uses_custom_assets(config: &AppConfig) -> bool {
    config
        .discord_app_id
        .as_deref()
        .is_some_and(|id| ![DEFAULT_DISCORD_APP_ID, UPSTREAM_DISCORD_APP_ID].contains(&id))
}

fn build_timestamps(
    track: &Track,
    config: &AppConfig,
    now_ms: i64,
    position_ms: i64,
    current_start_unix_ms: Option<i64>,
) -> Option<Timestamps> {
    if !config.show_timestamps {
        return None;
    }
    let start = if let Some(start) = current_start_unix_ms {
        start
    } else if track.state == PlaybackState::Playing && track.duration_ms > 0 {
        now_ms - position_ms
    } else {
        return None;
    };
    Some(
        Timestamps::new()
            .start(start)
            .end(start + track.duration_ms),
    )
}

fn build_assets<'a>(
    track: &'a Track,
    config: &AppConfig,
    metadata_url: Option<String>,
) -> Option<Assets<'a>> {
    let artwork_url = track
        .artwork_url
        .as_deref()
        .filter(|url| is_valid_artwork_url(url));
    let custom_assets = uses_custom_assets(config);

    if artwork_url.is_none() && !custom_assets {
        return None;
    }

    let hover_label = if !track.album.trim().is_empty() {
        track.album.as_str()
    } else if !track.title.trim().is_empty() {
        track.title.as_str()
    } else {
        "TIDAL"
    };

    let large_image = artwork_url.unwrap_or("tidal");
    let mut assets = Assets::new()
        .large_image(large_image)
        .large_text(truncate(hover_label, 128));

    if let Some(url) = metadata_url {
        assets = assets.large_url(url);
    }

    if custom_assets {
        let (small_key, small_label) = match track.state {
            PlaybackState::Playing => ("play", "Playing"),
            PlaybackState::Paused => ("pause", "Paused"),
        };
        assets = assets.small_image(small_key).small_text(small_label);
    }

    Some(assets)
}

fn build_activity<'a>(
    track: &'a Track,
    config: &AppConfig,
    now_ms: i64,
    position_ms: i64,
    current_start_unix_ms: Option<i64>,
) -> Activity<'a> {
    let progress = format_duration(position_ms);
    let duration = format_duration(track.duration_ms);
    let state = match track.state {
        PlaybackState::Playing => format!("{} • Playing", track.artist),
        PlaybackState::Paused => {
            format!("{} • Paused at {progress} / {duration}", track.artist)
        }
    };

    let status_type = match config.status_display {
        StatusDisplayMode::TrackTitle => StatusDisplayType::Details,
        StatusDisplayMode::ArtistName => StatusDisplayType::State,
        StatusDisplayMode::AppName => StatusDisplayType::Name,
    };

    let metadata_url = config
        .link_track_metadata
        .then(|| resolve_metadata_link_url(track))
        .flatten();

    let mut activity = Activity::new()
        .activity_type(ActivityType::Listening)
        .status_display_type(status_type)
        .details(truncate(&track.title, 128))
        .state(truncate(&state, 128));

    if let Some(url) = metadata_url.as_ref() {
        activity = activity.details_url(url.clone());
    }

    if config.show_listen_button
        && let Some(tidal_url) = resolve_listen_url(track)
    {
        activity = activity.buttons(vec![Button::new("Listen on TIDAL", tidal_url)]);
    }

    if let Some(timestamps) =
        build_timestamps(track, config, now_ms, position_ms, current_start_unix_ms)
    {
        activity = activity.timestamps(timestamps);
    }

    if let Some(assets) = build_assets(track, config, metadata_url) {
        activity = activity.assets(assets);
    }

    activity
}

fn unix_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn format_duration(milliseconds: i64) -> String {
    let seconds = milliseconds.max(0) / 1_000;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Limits text to Discord's field length, which counts UTF-16 code units, and pads very short text.
fn truncate(value: &str, max_utf16_units: usize) -> String {
    let mut units = 0;
    let truncated: String = value
        .chars()
        .take_while(|ch| {
            units += ch.len_utf16();
            units <= max_utf16_units
        })
        .collect();
    match truncated.chars().count() {
        0 => "  ".to_owned(),
        1 => format!("{truncated} "),
        _ => truncated,
    }
}

const fn is_unreserved_uri_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~')
}

fn push_percent_encoded_bytes(output: &mut String, bytes: &[u8]) {
    use std::fmt::Write;
    for &byte in bytes {
        if is_unreserved_uri_byte(byte) {
            output.push(byte as char);
        } else {
            let _ = write!(output, "%{byte:02X}");
        }
    }
}

fn build_tidal_search_url_with_limit(title: &str, artist: &str, max_len: usize) -> Option<String> {
    const PREFIX: &str = "https://tidal.com/search?q=";
    if max_len <= PREFIX.len() {
        return None;
    }
    let raw = format!("{title} {artist}");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut url = String::with_capacity(max_len.min(PREFIX.len() + trimmed.len() * 3));
    url.push_str(PREFIX);
    let mut utf8_buf = [0u8; 4];
    for ch in trimmed.chars() {
        let bytes = ch.encode_utf8(&mut utf8_buf).as_bytes();
        let encoded_len: usize = bytes
            .iter()
            .map(|&byte| if is_unreserved_uri_byte(byte) { 1 } else { 3 })
            .sum();
        if url.len() + encoded_len > max_len {
            break;
        }
        push_percent_encoded_bytes(&mut url, bytes);
    }

    (url.len() > PREFIX.len() && url.len() <= max_len).then_some(url)
}

#[cfg(test)]
fn build_tidal_search_url(title: &str, artist: &str) -> Option<String> {
    build_tidal_search_url_with_limit(title, artist, MAX_BUTTON_URL_LEN)
}

#[cfg(test)]
fn percent_encode(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    push_percent_encoded_bytes(&mut output, value.as_bytes());
    output
}

#[cfg(test)]
mod tests {
    use std::thread::{self, JoinHandle};

    use super::{
        ipc::test_server::{PipeServer, unique_pipe_prefix},
        *,
    };

    fn sample_track(title: &str, artist: &str) -> Track {
        Track {
            title: title.into(),
            artist: artist.into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
            listen_url: None,
        }
    }

    #[test]
    fn formats_progress() {
        assert_eq!(format_duration(183_900), "3:03");
    }

    #[test]
    fn encodes_utf8_search_text() {
        assert_eq!(
            percent_encode("Beyoncé & Jay-Z"),
            "Beyonc%C3%A9%20%26%20Jay-Z"
        );
    }

    #[test]
    fn tracks_with_pipe_do_not_trigger_spurious_updates() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let track = Track {
            title: "Intro | Live | Deluxe Edition".into(),
            artist: "Band | Side Project".into(),
            album: "Tour 2024 | Special".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: Some("https://example.com/art.jpg".into()),
            listen_url: None,
        };
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        let start0 = Some(1_000_000 - track.effective_position_ms(1_000_000));
        assert!(presence.should_update(&snap0, t0, start0));

        presence.set_last_snapshot_for_test(snap0, t0, start0);

        let t1 = t0 + Duration::from_secs(2);
        let snap1 = PresenceSnapshot::from_track(&track, 1_002_000, &config);
        let start1 = Some(1_002_000 - track.effective_position_ms(1_002_000));
        assert!(!presence.should_update(&snap1, t1, start1));

        let t2 = t0 + Duration::from_secs(16);
        let snap2 = PresenceSnapshot::from_track(&track, 1_016_000, &config);
        let start2 = Some(1_016_000 - track.effective_position_ms(1_016_000));
        assert!(presence.should_update(&snap2, t2, start2));
    }

    #[test]
    fn state_change_and_artwork_update_trigger_immediate_publish() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let mut track = sample_track("Song", "Artist");
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        let start0 = Some(990_000);
        presence.set_last_snapshot_for_test(snap0, t0, start0);

        track.artwork_url = Some("https://example.com/cover.jpg".into());
        let snap_art = PresenceSnapshot::from_track(&track, 1_001_000, &config);
        assert!(presence.should_update(&snap_art, t0 + Duration::from_secs(1), start0));
        presence.set_last_snapshot_for_test(snap_art, t0 + Duration::from_secs(1), start0);

        track.state = PlaybackState::Paused;
        track.position_ms = 12_000;
        let snap_paused = PresenceSnapshot::from_track(&track, 1_002_000, &config);
        assert!(presence.should_update(&snap_paused, t0 + Duration::from_secs(2), None));
        presence.set_last_snapshot_for_test(snap_paused, t0 + Duration::from_secs(2), None);

        let snap_paused_still = PresenceSnapshot::from_track(&track, 1_004_000, &config);
        assert!(!presence.should_update(&snap_paused_still, t0 + Duration::from_secs(4), None));

        track.position_ms = 45_000;
        let snap_paused_scrub = PresenceSnapshot::from_track(&track, 1_005_000, &config);
        assert!(presence.should_update(&snap_paused_scrub, t0 + Duration::from_secs(5), None));
    }

    #[test]
    fn truncate_handles_short_strings() {
        assert_eq!(truncate("", 128), "  ");
        assert_eq!(truncate("i", 128), "i ");
        assert_eq!(truncate("?", 128), "? ");
        assert_eq!(truncate("normal title", 128), "normal title");
    }

    #[test]
    fn truncate_counts_utf16_units_without_splitting_characters() {
        assert_eq!(truncate(&"a".repeat(200), 128), "a".repeat(128));
        assert_eq!(truncate(&"🎵".repeat(100), 128), "🎵".repeat(64));
        assert_eq!(
            truncate(&format!("a{}", "🎵".repeat(100)), 128),
            format!("a{}", "🎵".repeat(63))
        );
    }

    #[test]
    fn clear_resets_snapshot() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let track = sample_track("Song", "Artist");
        let config = AppConfig::default();
        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap0, t0, Some(990_000));
        presence.clear();
        assert!(presence.last_snapshot.is_none());
    }

    #[test]
    fn clear_resets_snapshot_even_when_disconnected() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let track = sample_track("Song", "Artist");
        let config = AppConfig::default();
        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap0, t0, Some(990_000));
        presence.connected = false;
        assert!(presence.last_snapshot.is_some());
        assert!(!presence.connected);

        presence.clear();
        assert!(presence.last_snapshot.is_none());
    }

    #[test]
    fn pause_behavior_clear_on_pause_clears_presence() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let mut track = sample_track("Song", "Artist");
        track.state = PlaybackState::Paused;
        let mut config = AppConfig::default();
        let snap = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap, Instant::now(), None);
        presence.connected = false;

        config.pause_behavior = PauseBehavior::ClearOnPause;
        presence.publish(&track, &config);
        assert!(presence.last_snapshot.is_none());
        assert!(!presence.has_pending_deferred_publish());
    }

    #[test]
    fn is_connected_reflects_state() {
        let presence = DiscordPresence::new("test_app_id".into());
        assert!(!presence.is_connected());
    }

    #[test]
    fn seek_while_playing_triggers_immediate_update() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let mut track = Track {
            duration_ms: 240_000,
            ..sample_track("Song", "Artist")
        };
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        let start0 = Some(990_000);
        presence.set_last_snapshot_for_test(snap0, t0, start0);

        track.position_ms = 70_000;
        track.timeline_updated_unix_ms = 1_002_000;
        let snap_seek = PresenceSnapshot::from_track(&track, 1_002_000, &config);
        let start_seek = Some(1_002_000 - track.effective_position_ms(1_002_000));
        assert!(presence.should_update(&snap_seek, t0 + Duration::from_secs(2), start_seek));
    }

    #[test]
    fn disconnected_presence_triggers_immediate_retry() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let mut track = sample_track("Song", "Artist");
        track.state = PlaybackState::Paused;
        let config = AppConfig::default();
        let t0 = Instant::now();
        let snap = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap.clone(), t0, None);
        presence.connected = false;

        assert!(presence.should_update(&snap, t0 + Duration::from_secs(2), None));
    }

    fn presence_on(pipe_prefix: &str) -> DiscordPresence {
        let mut presence = DiscordPresence::new(DEFAULT_DISCORD_APP_ID.into());
        presence.client = DiscordIpcClient::with_pipe_prefix(DEFAULT_DISCORD_APP_ID, pipe_prefix);
        presence
    }

    fn accept_in_background(server: PipeServer) -> JoinHandle<PipeServer> {
        thread::spawn(move || {
            server.accept_handshake();
            server
        })
    }

    #[test]
    fn discord_restart_during_pause_is_noticed_and_activity_republished() {
        let prefix = unique_pipe_prefix();
        let mut presence = presence_on(&prefix);
        let mut track = sample_track("Song", "Artist");
        track.state = PlaybackState::Paused;
        let config = AppConfig::default();
        let t0 = Instant::now();

        let first = accept_in_background(PipeServer::listen(&prefix, 0));
        presence.publish_at(&track, &config, t0, 1_000_000);
        let first = first.join().expect("first server");
        assert!(presence.is_connected());
        assert_eq!(first.read().1["cmd"], "SET_ACTIVITY");

        presence.publish_at(&track, &config, t0 + Duration::from_secs(16), 1_016_000);
        assert!(presence.is_connected());

        drop(first);
        let second = accept_in_background(PipeServer::listen(&prefix, 0));
        presence.publish_at(&track, &config, t0 + Duration::from_secs(32), 1_032_000);
        let second = second.join().expect("second server");
        assert!(presence.is_connected());
        assert_eq!(
            second.read().1["args"]["activity"]["details"],
            track.title.as_str()
        );
    }

    #[test]
    fn reconnect_attempts_back_off_while_discord_is_missing() {
        let prefix = unique_pipe_prefix();
        let mut presence = presence_on(&prefix);
        let track = sample_track("Song", "Artist");
        let config = AppConfig::default();
        let mut now = Instant::now();

        for expected_secs in [2, 4, 8, 15, 15] {
            presence.publish_at(&track, &config, now, 1_000_000);
            assert!(!presence.is_connected());
            let delay = presence.reconnect.remaining(now);
            assert!(delay >= Duration::from_secs(expected_secs));
            assert!(delay < Duration::from_secs(expected_secs + 1));
            now += delay;
        }

        let server = accept_in_background(PipeServer::listen(&prefix, 0));
        presence.publish_at(
            &track,
            &config,
            now.checked_sub(Duration::from_secs(1)).expect("instant"),
            1_000_000,
        );
        assert!(!presence.is_connected(), "retry must wait for the backoff");

        presence.publish_at(&track, &config, now, 1_000_000);
        server.join().expect("server thread");
        assert!(presence.is_connected());
        assert_eq!(presence.reconnect_delay(), Duration::ZERO);
    }

    #[test]
    fn long_utf8_track_title_keeps_button_url_within_discord_limit() {
        let long_cjk = "日本語タイトル🎵".repeat(40);
        let url = build_tidal_search_url(&long_cjk, "Artist")
            .expect("non-empty title must produce search url");
        assert!(url.starts_with("https://tidal.com/search?q="));
        assert!(url.len() <= MAX_BUTTON_URL_LEN);
        assert!(build_tidal_search_url("   ", "").is_none());
    }

    #[test]
    fn resolve_listen_url_prefers_valid_track_url_over_search_fallback() {
        let mut track = sample_track("Track Title", "Artist Name");
        track.listen_url = Some("https://tidal.com/browse/track/251380837".into());
        assert_eq!(
            resolve_listen_url(&track).as_deref(),
            Some("https://tidal.com/browse/track/251380837")
        );

        track.listen_url = Some("http://tidal.com/browse/track/251380837".into());
        assert_eq!(
            resolve_listen_url(&track).as_deref(),
            Some("https://tidal.com/search?q=Track%20Title%20Artist%20Name")
        );

        track.listen_url = Some(format!(
            "https://tidal.com/browse/track/{}",
            "1".repeat(500)
        ));
        assert_eq!(
            resolve_listen_url(&track).as_deref(),
            Some("https://tidal.com/search?q=Track%20Title%20Artist%20Name")
        );

        track.listen_url = None;
        assert_eq!(
            resolve_listen_url(&track).as_deref(),
            Some("https://tidal.com/search?q=Track%20Title%20Artist%20Name")
        );

        let blank = sample_track("   ", " ");
        assert_eq!(resolve_listen_url(&blank), None);
    }

    #[test]
    fn build_activity_respects_show_timestamps_toggle() {
        let track = sample_track("Song", "Artist");

        let cfg_on = AppConfig {
            show_timestamps: true,
            ..AppConfig::default()
        };
        let activity_on = build_activity(&track, &cfg_on, 1_000_000, 10_000, Some(990_000));
        let json_on = serde_json::to_value(&activity_on).expect("activity serializes");
        assert_eq!(json_on["timestamps"]["start"], 990_000);
        assert_eq!(json_on["timestamps"]["end"], 1_190_000);

        let activity_fallback = build_activity(&track, &cfg_on, 1_000_000, 10_000, None);
        let json_fallback = serde_json::to_value(&activity_fallback).expect("activity serializes");
        assert_eq!(json_fallback["timestamps"]["start"], 990_000);
        assert_eq!(json_fallback["timestamps"]["end"], 1_190_000);

        let cfg_off = AppConfig {
            show_timestamps: false,
            ..AppConfig::default()
        };
        let activity_off = build_activity(&track, &cfg_off, 1_000_000, 10_000, None);
        let json_off = serde_json::to_value(&activity_off).expect("activity serializes");
        assert!(json_off.get("timestamps").is_none());

        let mut paused = sample_track("Song", "Artist");
        paused.state = PlaybackState::Paused;
        let activity_paused = build_activity(&paused, &cfg_on, 1_000_000, 10_000, None);
        let json_paused = serde_json::to_value(&activity_paused).expect("activity serializes");
        assert!(json_paused.get("timestamps").is_none());
    }

    #[test]
    fn build_assets_gates_custom_assets_by_app_id() {
        let mut track = sample_track("Song", "Artist");
        let default_cfg = AppConfig::default();

        assert!(build_assets(&track, &default_cfg, None).is_none());

        for known_id in [DEFAULT_DISCORD_APP_ID, UPSTREAM_DISCORD_APP_ID] {
            let explicit_cfg = AppConfig {
                discord_app_id: Some(known_id.into()),
                ..AppConfig::default()
            };
            assert!(build_assets(&track, &explicit_cfg, None).is_none());
        }

        track.artwork_url = Some("https://resources.tidal.com/images/cover.jpg".into());
        let default_art = build_assets(&track, &default_cfg, None).expect("artwork assets present");
        let default_art_json = serde_json::to_value(&default_art).expect("assets serialize");
        assert_eq!(
            default_art_json["large_image"],
            "https://resources.tidal.com/images/cover.jpg"
        );
        assert!(default_art_json.get("large_url").is_none());
        assert!(default_art_json.get("small_image").is_none());

        let linked_art = build_assets(
            &track,
            &default_cfg,
            Some("https://tidal.com/browse/track/42".into()),
        )
        .expect("linked artwork assets present");
        let linked_art_json = serde_json::to_value(&linked_art).expect("assets serialize");
        assert_eq!(
            linked_art_json["large_url"],
            "https://tidal.com/browse/track/42"
        );

        let custom_cfg = AppConfig {
            discord_app_id: Some("123456789012345678".into()),
            ..AppConfig::default()
        };
        track.artwork_url = None;
        let custom_fallback =
            build_assets(&track, &custom_cfg, None).expect("custom fallback assets");
        let custom_fallback_json =
            serde_json::to_value(&custom_fallback).expect("assets serialize");
        assert_eq!(custom_fallback_json["large_image"], "tidal");
        assert_eq!(custom_fallback_json["small_image"], "play");
        assert_eq!(custom_fallback_json["small_text"], "Playing");

        track.artwork_url = Some("https://resources.tidal.com/images/cover.jpg".into());
        track.state = PlaybackState::Paused;
        let custom_paused = build_assets(&track, &custom_cfg, None).expect("custom paused assets");
        let custom_paused_json = serde_json::to_value(&custom_paused).expect("assets serialize");
        assert_eq!(
            custom_paused_json["large_image"],
            "https://resources.tidal.com/images/cover.jpg"
        );
        assert_eq!(custom_paused_json["small_image"], "pause");
        assert_eq!(custom_paused_json["small_text"], "Paused");
    }

    #[test]
    fn build_activity_respects_all_track_link_modes() {
        use crate::config::TrackLinkMode;

        let mut track = sample_track("Get Lucky", "Daft Punk");
        track.artwork_url = Some("https://resources.tidal.com/images/cover.jpg".into());
        track.listen_url = Some("https://tidal.com/browse/track/251380837".into());

        let build_json = |mode: TrackLinkMode, trk: &Track| {
            let mut cfg = AppConfig::default();
            cfg.set_track_link_mode(mode);
            let activity = build_activity(trk, &cfg, 1_000_000, 10_000, Some(990_000));
            serde_json::to_value(&activity).expect("activity serializes")
        };

        let both = build_json(TrackLinkMode::ButtonAndLinks, &track);
        assert_eq!(both["buttons"][0]["label"], "Listen on TIDAL");
        assert_eq!(
            both["buttons"][0]["url"],
            "https://tidal.com/browse/track/251380837"
        );
        assert_eq!(
            both["details_url"],
            "https://tidal.com/browse/track/251380837"
        );
        assert_eq!(
            both["assets"]["large_url"],
            "https://tidal.com/browse/track/251380837"
        );

        let button_only = build_json(TrackLinkMode::ButtonOnly, &track);
        assert_eq!(button_only["buttons"][0]["label"], "Listen on TIDAL");
        assert!(button_only.get("details_url").is_none());
        assert!(button_only["assets"].get("large_url").is_none());

        let links_only = build_json(TrackLinkMode::LinksOnly, &track);
        assert!(links_only.get("buttons").is_none());
        assert_eq!(
            links_only["details_url"],
            "https://tidal.com/browse/track/251380837"
        );
        assert_eq!(
            links_only["assets"]["large_url"],
            "https://tidal.com/browse/track/251380837"
        );

        let none = build_json(TrackLinkMode::None, &track);
        assert!(none.get("buttons").is_none());
        assert!(none.get("details_url").is_none());
        assert!(none["assets"].get("large_url").is_none());

        // When no artwork exists (and default app ID is used), LinksOnly still sets details_url without creating empty assets.
        let mut no_art = sample_track("Get Lucky", "Daft Punk");
        no_art.listen_url = Some("https://tidal.com/browse/track/251380837".into());
        let links_no_art = build_json(TrackLinkMode::LinksOnly, &no_art);
        assert_eq!(
            links_no_art["details_url"],
            "https://tidal.com/browse/track/251380837"
        );
        assert!(links_no_art.get("assets").is_none());
    }

    #[test]
    fn metadata_link_url_caps_search_and_field_url_to_256_bytes() {
        let mut track = sample_track(&"日本語タイトル🎵".repeat(40), "Artist");
        track.listen_url = Some(format!(
            "https://tidal.com/browse/track/{}",
            "1".repeat(300)
        ));

        let button_url = resolve_listen_url(&track).expect("button url within 512");
        assert!(button_url.len() > MAX_FIELD_URL_LEN);
        assert!(button_url.len() <= MAX_BUTTON_URL_LEN);

        let field_url = resolve_metadata_link_url(&track).expect("field url falls back to search");
        assert!(field_url.starts_with("https://tidal.com/search?q="));
        assert!(field_url.len() <= MAX_FIELD_URL_LEN);
    }

    #[test]
    fn dynamic_app_id_switch_resets_connection_and_snapshot() {
        let mut presence = DiscordPresence::new(DEFAULT_DISCORD_APP_ID.into());
        let track = sample_track("Song", "Artist");
        let mut config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap0, t0, Some(990_000));
        assert_eq!(presence.active_app_id(), DEFAULT_DISCORD_APP_ID);
        assert!(presence.is_connected());

        config.discord_app_id = Some("123456789012345678".into());
        presence.sync_app_id(&config);
        assert_eq!(presence.active_app_id(), "123456789012345678");
        assert!(!presence.is_connected());
        assert!(presence.last_snapshot.is_none());

        let snap1 = PresenceSnapshot::from_track(&track, 1_005_000, &config);
        presence.set_last_snapshot_for_test(snap1, t0 + Duration::from_secs(5), Some(995_000));
        assert!(presence.is_connected());

        config.discord_app_id = None;
        presence.sync_app_id(&config);
        assert_eq!(presence.active_app_id(), DEFAULT_DISCORD_APP_ID);
        assert!(!presence.is_connected());
        assert!(presence.last_snapshot.is_none());
    }

    #[test]
    fn rapid_distinct_track_switches_are_rate_limited_and_deferred() {
        let mut presence = DiscordPresence::new(DEFAULT_DISCORD_APP_ID.into());
        let track_a = sample_track("Track A", "Artist A");
        let track_b = sample_track("Track B", "Artist B");
        let track_c = sample_track("Track C", "Artist C");
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap_a = PresenceSnapshot::from_track(&track_a, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap_a.clone(), t0, Some(990_000));

        let t_400 = t0 + Duration::from_millis(400);
        presence.publish_at(&track_b, &config, t_400, 1_000_400);
        assert!(presence.has_pending_deferred_publish());
        assert_eq!(
            presence.deferred_publish_delay_at(t_400),
            Some(Duration::from_millis(1_100))
        );
        assert!(presence.is_connected());
        assert_eq!(presence.last_snapshot.as_ref(), Some(&snap_a));

        let t_900 = t0 + Duration::from_millis(900);
        presence.publish_at(&track_c, &config, t_900, 1_000_900);
        assert!(presence.has_pending_deferred_publish());
        assert_eq!(
            presence.deferred_publish_delay_at(t_900),
            Some(Duration::from_millis(600))
        );
        assert!(presence.is_connected());

        let t_1500 = t0 + MIN_PUBLISH_INTERVAL;
        presence.publish_at(&track_c, &config, t_1500, 1_001_500);
        assert!(!presence.has_pending_deferred_publish());
        assert_eq!(presence.deferred_publish_delay_at(t_1500), None);
    }

    #[test]
    fn same_track_updates_bypass_distinct_track_cooldown() {
        let mut presence = DiscordPresence::new(DEFAULT_DISCORD_APP_ID.into());
        let mut track = sample_track("Track A", "Artist A");
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap0, t0, Some(990_000));

        track.artwork_url = Some("https://resources.tidal.com/images/art.jpg".into());
        presence.publish_at(&track, &config, t0 + Duration::from_millis(400), 1_000_400);
        assert!(!presence.has_pending_deferred_publish());
    }

    #[test]
    fn returning_to_already_published_track_cancels_pending_deferred_publish() {
        let mut presence = DiscordPresence::new(DEFAULT_DISCORD_APP_ID.into());
        let track_a = sample_track("Track A", "Artist A");
        let track_b = sample_track("Track B", "Artist B");
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap_a = PresenceSnapshot::from_track(&track_a, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap_a, t0, Some(990_000));

        presence.publish_at(
            &track_b,
            &config,
            t0 + Duration::from_millis(400),
            1_000_400,
        );
        assert!(presence.has_pending_deferred_publish());

        presence.publish_at(
            &track_a,
            &config,
            t0 + Duration::from_millis(700),
            1_000_700,
        );
        assert!(!presence.has_pending_deferred_publish());
        assert!(presence.is_connected());
    }

    #[test]
    fn pause_behavior_clear_after_delay_keeps_paused_presence_until_clear() {
        let mut presence = DiscordPresence::new(DEFAULT_DISCORD_APP_ID.into());
        let mut track = sample_track("Song", "Artist");
        track.state = PlaybackState::Paused;
        let config = AppConfig {
            pause_behavior: PauseBehavior::ClearAfterDelay(300),
            ..AppConfig::default()
        };

        let t0 = Instant::now();
        let snap = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap.clone(), t0, None);

        presence.publish_at(&track, &config, t0 + Duration::from_secs(1), 1_001_000);
        assert_eq!(presence.last_snapshot.as_ref(), Some(&snap));

        let activity = build_activity(&track, &config, 1_001_000, 10_000, None);
        let json = serde_json::to_value(&activity).expect("activity serializes");
        assert_eq!(json["state"], "Artist • Paused at 0:10 / 3:20");

        presence.clear();
        assert!(presence.last_snapshot.is_none());
    }
}
