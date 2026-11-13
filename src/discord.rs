use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use discord_rich_presence::{
    DiscordIpc, DiscordIpcClient,
    activity::{Activity, ActivityType, Assets, Button, StatusDisplayType, Timestamps},
};

use crate::{
    artwork::is_valid_artwork_url,
    config::{AppConfig, PauseBehavior, StatusDisplayMode},
    media::{PlaybackState, Track},
};

const RESYNC_INTERVAL: Duration = Duration::from_secs(15);
const SEEK_DRIFT_THRESHOLD_MS: u64 = 2_000;
const MAX_BUTTON_URL_LEN: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackMetadataKey {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) duration_ms: i64,
    pub(crate) artwork_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresenceSnapshot {
    pub(crate) metadata: TrackMetadataKey,
    pub(crate) state: PlaybackState,
    pub(crate) paused_position_sec: Option<i64>,
    pub(crate) status_display: StatusDisplayMode,
    pub(crate) show_listen_button: bool,
}

impl PresenceSnapshot {
    pub(crate) fn from_track(track: &Track, now_ms: i64, config: &AppConfig) -> Self {
        let position_ms = track.effective_position_ms(now_ms);
        Self {
            metadata: TrackMetadataKey {
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: track.album.clone(),
                duration_ms: track.duration_ms,
                artwork_url: track.artwork_url.clone(),
            },
            state: track.state,
            paused_position_sec: match track.state {
                PlaybackState::Paused => Some(position_ms / 1_000),
                PlaybackState::Playing => None,
            },
            status_display: config.status_display,
            show_listen_button: config.show_listen_button,
        }
    }
}

pub(crate) struct DiscordPresence {
    client: DiscordIpcClient,
    connected: bool,
    last_snapshot: Option<PresenceSnapshot>,
    last_update: Option<Instant>,
    last_start_unix_ms: Option<i64>,
}

impl DiscordPresence {
    pub(crate) fn new(app_id: String) -> Self {
        Self {
            client: DiscordIpcClient::new(app_id),
            connected: false,
            last_snapshot: None,
            last_update: None,
            last_start_unix_ms: None,
        }
    }

    pub(crate) const fn is_connected(&self) -> bool {
        self.connected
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
        self.connected = true;
        self.last_snapshot = Some(snapshot);
        self.last_update = Some(update_time);
        self.last_start_unix_ms = start_unix_ms;
    }

    pub(crate) fn publish(&mut self, track: &Track, config: &AppConfig) {
        if !config.presence_enabled
            || (track.state == PlaybackState::Paused
                && config.pause_behavior == PauseBehavior::ClearOnPause)
        {
            self.clear();
            return;
        }

        let now_instant = Instant::now();
        let now_ms = unix_ms(SystemTime::now());
        let snapshot = PresenceSnapshot::from_track(track, now_ms, config);
        let position_ms = track.effective_position_ms(now_ms);
        let current_start_unix_ms = (track.state == PlaybackState::Playing
            && track.duration_ms > 0
            && track.timeline_updated_unix_ms > 0)
            .then_some(now_ms - position_ms);

        if !self.should_update(&snapshot, now_instant, current_start_unix_ms) {
            return;
        }
        if !self.ensure_connected() {
            return;
        }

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

        let mut activity = Activity::new()
            .activity_type(ActivityType::Listening)
            .status_display_type(status_type)
            .details(truncate(&track.title, 128))
            .state(truncate(&state, 128));

        if config.show_listen_button
            && let Some(tidal_url) = build_tidal_search_url(&track.title, &track.artist)
        {
            activity = activity.buttons(vec![Button::new("Listen on TIDAL", tidal_url)]);
        }

        if let Some(start) = current_start_unix_ms {
            activity = activity.timestamps(
                Timestamps::new()
                    .start(start)
                    .end(start + track.duration_ms),
            );
        } else if track.state == PlaybackState::Playing && track.duration_ms > 0 {
            let start = now_ms - position_ms;
            activity = activity.timestamps(
                Timestamps::new()
                    .start(start)
                    .end(start + track.duration_ms),
            );
        }

        if let Some(url) = track
            .artwork_url
            .as_deref()
            .filter(|url| is_valid_artwork_url(url))
        {
            let label = if track.album.trim().is_empty() {
                track.title.as_str()
            } else {
                track.album.as_str()
            };
            activity = activity.assets(
                Assets::new()
                    .large_image(url)
                    .large_text(truncate(label, 128)),
            );
        }

        if let Err(error) = self.client.set_activity(activity) {
            eprintln!("Discord update failed: {error}");
            self.connected = false;
            self.last_snapshot = None;
            self.last_update = None;
            self.last_start_unix_ms = None;
            let _ = self.client.close();
            return;
        }
        self.last_snapshot = Some(snapshot);
        self.last_update = Some(now_instant);
        self.last_start_unix_ms = current_start_unix_ms;
    }

