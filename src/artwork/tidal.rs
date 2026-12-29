use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::HashMap,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    artwork::{
        http::{HttpRequest, HttpStatusError, WinHttpClient},
        matching::score_candidate,
        providers::{CoverMatch, LookupScope, MIN_MATCH_SCORE},
    },
    config::{Secret, TidalCredentials},
    model::{Track, is_valid_artwork_url, is_valid_track_url},
};

const TOKEN_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
const SEARCH_URL: &str = "https://openapi.tidal.com/v2/searchResults";
const SEARCH_INCLUDES: &str = "tracks.artists,tracks.albums.coverArt";
const TOKEN_EXPIRY_MARGIN: Duration = Duration::from_secs(60);
const PREFERRED_COVER_WIDTH: u32 = 1280;

#[derive(Debug)]
struct AccessToken {
    value: Secret,
    credentials: TidalCredentials,
    valid_until: Instant,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

/// Catalog search through the official TIDAL API with the client credentials flow.
#[derive(Debug, Default)]
pub(crate) struct TidalCatalog {
    token: RefCell<Option<AccessToken>>,
}

impl TidalCatalog {
    pub(crate) fn search(
        &self,
        http: &WinHttpClient,
        term: &str,
        scope: &LookupScope<'_>,
    ) -> Result<Option<CoverMatch>> {
        let credentials = scope
            .tidal_credentials
            .context("TIDAL Client ID and Secret are not set")?;
        let (token, reused) = self.access_token(http, credentials, scope)?;
        let mut result = request_search(http, term, &token, scope);
        if reused && has_status(&result, &[401]) {
            self.token.take();
            let (token, _) = self.access_token(http, credentials, scope)?;
            result = request_search(http, term, &token, scope);
        }
        Ok(select_match(scope.track, &result?))
    }

