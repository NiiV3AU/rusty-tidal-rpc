use std::{
    io::Read,
    num::NonZeroUsize,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::Result;
use lru::LruCache;
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    config::{ArtworkProvider, is_valid_country_code},
    media::{PlaybackState, Track, TrackKey},
};

const CACHE_CAPACITY: usize = 500;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_HTTP_BODY_BYTES: u64 = 1_048_576;
const MAX_DISCORD_IMAGE_URL_LEN: usize = 256;
const TIDAL_WEB_TOKEN: &str = "CzET4vdadNUFQ5JU";

pub(crate) fn system_country_code() -> &'static str {
    static COUNTRY_CODE: OnceLock<String> = OnceLock::new();
    COUNTRY_CODE.get_or_init(|| {
        let code = windows::Globalization::GeographicRegion::new()
            .and_then(|region| region.CodeTwoLetter())
            .map(|c| c.to_string())
            .ok();

        if let Some(c) = code
            && is_valid_country_code(&c)
        {
            return c;
        }
        "US".to_string()
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkRequest {
    pub(crate) key: TrackKey,
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) generation: u64,
    pub(crate) country_code: Option<String>,
    pub(crate) providers: Vec<ArtworkProvider>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkResult {
    pub(crate) key: TrackKey,
    pub(crate) url: Option<String>,
    pub(crate) provider: Option<ArtworkProvider>,
    pub(crate) generation: u64,
}

pub(crate) struct ArtworkWorker {
    request_tx: Option<SyncSender<(u64, ArtworkRequest)>>,
    latest_request_id: Arc<AtomicU64>,
    next_request_id: AtomicU64,
    worker_handle: Option<JoinHandle<()>>,
}

impl ArtworkWorker {
    pub(crate) fn spawn<F>(running: Arc<AtomicBool>, on_resolved: F) -> Result<Self>
    where
        F: Fn(ArtworkResult) + Send + Sync + 'static,
    {
        let resolver = ArtworkResolver::new()?;
        Self::spawn_inner(
            running,
            move |track, req, active, req_id, latest_id| {
                resolver.lookup_with_config_cancellable(
                    track,
                    req.country_code.as_deref(),
                    &req.providers,
                    &|| {
                        !active.load(Ordering::Relaxed)
                            || latest_id.load(Ordering::Relaxed) != req_id
                    },
                )
            },
            on_resolved,
        )
    }

    #[cfg(test)]
    pub(crate) fn spawn_with_lookup<F, L>(
        running: Arc<AtomicBool>,
        lookup_fn: L,
        on_resolved: F,
    ) -> Result<Self>
    where
        F: Fn(ArtworkResult) + Send + Sync + 'static,
        L: Fn(&Track, &ArtworkRequest, &AtomicBool) -> (Option<String>, Option<ArtworkProvider>)
            + Send
            + 'static,
    {
        Self::spawn_inner(
            running,
            move |track, req, active, _req_id, _latest_id| lookup_fn(track, req, active),
            on_resolved,
        )
    }

    fn spawn_inner<F, L>(running: Arc<AtomicBool>, lookup_fn: L, on_resolved: F) -> Result<Self>
    where
        F: Fn(ArtworkResult) + Send + Sync + 'static,
        L: Fn(
                &Track,
                &ArtworkRequest,
                &AtomicBool,
                u64,
                &AtomicU64,
            ) -> (Option<String>, Option<ArtworkProvider>)
            + Send
            + 'static,
    {
        let (request_tx, request_rx) = sync_channel::<(u64, ArtworkRequest)>(32);
        let latest_request_id = Arc::new(AtomicU64::new(0));
        let worker_latest_id = Arc::clone(&latest_request_id);
        let callback = Arc::new(on_resolved);

        let handle = Builder::new()
            .name("tidal-artwork-resolver".into())
            .spawn(move || {
                while let Ok((mut req_id, mut request)) = request_rx.recv() {
                    if !running.load(Ordering::Relaxed) {
                        break;
                    }
                    while let Ok((newer_id, newer_req)) = request_rx.try_recv() {
                        req_id = newer_id;
                        request = newer_req;
                    }
                    if !running.load(Ordering::Relaxed) {
                        break;
                    }
                    let dummy_track = Track {
                        title: request.title.clone(),
                        artist: request.artist.clone(),
                        album: request.album.clone(),
                        state: PlaybackState::Playing,
                        position_ms: 0,
                        duration_ms: 0,
                        timeline_updated_unix_ms: 0,
                        artwork_url: None,
                    };
                    let (url, provider) =
                        lookup_fn(&dummy_track, &request, &running, req_id, &worker_latest_id);
                    let superseded = worker_latest_id.load(Ordering::Relaxed) != req_id;
                    if running.load(Ordering::Relaxed) && (url.is_some() || !superseded) {
                        callback(ArtworkResult {
                            key: request.key,
                            url,
                            provider,
                            generation: request.generation,
                        });
                    }
                }
            })?;

        Ok(Self {
            request_tx: Some(request_tx),
            latest_request_id,
            next_request_id: AtomicU64::new(0),
            worker_handle: Some(handle),
        })
    }

    pub(crate) fn request(&self, request: ArtworkRequest) -> bool {
        if let Some(tx) = &self.request_tx {
            let req_id = self.next_request_id.fetch_add(1, Ordering::Relaxed) + 1;
            self.latest_request_id.store(req_id, Ordering::Relaxed);
            tx.try_send((req_id, request)).is_ok()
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
    provider: Option<ArtworkProvider>,
    inserted_at: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CacheLookup {
    Hit(Option<String>, Option<ArtworkProvider>),
    Miss,
}

pub(crate) struct ArtworkCache {
    cache: LruCache<TrackKey, CacheEntry>,
}

impl ArtworkCache {
    pub(crate) fn new() -> Self {
        let capacity = NonZeroUsize::new(CACHE_CAPACITY).expect("CACHE_CAPACITY must be non-zero");
        Self {
            cache: LruCache::new(capacity),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        let cap = NonZeroUsize::new(capacity).expect("capacity must be non-zero");
        Self {
            cache: LruCache::new(cap),
        }
    }

    pub(crate) fn insert_cached(
        &mut self,
        key: TrackKey,
        url: Option<String>,
        provider: Option<ArtworkProvider>,
    ) {
        self.cache.put(
            key,
            CacheEntry {
                url,
                provider,
                inserted_at: Instant::now(),
            },
        );
    }

    pub(crate) fn get_cached(&mut self, key: &TrackKey) -> CacheLookup {
        if let Some(entry) = self.cache.get(key) {
            if let Some(url) = &entry.url {
                return CacheLookup::Hit(Some(url.clone()), entry.provider);
            }
            if entry.inserted_at.elapsed() < NEGATIVE_CACHE_TTL {
                return CacheLookup::Hit(None, None);
            }
        }
        CacheLookup::Miss
    }

    pub(crate) fn clear(&mut self) {
        self.cache.clear();
    }

    #[cfg(test)]
    pub(crate) fn cache_len(&self) -> usize {
        self.cache.len()
    }
}

impl Default for ArtworkCache {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct ArtworkResolver {
    client: Client,
}

pub(crate) fn is_valid_artwork_url(url: &str) -> bool {
    url.starts_with("https://") && url.len() <= MAX_DISCORD_IMAGE_URL_LEN
}

fn read_json_capped<T: DeserializeOwned>(response: Response) -> Result<T> {
    let reader = response.take(MAX_HTTP_BODY_BYTES);
    Ok(serde_json::from_reader(reader)?)
}

impl ArtworkResolver {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("tidal-discord-rpc/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(4))
                .build()?,
        })
    }

    #[allow(dead_code)]
    pub(crate) fn lookup(&self, track: &Track) -> Option<String> {
        self.lookup_cancellable(track, &AtomicBool::new(true))
    }

    #[allow(dead_code)]
    pub(crate) fn lookup_cancellable(&self, track: &Track, running: &AtomicBool) -> Option<String> {
        const DEFAULT_PROVIDERS: [ArtworkProvider; 3] = [
            ArtworkProvider::Tidal,
            ArtworkProvider::Deezer,
            ArtworkProvider::Itunes,
        ];
        self.lookup_with_config(track, None, &DEFAULT_PROVIDERS, running)
            .0
    }

    #[allow(dead_code)]
    pub(crate) fn lookup_with_config(
        &self,
        track: &Track,
        country_override: Option<&str>,
        providers: &[ArtworkProvider],
        running: &AtomicBool,
    ) -> (Option<String>, Option<ArtworkProvider>) {
        self.lookup_with_config_cancellable(track, country_override, providers, &|| {
            !running.load(Ordering::Relaxed)
        })
    }

    pub(crate) fn lookup_with_config_cancellable(
        &self,
        track: &Track,
        country_override: Option<&str>,
        providers: &[ArtworkProvider],
        is_cancelled: &dyn Fn() -> bool,
    ) -> (Option<String>, Option<ArtworkProvider>) {
        if is_cancelled() || providers.is_empty() {
            return (None, None);
        }

        let country = country_override
            .filter(|c| is_valid_country_code(c))
            .unwrap_or_else(|| system_country_code());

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

        for &provider in providers {
            match provider {
                ArtworkProvider::Tidal => {
                    for term in &terms {
                        if is_cancelled() {
                            return (None, None);
                        }
                        match self.search_tidal(term, track, country) {
                            Ok(Some(url)) => return (Some(url), Some(ArtworkProvider::Tidal)),
                            Ok(None) => {}
                            Err(_) => break,
                        }
                    }
                }
                ArtworkProvider::Deezer => {
                    for term in &terms {
                        if is_cancelled() {
                            return (None, None);
                        }
                        match self.search_deezer(term, track) {
                            Ok(Some(url)) => return (Some(url), Some(ArtworkProvider::Deezer)),
                            Ok(None) => {}
                            Err(_) => break,
                        }
                    }
                }
                ArtworkProvider::Itunes => {
                    for term in &terms {
                        if is_cancelled() {
                            return (None, None);
                        }
                        match self.search_itunes(term, track, country) {
                            Ok(Some(url)) => return (Some(url), Some(ArtworkProvider::Itunes)),
                            Ok(None) => {}
                            Err(_) => break,
                        }
                    }
                }
            }
        }

        (None, None)
    }

    fn search_tidal(
        &self,
        term: &str,
        track: &Track,
        country_code: &str,
    ) -> Result<Option<String>> {
        let http_resp = self
            .client
            .get("https://api.tidal.com/v1/search")
            .header("x-tidal-token", TIDAL_WEB_TOKEN)
            .query(&[
                ("query", term),
                ("limit", "5"),
                ("countryCode", country_code),
            ])
            .send()?
            .error_for_status()?;
        let response: TidalResponse = read_json_capped(http_resp)?;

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
                let cover = candidate
                    .album
                    .and_then(|a| a.cover)
                    .filter(|c| !c.trim().is_empty())
                    .map(|c| {
                        format!(
                            "https://resources.tidal.com/images/{}/640x640.jpg",
                            c.replace('-', "/")
                        )
                    })
                    .filter(|url| is_valid_artwork_url(url));
                cover.map(|url| (score, url))
            })
            .enumerate()
            .map(|(idx, (score, url))| (idx, score, url))
            .filter(|(_, score, _)| *score >= 8)
            .max_by_key(|(idx, score, _)| (*score, std::cmp::Reverse(*idx)));

        Ok(best.map(|(_, _, url)| url))
    }

    fn search_deezer(&self, term: &str, track: &Track) -> Result<Option<String>> {
        let http_resp = self
            .client
            .get("https://api.deezer.com/search")
            .query(&[("q", term), ("limit", "10")])
            .send()?
            .error_for_status()?;
        let response: DeezerResponse = read_json_capped(http_resp)?;

        let best = response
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
            .map(|(idx, (score, url))| (idx, score, url))
            .filter(|(_, score, _)| *score >= 8)
            .max_by_key(|(idx, score, _)| (*score, std::cmp::Reverse(*idx)));

        Ok(best.map(|(_, _, url)| url))
    }

    fn search_itunes(
        &self,
        term: &str,
        track: &Track,
        country_code: &str,
    ) -> Result<Option<String>> {
        let http_resp = self
            .client
            .get("https://itunes.apple.com/search")
            .query(&[
                ("term", term),
                ("entity", "song"),
                ("limit", "10"),
                ("country", country_code),
            ])
            .send()?
            .error_for_status()?;
        let response: SearchResponse = read_json_capped(http_resp)?;

        let best = response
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
            .map(|(idx, (score, url))| (idx, score, url))
            .filter(|(_, score, _)| *score >= 8)
            .max_by_key(|(idx, score, _)| (*score, std::cmp::Reverse(*idx)));

        Ok(best.map(|(_, _, url)| url))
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
    if let Some((base, _)) = clean.split_once(" - ")
        && !base.trim().is_empty()
    {
        clean = base.to_string();
    }
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if !collapsed.is_empty() {
        return collapsed;
    }

    let stripped_brackets: String = title
        .chars()
        .map(|ch| {
            if matches!(ch, '(' | ')' | '[' | ']') {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let fallback = stripped_brackets
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if fallback.is_empty() {
        title.trim().to_string()
    } else {
        fallback
    }
}

pub(crate) fn primary_artist(artist: &str) -> String {
    const SEPARATORS: [&str; 10] = [
        ",", " & ", "&", " feat. ", " feat ", " ft. ", " ft ", " / ", " + ", " with ",
    ];
    let mut first = artist.trim();
    for sep in SEPARATORS {
        let lower = first.to_ascii_lowercase();
        if let Some(idx) = lower.find(sep) {
            let candidate = first[..idx].trim();
            if !candidate.is_empty() {
                first = candidate;
            }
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
    for (idx, ch) in title.match_indices(['(', '[']) {
        let sub = &title[idx + ch.len()..];
        let sub_lower = sub.to_ascii_lowercase();
        for feat_marker in ["feat.", "feat ", "ft.", "ft ", "with "] {
            if let Some(pos) = sub_lower.find(feat_marker) {
                let before_marker = &sub[..pos];
                if before_marker.contains(')') || before_marker.contains(']') {
                    continue;
                }
                let after = &sub[pos + feat_marker.len()..];
                let end = after.find(&[')', ']'][..]).unwrap_or(after.len());
                let feat_part = &after[..end];
                for p in feat_part.split(&[',', '&', '/'][..]) {
                    raw_parts.push(p.trim().to_string());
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
    normalize(base_track) == norm_cand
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
    } else if clean_track_title.len() >= 4
        && clean_cand_title.len() >= 4
        && (norm_cand_title.starts_with(&clean_track_title)
            || norm_track_title.starts_with(&clean_cand_title))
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
        let mut cache = ArtworkCache::with_capacity(2);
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

        cache.insert_cached(
            k1.clone(),
            Some("url1".into()),
            Some(ArtworkProvider::Tidal),
        );
        cache.insert_cached(
            k2.clone(),
            Some("url2".into()),
            Some(ArtworkProvider::Deezer),
        );
        assert_eq!(cache.cache_len(), 2);

        // Access k1 so k2 becomes LRU
        assert_eq!(
            cache.get_cached(&k1),
            CacheLookup::Hit(Some("url1".into()), Some(ArtworkProvider::Tidal))
        );

        // Insert k3 -> should evict k2
        cache.insert_cached(
            k3.clone(),
            Some("url3".into()),
            Some(ArtworkProvider::Itunes),
        );
        assert_eq!(cache.cache_len(), 2);
        assert_eq!(
            cache.get_cached(&k1),
            CacheLookup::Hit(Some("url1".into()), Some(ArtworkProvider::Tidal))
        );
        assert_eq!(cache.get_cached(&k2), CacheLookup::Miss); // evicted!
        assert_eq!(
            cache.get_cached(&k3),
            CacheLookup::Hit(Some("url3".into()), Some(ArtworkProvider::Itunes))
        );
    }

    #[test]
    fn artwork_cache_clear() {
        let mut cache = ArtworkCache::new();
        let key = TrackKey {
            title: "T".into(),
            artist: "A".into(),
            album: "Al".into(),
        };
        cache.insert_cached(
            key.clone(),
            Some("url".into()),
            Some(ArtworkProvider::Tidal),
        );
        assert_eq!(
            cache.get_cached(&key),
            CacheLookup::Hit(Some("url".into()), Some(ArtworkProvider::Tidal))
        );
        cache.clear();
        assert_eq!(cache.get_cached(&key), CacheLookup::Miss);
    }

    #[test]
    fn artwork_worker_spawns_and_handles_graceful_shutdown() {
        let running = Arc::new(AtomicBool::new(true));
        let (tx, rx) = sync_channel(1);
        let worker = ArtworkWorker::spawn(Arc::clone(&running), move |res| {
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
    fn lookup_with_config_empty_providers_returns_none_immediately() {
        let resolver = ArtworkResolver::new().expect("resolver creation");
        let tr = track();
        let running = AtomicBool::new(true);
        let res = resolver.lookup_with_config(&tr, None, &[], &running);
        assert_eq!(res, (None, None));
    }

    #[test]
    fn artwork_worker_drains_stale_burst_requests() {
        let running = Arc::new(AtomicBool::new(true));
        let (started_tx, started_rx) = sync_channel::<()>(1);
        let (release_tx, release_rx) = sync_channel::<()>(1);
        let (tx, rx) = sync_channel(10);

        let lookup_fn = move |track: &Track, _req: &ArtworkRequest, _running: &AtomicBool| {
            if track.title == "Burst1" {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
            }
            (
                Some(format!("http://example.com/{}.jpg", track.title)),
                Some(ArtworkProvider::Tidal),
            )
        };

        let worker =
            ArtworkWorker::spawn_with_lookup(Arc::clone(&running), lookup_fn, move |res| {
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
            generation: 1,
            country_code: None,
            providers: vec![ArtworkProvider::Tidal],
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
            generation: 2,
            country_code: None,
            providers: vec![ArtworkProvider::Tidal],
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
            generation: 3,
            country_code: None,
            providers: vec![ArtworkProvider::Tidal],
        };
        let r4 = ArtworkRequest {
            key: TrackKey {
                title: "Burst4".into(),
                artist: "Artist".into(),
                album: "Album".into(),
            },
            title: "Burst4".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            generation: 4,
            country_code: None,
            providers: vec![ArtworkProvider::Tidal],
        };

        assert!(worker.request(r1));
        // Wait until Burst1 is actively being processed by the worker
        started_rx
            .recv()
            .expect("worker should have started Burst1");

        // Queue Burst2, Burst3, Burst4 while Burst1 is blocked
        assert!(worker.request(r2));
        assert!(worker.request(r3));
        assert!(worker.request(r4));

        // Release Burst1
        release_tx.send(()).expect("should release Burst1");

        // Collect resolved results: Burst1, then Burst4 (Burst2 and Burst3 were drained)
        let first = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Burst1 should be resolved");
        assert_eq!(first.key.title, "Burst1");
        assert_eq!(first.generation, 1);
        assert_eq!(first.provider, Some(ArtworkProvider::Tidal));

        let second = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Burst4 should be resolved");
        assert_eq!(second.key.title, "Burst4");
        assert_eq!(second.generation, 4);
        assert_eq!(second.provider, Some(ArtworkProvider::Tidal));

        // Burst2 and Burst3 were drained and dropped
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn extract_artist_tokens_handles_unicode_uppercase_without_panicking() {
        let tokens = extract_artist_tokens("Main Artist", "Song (İSTANBUL Remix feat. Veeze)");
        assert!(tokens.contains(&"veeze".to_string()));
        assert!(tokens.contains(&"mainartist".to_string()));

        let tokens_eszett = extract_artist_tokens("Main Artist", "Song [GROẞ Remix feat. Veeze]");
        assert!(tokens_eszett.contains(&"veeze".to_string()));
    }

    #[test]
    fn extract_artist_tokens_iterates_all_brackets() {
        let tokens = extract_artist_tokens(
            "Artist",
            "Song (Deluxe Edition) [feat. Veeze] (feat. Lil Baby)",
        );
        assert!(tokens.contains(&"veeze".to_string()));
        assert!(tokens.contains(&"lilbaby".to_string()));
    }

    #[test]
    fn short_title_does_not_match_intro_prefix() {
        let track = Track {
            title: "i".into(),
            artist: "Kendrick Lamar".into(),
            album: "To Pimp a Butterfly".into(),
            state: PlaybackState::Playing,
            position_ms: 0,
            duration_ms: 230_000,
            timeline_updated_unix_ms: 0,
            artwork_url: None,
        };
        let score = score_candidate(&track, "Intro", "Kendrick Lamar", "To Pimp a Butterfly");
        assert!(
            score < 8,
            "Score was {score}, expected < 8 to avoid false match"
        );
    }

    #[test]
    fn clean_title_preserves_bracket_only_titles() {
        assert_eq!(clean_title("[sic]"), "sic");
        assert_eq!(clean_title("(Intro)"), "Intro");
    }

    #[test]
    fn primary_artist_preserves_band_names_with_slash() {
        assert_eq!(primary_artist("AC/DC"), "AC/DC");
        assert_eq!(primary_artist("Artist A / Artist B"), "Artist A");
    }
}
