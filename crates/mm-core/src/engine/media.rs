//! Image fetching for the engine: one spawned task per wanted key, at most
//! `MAX_FETCHES` images fetching or fetched but not yet decoded, and
//! `MAX_DECODES` decodes at once, decoding off the async threads. Results
//! come back to the engine loop as `Event::Media`, as do the periodic
//! sweeps of stale images.

use std::sync::Arc;
use std::time::Duration;

use mm_api::{Client, ExternalFetcher};
use tokio::sync::{Semaphore, mpsc};
use tokio::time::{Interval, MissedTickBehavior};

use super::Engine;
use crate::heap;
use crate::media::{Image, MediaCache, decode};
use crate::rich::MediaKey;

/// Decoded RGBA kept in memory.
const MEDIA_BUDGET: usize = 48 * 1024 * 1024;
/// Images being fetched, or fetched and not yet decoded, at once.
const MAX_FETCHES: usize = 4;
/// Decodes running at once. A full decode may allocate up to
/// `DecodeLimits::DEFAULT.fallback_alloc`, so this bounds decode memory.
const MAX_DECODES: usize = 1;
/// Decode box for pictures: 400 x 300 logical px at 2x.
const PICTURE_BOX: (u32, u32) = (800, 600);
const EMOJI_BOX: (u32, u32) = (64, 64);
/// How often stale images are swept out.
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// A finished fetch: the session generation it was started in, the key and
/// the decoded image or why it failed.
pub(super) type Done = (u64, MediaKey, Result<Image, String>);

/// What the engine loop hears from `Media::next`.
pub(super) enum MediaEvent {
    Done(Done),
    Sweep,
}

/// The engine's clock as a `std` instant, so a paused tokio clock (in
/// tests) moves the cache's notion of time too.
fn now() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

pub(super) struct Media {
    pub(super) cache: MediaCache,
    /// `None` if the client could not be built: external images then fail.
    fetcher: Option<ExternalFetcher>,
    fetches: Arc<Semaphore>,
    /// Kept across resets, so an earlier session's decode still counts.
    decodes: Arc<Semaphore>,
    tx: mpsc::UnboundedSender<Done>,
    rx: mpsc::UnboundedReceiver<Done>,
    /// Bumped on every reset, so results of an earlier session are dropped.
    generation: u64,
    sweeps: Interval,
}

impl Media {
    pub(super) fn new() -> Media {
        let fetcher = ExternalFetcher::new()
            .inspect_err(|error| tracing::warn!(%error, "no external image client"))
            .ok();
        let (tx, rx) = mpsc::unbounded_channel();
        let first = tokio::time::Instant::now() + SWEEP_INTERVAL;
        let mut sweeps = tokio::time::interval_at(first, SWEEP_INTERVAL);
        sweeps.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Media {
            cache: MediaCache::new(MEDIA_BUDGET),
            fetcher,
            fetches: Arc::new(Semaphore::new(MAX_FETCHES)),
            decodes: Arc::new(Semaphore::new(MAX_DECODES)),
            tx,
            rx,
            generation: 0,
            sweeps,
        }
    }

    /// Forgets every image; results still in flight will be ignored, and
    /// their downloads no longer hold up the next session's. The freed
    /// memory goes back to the OS.
    pub(super) fn reset(&mut self) {
        self.cache.clear();
        self.generation += 1;
        self.fetches = Arc::new(Semaphore::new(MAX_FETCHES));
        heap::trim();
    }

    /// The next finished fetch, or the next sweep when it is due.
    pub(super) async fn next(&mut self) -> MediaEvent {
        tokio::select! {
            Some(done) = self.rx.recv() => MediaEvent::Done(done),
            _ = self.sweeps.tick() => MediaEvent::Sweep,
        }
    }

    pub(super) fn handle(&mut self, event: MediaEvent) {
        match event {
            MediaEvent::Done(done) => self.done(done),
            MediaEvent::Sweep => {
                self.sweep(now());
            }
        }
    }

    /// Takes in a finished fetch unless it belongs to an earlier session.
    fn done(&mut self, (generation, key, result): Done) {
        if generation == self.generation {
            self.cache.finish(key, result, now());
        }
    }

    /// Evicts stale images; if any went, returns the freed memory to the OS.
    /// Returns how many went (the engine emits the view after every event,
    /// so their removal shows at once).
    fn sweep(&mut self, now: std::time::Instant) -> usize {
        let evicted = self.cache.sweep(now);
        if evicted > 0 {
            tracing::debug!(evicted, "stale media swept");
            heap::trim();
        }
        evicted
    }
}