    /// Returns a valid token and whether it comes from an earlier lookup.
    fn access_token(
        &self,
        http: &WinHttpClient,
        credentials: &TidalCredentials,
        scope: &LookupScope<'_>,
    ) -> Result<(Secret, bool)> {
        if let Some(token) = self.token.borrow().as_ref()
            && token.credentials == *credentials
            && Instant::now() < token.valid_until
        {
            return Ok((token.value.clone(), true));
        }

        let requested_at = Instant::now();
        let authorization = basic_authorization(credentials);
        let response: Result<TokenResponse> = http.fetch_json(
            &HttpRequest {
                url: TOKEN_URL,
                query: &[],
                headers: &[
                    ("Authorization", &authorization),
                    ("Content-Type", "application/x-www-form-urlencoded"),
                ],
                form: Some("grant_type=client_credentials"),
            },
            scope.cancel,
            scope.is_cancelled,
        );
        if has_status(&response, &[400, 401]) {
            anyhow::bail!("TIDAL rejected the Client ID or Secret");
        }
        let response = response?;
        let value = Secret::new(response.access_token);
        let lifetime = Duration::from_secs(response.expires_in).saturating_sub(TOKEN_EXPIRY_MARGIN);
        self.token.replace(Some(AccessToken {
            value: value.clone(),
            credentials: credentials.clone(),
            valid_until: requested_at + lifetime,
        }));
        Ok((value, false))
    }
}

fn request_search(
    http: &WinHttpClient,
    term: &str,
    token: &Secret,
    scope: &LookupScope<'_>,
) -> Result<SearchDocument> {
    http.fetch_json(
        &HttpRequest {
            url: SEARCH_URL,
            query: &[
                ("filter[query]", term),
                ("countryCode", scope.country),
                ("include", SEARCH_INCLUDES),
            ],
            headers: &[
                ("Authorization", &format!("Bearer {}", token.expose())),
                ("Accept", "application/vnd.api+json"),
            ],
            form: None,
        },
        scope.cancel,
        scope.is_cancelled,
    )
}

fn has_status<T>(result: &Result<T>, expected: &[u32]) -> bool {
    result.as_ref().is_err_and(|error| {
        error
            .downcast_ref::<HttpStatusError>()
            .is_some_and(|error| expected.contains(&error.status))
    })
}

fn basic_authorization(credentials: &TidalCredentials) -> String {
    let pair = format!(
        "{}:{}",
        credentials.client_id,
        credentials.client_secret.expose()
    );
    format!("Basic {}", encode_base64(pair.as_bytes()))
}

fn encode_base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let bits = (0..3).fold(0usize, |bits, idx| {
            bits << 8 | usize::from(chunk.get(idx).copied().unwrap_or(0))
        });
        for position in 0..4 {
            if position <= chunk.len() {
                let index = bits >> (18 - 6 * position) & 0x3F;
                out.push(char::from(ALPHABET[index]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[derive(Deserialize)]
struct SearchDocument {
    #[serde(default)]
    data: Vec<Resource>,
    #[serde(default)]
    included: Vec<Resource>,
}

#[derive(Deserialize)]
struct Resource {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    attributes: Attributes,
    #[serde(default)]
    relationships: HashMap<String, Relationship>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Attributes {
    title: String,
    name: String,
    files: Vec<ArtworkFile>,
    external_links: Vec<ExternalLink>,
}

#[derive(Deserialize)]
struct ArtworkFile {
    href: String,
    meta: Option<ArtworkFileMeta>,
}

#[derive(Deserialize)]
struct ArtworkFileMeta {
    width: u32,
}

#[derive(Deserialize)]
struct ExternalLink {
    href: String,
    meta: ExternalLinkMeta,
}

#[derive(Deserialize)]
struct ExternalLinkMeta {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Relationship {
    #[serde(default)]
    data: Linkage,
}

#[derive(Default, Deserialize)]
#[serde(untagged)]
enum Linkage {
    Many(Vec<ResourceId>),
    One(ResourceId),
    #[default]
    Empty,
}

#[derive(Deserialize)]
struct ResourceId {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Resource {
    fn linked(&self, relationship: &str) -> &[ResourceId] {
        match self
            .relationships
            .get(relationship)
            .map(|relationship| &relationship.data)
        {
            Some(Linkage::Many(ids)) => ids,
            Some(Linkage::One(id)) => std::slice::from_ref(id),
            Some(Linkage::Empty) | None => &[],
        }
    }

    fn cover_url(&self) -> Option<String> {
        self.attributes
            .files
            .iter()
            .filter(|file| is_valid_artwork_url(&file.href))
            .max_by_key(|file| {
                let width = file.meta.as_ref().map_or(0, |meta| meta.width);
                if width <= PREFERRED_COVER_WIDTH {
                    (true, i64::from(width))
                } else {
                    (false, -i64::from(width))
                }
            })
            .map(|file| file.href.clone())
    }

    fn track_url(&self) -> Option<String> {
        self.attributes
            .external_links
            .iter()
            .find(|link| link.meta.kind == "TIDAL_SHARING")
            .map(|link| link.href.clone())
            .filter(|url| is_valid_track_url(url))
            .or_else(|| {
                Some(format!("https://tidal.com/browse/track/{}", self.id))
                    .filter(|url| is_valid_track_url(url))
            })
    }
}

fn select_match(track: &Track, document: &SearchDocument) -> Option<CoverMatch> {
    let included: HashMap<(&str, &str), &Resource> = document
        .included
        .iter()
        .map(|resource| ((resource.kind.as_str(), resource.id.as_str()), resource))
        .collect();
    let resolve = |id: &ResourceId| included.get(&(id.kind.as_str(), id.id.as_str())).copied();

    document
        .data
        .iter()
        .flat_map(|results| results.linked("tracks"))
        .filter_map(resolve)
        .flat_map(|candidate| {
            let artists = candidate
                .linked("artists")
                .iter()
                .filter_map(resolve)
                .map(|artist| artist.attributes.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            candidate
                .linked("albums")
                .iter()
                .filter_map(resolve)
                .filter_map(|album| {
                    let url = album
                        .linked("coverArt")
                        .iter()
                        .filter_map(resolve)
                        .find_map(Resource::cover_url)?;
                    let score = score_candidate(
                        track,
                        &candidate.attributes.title,
                        &artists,
                        &album.attributes.title,
                    );
                    Some((
                        score,
                        CoverMatch {
                            url,
                            track_url: candidate.track_url(),
                        },
                    ))
                })
                .collect::<Vec<_>>()
        })
        .enumerate()
        .filter(|(_, (score, _))| *score >= MIN_MATCH_SCORE)
        .max_by_key(|(idx, (score, _))| (*score, Reverse(*idx)))
        .map(|(_, (_, cover))| cover)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PlaybackState;

    const SEARCH_RESPONSE: &str = r#"{
        "data": [{
            "id": "opaque",
            "type": "searchResults",
            "relationships": {
                "tracks": {
                    "data": [
                        { "id": "1", "type": "tracks" },
                        { "id": "2", "type": "tracks" },
                        { "id": "404", "type": "tracks" }
                    ],
                    "links": { "self": "/searchResults/opaque/relationships/tracks" }
                }
            }
        }],
        "included": [
            {
                "id": "1",
                "type": "tracks",
                "attributes": { "title": "Unrelated", "duration": "PT2M58S" },
                "relationships": {
                    "artists": { "data": [{ "id": "11", "type": "artists" }] },
                    "albums": { "data": [{ "id": "21", "type": "albums" }] }
                }
            },
            {
                "id": "2",
                "type": "tracks",
                "attributes": {
                    "title": "gangster & efendi",
                    "externalLinks": [
                        { "href": "https://tidal.com/browse/track/2", "meta": { "type": "TIDAL_SHARING" } }
                    ]
                },
                "relationships": {
                    "artists": { "data": [
                        { "id": "11", "type": "artists" },
                        { "id": "12", "type": "artists" }
                    ] },
                    "albums": { "data": [{ "id": "21", "type": "albums" }] },
                    "replacement": { "data": null }
                }
            },
            { "id": "11", "type": "artists", "attributes": { "name": "CANEY030" } },
            { "id": "12", "type": "artists", "attributes": { "name": "Pashanim" } },
            {
                "id": "21",
                "type": "albums",
                "attributes": { "title": "gangster & efendi" },
                "relationships": { "coverArt": { "data": [{ "id": "31", "type": "artworks" }] } }
            },
            {
                "id": "31",
                "type": "artworks",
                "attributes": {
                    "mediaType": "IMAGE",
                    "files": [
                        { "href": "https://resources.tidal.com/images/a/3000x3000.jpg", "meta": { "width": 3000, "height": 3000 } },
                        { "href": "https://resources.tidal.com/images/a/1280x1280.jpg", "meta": { "width": 1280, "height": 1280 } },
                        { "href": "https://resources.tidal.com/images/a/80x80.jpg", "meta": { "width": 80, "height": 80 } }
                    ]
                }
            }
        ]
    }"#;

    fn sample_track() -> Track {
        Track {
            title: "gangster & efendi".into(),
            artist: "CANEY030, Pashanim".into(),
            album: "gangster & efendi".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 163_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
            listen_url: None,
        }
    }

    #[test]
    fn search_response_resolves_cover_and_track_url() {
        let document = serde_json::from_str(SEARCH_RESPONSE).expect("response parses");
        let cover = select_match(&sample_track(), &document).expect("track should match");
        assert_eq!(
            cover.url,
            "https://resources.tidal.com/images/a/1280x1280.jpg"
        );
        assert_eq!(
            cover.track_url.as_deref(),
            Some("https://tidal.com/browse/track/2")
        );
    }

    #[test]
    fn search_response_without_matches_yields_nothing() {
        for json in [
            r#"{"data":[]}"#,
            r#"{"data":[{"id":"x","type":"searchResults"}],"included":[]}"#,
        ] {
            let document = serde_json::from_str(json).expect("response parses");
            assert_eq!(select_match(&sample_track(), &document), None);
        }
    }

    #[test]
    fn cover_falls_back_to_the_smallest_oversized_file() {
        let artwork: Resource = serde_json::from_str(
            r#"{"id":"1","type":"artworks","attributes":{"files":[
                {"href":"https://resources.tidal.com/a/4000.jpg","meta":{"width":4000,"height":4000}},
                {"href":"https://resources.tidal.com/a/2000.jpg","meta":{"width":2000,"height":2000}}
            ]}}"#,
        )
        .expect("resource parses");
        assert_eq!(
            artwork.cover_url().as_deref(),
            Some("https://resources.tidal.com/a/2000.jpg")
        );
    }

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (plain, encoded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode_base64(plain.as_bytes()), encoded);
        }
        assert_eq!(encode_base64(&[0xFB, 0xFF, 0xBF]), "+/+/");
    }
}
