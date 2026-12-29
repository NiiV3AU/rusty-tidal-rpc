use std::{
    sync::{Arc, mpsc},
    time::Duration,
};

use anyhow::{Context, Result};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as WinStatus,
};
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

use crate::{
    media::{MediaSource, artist::resolve_display_artist},
    model::{MediaEvent, MediaSnapshot, PlaybackState, Track},
};

const TICKS_PER_MILLISECOND: i64 = 10_000;
const WINDOWS_TO_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;
const WINRT_OP_TIMEOUT: Duration = Duration::from_millis(1_500);

fn await_winrt_op<T: windows::core::RuntimeType>(
    op: &IAsyncOperation<T>,
    timeout: Duration,
) -> Result<T> {
    let (tx, rx) = mpsc::sync_channel::<()>(1);
    op.SetCompleted(&AsyncOperationCompletedHandler::new(
        move |_sender, _status| {
            let _ = tx.try_send(());
            Ok(())
        },
    ))?;
    match rx.recv_timeout(timeout) {
        Ok(()) => Ok(op.GetResults()?),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _ = op.Cancel();
            anyhow::bail!(
                "Windows media operation timed out after {} ms",
                timeout.as_millis()
            )
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            anyhow::bail!("Windows media operation callback disconnected")
        }
    }
}

struct SessionTokens {
    playback: i64,
    media_props: i64,
    timeline: i64,
}

pub(crate) struct TidalMedia {
    manager: GlobalSystemMediaTransportControlsSessionManager,
    manager_token: Option<i64>,
    active_session: Option<GlobalSystemMediaTransportControlsSession>,
    session_tokens: Option<SessionTokens>,
    on_event: Arc<dyn Fn(MediaEvent) + Send + Sync + 'static>,
}

