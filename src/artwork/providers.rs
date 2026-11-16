use std::cmp::Reverse;

use anyhow::Result;
use serde::Deserialize;

use crate::{
    artwork::{
        http::{ActiveHttpCancel, WinHttpClient},
        matching::{
            SearchResult, clean_title, high_resolution, match_score, primary_artist,
            score_candidate,
        },
    },
    config::{ArtworkProvider, is_valid_country_code},
    model::{Track, is_valid_artwork_url, is_valid_track_url},
    platform::{diagnostics, region::system_country_code},
};

const TIDAL_WEB_TOKEN: &str = "CzET4vdadNUFQ5JU";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ArtworkLookupOutcome {
    pub(crate) url: Option<String>,
    pub(crate) track_url: Option<String>,
    pub(crate) provider: Option<ArtworkProvider>,
    pub(crate) had_error: bool,
}

#[derive(Deserialize)]
struct SearchResponse {
    results: Vec<SearchResult>,
}

#[derive(Deserialize)]
struct DeezerResponse {
    #[serde(default)]
    data: Vec<DeezerTrack>,
}

#[derive(Deserialize)]
struct DeezerTrack {
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: Option<DeezerArtist>,
    #[serde(default)]
    album: Option<DeezerAlbum>,
}

#[derive(Deserialize)]
struct DeezerArtist {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct DeezerAlbum {
    #[serde(default)]
    title: String,
    cover_xl: Option<String>,
    cover_big: Option<String>,
}

#[derive(Deserialize)]
struct TidalResponse {
    tracks: Option<TidalTracks>,
}

#[derive(Deserialize)]
struct TidalTracks {
    #[serde(default)]
    items: Vec<TidalTrack>,
}

#[derive(Deserialize)]
struct TidalTrack {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artists: Vec<TidalArtist>,
    album: Option<TidalAlbum>,
}

#[derive(Deserialize)]
struct TidalArtist {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct TidalAlbum {
    #[serde(default)]
    title: String,
    cover: Option<String>,
}

#[derive(Debug)]
pub(crate) struct ArtworkResolver {
    client: WinHttpClient,
}

impl ArtworkResolver {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            client: WinHttpClient::new()?,
        })
    }

    pub(crate) fn lookup_with_config_cancellable(
        &self,
        track: &Track,
        country_override: Option<&str>,
        providers: &[ArtworkProvider],
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> ArtworkLookupOutcome {
        if is_cancelled() || providers.is_empty() {
            return ArtworkLookupOutcome::default();
        }

        let country = match country_override.filter(|c| is_valid_country_code(c)) {
            Some(code) => code,
            None => system_country_code(),
        };

        let terms = build_search_terms(track);
        let mut any_error = false;

        for &provider in providers {
            for term in &terms {
                if is_cancelled() {
                    return ArtworkLookupOutcome::default();
                }
                match self.search_provider(provider, term, track, country, cancel, is_cancelled) {
                    Ok(Some((url, track_url))) => {
                        return ArtworkLookupOutcome {
                            url: Some(url),
                            track_url,
                            provider: Some(provider),
                            had_error: false,
                        };
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if is_cancelled() {
                            return ArtworkLookupOutcome::default();
                        }
                        diagnostics::log_warn(
                            "artwork",
                            &format!("{} lookup failed: {error:#}", provider.short_badge()),
                        );
                        any_error = true;
                        break;
                    }
                }
            }
        }

        ArtworkLookupOutcome {
            url: None,
            track_url: None,
            provider: None,
            had_error: any_error && !is_cancelled(),
        }
    }

    fn search_provider(
        &self,
        provider: ArtworkProvider,
        term: &str,
        track: &Track,
        country_code: &str,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<(String, Option<String>)>> {
        match provider {
            ArtworkProvider::Tidal => {
                self.search_tidal(term, track, country_code, cancel, is_cancelled)
            }
            ArtworkProvider::Deezer => Ok(self
                .search_deezer(term, track, cancel, is_cancelled)?
                .map(|url| (url, None))),
            ArtworkProvider::Itunes => Ok(self
                .search_itunes(term, track, country_code, cancel, is_cancelled)?
                .map(|url| (url, None))),
        }
    }

    fn search_tidal(
        &self,
        term: &str,
        track: &Track,
        country_code: &str,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<(String, Option<String>)>> {
        let response: TidalResponse = self.client.get_json(
            "https://api.tidal.com/v1/search",
            &[
                ("query", term),
                ("limit", "5"),
                ("countryCode", country_code),
            ],
            &[("x-tidal-token", TIDAL_WEB_TOKEN)],
            cancel,
            is_cancelled,
        )?;
        Ok(select_tidal_match(track, response))
    }

    fn search_deezer(
        &self,
        term: &str,
        track: &Track,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<String>> {
        let response: DeezerResponse = self.client.get_json(
            "https://api.deezer.com/search",
            &[("q", term), ("limit", "10")],
            &[],
            cancel,
            is_cancelled,
        )?;
        Ok(select_deezer_match(track, response))
    }

    fn search_itunes(
        &self,
        term: &str,
        track: &Track,
        country_code: &str,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<String>> {
        let response: SearchResponse = self.client.get_json(
            "https://itunes.apple.com/search",
            &[
                ("term", term),
                ("entity", "song"),
                ("limit", "10"),
                ("country", country_code),
            ],
            &[],
            cancel,
            is_cancelled,
        )?;
        Ok(select_itunes_match(track, response))
    }
}

fn build_search_terms(track: &Track) -> Vec<String> {
    let clean = clean_title(&track.title);
    let primary = primary_artist(&track.artist);

    let mut terms = vec![format!("{clean} {primary}")];
    let full_artist_term = format!("{clean} {}", track.artist);
    if !terms.contains(&full_artist_term) {
        terms.push(full_artist_term);
    }
    let raw_term = format!("{} {}", track.title, track.artist);
    if !terms.contains(&raw_term) {
        terms.push(raw_term);
    }
    if !track.album.trim().is_empty() {
        let album_term = format!("{clean} {}", track.album);
        if !terms.contains(&album_term) {
            terms.push(album_term);
        }
    }
    terms
}

fn select_tidal_match(track: &Track, response: TidalResponse) -> Option<(String, Option<String>)> {
    let tracks = response.tracks?;
    tracks
        .items
        .into_iter()
        .filter_map(|candidate| {
            let cand_artist = candidate
                .artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let cand_album = candidate.album.as_ref().map_or("", |a| a.title.as_str());
            let score = score_candidate(track, &candidate.title, &cand_artist, cand_album);
            let track_url = candidate
                .id
                .map(|id| format!("https://tidal.com/browse/track/{id}"))
                .filter(|url| is_valid_track_url(url));
            let cover = candidate
                .album
                .and_then(|a| a.cover)
                .filter(|c| !c.trim().is_empty())
                .map(|c| {
                    format!(
                        "https://resources.tidal.com/images/{}/1280x1280.jpg",
                        c.trim().replace('-', "/")
                    )
                })
                .filter(|url| is_valid_artwork_url(url));
            cover.map(|url| (score, url, track_url))
        })
        .enumerate()
        .filter(|(_, (score, _, _))| *score >= 8)
        .max_by_key(|(idx, (score, _, _))| (*score, Reverse(*idx)))
        .map(|(_, (_, url, track_url))| (url, track_url))
}

fn select_deezer_match(track: &Track, response: DeezerResponse) -> Option<String> {
    response
        .data
        .into_iter()
        .filter_map(|candidate| {
            let cand_artist = candidate.artist.as_ref().map_or("", |a| a.name.as_str());
            let cand_album = candidate.album.as_ref().map_or("", |a| a.title.as_str());
            let score = score_candidate(track, &candidate.title, cand_artist, cand_album);
            let cover = candidate
                .album
                .and_then(|a| {
                    a.cover_xl
                        .filter(|c| !c.trim().is_empty())
                        .or_else(|| a.cover_big.filter(|c| !c.trim().is_empty()))
                })
                .filter(|url| is_valid_artwork_url(url));
            cover.map(|url| (score, url))
        })
        .enumerate()
        .filter(|(_, (score, _))| *score >= 8)
        .max_by_key(|(idx, (score, _))| (*score, Reverse(*idx)))
        .map(|(_, (_, url))| url)
}

fn select_itunes_match(track: &Track, response: SearchResponse) -> Option<String> {
    response
        .results
        .into_iter()
        .filter_map(|candidate| {
            let score = match_score(track, &candidate);
            let cover = candidate
                .artwork_url100
                .filter(|c| !c.trim().is_empty())
                .map(|url| high_resolution(&url))
                .filter(|url| is_valid_artwork_url(url));
            cover.map(|url| (score, url))
        })
        .enumerate()
        .filter(|(_, (score, _))| *score >= 8)
        .max_by_key(|(idx, (score, _))| (*score, Reverse(*idx)))
        .map(|(_, (_, url))| url)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::model::PlaybackState;

    fn sample_track() -> Track {
        Track {
            title: "Get Lucky".into(),
            artist: "Daft Punk".into(),
            album: "Random Access Memories".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        }
    }

    #[test]
    fn deserializes_deezer_response() {
        let json = r#"{
            "data": [
                {
                    "title": "overseas",
                    "artist": { "name": "Lucki" },
                    "album": {
                        "title": "Last Laugh [archive tape]",
                        "cover_xl": "https://cdn-images.dzcdn.net/images/cover/582a0cc292c2e45fe73c8305945d54f4/1000x1000.jpg"
                    }
                }
            ]
        }"#;
        let resp: DeezerResponse = serde_json::from_str(json).expect("should parse");
        assert_eq!(resp.data.len(), 1);
        assert_eq!(resp.data[0].title, "overseas");
        assert_eq!(
            resp.data[0]
                .album
                .as_ref()
                .and_then(|a| a.cover_xl.as_deref()),
            Some(
                "https://cdn-images.dzcdn.net/images/cover/582a0cc292c2e45fe73c8305945d54f4/1000x1000.jpg"
            )
        );
    }

    #[test]
    fn deserializes_and_selects_tidal_1280_and_track_url() {
        let json = r#"{
            "tracks": {
                "items": [
                    {
                        "id": 274954321,
                        "title": "gangster & efendi",
                        "artists": [{ "name": "CANEY030" }, { "name": "Pashanim" }],
                        "album": {
                            "title": "gangster & efendi",
                            "cover": "3f8773ae-8833-46c1-b3bd-ccf38df0e331"
                        }
                    }
                ]
            }
        }"#;
        let resp: TidalResponse = serde_json::from_str(json).expect("should parse");
        let track = Track {
            title: "gangster & efendi".into(),
            artist: "CANEY030, Pashanim".into(),
            album: "gangster & efendi".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 163_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        };
        let (cover_url, track_url) =
            select_tidal_match(&track, resp).expect("tidal match should resolve");
        assert_eq!(
            cover_url,
            "https://resources.tidal.com/images/3f8773ae/8833/46c1/b3bd/ccf38df0e331/1280x1280.jpg"
        );
        assert_eq!(
            track_url.as_deref(),
            Some("https://tidal.com/browse/track/274954321")
        );
    }

    #[test]
    fn tidal_match_without_id_returns_none_track_url() {
        let json = r#"{
            "tracks": {
                "items": [
                    {
                        "title": "Get Lucky",
                        "artists": [{ "name": "Daft Punk" }],
                        "album": {
                            "title": "Random Access Memories",
                            "cover": "3f8773ae-8833-46c1-b3bd-ccf38df0e331"
                        }
                    }
                ]
            }
        }"#;
        let resp: TidalResponse = serde_json::from_str(json).expect("should parse");
        let (cover_url, track_url) =
            select_tidal_match(&sample_track(), resp).expect("tidal match should resolve");
        assert_eq!(
            cover_url,
            "https://resources.tidal.com/images/3f8773ae/8833/46c1/b3bd/ccf38df0e331/1280x1280.jpg"
        );
        assert_eq!(track_url, None);
    }

    #[test]
    fn lookup_with_config_empty_providers_returns_none_immediately() {
        let resolver = ArtworkResolver::new().expect("resolver creation");
        let tr = sample_track();
        let cancel = ActiveHttpCancel::new();
        let running = AtomicBool::new(true);
        let res = resolver.lookup_with_config_cancellable(&tr, None, &[], &cancel, &|| {
            !running.load(Ordering::Relaxed)
        });
        assert_eq!(res, ArtworkLookupOutcome::default());
    }

    #[test]
    fn lookup_with_config_pre_cancelled_returns_no_error() {
        let resolver = ArtworkResolver::new().expect("resolver creation");
        let tr = sample_track();
        let cancel = ActiveHttpCancel::new();
        let res = resolver.lookup_with_config_cancellable(
            &tr,
            Some("US"),
            &[ArtworkProvider::Tidal],
            &cancel,
            &|| true,
        );
        assert_eq!(res, ArtworkLookupOutcome::default());
        assert!(!res.had_error);
    }
}
