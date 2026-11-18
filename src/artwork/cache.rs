use std::{
    env, fs, io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use lru::LruCache;
use serde::{Deserialize, Serialize};

use crate::{
    artwork::matching::{normalize, primary_artist},
    config::ArtworkProvider,
    model::{TrackKey, is_valid_artwork_url, is_valid_track_url},
    platform::branding::DIAGNOSTICS_DIR_NAME,
};

const CACHE_CAPACITY: usize = 500;
const ALBUM_CACHE_CAPACITY: usize = 200;
const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const POSITIVE_CACHE_TTL_SECS: u64 = 7 * 24 * 60 * 60;
const DISK_CACHE_VERSION: u32 = 1;
const MAX_DISK_CACHE_BYTES: u64 = 2 * 1024 * 1024;
const DISK_CACHE_FILE_NAME: &str = "artwork-cache.json";

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct AlbumKey {
    album: String,
    primary_artist: String,
}

impl AlbumKey {
    fn from_track_key(key: &TrackKey) -> Option<Self> {
        if key.album.trim().is_empty() {
            return None;
        }
        let norm_album = normalize(&key.album);
        let norm_artist = normalize(&primary_artist(&key.artist));
        if norm_album.is_empty() || norm_artist.is_empty() {
            return None;
        }
        Some(Self {
            album: norm_album,
            primary_artist: norm_artist,
        })
    }
}

#[derive(Clone, Debug)]
struct AlbumCacheEntry {
    url: String,
    provider: ArtworkProvider,
    cached_at_unix_secs: u64,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    url: Option<String>,
    track_url: Option<String>,
    provider: Option<ArtworkProvider>,
    inserted_at: Instant,
    cached_at_unix_secs: u64,
}

#[derive(Serialize, Deserialize)]
struct DiskCacheFile {
    version: u32,
    #[serde(default)]
    entries: Vec<DiskCacheEntry>,
}

#[derive(Serialize, Deserialize)]
struct DiskCacheEntry {
    title: String,
    artist: String,
    album: String,
    url: String,
    #[serde(default)]
    track_url: Option<String>,
    provider: ArtworkProvider,
    cached_at_unix_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CacheLookup {
    Hit {
        url: Option<String>,
        track_url: Option<String>,
        provider: Option<ArtworkProvider>,
    },
    Miss,
}

#[derive(Debug)]
pub(crate) struct ArtworkCache {
    cache: LruCache<TrackKey, CacheEntry>,
    album_cache: LruCache<AlbumKey, AlbumCacheEntry>,
    dirty: bool,
}

impl ArtworkCache {
    pub(crate) fn new() -> Self {
        const TRACK_CAP: NonZeroUsize = match NonZeroUsize::new(CACHE_CAPACITY) {
            Some(cap) => cap,
            None => panic!("CACHE_CAPACITY must be non-zero"),
        };
        const ALBUM_CAP: NonZeroUsize = match NonZeroUsize::new(ALBUM_CACHE_CAPACITY) {
            Some(cap) => cap,
            None => panic!("ALBUM_CACHE_CAPACITY must be non-zero"),
        };
        Self {
            cache: LruCache::new(TRACK_CAP),
            album_cache: LruCache::new(ALBUM_CAP),
            dirty: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_capacities(track_capacity: usize, album_capacity: usize) -> Self {
        let track_cap = NonZeroUsize::new(track_capacity).expect("track capacity must be non-zero");
        let album_cap = NonZeroUsize::new(album_capacity).expect("album capacity must be non-zero");
        Self {
            cache: LruCache::new(track_cap),
            album_cache: LruCache::new(album_cap),
            dirty: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self::with_capacities(capacity, ALBUM_CACHE_CAPACITY)
    }

    pub(crate) fn default_cache_path() -> Option<PathBuf> {
        env::var_os("LOCALAPPDATA").map(|base| {
            PathBuf::from(base)
                .join(DIAGNOSTICS_DIR_NAME)
                .join(DISK_CACHE_FILE_NAME)
        })
    }

    pub(crate) const fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(crate) fn insert_cached(
        &mut self,
        key: TrackKey,
        url: Option<String>,
        track_url: Option<String>,
        provider: Option<ArtworkProvider>,
    ) {
        let now_secs = current_unix_secs();
        self.insert_cached_at(key, url, track_url, provider, now_secs);
    }

    fn insert_cached_at(
        &mut self,
        key: TrackKey,
        url: Option<String>,
        track_url: Option<String>,
        provider: Option<ArtworkProvider>,
        now_secs: u64,
    ) {
        if let (Some(cover_url), Some(prov)) = (&url, provider) {
            self.insert_album_cover_at(&key, cover_url.clone(), prov, now_secs);
            self.dirty = true;
        }
        self.cache.put(
            key,
            CacheEntry {
                url,
                track_url,
                provider,
                inserted_at: Instant::now(),
                cached_at_unix_secs: now_secs,
            },
        );
    }

    pub(crate) fn get_cached(&mut self, key: &TrackKey) -> CacheLookup {
        self.get_cached_at(key, current_unix_secs())
    }

    fn get_cached_at(&mut self, key: &TrackKey, now_secs: u64) -> CacheLookup {
        let Some(entry) = self.cache.get(key) else {
            return CacheLookup::Miss;
        };
        if let Some(url) = &entry.url {
            if is_within_ttl(entry.cached_at_unix_secs, now_secs) {
                return CacheLookup::Hit {
                    url: Some(url.clone()),
                    track_url: entry.track_url.clone(),
                    provider: entry.provider,
                };
            }
        } else if entry.inserted_at.elapsed() < NEGATIVE_CACHE_TTL {
            return CacheLookup::Hit {
                url: None,
                track_url: None,
                provider: None,
            };
        }
        let _ = self.cache.pop(key);
        CacheLookup::Miss
    }

    #[cfg(test)]
    pub(crate) fn insert_album_cover(
        &mut self,
        key: &TrackKey,
        url: String,
        provider: ArtworkProvider,
    ) {
        self.insert_album_cover_at(key, url, provider, current_unix_secs());
    }

    fn insert_album_cover_at(
        &mut self,
        key: &TrackKey,
        url: String,
        provider: ArtworkProvider,
        now_secs: u64,
    ) {
        let Some(album_key) = AlbumKey::from_track_key(key) else {
            return;
        };
        self.album_cache.put(
            album_key,
            AlbumCacheEntry {
                url,
                provider,
                cached_at_unix_secs: now_secs,
            },
        );
    }

    pub(crate) fn get_album_cover(&mut self, key: &TrackKey) -> Option<(String, ArtworkProvider)> {
        self.get_album_cover_at(key, current_unix_secs())
    }

    fn get_album_cover_at(
        &mut self,
        key: &TrackKey,
        now_secs: u64,
    ) -> Option<(String, ArtworkProvider)> {
        let album_key = AlbumKey::from_track_key(key)?;
        let entry = self.album_cache.get(&album_key)?;
        if is_within_ttl(entry.cached_at_unix_secs, now_secs) {
            return Some((entry.url.clone(), entry.provider));
        }
        let _ = self.album_cache.pop(&album_key);
        None
    }

    pub(crate) fn get_cached_with_album(
        &mut self,
        key: &TrackKey,
        album_fallback: bool,
    ) -> CacheLookup {
        match self.get_cached(key) {
            hit @ CacheLookup::Hit { .. } => hit,
            CacheLookup::Miss if album_fallback => {
                if let Some((url, provider)) = self.get_album_cover(key) {
                    CacheLookup::Hit {
                        url: Some(url),
                        track_url: None,
                        provider: Some(provider),
                    }
                } else {
                    CacheLookup::Miss
                }
            }
            CacheLookup::Miss => CacheLookup::Miss,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.cache.clear();
        self.album_cache.clear();
        self.dirty = true;
    }

    pub(crate) fn load_from_path(&mut self, path: &Path) -> Result<usize> {
        self.load_from_path_at(path, current_unix_secs())
    }

    fn load_from_path_at(&mut self, path: &Path, now_secs: u64) -> Result<usize> {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => {
                return Err(err).with_context(|| format!("Failed to stat {}", path.display()));
            }
        };
        if meta.len() > MAX_DISK_CACHE_BYTES {
            anyhow::bail!(
                "Artwork disk cache {} exceeds {MAX_DISK_CACHE_BYTES} bytes",
                path.display()
            );
        }

        let bytes = fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
        let parsed: DiskCacheFile = serde_json::from_slice(&bytes)
            .with_context(|| format!("Failed to parse {}", path.display()))?;
        if parsed.version != DISK_CACHE_VERSION {
            return Ok(0);
        }

        let max_entries = self.cache.cap().get();
        let valid_entries: Vec<DiskCacheEntry> = parsed
            .entries
            .into_iter()
            .filter(|entry| {
                !entry.title.trim().is_empty()
                    && !entry.artist.trim().is_empty()
                    && is_valid_artwork_url(&entry.url)
                    && is_within_ttl(entry.cached_at_unix_secs, now_secs)
            })
            .take(max_entries)
            .collect();

        let loaded_count = valid_entries.len();
        // Insert oldest-to-newest so the first entries in the file remain most-recently-used.
        for entry in valid_entries.into_iter().rev() {
            let track_url = entry.track_url.filter(|url| is_valid_track_url(url));
            let key = TrackKey {
                title: entry.title,
                artist: entry.artist,
                album: entry.album,
            };
            self.insert_album_cover_at(
                &key,
                entry.url.clone(),
                entry.provider,
                entry.cached_at_unix_secs,
            );
            self.cache.put(
                key,
                CacheEntry {
                    url: Some(entry.url),
                    track_url,
                    provider: Some(entry.provider),
                    inserted_at: Instant::now(),
                    cached_at_unix_secs: entry.cached_at_unix_secs,
                },
            );
        }
        self.dirty = false;
        Ok(loaded_count)
    }

    pub(crate) fn save_to_path(&mut self, path: &Path) -> Result<()> {
        self.save_to_path_at(path, current_unix_secs())
    }

    fn save_to_path_at(&mut self, path: &Path, now_secs: u64) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }

        let entries: Vec<DiskCacheEntry> = self
            .cache
            .iter()
            .filter_map(|(key, entry)| {
                let url = entry.url.as_ref()?;
                let provider = entry.provider?;
                if !is_within_ttl(entry.cached_at_unix_secs, now_secs) {
                    return None;
                }
                Some(DiskCacheEntry {
                    title: key.title.clone(),
                    artist: key.artist.clone(),
                    album: key.album.clone(),
                    url: url.clone(),
                    track_url: entry.track_url.clone(),
                    provider,
                    cached_at_unix_secs: entry.cached_at_unix_secs,
                })
            })
            .take(CACHE_CAPACITY)
            .collect();

        let payload = serde_json::to_vec(&DiskCacheFile {
            version: DISK_CACHE_VERSION,
            entries,
        })
        .context("Failed to serialize artwork disk cache")?;

        let tmp_name = path.file_name().map_or_else(
            || std::ffi::OsString::from("artwork-cache.json.tmp"),
            |name| {
                let mut os = name.to_os_string();
                os.push(".tmp");
                os
            },
        );
        let tmp_path = path.with_file_name(tmp_name);
        fs::write(&tmp_path, payload)
            .with_context(|| format!("Failed to write {}", tmp_path.display()))?;
        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).with_context(|| format!("Failed to replace {}", path.display()));
        }

        self.dirty = false;
        Ok(())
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

const fn is_within_ttl(cached_at_unix_secs: u64, now_secs: u64) -> bool {
    now_secs.saturating_sub(cached_at_unix_secs) < POSITIVE_CACHE_TTL_SECS
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_temp_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("rusty-tidal-rpc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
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
            Some("track1".into()),
            Some(ArtworkProvider::Tidal),
        );
        cache.insert_cached(
            k2.clone(),
            Some("url2".into()),
            None,
            Some(ArtworkProvider::Deezer),
        );
        assert_eq!(cache.cache_len(), 2);

        assert_eq!(
            cache.get_cached(&k1),
            CacheLookup::Hit {
                url: Some("url1".into()),
                track_url: Some("track1".into()),
                provider: Some(ArtworkProvider::Tidal),
            }
        );

        cache.insert_cached(
            k3.clone(),
            Some("url3".into()),
            None,
            Some(ArtworkProvider::Itunes),
        );
        assert_eq!(cache.cache_len(), 2);
        assert_eq!(
            cache.get_cached(&k1),
            CacheLookup::Hit {
                url: Some("url1".into()),
                track_url: Some("track1".into()),
                provider: Some(ArtworkProvider::Tidal),
            }
        );
        assert_eq!(cache.get_cached(&k2), CacheLookup::Miss);
        assert_eq!(
            cache.get_cached(&k3),
            CacheLookup::Hit {
                url: Some("url3".into()),
                track_url: None,
                provider: Some(ArtworkProvider::Itunes),
            }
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
            Some("https://tidal.com/browse/track/1".into()),
            Some(ArtworkProvider::Tidal),
        );
        assert_eq!(
            cache.get_cached(&key),
            CacheLookup::Hit {
                url: Some("url".into()),
                track_url: Some("https://tidal.com/browse/track/1".into()),
                provider: Some(ArtworkProvider::Tidal),
            }
        );
        assert!(cache.get_album_cover(&key).is_some());

        cache.clear();
        assert_eq!(cache.get_cached(&key), CacheLookup::Miss);
        assert!(cache.get_album_cover(&key).is_none());
    }

    #[test]
    fn same_album_reuse_shares_cover_across_tracks_and_respects_empty_album() {
        let mut cache = ArtworkCache::with_capacities(50, 2);
        let track1 = TrackKey {
            title: "Get Lucky".into(),
            artist: "Daft Punk, Pharrell Williams".into(),
            album: "Random Access Memories".into(),
        };
        let track2 = TrackKey {
            title: "Instant Crush".into(),
            artist: "Daft Punk feat. Julian Casablancas".into(),
            album: "Random Access Memories".into(),
        };

        cache.insert_cached(
            track1,
            Some("https://resources.tidal.com/images/ram/1280x1280.jpg".into()),
            Some("https://tidal.com/browse/track/100".into()),
            Some(ArtworkProvider::Tidal),
        );

        // Exact track lookup stays Miss for track2, while album cover & fallback hit without track_url.
        assert_eq!(cache.get_cached(&track2), CacheLookup::Miss);
        assert_eq!(
            cache.get_album_cover(&track2),
            Some((
                "https://resources.tidal.com/images/ram/1280x1280.jpg".into(),
                ArtworkProvider::Tidal,
            ))
        );
        assert_eq!(
            cache.get_cached_with_album(&track2, true),
            CacheLookup::Hit {
                url: Some("https://resources.tidal.com/images/ram/1280x1280.jpg".into()),
                track_url: None,
                provider: Some(ArtworkProvider::Tidal),
            }
        );
        assert_eq!(
            cache.get_cached_with_album(&track2, false),
            CacheLookup::Miss
        );

        // Empty album must not participate in album-level caching.
        let empty_album = TrackKey {
            title: "Single".into(),
            artist: "Daft Punk".into(),
            album: "   ".into(),
        };
        cache.insert_album_cover(
            &empty_album,
            "https://example.com/single.jpg".into(),
            ArtworkProvider::Deezer,
        );
        assert!(cache.get_album_cover(&empty_album).is_none());

        // Album LRU capacity of 2 evicts oldest album.
        let alb2 = TrackKey {
            title: "Song A".into(),
            artist: "Artist 2".into(),
            album: "Album 2".into(),
        };
        let alb3 = TrackKey {
            title: "Song B".into(),
            artist: "Artist 3".into(),
            album: "Album 3".into(),
        };
        cache.insert_album_cover(
            &alb2,
            "https://example.com/2.jpg".into(),
            ArtworkProvider::Deezer,
        );
        cache.insert_album_cover(
            &alb3,
            "https://example.com/3.jpg".into(),
            ArtworkProvider::Itunes,
        );
        assert!(cache.get_album_cover(&track2).is_none());
        assert!(cache.get_album_cover(&alb2).is_some());
        assert!(cache.get_album_cover(&alb3).is_some());
    }

    #[test]
    fn disk_cache_roundtrip_respects_ttl_and_bounds() {
        let dir = test_temp_dir("disk-cache");
        let path = dir.join("artwork-cache.json");

        let base_time: u64 = 1_700_000_000;
        let k1 = TrackKey {
            title: "Fresh Track".into(),
            artist: "Artist One".into(),
            album: "Album One".into(),
        };
        let k2 = TrackKey {
            title: "Old Track".into(),
            artist: "Artist Two".into(),
            album: "Album Two".into(),
        };
        let k_neg = TrackKey {
            title: "Negative Track".into(),
            artist: "Artist Three".into(),
            album: "Album Three".into(),
        };

        let mut writer = ArtworkCache::new();
        writer.insert_cached_at(
            k2.clone(),
            Some("https://example.com/old.jpg".into()),
            None,
            Some(ArtworkProvider::Deezer),
            base_time,
        );
        writer.insert_cached_at(
            k1.clone(),
            Some("https://resources.tidal.com/images/fresh/1280x1280.jpg".into()),
            Some("https://tidal.com/browse/track/42".into()),
            Some(ArtworkProvider::Tidal),
            base_time + 100_000,
        );
        writer.insert_cached_at(k_neg.clone(), None, None, None, base_time + 100_000);
        assert!(writer.is_dirty());

        writer
            .save_to_path_at(&path, base_time + 100_000)
            .expect("save should succeed");
        assert!(!writer.is_dirty());

        // Reload right before k2 expires (base_time + 7 days - 1s): both positive entries load, negative skipped.
        let mut reader_before = ArtworkCache::new();
        let loaded_before = reader_before
            .load_from_path_at(&path, base_time + POSITIVE_CACHE_TTL_SECS - 1)
            .expect("load before expiry");
        assert_eq!(loaded_before, 2);
        assert_eq!(
            reader_before.get_cached_at(&k1, base_time + POSITIVE_CACHE_TTL_SECS - 1),
            CacheLookup::Hit {
                url: Some("https://resources.tidal.com/images/fresh/1280x1280.jpg".into()),
                track_url: Some("https://tidal.com/browse/track/42".into()),
                provider: Some(ArtworkProvider::Tidal),
            }
        );
        assert_eq!(
            reader_before.get_cached_at(&k_neg, base_time + POSITIVE_CACHE_TTL_SECS - 1),
            CacheLookup::Miss
        );

        // Reload at base_time + 7 days: k2 is expired, only k1 loads (and populates album cache).
        let mut reader_after = ArtworkCache::new();
        let loaded_after = reader_after
            .load_from_path_at(&path, base_time + POSITIVE_CACHE_TTL_SECS)
            .expect("load after k2 expiry");
        assert_eq!(loaded_after, 1);
        assert_eq!(
            reader_after.get_cached_at(&k2, base_time + POSITIVE_CACHE_TTL_SECS),
            CacheLookup::Miss
        );
        assert!(
            reader_after
                .get_album_cover_at(&k1, base_time + POSITIVE_CACHE_TTL_SECS)
                .is_some()
        );

        // Missing file returns Ok(0) hermetically.
        let mut cold = ArtworkCache::new();
        assert_eq!(
            cold.load_from_path(&dir.join("missing.json"))
                .expect("missing cache file should return 0"),
            0
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_cache_caps_entries_at_500_and_rejects_invalid_urls() {
        let dir = test_temp_dir("disk-cap");
        let path = dir.join("artwork-cache.json");
        let now = 1_700_000_000;

        let mut entries = Vec::with_capacity(550);
        entries.push(DiskCacheEntry {
            title: "Bad HTTP".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            url: "http://insecure.example.com/art.jpg".into(),
            track_url: Some("http://insecure.example.com/track".into()),
            provider: ArtworkProvider::Deezer,
            cached_at_unix_secs: now,
        });
        for i in 0..550 {
            entries.push(DiskCacheEntry {
                title: format!("Title {i}"),
                artist: format!("Artist {i}"),
                album: format!("Album {i}"),
                url: format!("https://example.com/{i}.jpg"),
                track_url: None,
                provider: ArtworkProvider::Itunes,
                cached_at_unix_secs: now,
            });
        }

        let raw = serde_json::to_vec(&DiskCacheFile {
            version: DISK_CACHE_VERSION,
            entries,
        })
        .expect("serialize test file");
        fs::write(&path, raw).expect("write test file");

        let mut cache = ArtworkCache::new();
        let loaded = cache
            .load_from_path_at(&path, now + 10)
            .expect("load capped cache");
        assert_eq!(loaded, CACHE_CAPACITY);
        assert_eq!(cache.cache_len(), CACHE_CAPACITY);
        assert_eq!(
            cache.get_cached_at(
                &TrackKey {
                    title: "Bad HTTP".into(),
                    artist: "Artist".into(),
                    album: "Album".into(),
                },
                now + 10,
            ),
            CacheLookup::Miss
        );
        // Entry 0 was first valid entry (MRU), entry 500 was beyond 500 cap.
        assert!(matches!(
            cache.get_cached_at(
                &TrackKey {
                    title: "Title 0".into(),
                    artist: "Artist 0".into(),
                    album: "Album 0".into(),
                },
                now + 10,
            ),
            CacheLookup::Hit { .. }
        ));
        assert_eq!(
            cache.get_cached_at(
                &TrackKey {
                    title: "Title 500".into(),
                    artist: "Artist 500".into(),
                    album: "Album 500".into(),
                },
                now + 10,
            ),
            CacheLookup::Miss
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
