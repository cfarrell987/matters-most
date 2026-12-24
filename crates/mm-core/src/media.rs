//! Image decoding and the byte-budgeted LRU cache of decoded images.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::rich::MediaKey;

mod decode;

pub use decode::decode;

/// A decoded image as straight RGBA, already downscaled to display size.
#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

/// Same pixel buffer and dimensions; never compares the bytes.
impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.width == other.width
            && self.height == other.height
            && Arc::ptr_eq(&self.rgba, &other.rgba)
    }
}

impl Eq for Image {}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaState {
    Loading,
    Ready(Image),
    Failed,
}

/// Shortest and longest time a `Ready` entry may go unused before a sweep
/// evicts it.
const STALE_MIN: Duration = Duration::from_secs(2 * 60);
const STALE_MAX: Duration = Duration::from_secs(15 * 60);
/// Time constant of the ingest-rate average, in seconds.
const INGEST_TAU: f64 = 60.0;

/// Decoded bytes with exponential decay: each finished image adds its
/// bytes, and the total decays by `e^(-dt / INGEST_TAU)`. The total divided
/// by `INGEST_TAU` is an exponentially weighted moving average of the
/// ingest rate in bytes per second (a steady `r` bytes/s settles at
/// `r * INGEST_TAU`); a burst fades out with a 60 s time constant
/// (about a 42 s half-life).
#[derive(Debug, Clone, Copy)]
struct Ingest {
    bytes: f64,
    at: Instant,
}

impl Ingest {
    /// Decays the total to `now` (never backwards).
    fn decay(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.at).as_secs_f64();
        self.bytes *= (-dt / INGEST_TAU).exp();
        self.at = self.at.max(now);
    }

    fn rate(&self) -> f64 {
        self.bytes / INGEST_TAU
    }
}

/// Decoded images by key, bounded by the bytes of `Ready` RGBA (except
/// that the most recent entry is kept even if alone over the budget), with
/// entries unused for longer than `stale_after` evicted by `sweep`.
pub struct MediaCache {
    budget: usize,
    entries: Arc<HashMap<MediaKey, MediaState>>,
    /// Recency of `Ready` entries: tick to key, and key to its tick and the
    /// time it was last used.
    order: BTreeMap<u64, MediaKey>,
    used_at: HashMap<MediaKey, (u64, Instant)>,
    tick: u64,
    used: usize,
    /// `None` until the first image is decoded.
    ingest: Option<Ingest>,
}

impl MediaCache {
    pub fn new(budget: usize) -> Self {
        MediaCache {
            budget,
            entries: Arc::default(),
            order: BTreeMap::new(),
            used_at: HashMap::new(),
            tick: 0,
            used: 0,
            ingest: None,
        }
    }

    /// The keys not present yet, each once; they are now `Loading`. Keys
    /// already present count as used at `now`.
    pub fn wanted(&mut self, keys: &[MediaKey], now: Instant) -> Vec<MediaKey> {
        let mut out: Vec<MediaKey> = Vec::new();
        for key in keys {
            if self.entries.contains_key(key) {
                self.touch(key, now);
            } else if !out.contains(key) {
                out.push(key.clone());
            }
        }
        if !out.is_empty() {
            let entries = Arc::make_mut(&mut self.entries);
            for key in &out {
                entries.insert(key.clone(), MediaState::Loading);
            }
        }
        out
    }

    /// Records a fetch result at `now`. Ignored unless the key is `Loading`.
    pub fn finish(&mut self, key: MediaKey, result: Result<Image, String>, now: Instant) {
        if self.entries.get(&key) != Some(&MediaState::Loading) {
            return;
        }
        let state = match result {
            Ok(image) => {
                let bytes = image.rgba.len();
                self.used += bytes;
                let ingest = self.ingest.get_or_insert(Ingest {
                    bytes: 0.0,
                    at: now,
                });
                ingest.decay(now);
                ingest.bytes += bytes as f64;
                MediaState::Ready(image)
            }
            Err(error) => {
                tracing::debug!(?key, %error, "media failed");
                MediaState::Failed
            }
        };
        let ready = matches!(state, MediaState::Ready(_));
        Arc::make_mut(&mut self.entries).insert(key.clone(), state);
        if ready {
            self.touch(&key, now);
            self.evict();
        }
    }

