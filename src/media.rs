use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as WinStatus,
};
use windows_future::{AsyncOperationCompletedHandler, IAsyncOperation};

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlaybackState {
    Playing,
    Paused,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(clippy::enum_variant_names)]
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
        let elapsed = if self.state == PlaybackState::Playing && self.timeline_updated_unix_ms > 0 {
            (now_ms - self.timeline_updated_unix_ms).max(0)
        } else {
            0
        };
        (self.position_ms + elapsed).clamp(0, self.duration_ms.max(0))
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
            if !source_id.to_string().to_ascii_lowercase().contains("tidal") {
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

    pub(crate) fn current(&mut self) -> Result<Option<Track>> {
        let _ = self.sync_session();
        let Some(session) = &self.active_session else {
            return Ok(None);
        };

        let Ok(playback) = session.GetPlaybackInfo() else {
            self.unregister_session();
            return Ok(None);
        };

        let mut status = playback.PlaybackStatus()?;
        if status == WinStatus::Changing {
            for _ in 0..3 {
                thread::sleep(Duration::from_millis(50));
                if let Ok(info) = session.GetPlaybackInfo()
                    && let Ok(new_status) = info.PlaybackStatus()
                    && new_status != WinStatus::Changing
                {
                    status = new_status;
                    break;
                }
            }
        }

        let state = match status {
            WinStatus::Playing => PlaybackState::Playing,
            WinStatus::Paused => PlaybackState::Paused,
            WinStatus::Closed => {
                self.unregister_session();
                return Ok(None);
            }
            _ => return Ok(None),
        };

        let props_op = session.TryGetMediaPropertiesAsync()?;
        let mut properties = await_winrt_op(&props_op, WINRT_OP_TIMEOUT)?;
        let mut title = properties.Title()?.to_string();
        if title.trim().is_empty() {
            for _ in 0..3 {
                thread::sleep(Duration::from_millis(50));
                if let Ok(async_op) = session.TryGetMediaPropertiesAsync()
                    && let Ok(props) = await_winrt_op(&async_op, WINRT_OP_TIMEOUT)
                    && let Ok(t) = props.Title()
                {
                    let s = t.to_string();
                    if !s.trim().is_empty() {
                        title = s;
                        properties = props;
                        break;
                    }
                }
            }
        }
        if title.trim().is_empty() {
            return Ok(None);
        }

        let timeline = session.GetTimelineProperties()?;
        let start_ms = (timeline.StartTime()?.Duration / TICKS_PER_MILLISECOND).max(0);
        let position_ms = (timeline.Position()?.Duration / TICKS_PER_MILLISECOND - start_ms).max(0);
        let duration_ms = (timeline.EndTime()?.Duration / TICKS_PER_MILLISECOND - start_ms).max(0);
        let updated_ticks = timeline.LastUpdatedTime()?.UniversalTime;
        let timeline_updated_unix_ms = if updated_ticks > 0 {
            (updated_ticks / TICKS_PER_MILLISECOND - WINDOWS_TO_UNIX_EPOCH_MS).max(0)
        } else {
            0
        };

        let artist = properties.Artist()?.to_string();
        let album_artist = properties.AlbumArtist()?.to_string();
        let subtitle = properties.Subtitle().map_or_default(|s| s.to_string());

        let artist = resolve_display_artist(&artist, &album_artist, &subtitle, &title);

        Ok(Some(Track {
            title,
            artist,
            album: properties.AlbumTitle()?.to_string(),
            state,
            position_ms,
            duration_ms,
            timeline_updated_unix_ms,
            artwork_url: None,
        }))
    }
}

fn strip_feat_prefix(s: &str) -> &str {
    const PREFIXES: [&str; 5] = ["feat. ", "feat ", "ft. ", "ft ", "with "];
    for prefix in PREFIXES {
        if s.get(..prefix.len())
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(prefix))
        {
            return s[prefix.len()..].trim_start();
        }
    }
    s
}

pub(crate) fn resolve_display_artist(
    artist: &str,
    album_artist: &str,
    subtitle: &str,
    title: &str,
) -> String {
    let mut resolved = artist.trim().to_string();

    let norm_album_artist = album_artist.trim().to_lowercase();
    let is_generic = norm_album_artist == "various artists"
        || norm_album_artist == "various"
        || norm_album_artist == "soundtrack"
        || norm_album_artist.is_empty();

    if !is_generic
        && !resolved.is_empty()
        && album_artist
            .to_lowercase()
            .contains(&resolved.to_lowercase())
        && count_artist_separators(album_artist) > count_artist_separators(&resolved)
    {
        resolved = album_artist.trim().to_string();
    }

    let sub = subtitle.trim();
    if !sub.is_empty() && !resolved.to_lowercase().contains(&sub.to_lowercase()) {
        let sub_clean = strip_feat_prefix(sub);
        if !sub_clean.is_empty() && !resolved.to_lowercase().contains(&sub_clean.to_lowercase()) {
            resolved = format!("{resolved} feat. {sub_clean}");
        }
    }

    if let Some(featured) = extract_featured_from_title(title)
        && !resolved.to_lowercase().contains(&featured.to_lowercase())
    {
        resolved = format!("{resolved} feat. {featured}");
    }

    if resolved.is_empty() {
        album_artist.trim().to_string()
    } else {
        resolved
    }
}