    pub(crate) fn clear(&mut self) {
        if self.connected && self.last_snapshot.is_some() && self.client.clear_activity().is_err() {
            self.connected = false;
            let _ = self.client.close();
        }
        self.last_snapshot = None;
        self.last_update = None;
        self.last_start_unix_ms = None;
    }

    fn ensure_connected(&mut self) -> bool {
        if self.connected {
            return true;
        }
        match self.client.connect() {
            Ok(()) => {
                self.connected = true;
                true
            }
            Err(_) => false,
        }
    }
}

impl Drop for DiscordPresence {
    fn drop(&mut self) {
        self.clear();
    }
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

fn truncate(value: &str, max_chars: usize) -> String {
    let truncated: String = value.chars().take(max_chars).collect();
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

fn build_tidal_search_url(title: &str, artist: &str) -> Option<String> {
    const PREFIX: &str = "https://tidal.com/search?q=";
    let raw = format!("{title} {artist}");
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut url = String::with_capacity(MAX_BUTTON_URL_LEN.min(PREFIX.len() + trimmed.len() * 3));
    url.push_str(PREFIX);
    let mut utf8_buf = [0u8; 4];
    for ch in trimmed.chars() {
        let bytes = ch.encode_utf8(&mut utf8_buf).as_bytes();
        let encoded_len: usize = bytes
            .iter()
            .map(|&byte| if is_unreserved_uri_byte(byte) { 1 } else { 3 })
            .sum();
        if url.len() + encoded_len > MAX_BUTTON_URL_LEN {
            break;
        }
        push_percent_encoded_bytes(&mut url, bytes);
    }

    (url.len() > PREFIX.len() && url.len() <= MAX_BUTTON_URL_LEN).then_some(url)
}

#[cfg(test)]
fn percent_encode(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    push_percent_encoded_bytes(&mut output, value.as_bytes());
    output
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        let start0 = Some(1_000_000 - track.effective_position_ms(1_000_000));
        assert!(presence.should_update(&snap0, t0, start0));

        // Simulate having published snap0
        presence.set_last_snapshot_for_test(snap0, t0, start0);

        // 2 seconds later: position advances, time advances by 2s
        let t1 = t0 + Duration::from_secs(2);
        let snap1 = PresenceSnapshot::from_track(&track, 1_002_000, &config);
        let start1 = Some(1_002_000 - track.effective_position_ms(1_002_000));

        // Must NOT trigger an update (0% IPC spam!)
        assert!(!presence.should_update(&snap1, t1, start1));

        // 16 seconds later: resync heartbeat triggers
        let t2 = t0 + Duration::from_secs(16);
        let snap2 = PresenceSnapshot::from_track(&track, 1_016_000, &config);
        let start2 = Some(1_016_000 - track.effective_position_ms(1_016_000));
        assert!(presence.should_update(&snap2, t2, start2));
    }

    #[test]
    fn state_change_and_artwork_update_trigger_immediate_publish() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let mut track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        let start0 = Some(990_000);
        presence.set_last_snapshot_for_test(snap0, t0, start0);

        // Cover art arrives
        track.artwork_url = Some("https://example.com/cover.jpg".into());
        let snap_art = PresenceSnapshot::from_track(&track, 1_001_000, &config);
        assert!(presence.should_update(&snap_art, t0 + Duration::from_secs(1), start0));
        presence.set_last_snapshot_for_test(snap_art, t0 + Duration::from_secs(1), start0);

        // Track is paused at second 12
        track.state = PlaybackState::Paused;
        track.position_ms = 12_000;
        let snap_paused = PresenceSnapshot::from_track(&track, 1_002_000, &config);
        assert!(presence.should_update(&snap_paused, t0 + Duration::from_secs(2), None));
        presence.set_last_snapshot_for_test(snap_paused, t0 + Duration::from_secs(2), None);

        // Remains paused at same second: should NOT update
        let snap_paused_still = PresenceSnapshot::from_track(&track, 1_004_000, &config);
        assert!(!presence.should_update(&snap_paused_still, t0 + Duration::from_secs(4), None));

        // User scrubs while paused to second 45: should update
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
    fn clear_resets_snapshot() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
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
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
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
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Paused,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
        let mut config = AppConfig::default();
        let snap = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap, Instant::now(), None);
        presence.connected = false;