    /// Marks a `Ready` entry as used at `now`.
    pub fn touch(&mut self, key: &MediaKey, now: Instant) {
        if !matches!(self.entries.get(key), Some(MediaState::Ready(_))) {
            return;
        }
        self.tick += 1;
        if let Some((old, _)) = self.used_at.insert(key.clone(), (self.tick, now)) {
            self.order.remove(&old);
        }
        self.order.insert(self.tick, key.clone());
    }

    /// How long a `Ready` entry may go unused: the time the ingest rate
    /// would take to fill the budget, clamped to [2 min, 15 min]; 15 min
    /// before anything is decoded. The rate is as of the last `finish` or
    /// `sweep`.
    pub fn stale_after(&self) -> Duration {
        let Some(rate) = self.ingest.map(|i| i.rate()).filter(|r| *r > 0.0) else {
            return STALE_MAX;
        };
        Duration::try_from_secs_f64(self.budget as f64 / rate)
            .unwrap_or(STALE_MAX)
            .clamp(STALE_MIN, STALE_MAX)
    }

    /// Evicts the `Ready` entries unused for longer than `stale_after` at
    /// `now`; returns how many. `Loading` and `Failed` entries stay.
    pub fn sweep(&mut self, now: Instant) -> usize {
        if let Some(ingest) = &mut self.ingest {
            ingest.decay(now);
        }
        let stale_after = self.stale_after();
        let stale: Vec<MediaKey> = self
            .used_at
            .iter()
            .filter(|(_, (_, at))| now.saturating_duration_since(*at) > stale_after)
            .map(|(key, _)| key.clone())
            .collect();
        for key in &stale {
            self.remove(key);
        }
        stale.len()
    }

    /// Drops least-recently-used `Ready` entries until within the budget.
    /// The most recent always stays, even when it alone is over the budget:
    /// evicting it would fetch it again every time it is shown.
    fn evict(&mut self) {
        while self.used > self.budget && self.order.len() > 1 {
            let Some(key) = self.order.first_key_value().map(|(_, k)| k.clone()) else {
                break;
            };
            self.remove(&key);
        }
    }

    /// Drops a `Ready` entry and its recency.
    fn remove(&mut self, key: &MediaKey) {
        if let Some((tick, _)) = self.used_at.remove(key) {
            self.order.remove(&tick);
        }
        if let Some(MediaState::Ready(image)) = Arc::make_mut(&mut self.entries).remove(key) {
            self.used -= image.rgba.len();
        }
    }

    pub fn snapshot(&self) -> Arc<HashMap<MediaKey, MediaState>> {
        Arc::clone(&self.entries)
    }

