use std::{future::IntoFuture, sync::Arc};

use anyhow::{Context, Result};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as WinStatus,
};

const TICKS_PER_MILLISECOND: i64 = 10_000;
const WINDOWS_TO_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackState {
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::enum_variant_names)]
pub enum MediaEvent {
    SessionsChanged,
    PlaybackInfoChanged,
    MediaPropertiesChanged,
    TimelinePropertiesChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TrackKey {
    pub title: String,
    pub artist: String,
    pub album: String,
}

#[derive(Clone, Debug)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub state: PlaybackState,
    pub position_ms: i64,
    pub duration_ms: i64,
    pub timeline_updated_unix_ms: i64,
    pub artwork_url: Option<String>,
}

impl Track {
    pub fn key(&self) -> TrackKey {
        TrackKey {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
        }
    }

    pub fn effective_position_ms(&self, now_ms: i64) -> i64 {
        let elapsed = if self.state == PlaybackState::Playing {
            (now_ms - self.timeline_updated_unix_ms).max(0)
        } else {
            0
        };
        (self.position_ms + elapsed).clamp(0, self.duration_ms.max(0))
    }
}

struct SessionTokens {
    playback_token: i64,
    media_props_token: i64,
    timeline_token: i64,
}

pub struct TidalMedia {
    manager: GlobalSystemMediaTransportControlsSessionManager,
    manager_token: Option<i64>,
    active_session: Option<GlobalSystemMediaTransportControlsSession>,
    session_tokens: Option<SessionTokens>,
    on_event: Arc<dyn Fn(MediaEvent) + Send + Sync + 'static>,
}

impl TidalMedia {
    pub fn connect<F>(on_event: F) -> Result<Self>
    where
        F: Fn(MediaEvent) + Send + Sync + 'static,
    {
        let manager = futures_lite::future::block_on(
            GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.into_future(),
        )
        .context("Windows denied global media-session access")?;

        let on_event = Arc::new(on_event);
        let cb = Arc::clone(&on_event);
        let manager_token = manager.SessionsChanged(&TypedEventHandler::new(
            move |_sender, _args| {
                cb(MediaEvent::SessionsChanged);
                Ok(())
            },
        ))?;

        let mut media = Self {
            manager,
            manager_token: Some(manager_token),
            active_session: None,
            session_tokens: None,
            on_event,
        };

        let _ = media.sync_session();
        Ok(media)
    }

    pub fn sync_session(&mut self) -> Result<bool> {
        let current_session = self.find_tidal_session()?;
        match (current_session, &self.active_session) {
            (Some(new_session), Some(existing)) => {
                let new_id = new_session
                    .SourceAppUserModelId()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let old_id = existing
                    .SourceAppUserModelId()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if new_id == old_id {
                    return Ok(false);
                }
                self.unregister_session();
                self.register_session(new_session)?;
                Ok(true)
            }
            (Some(new_session), None) => {
                self.register_session(new_session)?;
                Ok(true)
            }
            (None, Some(_)) => {
                self.unregister_session();
                Ok(true)
            }
            (None, None) => Ok(false),
        }
    }

    fn register_session(
        &mut self,
        session: GlobalSystemMediaTransportControlsSession,
    ) -> Result<()> {
        let cb1 = Arc::clone(&self.on_event);
        let playback_token = session.PlaybackInfoChanged(&TypedEventHandler::new(
            move |_sender, _args| {
                cb1(MediaEvent::PlaybackInfoChanged);
                Ok(())
            },
        ))?;

        let cb2 = Arc::clone(&self.on_event);
        let media_props_token = session.MediaPropertiesChanged(&TypedEventHandler::new(
            move |_sender, _args| {
                cb2(MediaEvent::MediaPropertiesChanged);
                Ok(())
            },
        ))?;

        let cb3 = Arc::clone(&self.on_event);
        let timeline_token = session.TimelinePropertiesChanged(&TypedEventHandler::new(
            move |_sender, _args| {
                cb3(MediaEvent::TimelinePropertiesChanged);
                Ok(())
            },
        ))?;

        self.session_tokens = Some(SessionTokens {
            playback_token,
            media_props_token,
            timeline_token,
        });
        self.active_session = Some(session);
        Ok(())
    }