        config.pause_behavior = PauseBehavior::ClearOnPause;
        presence.publish(&track, &config);
        assert!(presence.last_snapshot.is_none());
    }

    #[test]
    fn status_display_mode_change_triggers_update() {
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
        let cfg1 = AppConfig {
            status_display: StatusDisplayMode::TrackTitle,
            ..AppConfig::default()
        };
        let cfg2 = AppConfig {
            status_display: StatusDisplayMode::ArtistName,
            ..AppConfig::default()
        };
        let snap1 = PresenceSnapshot::from_track(&track, 1_000_000, &cfg1);
        let snap2 = PresenceSnapshot::from_track(&track, 1_000_000, &cfg2);
        assert_ne!(snap1, snap2);
    }

    #[test]
    fn presence_snapshot_show_listen_button_diff() {
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
        let cfg1 = AppConfig {
            show_listen_button: true,
            ..AppConfig::default()
        };
        let cfg2 = AppConfig {
            show_listen_button: false,
            ..AppConfig::default()
        };
        let snap1 = PresenceSnapshot::from_track(&track, 1_000_000, &cfg1);
        let snap2 = PresenceSnapshot::from_track(&track, 1_000_000, &cfg2);
        assert_ne!(snap1, snap2);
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
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 240_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
        let config = AppConfig::default();

        let t0 = Instant::now();
        let snap0 = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        let start0 = Some(990_000);
        presence.set_last_snapshot_for_test(snap0, t0, start0);

        // User seeks forward by 60 seconds only 2 seconds later while still Playing
        track.position_ms = 70_000;
        track.timeline_updated_unix_ms = 1_002_000;
        let snap_seek = PresenceSnapshot::from_track(&track, 1_002_000, &config);
        let start_seek = Some(1_002_000 - track.effective_position_ms(1_002_000));
        assert!(presence.should_update(&snap_seek, t0 + Duration::from_secs(2), start_seek));
    }

    #[test]
    fn disconnected_presence_triggers_immediate_retry() {
        let mut presence = DiscordPresence::new("test_app_id".into());
        let track = Track {
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Paused,
            position_ms: 10_000,
            duration_ms: 200_000,
            timeline_updated_unix_ms: 1_000_000,
            artwork_url: None,
        };
        let config = AppConfig::default();
        let t0 = Instant::now();
        let snap = PresenceSnapshot::from_track(&track, 1_000_000, &config);
        presence.set_last_snapshot_for_test(snap.clone(), t0, None);
        presence.connected = false;

        assert!(presence.should_update(&snap, t0 + Duration::from_secs(2), None));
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
}
