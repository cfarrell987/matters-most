//! Image fetching for the engine: one spawned task per wanted key, at most
//! `MAX_FETCHES` images fetching or fetched but not yet decoded, and
//! `MAX_DECODES` decodes at once, decoding off the async threads. Results
//! come back to the engine loop as `Event::Media`, as do the periodic
//! sweeps of stale images.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
/// Display box of a picture, in logical px; decoded at the window's scale.
const PICTURE_BOX: (f32, f32) = (400.0, 300.0);
/// Display box of a custom emoji, in logical px.
const EMOJI_BOX: f32 = 32.0;
/// Scale assumed until the desktop reports the window's.
const DEFAULT_SCALE: f32 = 2.0;
/// Scales outside this range are clamped to it.
const SCALE_RANGE: (f32, f32) = (1.0, 3.0);
/// How often stale images are swept out.
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// A finished fetch: the session generation it was started in, the key and
/// the decoded image or why it failed.
pub(super) type Done = (u64, MediaKey, Result<Image, String>);

/// Decode boxes in physical px, for one display scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Boxes {
    picture: (u32, u32),
    emoji: (u32, u32),
}

impl Boxes {
    /// The boxes at `scale` (clamped to `SCALE_RANGE`), rounded up.
    pub(super) fn at(scale: f32) -> Boxes {
        let scale = if scale.is_finite() {
            scale.clamp(SCALE_RANGE.0, SCALE_RANGE.1)
        } else {
            DEFAULT_SCALE
        };
        let px = |logical: f32| (logical * scale).ceil() as u32;
        Boxes {
            picture: (px(PICTURE_BOX.0), px(PICTURE_BOX.1)),
            emoji: (px(EMOJI_BOX), px(EMOJI_BOX)),
        }
    }
}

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
    /// Bumped on every reset. Tasks of an earlier session see it and give up
    /// before decoding; results they still send are dropped.
    generation: Arc<AtomicU64>,
    sweeps: Interval,
    /// Set when images were dropped; the next sweep tick returns the memory
    /// to the OS. Not at once: the last emitted view (and the app's image
    /// handles) still share the dropped buffers until the app applies the
    /// next view, so trimming then would release nothing.
    trim_pending: bool,
    /// `heap::trim`, run on a blocking thread; replaceable in tests.
    trim: fn(),
    /// Decode boxes for new fetches. A scale change leaves images already
    /// decoded as they are: they still display at the right size, and the
    /// stale sweep or LRU replaces them in time.
    boxes: Boxes,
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
            generation: Arc::default(),
            sweeps,
            trim_pending: false,
            trim: heap::trim,
            boxes: Boxes::at(DEFAULT_SCALE),
        }
    }

    /// The window's display scale: later decodes fit its physical pixels.
    pub(super) fn set_scale(&mut self, scale: f32) {
        self.boxes = Boxes::at(scale);
    }

    /// Whether the session of now is still the current one.
    fn is_current(&self) -> impl Fn() -> bool + Send + 'static {
        let generation = Arc::clone(&self.generation);
        let now = generation.load(Ordering::SeqCst);
        move || generation.load(Ordering::SeqCst) == now
    }

    /// Runs `load` for `key` on its own task. Its result comes back through
    /// `next`, and so does an `Err` if the task panics or is dropped first,
    /// so the key never stays `Loading`.
    pub(super) fn spawn_load(
        &self,
        key: MediaKey,
        load: impl Future<Output = Result<Image, String>> + Send + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let report = Report {
            tx: self.tx.clone(),
            generation: self.generation.load(Ordering::SeqCst),
            key: Some(key),
        };
        tokio::spawn(async move {
            let result = load.await;
            report.send(result);
        })
    }

    /// Forgets every image; results still in flight will be ignored, and
    /// their downloads no longer hold up the next session's. The freed
    /// memory goes back to the OS at the next sweep tick.
    pub(super) fn reset(&mut self) {
        self.cache.clear();
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.fetches = Arc::new(Semaphore::new(MAX_FETCHES));
        self.trim_pending = true;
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
            MediaEvent::Sweep => drop(self.on_tick(now())),
        }
    }

    /// Takes in a finished fetch unless it belongs to an earlier session.
    fn done(&mut self, (generation, key, result): Done) {
        if generation == self.generation.load(Ordering::SeqCst) {
            self.cache.finish(key, result, now());
        }
    }

    /// A sweep tick: returns memory dropped since the last tick to the OS
    /// (the app has long since let go of it), then evicts stale images and,
    /// if any went, leaves their memory for the next tick. The engine loop
    /// sends a view afterwards only if it changed, so a tick that evicts
    /// nothing sends none.
    ///
    /// The trim walks the whole heap, so it runs on a blocking thread, not
    /// the engine task; its handle is returned for tests.
    fn on_tick(&mut self, now: std::time::Instant) -> Option<tokio::task::JoinHandle<()>> {
        let trim =
            std::mem::take(&mut self.trim_pending).then(|| tokio::task::spawn_blocking(self.trim));
        let evicted = self.cache.sweep(now);
        if evicted > 0 {
            tracing::debug!(evicted, "stale media swept");
            self.trim_pending = true;
        }
        trim
    }
}

