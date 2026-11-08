use std::{
    num::NonZeroUsize,
    sync::{
        Arc,
        mpsc::{SyncSender, sync_channel},
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Result;
use lru::LruCache;
use reqwest::blocking::Client;
use serde::Deserialize;

use crate::media::{PlaybackState, Track, TrackKey};

const CACHE_CAPACITY: usize = 500;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const TIDAL_WEB_TOKEN: &str = "CzET4vdadNUFQ5JU";

fn system_country_code() -> String {
    windows::Globalization::GeographicRegion::new()
        .and_then(|region| region.CodeTwoLetter())
        .map_or_else(|_| "US".to_string(), |code| code.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkRequest {
    pub(crate) key: TrackKey,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkResult {
    pub(crate) key: TrackKey,
    pub(crate) url: Option<String>,
}

pub(crate) struct ArtworkWorker {
    request_tx: Option<SyncSender<ArtworkRequest>>,
    worker_handle: Option<JoinHandle<()>>,
}

impl ArtworkWorker {
    pub(crate) fn spawn<F>(on_resolved: F) -> Result<Self>
    where
        F: Fn(ArtworkResult) + Send + Sync + 'static,
    {
        let (request_tx, request_rx) = sync_channel::<ArtworkRequest>(32);
        let resolver = ArtworkResolver::new()?;
        let callback = Arc::new(on_resolved);

        let handle = Builder::new()
            .name("tidal-artwork-resolver".into())
            .spawn(move || {
                while let Ok(mut request) = request_rx.recv() {
                    while let Ok(newer) = request_rx.try_recv() {
                        request = newer;
                    }
                    let dummy_track = Track {
                        title: request.title,
                        artist: request.artist,
                        album: request.album,
                        state: PlaybackState::Playing,
                        position_ms: 0,
                        duration_ms: 0,
                        timeline_updated_unix_ms: 0,
                        artwork_url: None,
                    };
                    let url = resolver.lookup(&dummy_track);
                    callback(ArtworkResult {
                        key: request.key,
                        url,
                    });
                }
            })?;

        Ok(Self {
            request_tx: Some(request_tx),
            worker_handle: Some(handle),
        })
    }

    pub(crate) fn request(&self, request: ArtworkRequest) -> bool {
        if let Some(tx) = &self.request_tx {
            tx.try_send(request).is_ok()
        } else {
            false
        }
    }
}

impl Drop for ArtworkWorker {
    fn drop(&mut self) {
        drop(self.request_tx.take());
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    results: Vec<SearchResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchResult {
    #[serde(default)]
    pub(crate) track_name: String,
    #[serde(default)]
    pub(crate) artist_name: String,
    #[serde(default)]
    pub(crate) collection_name: String,
    pub(crate) artwork_url100: Option<String>,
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

#[derive(Clone, Debug)]
struct CacheEntry {
    url: Option<String>,
    inserted_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CacheLookup {
    Hit(Option<String>),
    Miss,
}

pub(crate) struct ArtworkResolver {
    client: Client,
    cache: LruCache<TrackKey, CacheEntry>,
}

impl ArtworkResolver {
    pub(crate) fn new() -> Result<Self> {
        let capacity = NonZeroUsize::new(CACHE_CAPACITY).expect("CACHE_CAPACITY must be non-zero");
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("tidal-discord-rpc/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(5))
                .build()?,
            cache: LruCache::new(capacity),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: usize) -> Result<Self> {
        let cap = NonZeroUsize::new(capacity).expect("capacity must be non-zero");
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("tidal-discord-rpc/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(5))
                .build()?,
            cache: LruCache::new(cap),
        })
    }

    pub(crate) fn insert_cached(&mut self, key: TrackKey, url: Option<String>) {
        self.cache.put(
            key,
            CacheEntry {
                url,
                inserted_at: Instant::now(),
            },
        );
    }

    pub(crate) fn get_cached(&mut self, key: &TrackKey) -> CacheLookup {
        if let Some(entry) = self.cache.get(key) {
            if let Some(url) = &entry.url {
                return CacheLookup::Hit(Some(url.clone()));
            }
            if entry.inserted_at.elapsed() < NEGATIVE_CACHE_TTL {
                return CacheLookup::Hit(None);
            }
        }
        CacheLookup::Miss
    }

    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub(crate) fn lookup(&self, track: &Track) -> Option<String> {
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

        let country = system_country_code();

        // Tier 1: TIDAL Search API (exact catalog match for what is playing on TIDAL)
        for term in &terms {
            match self.search_tidal(term, track, &country) {
                Ok(Some(url)) => return Some(url),
                Ok(None) => {}
                Err(_) => break,
            }
        }

        // Tier 2: Deezer API (broad catalog, covers indie/mixtapes/rap without auth tokens)
        for term in &terms {
            match self.search_deezer(term, track) {
                Ok(Some(url)) => return Some(url),
                Ok(None) => {}
                Err(_) => break,
            }
        }

        // Tier 3: Apple Music / iTunes API (legacy fallback)
        for term in &terms {
            match self.search_itunes(term, track, &country) {
                Ok(Some(url)) => return Some(url),
                Ok(None) => {}
                Err(_) => break,
            }
        }

        None
    }

    fn search_tidal(
        &self,
        term: &str,
        track: &Track,
        country_code: &str,
    ) -> Result<Option<String>> {
        let response = self
            .client
            .get("https://api.tidal.com/v1/search")
            .header("x-tidal-token", TIDAL_WEB_TOKEN)
            .query(&[
                ("query", term),
                ("limit", "5"),
                ("countryCode", country_code),
            ])
            .send()?
            .error_for_status()?
            .json::<TidalResponse>()?;

        let Some(tracks) = response.tracks else {
            return Ok(None);
        };

        let best = tracks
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
                let cover = candidate.album.and_then(|a| a.cover);
                cover.map(|c| (score, c))
            })
            .filter(|(score, _)| *score >= 8)
            .max_by_key(|(score, _)| *score);

        Ok(best.map(|(_, cover)| {
            format!(
                "https://resources.tidal.com/images/{}/640x640.jpg",
                cover.replace('-', "/")
            )
        }))
    }

    fn search_deezer(&self, term: &str, track: &Track) -> Result<Option<String>> {
        let response = self
            .client
            .get("https://api.deezer.com/search")
            .query(&[("q", term), ("limit", "10")])
            .send()?
            .error_for_status()?
            .json::<DeezerResponse>()?;

        let best = response
            .data
            .into_iter()
            .filter_map(|candidate| {
                let cand_artist = candidate.artist.as_ref().map_or("", |a| a.name.as_str());
                let cand_album = candidate.album.as_ref().map_or("", |a| a.title.as_str());
                let score = score_candidate(track, &candidate.title, cand_artist, cand_album);
                let cover = candidate.album.and_then(|a| a.cover_xl.or(a.cover_big));
                cover.map(|url| (score, url))
            })
            .filter(|(score, _)| *score >= 8)
            .max_by_key(|(score, _)| *score);

        Ok(best.map(|(_, url)| url))
    }

    fn search_itunes(
        &self,
        term: &str,
        track: &Track,
        country_code: &str,
    ) -> Result<Option<String>> {
        let response = self
            .client
            .get("https://itunes.apple.com/search")
            .query(&[
                ("term", term),
                ("entity", "song"),
                ("limit", "10"),
                ("country", country_code),
            ])
            .send()?
            .error_for_status()?
            .json::<SearchResponse>()?;

        let best = response
            .results
            .into_iter()
            .filter_map(|candidate| {
                let score = match_score(track, &candidate);
                candidate.artwork_url100.map(|url| (score, url))
            })
            .filter(|(score, _)| *score >= 8)
            .max_by_key(|(score, _)| *score);

        Ok(best.map(|(_, url)| high_resolution(&url)))
    }
}

pub(crate) fn clean_title(title: &str) -> String {
    let mut clean = title.to_string();
    while let Some(start) = clean.find('(') {
        if let Some(end) = clean[start..].find(')') {
            clean.replace_range(start..=(start + end), " ");
        } else {
            break;
        }
    }
    while let Some(start) = clean.find('[') {
        if let Some(end) = clean[start..].find(']') {
            clean.replace_range(start..=(start + end), " ");
        } else {
            break;
        }
    }
    if let Some((base, _)) = clean.split_once(" - ") {
        clean = base.to_string();
    }
    clean.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn primary_artist(artist: &str) -> String {
    let separators = [
        ",", "&", " feat. ", " feat ", " ft. ", " ft ", "/", " x ", " + ", " with ",
    ];
    let mut first = artist;
    for sep in separators {
        if let Some((head, _)) = first.split_once(sep) {
            first = head.trim();
        }
    }
    first.to_string()
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

pub(crate) fn artist_compatible(
    track_artist: &str,
    track_title: &str,
    cand_artist: &str,
    cand_title: &str,
) -> bool {
    let track_tokens = extract_artist_tokens(track_artist, track_title);
    let cand_tokens = extract_artist_tokens(cand_artist, cand_title);
    if track_tokens.is_empty() || cand_tokens.is_empty() {
        return false;
    }
    track_tokens.iter().any(|token| cand_tokens.contains(token))
}

pub(crate) fn extract_artist_tokens(artist: &str, title: &str) -> Vec<String> {
    let mut raw_parts = vec![artist.to_string()];
    let separators = [
        ",", "&", " feat. ", " feat ", " ft. ", " ft ", "/", " x ", " + ", " with ", " vs ",
        " vs. ",
    ];
    for sep in separators {
        raw_parts = raw_parts
            .into_iter()
            .flat_map(|p| {
                p.split(sep)
                    .map(str::trim)
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    for open_char in ['(', '['] {
        if let Some(idx) = title.find(open_char) {
            let sub = &title[idx..];
            for feat_marker in ["feat.", "feat ", "ft.", "ft ", "with "] {
                if let Some(pos) = sub.to_lowercase().find(feat_marker) {
                    let after = &sub[pos + feat_marker.len()..];
                    let end = after.find(&[')', ']'][..]).unwrap_or(after.len());
                    let feat_part = &after[..end];
                    for p in feat_part.split(&[',', '&', '/'][..]) {
                        raw_parts.push(p.trim().to_string());
                    }
                }
            }
        }
    }
    raw_parts
        .into_iter()
        .map(|p| normalize(&p))
        .filter(|p| !p.is_empty())
        .collect()
}

fn album_compatible(track_album: &str, candidate_album: &str) -> bool {
    let norm_track = normalize(track_album);
    let norm_cand = normalize(candidate_album);
    if norm_track.is_empty() || norm_cand.is_empty() {
        return false;
    }
    if norm_track == norm_cand {
        return true;
    }

    let base_cand = candidate_album
        .split(&['(', '[', '-'][..])
        .next()
        .unwrap_or(candidate_album);
    if normalize(base_cand) == norm_track {
        return true;
    }

    let base_track = track_album
        .split(&['(', '[', '-'][..])
        .next()
        .unwrap_or(track_album);
    if normalize(base_track) == norm_cand {
        return true;
    }
    false
}

pub(crate) fn score_candidate(
    track: &Track,
    cand_title: &str,
    cand_artist: &str,
    cand_album: &str,
) -> u8 {
    let mut score = 0;

    let norm_track_title = normalize(&track.title);
    let norm_cand_title = normalize(cand_title);
    let clean_track_title = normalize(&clean_title(&track.title));
    let clean_cand_title = normalize(&clean_title(cand_title));

    if norm_track_title == norm_cand_title
        || (!clean_track_title.is_empty() && clean_track_title == clean_cand_title)
    {
        score += 6;
    } else if (!clean_track_title.is_empty() && norm_cand_title.starts_with(&clean_track_title))
        || (!clean_cand_title.is_empty() && norm_track_title.starts_with(&clean_cand_title))
    {
        score += 5;
    }

    if artist_compatible(&track.artist, &track.title, cand_artist, cand_title) {
        score += 4;
    }
    if album_compatible(&track.album, cand_album) {
        score += 3;
    }
    score
}

pub(crate) fn match_score(track: &Track, candidate: &SearchResult) -> u8 {
    score_candidate(
        track,
        &candidate.track_name,
        &candidate.artist_name,
        &candidate.collection_name,
    )
}

fn high_resolution(url: &str) -> String {
    url.replace("/100x100bb.", "/600x600bb.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::PlaybackState;

    fn track() -> Track {
        Track {
            title: "Get Lucky".into(),
            artist: "Daft Punk".into(),
            album: "Random Access Memories".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        }
    }

    #[test]
    fn accepts_featured_artist_and_exact_album() {
        let candidate = SearchResult {
            track_name: "Get Lucky".into(),
            artist_name: "Daft Punk, Pharrell Williams & Nile Rodgers".into(),
            collection_name: "Random Access Memories".into(),
            artwork_url100: None,
        };
        assert_eq!(match_score(&track(), &candidate), 13);
    }

    #[test]
    fn rejects_unrelated_song() {
        let candidate = SearchResult {
            track_name: "Around the World".into(),
            artist_name: "Daft Punk".into(),
            collection_name: "Homework".into(),
            artwork_url100: None,
        };
        assert!(match_score(&track(), &candidate) < 8);
    }

    #[test]
    fn short_artist_names_do_not_match_unrelated_substrings() {
        let track_a = Track {
            title: "Song".into(),
            artist: "A".into(),
            album: "Album".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        };
        let candidate_daft = SearchResult {
            track_name: "Song".into(),
            artist_name: "Daft Punk".into(),
            collection_name: "Album".into(),
            artwork_url100: None,
        };
        assert!(!artist_compatible(
            &track_a.artist,
            &track_a.title,
            &candidate_daft.artist_name,
            &candidate_daft.track_name,
        ));
        assert!(match_score(&track_a, &candidate_daft) < 10);
    }

    #[test]
    fn matches_song_with_featured_artists_in_title_and_artist() {
        let track = Track {
            title: "Sorry Not Sorry (feat. Veeze)".into(),
            artist: "Lil Yachty".into(),
            album: "Sorry Not Sorry - Single".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 1,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        };
        let candidate = SearchResult {
            track_name: "Sorry Not Sorry".into(),
            artist_name: "Lil Yachty & Veeze".into(),
            collection_name: "Sorry Not Sorry - Single".into(),
            artwork_url100: Some("http://example.com/cover.jpg".into()),
        };
        assert!(match_score(&track, &candidate) >= 8);
    }

    #[test]
    fn clean_title_strips_brackets_and_suffixes() {
        assert_eq!(
            clean_title("Sorry Not Sorry (feat. Veeze)"),
            "Sorry Not Sorry"
        );
        assert_eq!(
            clean_title("Track Name [Deluxe Edition] - Remastered 2021"),
            "Track Name"
        );
    }

    #[test]
    fn album_with_deluxe_bracket_matches_clean_album() {
        assert!(album_compatible(
            "Random Access Memories",
            "Random Access Memories (10th Anniversary Edition)"
        ));
    }

    #[test]
    fn lru_cache_evicts_oldest_when_capacity_reached() {
        let mut resolver = ArtworkResolver::with_capacity(2).unwrap();
        let k1 = TrackKey {
            title: "T1".into(),
            artist: "A1".into(),
            album: "Al1".into(),
        };
        let k2 = TrackKey {
            title: "T2".into(),
            artist: "A2".into(),
            album: "Al2".into(),
        };
        let k3 = TrackKey {
            title: "T3".into(),
            artist: "A3".into(),
            album: "Al3".into(),
        };

        resolver.insert_cached(k1.clone(), Some("url1".into()));
        resolver.insert_cached(k2.clone(), Some("url2".into()));
        assert_eq!(resolver.cache_len(), 2);

        // Access k1 so k2 becomes LRU
        assert_eq!(
            resolver.get_cached(&k1),
            CacheLookup::Hit(Some("url1".into()))
        );

        // Insert k3 -> should evict k2
        resolver.insert_cached(k3.clone(), Some("url3".into()));
        assert_eq!(resolver.cache_len(), 2);
        assert_eq!(
            resolver.get_cached(&k1),
            CacheLookup::Hit(Some("url1".into()))
        );
        assert_eq!(resolver.get_cached(&k2), CacheLookup::Miss); // evicted!
        assert_eq!(
            resolver.get_cached(&k3),
            CacheLookup::Hit(Some("url3".into()))
        );
    }

    #[test]
    fn artwork_worker_spawns_and_handles_graceful_shutdown() {
        let (tx, rx) = sync_channel(1);
        let worker = ArtworkWorker::spawn(move |res| {
            let _ = tx.send(res);
        })
        .expect("spawn should succeed");

        drop(worker);
        assert!(rx.recv().is_err());
    }

    #[test]
    fn matches_overseas_lucki_on_deezer_and_tidal() {
        let track = Track {
            title: "overseas".into(),
            artist: "LUCKI".into(),
            album: "Last Laugh [archive tape]".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 120_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        };

        // Deezer candidate
        let score_dz = score_candidate(&track, "overseas", "Lucki", "Last Laugh [archive tape]");
        assert!(score_dz >= 8, "Deezer score was {score_dz}");

        // Tidal candidate
        let score_td = score_candidate(&track, "overseas", "LUCKI", "Last Laugh [archive tape]");
        assert!(score_td >= 8, "Tidal score was {score_td}");
    }

    #[test]
    fn matches_gangster_and_efendi_with_collaborators() {
        let track = Track {
            title: "gangster & efendi".into(),
            artist: "CANEY030, Pashanim & Selim61".into(),
            album: "gangster & efendi".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 163_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        };

        let score = score_candidate(
            &track,
            "gangster & efendi",
            "CANEY030, Pashanim, Selim61",
            "gangster & efendi",
        );
        assert!(score >= 8, "Score was {score}");
    }

    #[test]
    fn matches_suv_freestyle_karamel19() {
        let track = Track {
            title: "SUV Freestyle".into(),
            artist: "Karamel19".into(),
            album: "SUV Freestyle".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 125_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        };

        let score = score_candidate(&track, "SUV Freestyle", "Karamel19", "SUV Freestyle");
        assert!(score >= 8, "Score was {score}");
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
    fn deserializes_tidal_response() {
        let json = r#"{
            "tracks": {
                "items": [
                    {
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
        let tracks = resp.tracks.expect("tracks should exist");
        assert_eq!(tracks.items.len(), 1);
        assert_eq!(tracks.items[0].title, "gangster & efendi");
        let cover = tracks.items[0]
            .album
            .as_ref()
            .and_then(|a| a.cover.as_deref())
            .expect("cover should exist");
        assert_eq!(
            format!(
                "https://resources.tidal.com/images/{}/640x640.jpg",
                cover.replace('-', "/")
            ),
            "https://resources.tidal.com/images/3f8773ae/8833/46c1/b3bd/ccf38df0e331/640x640.jpg"
        );
    }

    #[test]
    fn artwork_worker_drains_stale_burst_requests() {
        let (tx, rx) = sync_channel(10);
        let worker = ArtworkWorker::spawn(move |res| {
            let _ = tx.send(res);
        })
        .expect("spawn should succeed");

        let r1 = ArtworkRequest {
            key: TrackKey {
                title: "Burst1".into(),
                artist: "Artist".into(),
                album: "Album".into(),
            },
            title: "Burst1".into(),
            artist: "Artist".into(),
            album: "Album".into(),
        };
        let r2 = ArtworkRequest {
            key: TrackKey {
                title: "Burst2".into(),
                artist: "Artist".into(),
                album: "Album".into(),
            },
            title: "Burst2".into(),
            artist: "Artist".into(),
            album: "Album".into(),
        };
        let r3 = ArtworkRequest {
            key: TrackKey {
                title: "Burst3".into(),
                artist: "Artist".into(),
                album: "Album".into(),
            },
            title: "Burst3".into(),
            artist: "Artist".into(),
            album: "Album".into(),
        };

        assert!(worker.request(r1));
        assert!(worker.request(r2));
        assert!(worker.request(r3));

        // When receiving resolutions, the latest request must complete
        let mut titles = Vec::new();
        while let Ok(res) = rx.recv_timeout(Duration::from_secs(8)) {
            titles.push(res.key.title);
            if titles.contains(&"Burst3".to_string()) {
                break;
            }
        }
        assert!(titles.contains(&"Burst3".to_string()));
    }
}
