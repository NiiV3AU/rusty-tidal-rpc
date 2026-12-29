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
        tidal::TidalCatalog,
    },
    config::{ArtworkProvider, TidalCredentials, is_valid_country_code},
    model::{ArtworkRequest, Track, is_valid_artwork_url},
    platform::{diagnostics, region::system_country_code},
};

pub(crate) const MIN_MATCH_SCORE: u8 = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ArtworkLookupOutcome {
    pub(crate) url: Option<String>,
    pub(crate) track_url: Option<String>,
    pub(crate) provider: Option<ArtworkProvider>,
    pub(crate) error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CoverMatch {
    pub(crate) url: String,
    pub(crate) track_url: Option<String>,
}

/// Everything that stays the same while one track is looked up.
pub(crate) struct LookupScope<'a> {
    pub(crate) track: &'a Track,
    pub(crate) country: &'a str,
    pub(crate) tidal_credentials: Option<&'a TidalCredentials>,
    pub(crate) cancel: &'a ActiveHttpCancel,
    pub(crate) is_cancelled: &'a dyn Fn() -> bool,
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

#[derive(Debug)]
pub(crate) struct ArtworkResolver {
    client: WinHttpClient,
    tidal: TidalCatalog,
}

impl ArtworkResolver {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            client: WinHttpClient::new()?,
            tidal: TidalCatalog::default(),
        })
    }

    pub(crate) fn lookup(
        &self,
        track: &Track,
        request: &ArtworkRequest,
        cancel: &ActiveHttpCancel,
        is_cancelled: &dyn Fn() -> bool,
    ) -> ArtworkLookupOutcome {
        if is_cancelled() || request.providers.is_empty() {
            return ArtworkLookupOutcome::default();
        }

        let country = request
            .country_code
            .as_deref()
            .filter(|code| is_valid_country_code(code))
            .unwrap_or_else(|| system_country_code());
        let scope = LookupScope {
            track,
            country,
            tidal_credentials: request.tidal_credentials.as_ref(),
            cancel,
            is_cancelled,
        };
        let terms = build_search_terms(track);
        let mut first_error = None;

        for &provider in &request.providers {
            for term in &terms {
                if is_cancelled() {
                    return ArtworkLookupOutcome::default();
                }
                match self.search_provider(provider, term, &scope) {
                    Ok(Some(cover)) => {
                        return ArtworkLookupOutcome {
                            url: Some(cover.url),
                            track_url: cover.track_url,
                            provider: Some(provider),
                            error: None,
                        };
                    }
                    Ok(None) => {}
                    Err(error) => {
                        if is_cancelled() {
                            return ArtworkLookupOutcome::default();
                        }
                        let message =
                            format!("{} lookup failed: {error:#}", provider.short_badge());
                        diagnostics::log_warn("artwork", &message);
                        first_error.get_or_insert(message);
                        break;
                    }
                }
            }
        }

        ArtworkLookupOutcome {
            error: first_error.filter(|_| !is_cancelled()),
            ..ArtworkLookupOutcome::default()
        }
    }

    fn search_provider(
        &self,
        provider: ArtworkProvider,
        term: &str,
        scope: &LookupScope<'_>,
    ) -> Result<Option<CoverMatch>> {
        let cover_only = |url| CoverMatch {
            url,
            track_url: None,
        };
        match provider {
            ArtworkProvider::Tidal => self.tidal.search(&self.client, term, scope),
            ArtworkProvider::Deezer => Ok(self.search_deezer(term, scope)?.map(cover_only)),
            ArtworkProvider::Itunes => Ok(self.search_itunes(term, scope)?.map(cover_only)),
        }
    }

    fn search_deezer(&self, term: &str, scope: &LookupScope<'_>) -> Result<Option<String>> {
        let response: DeezerResponse = self.client.get_json(
            "https://api.deezer.com/search",
            &[("q", term), ("limit", "10")],
            &[],
            scope.cancel,
            scope.is_cancelled,
        )?;
        Ok(select_deezer_match(scope.track, response))
    }

    fn search_itunes(&self, term: &str, scope: &LookupScope<'_>) -> Result<Option<String>> {
        let response: SearchResponse = self.client.get_json(
            "https://itunes.apple.com/search",
            &[
                ("term", term),
                ("entity", "song"),
                ("limit", "10"),
                ("country", scope.country),
            ],
            &[],
            scope.cancel,
            scope.is_cancelled,
        )?;
        Ok(select_itunes_match(scope.track, response))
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
        .filter(|(_, (score, _))| *score >= MIN_MATCH_SCORE)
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
        .filter(|(_, (score, _))| *score >= MIN_MATCH_SCORE)
        .max_by_key(|(idx, (score, _))| (*score, Reverse(*idx)))
        .map(|(_, (_, url))| url)
}

#[cfg(test)]
mod tests {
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

    fn sample_request(providers: Vec<ArtworkProvider>) -> ArtworkRequest {
        let track = sample_track();
        ArtworkRequest {
            key: track.key(),
            title: track.title,
            artist: track.artist,
            album: track.album,
            generation: 0,
            country_code: Some("US".to_owned()),
            providers,
            tidal_credentials: None,
        }
    }

    #[test]
    fn lookup_without_providers_returns_none_immediately() {
        let resolver = ArtworkResolver::new().expect("resolver creation");
        let outcome = resolver.lookup(
            &sample_track(),
            &sample_request(Vec::new()),
            &ActiveHttpCancel::new(),
            &|| false,
        );
        assert_eq!(outcome, ArtworkLookupOutcome::default());
    }

    #[test]
    fn cancelled_lookup_returns_no_error() {
        let resolver = ArtworkResolver::new().expect("resolver creation");
        let outcome = resolver.lookup(
            &sample_track(),
            &sample_request(vec![ArtworkProvider::Tidal]),
            &ActiveHttpCancel::new(),
            &|| true,
        );
        assert_eq!(outcome, ArtworkLookupOutcome::default());
    }

    #[test]
    fn lookup_reports_why_a_provider_failed() {
        let resolver = ArtworkResolver::new().expect("resolver creation");
        let outcome = resolver.lookup(
            &sample_track(),
            &sample_request(vec![ArtworkProvider::Tidal]),
            &ActiveHttpCancel::new(),
            &|| false,
        );
        assert_eq!(outcome.url, None);
        assert_eq!(
            outcome.error.as_deref(),
            Some("TIDAL lookup failed: TIDAL Client ID and Secret are not set")
        );
    }
}