    fn unregister_session(&mut self) {
        if let (Some(session), Some(tokens)) =
            (self.active_session.take(), self.session_tokens.take())
        {
            let _ = session.RemovePlaybackInfoChanged(tokens.playback_token);
            let _ = session.RemoveMediaPropertiesChanged(tokens.media_props_token);
            let _ = session.RemoveTimelinePropertiesChanged(tokens.timeline_token);
        }
    }

    fn find_tidal_session(&self) -> Result<Option<GlobalSystemMediaTransportControlsSession>> {
        let sessions = self.manager.GetSessions()?;
        for session in &sessions {
            let source = session
                .SourceAppUserModelId()?
                .to_string()
                .to_ascii_lowercase();
            if source.contains("tidal") {
                return Ok(Some(session));
            }
        }
        Ok(None)
    }

    pub fn current(&mut self) -> Result<Option<Track>> {
        let _ = self.sync_session();
        let Some(session) = &self.active_session else {
            return Ok(None);
        };

        let playback = match session.GetPlaybackInfo() {
            Ok(p) => p,
            Err(_) => {
                self.unregister_session();
                return Ok(None);
            }
        };

        let state = match playback.PlaybackStatus()? {
            WinStatus::Playing => PlaybackState::Playing,
            WinStatus::Paused => PlaybackState::Paused,
            _ => return Ok(None),
        };

        let properties =
            futures_lite::future::block_on(session.TryGetMediaPropertiesAsync()?.into_future())?;
        let timeline = session.GetTimelineProperties()?;
        let title = properties.Title()?.to_string();
        if title.trim().is_empty() {
            return Ok(None);
        }

        let artist = properties.Artist()?.to_string();
        let album_artist = properties.AlbumArtist()?.to_string();

        Ok(Some(Track {
            title,
            artist: if artist.trim().is_empty() {
                album_artist
            } else {
                artist
            },
            album: properties.AlbumTitle()?.to_string(),
            state,
            position_ms: timeline.Position()?.Duration / TICKS_PER_MILLISECOND,
            duration_ms: timeline.EndTime()?.Duration / TICKS_PER_MILLISECOND,
            timeline_updated_unix_ms: timeline.LastUpdatedTime()?.UniversalTime
                / TICKS_PER_MILLISECOND
                - WINDOWS_TO_UNIX_EPOCH_MS,
            artwork_url: None,
        }))
    }
}

impl Drop for TidalMedia {
    fn drop(&mut self) {
        self.unregister_session();
        if let Some(token) = self.manager_token.take() {
            let _ = self.manager.RemoveSessionsChanged(token);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playing_position_advances_from_timeline_update() {
        let track = Track {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 30_000,
            timeline_updated_unix_ms: 100_000,
            artwork_url: None,
        };
        assert_eq!(track.effective_position_ms(103_500), 13_500);
    }

    #[test]
    fn paused_position_stays_fixed() {
        let mut track = Track {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            state: PlaybackState::Playing,
            position_ms: 10_000,
            duration_ms: 30_000,
            timeline_updated_unix_ms: 100_000,
            artwork_url: None,
        };
        track.state = PlaybackState::Paused;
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
        };
        // 10s elapsed on a 30s track starting at 25s -> should clamp to 30_000
        assert_eq!(track.effective_position_ms(110_000), 30_000);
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
        };
        let t2 = Track {
            title: "Song A".into(),
            artist: "Artist B".into(),
            album: "Album C".into(),
            state: PlaybackState::Paused,
            position_ms: 50,
            duration_ms: 100,
            timeline_updated_unix_ms: 50,
            artwork_url: Some("http://url".into()),
        };
        assert_eq!(t1.key(), t2.key());
    }
}
