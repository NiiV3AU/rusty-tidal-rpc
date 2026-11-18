use crate::{
    config::{AppConfig, StatusDisplayMode},
    model::{PlaybackState, Track},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackMetadataKey {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) duration_ms: i64,
    pub(crate) artwork_url: Option<String>,
    pub(crate) listen_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresenceSnapshot {
    pub(crate) metadata: TrackMetadataKey,
    pub(crate) state: PlaybackState,
    pub(crate) paused_position_sec: Option<i64>,
    pub(crate) status_display: StatusDisplayMode,
    pub(crate) show_listen_button: bool,
    pub(crate) link_track_metadata: bool,
    pub(crate) show_timestamps: bool,
    pub(crate) discord_app_id: Option<String>,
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
                listen_url: track.listen_url.clone(),
            },
            state: track.state,
            paused_position_sec: match track.state {
                PlaybackState::Paused => Some(position_ms / 1_000),
                PlaybackState::Playing => None,
            },
            status_display: config.status_display,
            show_listen_button: config.show_listen_button,
            link_track_metadata: config.link_track_metadata,
            show_timestamps: config.show_timestamps,
            discord_app_id: config.discord_app_id.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track() -> Track {
        Track {
            title: "Song".into(),
            artist: "Artist".into(),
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
    fn status_display_mode_change_triggers_update() {
        let track = sample_track();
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
    fn presence_snapshot_track_link_mode_diff() {
        let track = sample_track();
        let snaps: Vec<_> = crate::config::TrackLinkMode::ALL
            .into_iter()
            .map(|mode| {
                let mut cfg = AppConfig::default();
                cfg.set_track_link_mode(mode);
                PresenceSnapshot::from_track(&track, 1_000_000, &cfg)
            })
            .collect();
        for (i, a) in snaps.iter().enumerate() {
            for (j, b) in snaps.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b);
                }
            }
        }
    }

    #[test]
    fn track_url_change_triggers_update() {
        let mut track = sample_track();
        let cfg = AppConfig::default();

        let snap_none = PresenceSnapshot::from_track(&track, 1_000_000, &cfg);
        track.listen_url = Some("https://tidal.com/browse/track/123456".into());
        let snap_url_a = PresenceSnapshot::from_track(&track, 1_000_000, &cfg);
        track.listen_url = Some("https://tidal.com/browse/track/999999".into());
        let snap_url_b = PresenceSnapshot::from_track(&track, 1_000_000, &cfg);

        assert_ne!(snap_none, snap_url_a);
        assert_ne!(snap_url_a, snap_url_b);
    }

    #[test]
    fn show_timestamps_change_triggers_update() {
        let track = sample_track();
        let cfg_on = AppConfig {
            show_timestamps: true,
            ..AppConfig::default()
        };
        let cfg_off = AppConfig {
            show_timestamps: false,
            ..AppConfig::default()
        };
        let snap_on = PresenceSnapshot::from_track(&track, 1_000_000, &cfg_on);
        let snap_off = PresenceSnapshot::from_track(&track, 1_000_000, &cfg_off);
        assert_ne!(snap_on, snap_off);
    }

    #[test]
    fn discord_app_id_change_triggers_update() {
        let track = sample_track();
        let cfg_default = AppConfig::default();
        let cfg_custom_a = AppConfig {
            discord_app_id: Some("123456789012345678".into()),
            ..AppConfig::default()
        };
        let cfg_custom_b = AppConfig {
            discord_app_id: Some("987654321098765432".into()),
            ..AppConfig::default()
        };

        let snap_default = PresenceSnapshot::from_track(&track, 1_000_000, &cfg_default);
        let snap_custom_a = PresenceSnapshot::from_track(&track, 1_000_000, &cfg_custom_a);
        let snap_custom_b = PresenceSnapshot::from_track(&track, 1_000_000, &cfg_custom_b);

        assert_ne!(snap_default, snap_custom_a);
        assert_ne!(snap_custom_a, snap_custom_b);
    }
}
