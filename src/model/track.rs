use std::time::{SystemTime, UNIX_EPOCH};

const MAX_DISCORD_IMAGE_URL_LEN: usize = 256;
const MAX_DISCORD_FIELD_URL_LEN: usize = 256;
const MAX_DISCORD_BUTTON_URL_LEN: usize = 512;

pub(crate) fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn compute_effective_position_ms(
    position_ms: i64,
    duration_ms: i64,
    timeline_updated_unix_ms: i64,
    state: PlaybackState,
    now_ms: i64,
) -> i64 {
    let elapsed = if state == PlaybackState::Playing && timeline_updated_unix_ms > 0 {
        (now_ms - timeline_updated_unix_ms).max(0)
    } else {
        0
    };
    (position_ms + elapsed).clamp(0, duration_ms.max(0))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlaybackState {
    Playing,
    Paused,
}

#[derive(Clone, Debug)]
pub(crate) enum MediaSnapshot {
    Track(Track),
    Changing,
    Idle,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[expect(
    clippy::enum_variant_names,
    reason = "Windows SMTC event names end with Changed"
)]
pub(crate) enum MediaEvent {
    SessionsChanged,
    PlaybackInfoChanged,
    MediaPropertiesChanged,
    TimelinePropertiesChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TrackKey {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Track {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) state: PlaybackState,
    pub(crate) position_ms: i64,
    pub(crate) duration_ms: i64,
    pub(crate) timeline_updated_unix_ms: i64,
    pub(crate) artwork_url: Option<String>,
    pub(crate) listen_url: Option<String>,
}

impl Track {
    pub(crate) fn key(&self) -> TrackKey {
        TrackKey {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
        }
    }

    pub(crate) fn effective_position_ms(&self, now_ms: i64) -> i64 {
        compute_effective_position_ms(
            self.position_ms,
            self.duration_ms,
            self.timeline_updated_unix_ms,
            self.state,
            now_ms,
        )
    }
}

fn is_valid_https_url(url: &str, max_len: usize) -> bool {
    url.starts_with("https://") && url.len() <= max_len
}

pub(crate) fn is_valid_artwork_url(url: &str) -> bool {
    is_valid_https_url(url, MAX_DISCORD_IMAGE_URL_LEN)
}

pub(crate) fn is_valid_field_url(url: &str) -> bool {
    is_valid_https_url(url, MAX_DISCORD_FIELD_URL_LEN)
}

pub(crate) fn is_valid_track_url(url: &str) -> bool {
    is_valid_https_url(url, MAX_DISCORD_BUTTON_URL_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playing_position_advances_from_timeline_update() {
        let track = Track {
            title: "Test".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 30_000,
            timeline_updated_unix_ms: 100_000,
            artwork_url: None,
            listen_url: None,
        };
        assert_eq!(track.effective_position_ms(103_500), 13_500);
    }

    #[test]
    fn paused_position_stays_fixed() {
        let track = Track {
            title: "Test".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Paused,
            position_ms: 10_000,
            duration_ms: 30_000,
            timeline_updated_unix_ms: 100_000,
            artwork_url: None,
            listen_url: None,
        };
        assert_eq!(track.effective_position_ms(103_500), 10_000);
    }

    #[test]
    fn effective_position_clamps_to_duration() {
        let track = Track {
            title: "Test".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 25_000,
            duration_ms: 30_000,
            timeline_updated_unix_ms: 100_000,
            artwork_url: None,
            listen_url: None,
        };
        assert_eq!(track.effective_position_ms(110_000), 30_000);
    }

    #[test]
    fn effective_position_stays_fixed_when_timeline_uninitialized() {
        let mut track = Track {
            title: "Test".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 5_000,
            duration_ms: 30_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };
        assert_eq!(track.effective_position_ms(100_000), 5_000);

        track.timeline_updated_unix_ms = -1;
        assert_eq!(track.effective_position_ms(100_000), 5_000);
    }

    #[test]
    fn track_key_derivation_and_equality() {
        let t1 = Track {
            title: "Song A".into(),
            artist: "Artist B".into(),
            album: "Album C".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 100,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };
        let t2 = Track {
            title: "Song A".into(),
            artist: "Artist B".into(),
            album: "Album C".into(),
            state: PlaybackState::Paused,
            position_ms: 50,
            duration_ms: 100,
            timeline_updated_unix_ms: 50,
            artwork_url: Some("https://example.com/art.jpg".into()),
            listen_url: Some("https://tidal.com/browse/track/123".into()),
        };
        assert_eq!(t1.key(), t2.key());
    }
}
