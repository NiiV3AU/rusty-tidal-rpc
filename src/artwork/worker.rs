use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{Builder, JoinHandle},
};

use anyhow::Result;

use crate::{
    artwork::{
        http::ActiveHttpCancel,
        providers::{ArtworkLookupOutcome, ArtworkResolver},
    },
    model::{ArtworkRequest, ArtworkResult, PlaybackState, Track},
};

#[derive(Debug)]
struct WorkerSlot {
    pending: Option<(u64, ArtworkRequest)>,
    closed: bool,
}

#[derive(Debug)]
pub(crate) struct ArtworkWorker {
    queue: Arc<(Mutex<WorkerSlot>, Condvar)>,
    latest_request_id: Arc<AtomicU64>,
    next_request_id: AtomicU64,
    closed: Arc<AtomicBool>,
    active_cancel: ActiveHttpCancel,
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
            move |track, req, is_cancelled, cancel| {
                resolver.lookup_with_config_cancellable(
                    track,
                    req.country_code.as_deref(),
                    &req.providers,
                    cancel,
                    is_cancelled,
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
        L: Fn(
                &Track,
                &ArtworkRequest,
                &dyn Fn() -> bool,
                &ActiveHttpCancel,
            ) -> ArtworkLookupOutcome
            + Send
            + 'static,
    {
        Self::spawn_inner(running, lookup_fn, on_resolved)
    }

    fn spawn_inner<F, L>(running: Arc<AtomicBool>, lookup_fn: L, on_resolved: F) -> Result<Self>
    where
        F: Fn(ArtworkResult) + Send + Sync + 'static,
        L: Fn(
                &Track,
                &ArtworkRequest,
                &dyn Fn() -> bool,
                &ActiveHttpCancel,
            ) -> ArtworkLookupOutcome
            + Send
            + 'static,
    {
        let queue = Arc::new((
            Mutex::new(WorkerSlot {
                pending: None,
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_queue = Arc::clone(&queue);
        let latest_request_id = Arc::new(AtomicU64::new(0));
        let worker_latest_id = Arc::clone(&latest_request_id);
        let closed = Arc::new(AtomicBool::new(false));
        let worker_closed = Arc::clone(&closed);
        let active_cancel = ActiveHttpCancel::new();
        let worker_cancel = active_cancel.clone();
        let callback = Arc::new(on_resolved);

        let handle = Builder::new()
            .name("tidal-artwork-resolver".into())
            .spawn(move || {
                loop {
                    let next_item = {
                        let (lock, cvar) = &*worker_queue;
                        let Ok(mut slot) = lock.lock() else {
                            break;
                        };
                        while slot.pending.is_none() && !slot.closed {
                            let Ok(guard) = cvar.wait(slot) else {
                                return;
                            };
                            slot = guard;
                        }
                        if slot.closed {
                            break;
                        }
                        slot.pending.take()
                    };

                    let Some((req_id, request)) = next_item else {
                        continue;
                    };
                    if !running.load(Ordering::Relaxed) || worker_closed.load(Ordering::Acquire) {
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
                        listen_url: None,
                    };
                    let is_cancelled = || {
                        !running.load(Ordering::Relaxed)
                            || worker_closed.load(Ordering::Acquire)
                            || worker_latest_id.load(Ordering::Acquire) != req_id
                    };
                    let outcome = lookup_fn(&dummy_track, &request, &is_cancelled, &worker_cancel);
                    let superseded = worker_latest_id.load(Ordering::Acquire) != req_id;
                    let shutting_down =
                        !running.load(Ordering::Relaxed) || worker_closed.load(Ordering::Acquire);
                    if !shutting_down && (outcome.url.is_some() || !superseded) {
                        let error = (outcome.url.is_none() && outcome.had_error)
                            .then(|| "Artwork provider lookup failed".to_owned());
                        callback(ArtworkResult {
                            key: request.key,
                            url: outcome.url,
                            track_url: outcome.track_url,
                            provider: outcome.provider,
                            generation: request.generation,
                            error,
                        });
                    }
                }
            })?;

        Ok(Self {
            queue,
            latest_request_id,
            next_request_id: AtomicU64::new(0),
            closed,
            active_cancel,
            worker_handle: Some(handle),
        })
    }

    pub(crate) fn request(&self, request: ArtworkRequest) -> bool {
        {
            let (lock, cvar) = &*self.queue;
            let Ok(mut slot) = lock.lock() else {
                return false;
            };
            if slot.closed {
                return false;
            }
            let req_id = self.next_request_id.fetch_add(1, Ordering::Relaxed) + 1;
            self.latest_request_id.store(req_id, Ordering::Release);
            slot.pending = Some((req_id, request));
            cvar.notify_one();
        }
        self.active_cancel.cancel();
        true
    }

    pub(crate) fn cancel_inflight(&self) {
        {
            let (lock, _cvar) = &*self.queue;
            let Ok(mut slot) = lock.lock() else {
                return;
            };
            if slot.closed {
                return;
            }
            let req_id = self.next_request_id.fetch_add(1, Ordering::Relaxed) + 1;
            self.latest_request_id.store(req_id, Ordering::Release);
            slot.pending = None;
        }
        self.active_cancel.cancel();
    }
}

impl Drop for ArtworkWorker {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        {
            let (lock, cvar) = &*self.queue;
            if let Ok(mut slot) = lock.lock() {
                slot.closed = true;
                slot.pending = None;
                cvar.notify_all();
            }
        }
        self.active_cancel.cancel();
        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc::sync_channel, thread, time::Duration};

    use super::*;
    use crate::{config::ArtworkProvider, model::TrackKey};

    fn make_request(title: &str, generation: u64) -> ArtworkRequest {
        ArtworkRequest {
            key: TrackKey {
                title: title.into(),
                artist: "Artist".into(),
                album: "Album".into(),
            },
            title: title.into(),
            artist: "Artist".into(),
            album: "Album".into(),
            generation,
            country_code: None,
            providers: vec![ArtworkProvider::Tidal],
        }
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
    fn artwork_worker_drains_stale_burst_requests() {
        let running = Arc::new(AtomicBool::new(true));
        let (started_tx, started_rx) = sync_channel::<()>(1);
        let (release_tx, release_rx) = sync_channel::<()>(1);
        let (tx, rx) = sync_channel(10);

        let lookup_fn = move |track: &Track,
                              _req: &ArtworkRequest,
                              _is_cancelled: &dyn Fn() -> bool,
                              _cancel: &ActiveHttpCancel| {
            if track.title == "Burst1" {
                let _ = started_tx.send(());
                let _ = release_rx.recv();
            }
            ArtworkLookupOutcome {
                url: Some(format!("https://example.com/{}.jpg", track.title)),
                track_url: None,
                provider: Some(ArtworkProvider::Tidal),
                had_error: false,
            }
        };

        let worker =
            ArtworkWorker::spawn_with_lookup(Arc::clone(&running), lookup_fn, move |res| {
                let _ = tx.send(res);
            })
            .expect("spawn_with_lookup should succeed");

        assert!(worker.request(make_request("Burst1", 1)));
        started_rx
            .recv()
            .expect("worker should have started Burst1");

        assert!(worker.request(make_request("Burst2", 2)));
        assert!(worker.request(make_request("Burst3", 3)));
        assert!(worker.request(make_request("Burst4", 4)));

        release_tx.send(()).expect("should release Burst1");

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

        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn artwork_worker_propagates_track_url_and_error() {
        let running = Arc::new(AtomicBool::new(true));
        let (tx, rx) = sync_channel(4);

        let lookup_fn =
            move |track: &Track,
                  _req: &ArtworkRequest,
                  _is_cancelled: &dyn Fn() -> bool,
                  _cancel: &ActiveHttpCancel| match track.title.as_str() {
                "WithTrackUrl" => ArtworkLookupOutcome {
                    url: Some("https://resources.tidal.com/images/a/1280x1280.jpg".into()),
                    track_url: Some("https://tidal.com/browse/track/99".into()),
                    provider: Some(ArtworkProvider::Tidal),
                    had_error: false,
                },
                "ApiError" => ArtworkLookupOutcome {
                    url: None,
                    track_url: None,
                    provider: None,
                    had_error: true,
                },
                _ => ArtworkLookupOutcome::default(),
            };

        let worker =
            ArtworkWorker::spawn_with_lookup(Arc::clone(&running), lookup_fn, move |res| {
                let _ = tx.send(res);
            })
            .expect("spawn_with_lookup should succeed");

        assert!(worker.request(make_request("WithTrackUrl", 1)));
        let resolved = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("WithTrackUrl result");
        assert_eq!(
            resolved.track_url.as_deref(),
            Some("https://tidal.com/browse/track/99")
        );
        assert_eq!(resolved.error, None);

        assert!(worker.request(make_request("ApiError", 2)));
        let err_res = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("ApiError result");
        assert_eq!(err_res.url, None);
        assert_eq!(err_res.track_url, None);
        assert!(err_res.error.is_some());

        assert!(worker.request(make_request("NotFound", 3)));
        let miss_res = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("NotFound result");
        assert_eq!(miss_res.url, None);
        assert_eq!(miss_res.error, None);
    }

    #[test]
    fn artwork_worker_cancels_inflight_on_cancel_and_drop() {
        let running = Arc::new(AtomicBool::new(true));
        let (started_tx, started_rx) = sync_channel::<()>(2);
        let (cancelled_tx, cancelled_rx) = sync_channel::<()>(2);
        let (tx, rx) = sync_channel(4);

        let lookup_fn = move |_track: &Track,
                              _req: &ArtworkRequest,
                              is_cancelled: &dyn Fn() -> bool,
                              _cancel: &ActiveHttpCancel| {
            let _ = started_tx.send(());
            while !is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            let _ = cancelled_tx.send(());
            ArtworkLookupOutcome::default()
        };

        let worker =
            ArtworkWorker::spawn_with_lookup(Arc::clone(&running), lookup_fn, move |res| {
                let _ = tx.send(res);
            })
            .expect("spawn_with_lookup should succeed");

        assert!(worker.request(make_request("Slow1", 1)));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("started Slow1");
        worker.cancel_inflight();
        cancelled_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Slow1 should observe cancellation immediately");
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());

        assert!(worker.request(make_request("Slow2", 2)));
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("started Slow2");
        drop(worker);
        cancelled_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("Slow2 should observe cancellation immediately on Drop");
        assert!(rx.try_recv().is_err());
    }
}