impl Engine {
    /// Starts fetching the keys that are not cached or loading yet; keys
    /// already `Ready` are marked as just used.
    pub(super) fn load_media(&mut self, keys: &[MediaKey]) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let media = &mut self.media;
        for key in media.cache.wanted(keys, now()) {
            let client = client.clone();
            let fetcher = media.fetcher.clone();
            let fetches = Arc::clone(&media.fetches);
            let decodes = Arc::clone(&media.decodes);
            let tx = media.tx.clone();
            let generation = media.generation;
            tokio::spawn(async move {
                let result = load(&client, fetcher.as_ref(), &key, &fetches, &decodes).await;
                let _ = tx.send((generation, key, result));
            });
        }
    }

    /// Opens the current team's member channel named `name`, if any.
    pub(super) async fn open_channel_by_name(&mut self, name: &str) {
        let store = &self.store;
        let found = store
            .current_team
            .as_ref()
            .and_then(|team| store.team_channels.get(team))
            .into_iter()
            .flatten()
            .find(|id| store.channels.get(*id).is_some_and(|c| c.name == name))
            .cloned();
        if let Some(channel_id) = found {
            self.open_channel(channel_id).await;
        }
    }
}

/// Fetches `key`, then decodes it into its display box.
async fn load(
    client: &Client,
    fetcher: Option<&ExternalFetcher>,
    key: &MediaKey,
    fetches: &Semaphore,
    decodes: &Semaphore,
) -> Result<Image, String> {
    fetch_then_decode(
        fetches,
        decodes,
        fetch(client, fetcher, key),
        |(bytes, (max_w, max_h))| decode(&bytes, max_w, max_h),
    )
    .await
}

/// Runs `fetch` under a permit of `fetches`, then `decode` on its output on
/// a blocking thread under a permit of `decodes`. The fetch permit is held
/// until the decode is done, so fetched bytes in memory (waiting or being
/// decoded) never exceed `MAX_FETCHES` x `MAX_MEDIA_BYTES`.
async fn fetch_then_decode<F, D, B, T>(
    fetches: &Semaphore,
    decodes: &Semaphore,
    fetch: F,
    decode: D,
) -> Result<T, String>
where
    F: Future<Output = Result<B, String>>,
    D: FnOnce(B) -> Result<T, String> + Send + 'static,
    B: Send + 'static,
    T: Send + 'static,
{
    let _fetch = fetches.acquire().await.map_err(|e| e.to_string())?;
    let bytes = fetch.await?;
    let _decode = decodes.acquire().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || decode(bytes))
        .await
        .map_err(|e| e.to_string())?
}

/// Fetches `key`'s bytes through the right client, with its display box.
async fn fetch(
    client: &Client,
    fetcher: Option<&ExternalFetcher>,
    key: &MediaKey,
) -> Result<(Vec<u8>, (u32, u32)), String> {
    let (bytes, (max_w, max_h)) = match key {
        MediaKey::FilePreview(id) => (client.file_preview(id).await, PICTURE_BOX),
        MediaKey::Emoji(id) => (client.emoji_image(id).await, EMOJI_BOX),
        MediaKey::External(url) => match fetcher {
            Some(fetcher) => (fetcher.fetch(url).await, PICTURE_BOX),
            None => return Err("no external image client".to_string()),
        },
    };
    Ok((bytes.map_err(|e| e.to_string())?, (max_w, max_h)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn decodes_run_one_at_a_time() {
        let decodes = Arc::new(Semaphore::new(MAX_DECODES));
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let tasks: Vec<_> = (0..6)
            .map(|_| {
                let (decodes, running, peak) = (
                    Arc::clone(&decodes),
                    Arc::clone(&running),
                    Arc::clone(&peak),
                );
                tokio::spawn(async move {
                    let fetches = Semaphore::new(6);
                    fetch_then_decode(&fetches, &decodes, async { Ok(()) }, move |()| {
                        let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(20));
                        running.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
                })
            })
            .collect();
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        assert_eq!(MAX_DECODES, 1);
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fetch_permit_held_until_decode_finishes() {
        let fetches = Arc::new(Semaphore::new(2));
        let decodes = Arc::new(Semaphore::new(1));
        let fetched = Arc::new(AtomicUsize::new(0));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let tasks: Vec<_> = (0..3)
            .map(|_| {
                let (fetches, decodes, fetched, released) = (
                    Arc::clone(&fetches),
                    Arc::clone(&decodes),
                    Arc::clone(&fetched),
                    Arc::clone(&released),
                );
                tokio::spawn(async move {
                    let fetch = async {
                        fetched.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    };
                    fetch_then_decode(&fetches, &decodes, fetch, move |()| {
                        released.lock().unwrap().recv().unwrap();
                        Ok(())
                    })
                    .await
                })
            })
            .collect();
        // One task decodes (blocked) and one waits for the decode permit.
        let deadline = Instant::now() + Duration::from_secs(2);
        while decodes.available_permits() > 0 || fetched.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "decode never started");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        // Both still hold their fetch permits, so the third cannot fetch.
        assert_eq!(fetches.available_permits(), 0);
        assert_eq!(fetched.load(Ordering::SeqCst), 2);
        for _ in 0..3 {
            release.send(()).unwrap();
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }
        assert_eq!(fetched.load(Ordering::SeqCst), 3);
        assert_eq!(fetches.available_permits(), 2);
    }
}