impl TidalMedia {
    pub(crate) fn connect<F>(on_event: F) -> Result<Self>
    where
        F: Fn(MediaEvent) + Send + Sync + 'static,
    {
        let op = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?;
        let manager = await_winrt_op(&op, WINRT_OP_TIMEOUT)
            .context("Windows denied or timed out global media-session access")?;

        let on_event = Arc::new(on_event);
        let cb = Arc::clone(&on_event);
        let manager_token =
            manager.SessionsChanged(&TypedEventHandler::new(move |_sender, _args| {
                cb(MediaEvent::SessionsChanged);
                Ok(())
            }))?;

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

    pub(crate) fn sync_session(&mut self) -> Result<bool> {
        let current_session = self.find_tidal_session()?;
        match (current_session, &self.active_session) {
            (Some(new_session), Some(existing)) => {
                let is_alive = existing
                    .GetPlaybackInfo()
                    .and_then(|info| info.PlaybackStatus())
                    .is_ok_and(|status| status != WinStatus::Closed);
                if new_session == *existing && is_alive {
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
        let playback_token =
            session.PlaybackInfoChanged(&TypedEventHandler::new(move |_sender, _args| {
                cb1(MediaEvent::PlaybackInfoChanged);
                Ok(())
            }))?;

        let cb2 = Arc::clone(&self.on_event);
        let media_props_token =
            match session.MediaPropertiesChanged(&TypedEventHandler::new(move |_sender, _args| {
                cb2(MediaEvent::MediaPropertiesChanged);
                Ok(())
            })) {
                Ok(token) => token,
                Err(err) => {
                    let _ = session.RemovePlaybackInfoChanged(playback_token);
                    return Err(err.into());
                }
            };

        let cb3 = Arc::clone(&self.on_event);
        let timeline_token = match session.TimelinePropertiesChanged(&TypedEventHandler::new(
            move |_sender, _args| {
                cb3(MediaEvent::TimelinePropertiesChanged);
                Ok(())
            },
        )) {
            Ok(token) => token,
            Err(err) => {
                let _ = session.RemoveMediaPropertiesChanged(media_props_token);
                let _ = session.RemovePlaybackInfoChanged(playback_token);
                return Err(err.into());
            }
        };

        self.session_tokens = Some(SessionTokens {
            playback: playback_token,
            media_props: media_props_token,
            timeline: timeline_token,
        });
        self.active_session = Some(session);
        Ok(())
    }

    fn unregister_session(&mut self) {
        if let (Some(session), Some(tokens)) =
            (self.active_session.take(), self.session_tokens.take())
        {
            let _ = session.RemovePlaybackInfoChanged(tokens.playback);
            let _ = session.RemoveMediaPropertiesChanged(tokens.media_props);
            let _ = session.RemoveTimelinePropertiesChanged(tokens.timeline);
        }
    }

    fn find_tidal_session(&self) -> Result<Option<GlobalSystemMediaTransportControlsSession>> {
        let sessions = self.manager.GetSessions()?;
        let mut paused_session = None;
        let mut first_session = None;

        for session in &sessions {
            let Ok(source_id) = session.SourceAppUserModelId() else {
                continue;
            };
            if !source_id
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("tidal")
            {
                continue;
            }

            let status = session
                .GetPlaybackInfo()
                .and_then(|info| info.PlaybackStatus())
                .ok();

            match status {
                Some(WinStatus::Playing) => return Ok(Some(session)),
                Some(WinStatus::Paused) => {
                    if paused_session.is_none() {
                        paused_session = Some(session);
                    }
                }
                _ => {
                    if first_session.is_none() {
                        first_session = Some(session);
                    }
                }
            }
        }

        Ok(paused_session.or(first_session))
    }
}

impl MediaSource for TidalMedia {
    fn current(&mut self) -> Result<MediaSnapshot> {
        let _ = self.sync_session();
        let Some(session) = &self.active_session else {
            return Ok(MediaSnapshot::Idle);
        };

        let Ok(playback) = session.GetPlaybackInfo() else {
            self.unregister_session();
            return Ok(MediaSnapshot::Idle);
        };

        let status = playback.PlaybackStatus()?;
        let state = match status {
            WinStatus::Playing => PlaybackState::Playing,
            WinStatus::Paused => PlaybackState::Paused,
            WinStatus::Changing => return Ok(MediaSnapshot::Changing),
            WinStatus::Closed => {
                self.unregister_session();
                return Ok(MediaSnapshot::Idle);
            }
            _ => return Ok(MediaSnapshot::Idle),
        };

        let props_op = session.TryGetMediaPropertiesAsync()?;
        let properties = await_winrt_op(&props_op, WINRT_OP_TIMEOUT)?;
        let title = properties.Title()?.to_string_lossy();
        if title.trim().is_empty() {
            return Ok(MediaSnapshot::Changing);
        }

        let timeline = session.GetTimelineProperties()?;
        let start_ms = (timeline.StartTime()?.duration / TICKS_PER_MILLISECOND).max(0);
        let position_ms = (timeline.Position()?.duration / TICKS_PER_MILLISECOND - start_ms).max(0);
        let duration_ms = (timeline.EndTime()?.duration / TICKS_PER_MILLISECOND - start_ms).max(0);
        let updated_ticks = timeline.LastUpdatedTime()?.universal_time;
        let timeline_updated_unix_ms = if updated_ticks > 0 {
            (updated_ticks / TICKS_PER_MILLISECOND - WINDOWS_TO_UNIX_EPOCH_MS).max(0)
        } else {
            0
        };

        let artist = properties.Artist()?.to_string_lossy();
        let album_artist = properties.AlbumArtist()?.to_string_lossy();
        let subtitle = properties
            .Subtitle()
            .map_or_else(|_| String::new(), |s| s.to_string_lossy());

        let artist = resolve_display_artist(&artist, &album_artist, &subtitle, &title);

        Ok(MediaSnapshot::Track(Track {
            title,
            artist,
            album: properties.AlbumTitle()?.to_string_lossy(),
            state,
            position_ms,
            duration_ms,
            timeline_updated_unix_ms,
            artwork_url: None,
            listen_url: None,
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

#[derive(Debug)]
pub(crate) struct WinRtGuard;

impl Drop for WinRtGuard {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::WinRT::RoUninitialize() };
    }
}