/// Sends a media task's result once; if the task ends without one (it
/// panicked or was dropped), sends an `Err` from `drop` instead.
struct Report {
    tx: mpsc::UnboundedSender<Done>,
    generation: u64,
    /// `None` once sent.
    key: Option<MediaKey>,
}

impl Report {
    fn send(mut self, result: Result<Image, String>) {
        if let Some(key) = self.key.take() {
            let _ = self.tx.send((self.generation, key, result));
        }
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let error = "media task ended without a result".to_string();
            let _ = self.tx.send((self.generation, key, Err(error)));
        }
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
        let boxes = media.boxes;
        for key in media.cache.wanted(keys, now()) {
            let client = client.clone();
            let fetcher = media.fetcher.clone();
            let fetches = Arc::clone(&media.fetches);
            let decodes = Arc::clone(&media.decodes);
            let is_current = media.is_current();
            let task_key = key.clone();
            media.spawn_load(key, async move {
                let fetch = fetch(&client, fetcher.as_ref(), &task_key, boxes);
                load(fetch, &fetches, &decodes, is_current).await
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

/// Runs `fetch`, then decodes the bytes into their display box unless the
/// session has changed meanwhile.
async fn load(
    fetch: impl Future<Output = Result<(Vec<u8>, (u32, u32)), String>>,
    fetches: &Semaphore,
    decodes: &Semaphore,
    is_current: impl Fn() -> bool,
) -> Result<Image, String> {
    fetch_then_decode(
        fetches,
        decodes,
        is_current,
        fetch,
        |(bytes, (max_w, max_h))| decode(&bytes, max_w, max_h),
    )
    .await
}

/// Runs `fetch` under a permit of `fetches`, then `decode` on its output on
/// a blocking thread under a permit of `decodes`. The fetch permit is held
/// until the decode is done, so fetched bytes in memory (waiting or being
/// decoded) never exceed `MAX_FETCHES` x `MAX_MEDIA_BYTES`. Gives up without
/// decoding if `is_current` turns false (the session ended), checked before
/// waiting for the decode permit and again once it is held, so an earlier
/// session's queued work never delays the next session's decodes.
async fn fetch_then_decode<F, D, B, T>(
    fetches: &Semaphore,
    decodes: &Semaphore,
    is_current: impl Fn() -> bool,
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
    const STALE: &str = "session ended before the decode";
    if !is_current() {
        return Err(STALE.into());
    }
    let _decode = decodes.acquire().await.map_err(|e| e.to_string())?;
    if !is_current() {
        return Err(STALE.into());
    }
    tokio::task::spawn_blocking(move || decode(bytes))
        .await
        .map_err(|e| e.to_string())?
}

/// Fetches `key`'s bytes through the right client, with its decode box.
async fn fetch(
    client: &Client,
    fetcher: Option<&ExternalFetcher>,
    key: &MediaKey,
    boxes: Boxes,
) -> Result<(Vec<u8>, (u32, u32)), String> {
    let (bytes, (max_w, max_h)) = match key {
        MediaKey::FilePreview(id) => (client.file_preview(id).await, boxes.picture),
        MediaKey::Emoji(id) => (client.emoji_image(id).await, boxes.emoji),
        MediaKey::External(url) => match fetcher {
            Some(fetcher) => (fetcher.fetch(url).await, boxes.picture),
            None => return Err("no external image client".to_string()),
        },
    };
    Ok((bytes.map_err(|e| e.to_string())?, (max_w, max_h)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use crate::media::MediaState;
    use std::time::{Duration, Instant};

    use super::*;

    static TRIMS: AtomicUsize = AtomicUsize::new(0);

    fn count_trim() {
        TRIMS.fetch_add(1, Ordering::SeqCst);
    }

    #[tokio::test]
    async fn trim_deferred_to_next_tick() {
        let mut media = Media::new();
        media.trim = count_trim;
        let t = Instant::now();
        let key = MediaKey::FilePreview("a".into());
        let image = Image {
            width: 1,
            height: 1,
            rgba: vec![0u8; 4].into(),
        };
        media.cache.wanted(std::slice::from_ref(&key), t);
        media.cache.finish(key.clone(), Ok(image), t);
        // Nothing evicted, nothing pending: no trim.
        assert!(media.on_tick(t + Duration::from_secs(30)).is_none());
        assert_eq!(TRIMS.load(Ordering::SeqCst), 0);
        // The sweep evicts, but the old view may still hold the buffer.
        let stale = t + Duration::from_secs(16 * 60);
        assert!(media.on_tick(stale).is_none());
        assert!(!media.cache.snapshot().contains_key(&key));
        assert_eq!(TRIMS.load(Ordering::SeqCst), 0);
        assert!(media.trim_pending);
        // The next tick trims, once, on a blocking thread.
        let trim = media.on_tick(stale + Duration::from_secs(30));
        trim.expect("trim spawned").await.unwrap();
        assert_eq!(TRIMS.load(Ordering::SeqCst), 1);
        assert!(media.on_tick(stale + Duration::from_secs(60)).is_none());
        assert_eq!(TRIMS.load(Ordering::SeqCst), 1);
        // A reset trims at the next tick too, not at once.
        media.reset();
        assert_eq!(TRIMS.load(Ordering::SeqCst), 1);
        let trim = media.on_tick(stale + Duration::from_secs(90));
        trim.expect("trim spawned").await.unwrap();
        assert_eq!(TRIMS.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn decode_boxes_follow_scale() {
        let at = |s: f32| {
            let b = Boxes::at(s);
            (b.picture, b.emoji)
        };
        assert_eq!(at(1.0), ((400, 300), (32, 32)));
        assert_eq!(at(2.0), ((800, 600), (64, 64)));
        // Fractional scales round up, so the image is never upscaled.
        assert_eq!(at(1.25), ((500, 375), (40, 40)));
        assert_eq!(at(1.33), ((532, 399), (43, 43)));
        // Clamped to 1x..3x.
        assert_eq!(at(0.5), at(1.0));
        assert_eq!(at(4.0), ((1200, 900), (96, 96)));
        assert_eq!(at(f32::NAN), at(DEFAULT_SCALE));
    }

    #[tokio::test]
    async fn set_scale_changes_the_boxes_of_later_fetches() {
        let mut media = Media::new();
        assert_eq!(media.boxes, Boxes::at(2.0));
        media.set_scale(1.0);
        assert_eq!(media.boxes.picture, (400, 300));
        assert_eq!(media.boxes.emoji, (32, 32));
    }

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
                    fetch_then_decode(
                        &fetches,
                        &decodes,
                        || true,
                        async { Ok(()) },
                        move |()| {
                            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                            peak.fetch_max(now, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(20));
                            running.fetch_sub(1, Ordering::SeqCst);
                            Ok(())
                        },
                    )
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
                    fetch_then_decode(
                        &fetches,
                        &decodes,
                        || true,
                        fetch,
                        move |()| {
                            released.lock().unwrap().recv().unwrap();
                            Ok(())
                        },
                    )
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

    /// Takes the next finished fetch into `media`.
    async fn take_done(media: &mut Media) {
        match media.next().await {
            MediaEvent::Done(done) => media.handle(MediaEvent::Done(done)),
            MediaEvent::Sweep => panic!("sweep before the result"),
        }
    }

    #[tokio::test]
    async fn panicking_fetch_task_reports_failure() {
        let mut media = Media::new();
        let (panics, dropped) = (
            MediaKey::FilePreview("p".into()),
            MediaKey::Emoji("d".into()),
        );
        media
            .cache
            .wanted(&[panics.clone(), dropped.clone()], now());
        // Unwinds without the panic hook, so the test output stays clean.
        media.spawn_load(panics.clone(), async {
            std::panic::resume_unwind(Box::new("fetch blew up"))
        });
        // A task dropped before it finishes, as on runtime shutdown.
        let stuck = media.spawn_load(dropped.clone(), std::future::pending());
        stuck.abort();
        take_done(&mut media).await;
        take_done(&mut media).await;
        let snap = media.cache.snapshot();
        assert_eq!(snap[&panics], MediaState::Failed);
        assert_eq!(snap[&dropped], MediaState::Failed);
    }

    #[tokio::test]
    async fn stale_generation_skips_decode() {
        let generation = Arc::new(AtomicU64::new(0));
        let current = {
            let generation = Arc::clone(&generation);
            move || generation.load(Ordering::SeqCst) == 0
        };
        let decoded = Arc::new(AtomicUsize::new(0));
        let decode = |decoded: &Arc<AtomicUsize>| {
            let decoded = Arc::clone(decoded);
            move |()| {
                decoded.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        };
        let fetches = Arc::new(Semaphore::new(MAX_FETCHES));
        let decodes = Arc::new(Semaphore::new(MAX_DECODES));
        // Signed out during the fetch: given up before the decode permit.
        let fetch = async {
            generation.fetch_add(1, Ordering::SeqCst);
            Ok(())
        };
        let result =
            fetch_then_decode(&fetches, &decodes, current.clone(), fetch, decode(&decoded)).await;
        assert!(result.is_err());
        assert_eq!(decoded.load(Ordering::SeqCst), 0);
        assert_eq!(decodes.available_permits(), MAX_DECODES);

        // Signed out while queued behind an earlier decode: given up once
        // the permit comes, without decoding.
        generation.store(0, Ordering::SeqCst);
        let checks = Arc::new(AtomicUsize::new(0));
        let counted = {
            let checks = Arc::clone(&checks);
            move || {
                checks.fetch_add(1, Ordering::SeqCst);
                current()
            }
        };
        let held = Arc::clone(&decodes).acquire_owned().await.unwrap();
        let (fetched_tx, fetched) = tokio::sync::oneshot::channel();
        let task = tokio::spawn({
            let (fetches, decodes) = (Arc::clone(&fetches), Arc::clone(&decodes));
            let decode = decode(&decoded);
            let fetch = async move {
                fetched_tx.send(()).unwrap();
                Ok(())
            };
            async move { fetch_then_decode(&fetches, &decodes, counted, fetch, decode).await }
        });
        // On this single-threaded runtime the task runs on from the fetch
        // through the first check until it waits for the decode permit,
        // before this test task resumes.
        fetched.await.unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 1, "first check passed");
        assert_eq!(decodes.available_permits(), 0);
        assert!(!task.is_finished(), "parked on the decode permit");
        generation.fetch_add(1, Ordering::SeqCst);
        drop(held);
        assert!(task.await.unwrap().is_err());
        // Given up by the second check, once the permit came.
        assert_eq!(checks.load(Ordering::SeqCst), 2);
        assert_eq!(decoded.load(Ordering::SeqCst), 0);
        assert_eq!(decodes.available_permits(), MAX_DECODES);
    }
}
