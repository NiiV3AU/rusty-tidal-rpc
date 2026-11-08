use std::{
    num::NonZeroUsize,
    sync::{Arc, mpsc::{SyncSender, sync_channel}},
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtworkRequest {
    pub key: TrackKey,
    pub title: String,
    pub artist: String,
    pub album: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtworkResult {
    pub key: TrackKey,
    pub url: Option<String>,
}

pub struct ArtworkWorker {
    request_tx: Option<SyncSender<ArtworkRequest>>,
    worker_handle: Option<JoinHandle<()>>,
}

impl ArtworkWorker {
    pub fn spawn<F>(on_resolved: F) -> Result<Self>
    where
        F: Fn(ArtworkResult) + Send + Sync + 'static,
    {
        let (request_tx, request_rx) = sync_channel::<ArtworkRequest>(32);
        let resolver = ArtworkResolver::new()?;
        let callback = Arc::new(on_resolved);

        let handle = Builder::new()
            .name("tidal-artwork-resolver".into())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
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
                    let url = resolver.lookup(&dummy_track).ok().flatten();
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

    pub fn request(&self, request: ArtworkRequest) -> bool {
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
struct SearchResult {
    #[serde(default)]
    track_name: String,
    #[serde(default)]
    artist_name: String,
    #[serde(default)]
    collection_name: String,
    artwork_url100: Option<String>,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    url: Option<String>,
    inserted_at: Instant,
}

pub struct ArtworkResolver {
    client: Client,
    cache: LruCache<TrackKey, CacheEntry>,
}

impl ArtworkResolver {
    pub fn new() -> Result<Self> {
        let capacity = NonZeroUsize::new(CACHE_CAPACITY)
            .expect("CACHE_CAPACITY must be non-zero");
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("tidal-discord-rpc/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(5))
                .build()?,
            cache: LruCache::new(capacity),
        })
    }

    #[cfg(test)]
    pub fn with_capacity(capacity: usize) -> Result<Self> {
        let cap = NonZeroUsize::new(capacity).expect("capacity must be non-zero");
        Ok(Self {
            client: Client::builder()
                .user_agent(concat!("tidal-discord-rpc/", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(5))
                .build()?,
            cache: LruCache::new(cap),
        })
    }

    pub fn insert_cached(&mut self, key: TrackKey, url: Option<String>) {
        self.cache.put(
            key,
            CacheEntry {
                url,
                inserted_at: Instant::now(),
            },
        );
    }

    pub fn get_cached(&mut self, key: &TrackKey) -> Option<Option<String>> {
        if let Some(entry) = self.cache.get(key) {
            if let Some(url) = &entry.url {
                return Some(Some(url.clone()));
            }
            if entry.inserted_at.elapsed() < NEGATIVE_CACHE_TTL {
                return Some(None);
            }
        }
        None
    }

    #[cfg(test)]
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    pub(crate) fn lookup(&self, track: &Track) -> Result<Option<String>> {
        let query = format!("{} {} {}", track.title, track.artist, track.album);
        let response = self
            .client
            .get("https://itunes.apple.com/search")
            .query(&[
                ("term", query.as_str()),
                ("entity", "song"),
                ("limit", "10"),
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

        Ok(best.map(|(_, url)| high_resolution(url)))
    }
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|character| character.is_alphanumeric())
        .collect()
}

fn artist_compatible(track_artist: &str, candidate_artist: &str) -> bool {
    let norm_track = normalize(track_artist);
    let norm_cand = normalize(candidate_artist);
    if norm_track.is_empty() || norm_cand.is_empty() {
        return false;
    }
    if norm_track == norm_cand {
        return true;
    }

    let separators = [
        ",", "&", " feat. ", " feat ", " ft. ", " ft ", "/", " x ", " + ", " with ",
    ];
    let mut cand_parts = vec![candidate_artist];
    for sep in separators {
        cand_parts = cand_parts.into_iter().flat_map(|p| p.split(sep)).collect();
    }
    for part in cand_parts {
        if normalize(part.trim()) == norm_track {
            return true;
        }
    }

    let mut track_parts = vec![track_artist];
    for sep in separators {
        track_parts = track_parts.into_iter().flat_map(|p| p.split(sep)).collect();
    }
    for part in track_parts {
        if normalize(part.trim()) == norm_cand {
            return true;
        }
    }
    false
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

fn match_score(track: &Track, candidate: &SearchResult) -> u8 {
    let mut score = 0;
    if normalize(&track.title) == normalize(&candidate.track_name) {
        score += 6;
    }
    if artist_compatible(&track.artist, &candidate.artist_name) {
        score += 4;
    }
    if album_compatible(&track.album, &candidate.collection_name) {
        score += 3;
    }
    score
}

fn high_resolution(url: String) -> String {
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
        // Old compatible() would match "a" inside "daftpunk"!
        // New artist_compatible correctly rejects "Daft Punk" for artist "A"
        assert!(!artist_compatible(&track_a.artist, &candidate_daft.artist_name));
        assert!(match_score(&track_a, &candidate_daft) < 10);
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
        assert_eq!(resolver.get_cached(&k1), Some(Some("url1".into())));

        // Insert k3 -> should evict k2
        resolver.insert_cached(k3.clone(), Some("url3".into()));
        assert_eq!(resolver.cache_len(), 2);
        assert_eq!(resolver.get_cached(&k1), Some(Some("url1".into())));
        assert_eq!(resolver.get_cached(&k2), None); // evicted!
        assert_eq!(resolver.get_cached(&k3), Some(Some("url3".into())));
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
}
