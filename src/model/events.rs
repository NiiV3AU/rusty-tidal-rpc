use crate::{
    config::{AppConfig, ArtworkProvider, TidalCredentials},
    model::track::{PlaybackState, TrackKey, compute_effective_position_ms},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkRequest {
    pub(crate) key: TrackKey,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) generation: u64,
    pub(crate) country_code: Option<String>,
    pub(crate) providers: Vec<ArtworkProvider>,
    pub(crate) tidal_credentials: Option<TidalCredentials>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkResult {
    pub(crate) key: TrackKey,
    pub(crate) url: Option<String>,
    pub(crate) track_url: Option<String>,
    pub(crate) provider: Option<ArtworkProvider>,
    pub(crate) generation: u64,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ArtworkStatus {
    #[default]
    Idle,
    Searching,
    Resolved(ArtworkProvider),
    NoProvidersEnabled,
    NotFound,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiscordConnectionState {
    #[default]
    Disconnected,
    Connected,
    IdleCleared,
    PausedCleared,
    Disabled,
    /// The background coordinator ended unexpectedly.
    Stopped,
}

#[derive(Clone, Debug)]
pub(crate) enum AppEvent {
    MediaChanged,
    ArtworkResolved(ArtworkResult),
    ConfigUpdated(AppConfig),
    TogglePresence,
    ToggleAutostart,
    Shutdown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UiStatusSnapshot {
    pub(crate) track_title: Option<String>,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) state: Option<PlaybackState>,
    pub(crate) position_ms: i64,
    pub(crate) duration_ms: i64,
    pub(crate) timeline_updated_unix_ms: i64,
    pub(crate) artwork_provider: Option<ArtworkProvider>,
    pub(crate) artwork_status: ArtworkStatus,
    pub(crate) discord_connected: bool,
    pub(crate) discord_state: DiscordConnectionState,
    pub(crate) status_note: Option<String>,
}

impl UiStatusSnapshot {
    pub(crate) fn effective_position_ms(&self, now_ms: i64) -> i64 {
        match self.state {
            Some(state) => compute_effective_position_ms(
                self.position_ms,
                self.duration_ms,
                self.timeline_updated_unix_ms,
                state,
                now_ms,
            ),
            None => 0,
        }
    }
}

pub(crate) trait UiNotifier: Send + Sync {
    fn notify_state_changed(&self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_status_snapshot_advances_effective_position_when_playing() {
        let playing = UiStatusSnapshot {
            state: Some(PlaybackState::Playing),
            position_ms: 10_000,
            duration_ms: 60_000,
            timeline_updated_unix_ms: 100_000,
            ..UiStatusSnapshot::default()
        };
        assert_eq!(playing.effective_position_ms(104_500), 14_500);
        assert_eq!(playing.effective_position_ms(190_000), 60_000);

        let paused = UiStatusSnapshot {
            state: Some(PlaybackState::Paused),
            ..playing
        };
        assert_eq!(paused.effective_position_ms(104_500), 10_000);

        assert_eq!(
            UiStatusSnapshot::default().effective_position_ms(104_500),
            0
        );
    }
}