    /// Forgets failures so they are fetched again when next wanted.
    pub fn clear_failed(&mut self) {
        if self.entries.values().any(|s| *s == MediaState::Failed) {
            Arc::make_mut(&mut self.entries).retain(|_, s| *s != MediaState::Failed);
        }
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        *self = MediaCache::new(self.budget);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn image(width: u32, height: u32) -> Image {
        Image {
            width,
            height,
            rgba: vec![0u8; (width * height * 4) as usize].into(),
        }
    }

    fn file(id: &str) -> MediaKey {
        MediaKey::FilePreview(id.into())
    }

    #[test]
    fn cache_wanted_dedupes() {
        let t = Instant::now();
        let mut cache = MediaCache::new(1 << 20);
        let keys = [file("a"), file("b"), file("a")];
        assert_eq!(cache.wanted(&keys, t), [file("a"), file("b")]);
        assert_eq!(cache.snapshot()[&file("a")], MediaState::Loading);
        // Already loading: not wanted again.
        assert_eq!(cache.wanted(&[file("b"), file("c")], t), [file("c")]);
        cache.finish(file("a"), Ok(image(2, 2)), t);
        // Ready: not wanted again either.
        assert!(cache.wanted(&[file("a")], t).is_empty());
        assert!(matches!(cache.snapshot()[&file("a")], MediaState::Ready(_)));
    }

    #[test]
    fn cache_evicts_lru_over_budget() {
        // Room for two 10x10 images (400 bytes each).
        let t = Instant::now();
        let mut cache = MediaCache::new(800);
        cache.wanted(&[file("a"), file("b"), file("c")], t);
        cache.finish(file("a"), Ok(image(10, 10)), t);
        cache.finish(file("b"), Ok(image(10, 10)), t);
        // `a` was used more recently than `b`.
        cache.touch(&file("a"), t);
        cache.finish(file("c"), Ok(image(10, 10)), t);
        let snap = cache.snapshot();
        assert!(!snap.contains_key(&file("b")), "{snap:?}");
        assert!(matches!(snap[&file("a")], MediaState::Ready(_)));
        assert!(matches!(snap[&file("c")], MediaState::Ready(_)));
        // Loading and Failed entries are never evicted by size.
        cache.wanted(&[file("d"), file("e"), file("f")], t);
        cache.finish(file("e"), Err("boom".into()), t);
        cache.finish(file("f"), Ok(image(10, 10)), t);
        let snap = cache.snapshot();
        assert_eq!(snap[&file("d")], MediaState::Loading);
        assert_eq!(snap[&file("e")], MediaState::Failed);
        assert!(!snap.contains_key(&file("a")), "{snap:?}");
        assert!(matches!(snap[&file("c")], MediaState::Ready(_)));
        assert!(matches!(snap[&file("f")], MediaState::Ready(_)));
        // An evicted key can be wanted again.
        assert_eq!(cache.wanted(&[file("b")], t), [file("b")]);
    }

    #[test]
    fn oversized_image_stays_cached() {
        // 1600 bytes against an 800-byte budget.
        let t = Instant::now();
        let mut cache = MediaCache::new(800);
        cache.wanted(&[file("big")], t);
        cache.finish(file("big"), Ok(image(20, 20)), t);
        // Kept as the most recent entry, so showing it again fetches nothing.
        assert!(matches!(
            cache.snapshot()[&file("big")],
            MediaState::Ready(_)
        ));
        assert!(cache.wanted(&[file("big")], t).is_empty());
        // The next image pushes it out: it is now the least recent.
        cache.wanted(&[file("a")], t);
        cache.finish(file("a"), Ok(image(10, 10)), t);
        let snap = cache.snapshot();
        assert!(!snap.contains_key(&file("big")), "{snap:?}");
        assert!(matches!(snap[&file("a")], MediaState::Ready(_)));
        assert_eq!(cache.used, 400);
        // Another oversized one evicts `a` and stays itself.
        cache.wanted(&[file("big2")], t);
        cache.finish(file("big2"), Ok(image(30, 30)), t);
        let snap = cache.snapshot();
        assert!(!snap.contains_key(&file("a")), "{snap:?}");
        assert!(matches!(snap[&file("big2")], MediaState::Ready(_)));
        assert_eq!(cache.used, 3600);
    }

    #[test]
    fn rewanting_ready_key_refreshes_recency() {
        // Room for two 10x10 images; `a` and `b` loaded in that order.
        let t = Instant::now();
        let mut cache = MediaCache::new(800);
        cache.wanted(&[file("a"), file("b"), file("c")], t);
        cache.finish(file("a"), Ok(image(10, 10)), t);
        cache.finish(file("b"), Ok(image(10, 10)), t);
        // The post with `a` is shown again: wanted, not refetched...
        assert!(cache.wanted(&[file("a")], t).is_empty());
        // ...but now the most recent, so `b` goes first (true LRU, not FIFO).
        cache.finish(file("c"), Ok(image(10, 10)), t);
        let snap = cache.snapshot();
        assert!(matches!(snap[&file("a")], MediaState::Ready(_)), "{snap:?}");
        assert!(!snap.contains_key(&file("b")), "{snap:?}");
    }

    #[test]
    fn failed_not_rewanted_until_cleared() {
        let t = Instant::now();
        let mut cache = MediaCache::new(1 << 20);
        cache.wanted(&[file("a"), file("b")], t);
        cache.finish(file("a"), Err("404".into()), t);
        cache.finish(file("b"), Ok(image(1, 1)), t);
        assert!(cache.wanted(&[file("a")], t).is_empty());
        cache.clear_failed();
        assert!(!cache.snapshot().contains_key(&file("a")));
        assert!(matches!(cache.snapshot()[&file("b")], MediaState::Ready(_)));
        assert_eq!(cache.wanted(&[file("a"), file("b")], t), [file("a")]);
        cache.clear();
        assert!(cache.snapshot().is_empty());
        assert_eq!(cache.wanted(&[file("b")], t), [file("b")]);
    }

    #[test]
    fn stale_after_clamps() {
        let t = Instant::now();
        // No ingest yet: the longest.
        let cache = MediaCache::new(1_000_000);
        assert_eq!(cache.stale_after(), 15 * MIN);

        // A budget's worth decoded within seconds: the shortest.
        let mut cache = MediaCache::new(1_000_000);
        let keys: Vec<_> = (0..4).map(|i| file(&i.to_string())).collect();
        cache.wanted(&keys, t);
        for (i, key) in keys.iter().enumerate() {
            // 250 x 250 RGBA = 250,000 bytes; four of them make the budget.
            let at = t + Duration::from_secs(i as u64);
            cache.finish(key.clone(), Ok(image(250, 250)), at);
        }
        assert_eq!(cache.stale_after(), 2 * MIN);

        // A tenth of the budget at once: the rate is that over the 60 s
        // time constant, so budget / rate = 600 s.
        let mut cache = MediaCache::new(1_000_000);
        cache.wanted(&[file("a")], t);
        cache.finish(file("a"), Ok(image(250, 100)), t);
        let secs = cache.stale_after().as_secs_f64();
        assert!((secs - 600.0).abs() < 1.0, "{secs}");

        // A quiet hour later the rate has decayed: back to the longest.
        cache.sweep(t + 60 * MIN);
        assert_eq!(cache.stale_after(), 15 * MIN);
    }

    #[test]
    fn sweep_evicts_only_stale_ready() {
        let t = Instant::now();
        let mut cache = MediaCache::new(1 << 20);
        let keys = [file("a"), file("b"), file("loading"), file("failed")];
        cache.wanted(&keys, t);
        cache.finish(file("a"), Ok(image(10, 10)), t);
        cache.finish(file("b"), Ok(image(10, 20)), t);
        cache.finish(file("failed"), Err("404".into()), t);
        cache.touch(&file("b"), t + 14 * MIN);
        assert_eq!(cache.stale_after(), 15 * MIN);
        let used = cache.used;

        assert_eq!(cache.sweep(t + 16 * MIN), 1);
        let snap = cache.snapshot();
        assert!(!snap.contains_key(&file("a")), "{snap:?}");
        assert!(matches!(snap[&file("b")], MediaState::Ready(_)));
        assert_eq!(snap[&file("loading")], MediaState::Loading);
        assert_eq!(snap[&file("failed")], MediaState::Failed);
        assert_eq!(cache.used, used - 400);
        // Nothing else stale: nothing evicted, and the map is not copied.
        assert_eq!(cache.sweep(t + 16 * MIN), 0);
        assert!(Arc::ptr_eq(&snap, &cache.snapshot()));
        // `a` can be wanted again; `b` goes once it too is stale.
        assert_eq!(cache.wanted(&[file("a")], t + 16 * MIN), [file("a")]);
        assert_eq!(cache.sweep(t + 30 * MIN), 1);
        assert!(!cache.snapshot().contains_key(&file("b")));
        assert_eq!(cache.used, 0);
    }

    #[test]
    fn touch_keeps_entry_fresh() {
        let t = Instant::now();
        let mut cache = MediaCache::new(1 << 20);
        cache.wanted(&[file("a"), file("b")], t);
        cache.finish(file("a"), Ok(image(10, 10)), t);
        cache.finish(file("b"), Ok(image(10, 10)), t);
        // On screen for an hour: `a` re-touched every 30 s, `b` re-wanted
        // (as a post coming back into view does), each followed by a sweep.
        let mut now = t;
        for _ in 0..120 {
            now += Duration::from_secs(30);
            cache.touch(&file("a"), now);
            assert!(cache.wanted(&[file("b")], now).is_empty());
            assert_eq!(cache.sweep(now), 0);
        }
        // Off screen: gone once unused for longer than `stale_after`.
        assert_eq!(cache.sweep(now + 15 * MIN), 0);
        assert_eq!(cache.sweep(now + 15 * MIN + Duration::from_secs(1)), 2);
        assert!(cache.snapshot().is_empty());
    }

    #[test]
    fn snapshot_is_cheap_when_unchanged() {
        let t = Instant::now();
        let mut cache = MediaCache::new(1 << 20);
        cache.wanted(&[file("a")], t);
        cache.finish(file("a"), Ok(image(1, 1)), t);
        let first = cache.snapshot();
        // Neither a no-op `wanted`, a `touch` nor a no-op `clear_failed`
        // copies the map.
        assert!(cache.wanted(&[file("a")], t).is_empty());
        cache.touch(&file("a"), t);
        cache.clear_failed();
        assert!(Arc::ptr_eq(&first, &cache.snapshot()));
        // A change does, and leaves the old snapshot as it was.
        cache.wanted(&[file("b")], t);
        assert!(!Arc::ptr_eq(&first, &cache.snapshot()));
        assert_eq!(first.len(), 1);
    }
}