pub(crate) fn count_artist_separators(s: &str) -> usize {
    s.chars()
        .filter(|c| *c == ',' || *c == '&' || *c == '/')
        .count()
}

pub(crate) fn extract_featured_from_title(title: &str) -> Option<String> {
    const MARKERS: [&str; 5] = ["feat. ", "feat ", "ft. ", "ft ", "with "];

    for (start, ch) in title.char_indices() {
        if ch == '(' || ch == '[' {
            let sub = &title[start + ch.len_utf8()..];
            let sub_lower = sub.to_ascii_lowercase();
            for marker in MARKERS {
                if let Some(pos) = sub_lower.find(marker) {
                    let before_marker = &sub[..pos];
                    if before_marker.contains(')') || before_marker.contains(']') {
                        continue;
                    }
                    let after = &sub[pos + marker.len()..];
                    let end = after.find(&[')', ']'][..]).unwrap_or(after.len());
                    let feat = after[..end].trim();
                    if !feat.is_empty() {
                        return Some(feat.to_string());
                    }
                }
            }
        }
    }
    None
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

    #[test]
    fn multi_artist_resolved_from_album_artist_when_more_complete() {
        let artist = "Lil Yachty";
        let album_artist = "Lil Yachty, Veeze, Babyface Ray";
        let resolved = resolve_display_artist(artist, album_artist, "", "Sorry Not Sorry");
        assert_eq!(resolved, "Lil Yachty, Veeze, Babyface Ray");
    }

    #[test]
    fn multi_artist_resolved_from_title_when_featured() {
        let artist = "Lil Yachty";
        let album_artist = "Lil Yachty";
        let resolved = resolve_display_artist(
            artist,
            album_artist,
            "",
            "Sorry Not Sorry (feat. Veeze & Babyface Ray)",
        );
        assert_eq!(resolved, "Lil Yachty feat. Veeze & Babyface Ray");
    }

    #[test]
    fn multi_artist_resolved_from_subtitle() {
        let artist = "Artist 1";
        let album_artist = "Artist 1";
        let resolved =
            resolve_display_artist(artist, album_artist, "feat. Artist 2, Artist 3", "Song");
        assert_eq!(resolved, "Artist 1 feat. Artist 2, Artist 3");
    }

    #[test]
    fn generic_compilation_album_artist_ignored() {
        let artist = "Daft Punk";
        let album_artist = "Various Artists";
        let resolved = resolve_display_artist(artist, album_artist, "", "Get Lucky");
        assert_eq!(resolved, "Daft Punk");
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
        };
        assert_eq!(track.effective_position_ms(100_000), 5_000);

        track.timeline_updated_unix_ms = -1;
        assert_eq!(track.effective_position_ms(100_000), 5_000);
    }

    #[test]
    fn multi_artist_resolved_from_subtitle_case_insensitive() {
        let artist = "Artist 1";
        let album_artist = "Artist 1";
        let resolved = resolve_display_artist(artist, album_artist, "Feat. Artist 2", "Song");
        assert_eq!(resolved, "Artist 1 feat. Artist 2");
    }

    #[test]
    fn extract_featured_with_turkish_and_german_unicode() {
        assert_eq!(
            extract_featured_from_title("Song (İSTANBUL Remix feat. Pashanim)"),
            Some("Pashanim".to_string())
        );
        assert_eq!(
            extract_featured_from_title("Track (GROẞSTADT [feat. Artist])"),
            Some("Artist".to_string())
        );
    }

    #[test]
    fn extract_featured_with_multiple_brackets() {
        assert_eq!(
            extract_featured_from_title("Song (Live) (feat. Veeze)"),
            Some("Veeze".to_string())
        );
        assert_eq!(
            extract_featured_from_title("Song (Remastered) (feat. Artist)"),
            Some("Artist".to_string())
        );
    }

    #[test]
    fn resolve_display_artist_does_not_overwrite_unrelated_guest_artist() {
        let resolved =
            resolve_display_artist("Guest Artist", "Tyler, The Creator", "", "Album Track");
        assert_eq!(resolved, "Guest Artist");
    }
}
