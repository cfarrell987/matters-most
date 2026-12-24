//! Image decoding and the byte-budgeted LRU cache of decoded images.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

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

/// Decoded images by key, bounded by the bytes of `Ready` RGBA.
pub struct MediaCache {
    budget: usize,
    entries: Arc<HashMap<MediaKey, MediaState>>,
    /// Recency of `Ready` entries: tick to key, and key to tick.
    order: BTreeMap<u64, MediaKey>,
    ticks: HashMap<MediaKey, u64>,
    tick: u64,
    used: usize,
}

impl MediaCache {
    pub fn new(budget: usize) -> Self {
        MediaCache {
            budget,
            entries: Arc::default(),
            order: BTreeMap::new(),
            ticks: HashMap::new(),
            tick: 0,
            used: 0,
        }
    }

    /// The keys not present yet, each once; they are now `Loading`. Keys
    /// already present count as used.
    pub fn wanted(&mut self, keys: &[MediaKey]) -> Vec<MediaKey> {
        let mut out: Vec<MediaKey> = Vec::new();
        for key in keys {
            if self.entries.contains_key(key) {
                self.touch(key);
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

    /// Records a fetch result. Ignored unless the key is `Loading`.
    pub fn finish(&mut self, key: MediaKey, result: Result<Image, String>) {
        if self.entries.get(&key) != Some(&MediaState::Loading) {
            return;
        }
        let state = match result {
            Ok(image) => {
                self.used += image.rgba.len();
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
            self.touch(&key);
            self.evict();
        }
    }

    /// Marks a `Ready` entry as just used.
    pub fn touch(&mut self, key: &MediaKey) {
        if !matches!(self.entries.get(key), Some(MediaState::Ready(_))) {
            return;
        }
        self.tick += 1;
        if let Some(old) = self.ticks.insert(key.clone(), self.tick) {
            self.order.remove(&old);
        }
        self.order.insert(self.tick, key.clone());
    }

    /// Drops least-recently-used `Ready` entries until within the budget.
    fn evict(&mut self) {
        while self.used > self.budget {
            let Some((_, key)) = self.order.pop_first() else {
                break;
            };
            self.ticks.remove(&key);
            if let Some(MediaState::Ready(image)) = Arc::make_mut(&mut self.entries).remove(&key) {
                self.used -= image.rgba.len();
            }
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
        let mut cache = MediaCache::new(1 << 20);
        let keys = [file("a"), file("b"), file("a")];
        assert_eq!(cache.wanted(&keys), [file("a"), file("b")]);
        assert_eq!(cache.snapshot()[&file("a")], MediaState::Loading);
        // Already loading: not wanted again.
        assert_eq!(cache.wanted(&[file("b"), file("c")]), [file("c")]);
        cache.finish(file("a"), Ok(image(2, 2)));
        // Ready: not wanted again either.
        assert!(cache.wanted(&[file("a")]).is_empty());
        assert!(matches!(cache.snapshot()[&file("a")], MediaState::Ready(_)));
    }

    #[test]
    fn cache_evicts_lru_over_budget() {
        // Room for two 10x10 images (400 bytes each).
        let mut cache = MediaCache::new(800);
        cache.wanted(&[file("a"), file("b"), file("c")]);
        cache.finish(file("a"), Ok(image(10, 10)));
        cache.finish(file("b"), Ok(image(10, 10)));
        // `a` was used more recently than `b`.
        cache.touch(&file("a"));
        cache.finish(file("c"), Ok(image(10, 10)));
        let snap = cache.snapshot();
        assert!(!snap.contains_key(&file("b")), "{snap:?}");
        assert!(matches!(snap[&file("a")], MediaState::Ready(_)));
        assert!(matches!(snap[&file("c")], MediaState::Ready(_)));
        // Loading and Failed entries are never evicted by size.
        cache.wanted(&[file("d"), file("e"), file("f")]);
        cache.finish(file("e"), Err("boom".into()));
        cache.finish(file("f"), Ok(image(10, 10)));
        let snap = cache.snapshot();
        assert_eq!(snap[&file("d")], MediaState::Loading);
        assert_eq!(snap[&file("e")], MediaState::Failed);
        assert!(!snap.contains_key(&file("a")), "{snap:?}");
        assert!(matches!(snap[&file("c")], MediaState::Ready(_)));
        assert!(matches!(snap[&file("f")], MediaState::Ready(_)));
        // An evicted key can be wanted again.
        assert_eq!(cache.wanted(&[file("b")]), [file("b")]);
    }

    #[test]
    fn rewanting_ready_key_refreshes_recency() {
        // Room for two 10x10 images; `a` and `b` loaded in that order.
        let mut cache = MediaCache::new(800);
        cache.wanted(&[file("a"), file("b"), file("c")]);
        cache.finish(file("a"), Ok(image(10, 10)));
        cache.finish(file("b"), Ok(image(10, 10)));
        // The post with `a` is shown again: wanted, not refetched...
        assert!(cache.wanted(&[file("a")]).is_empty());
        // ...but now the most recent, so `b` goes first (true LRU, not FIFO).
        cache.finish(file("c"), Ok(image(10, 10)));
        let snap = cache.snapshot();
        assert!(matches!(snap[&file("a")], MediaState::Ready(_)), "{snap:?}");
        assert!(!snap.contains_key(&file("b")), "{snap:?}");
    }

    #[test]
    fn failed_not_rewanted_until_cleared() {
        let mut cache = MediaCache::new(1 << 20);
        cache.wanted(&[file("a"), file("b")]);
        cache.finish(file("a"), Err("404".into()));
        cache.finish(file("b"), Ok(image(1, 1)));
        assert!(cache.wanted(&[file("a")]).is_empty());
        cache.clear_failed();
        assert!(!cache.snapshot().contains_key(&file("a")));
        assert!(matches!(cache.snapshot()[&file("b")], MediaState::Ready(_)));
        assert_eq!(cache.wanted(&[file("a"), file("b")]), [file("a")]);
        cache.clear();
        assert!(cache.snapshot().is_empty());
        assert_eq!(cache.wanted(&[file("b")]), [file("b")]);
    }

    #[test]
    fn snapshot_is_cheap_when_unchanged() {
        let mut cache = MediaCache::new(1 << 20);
        cache.wanted(&[file("a")]);
        cache.finish(file("a"), Ok(image(1, 1)));
        let first = cache.snapshot();
        // Neither a no-op `wanted`, a `touch` nor a no-op `clear_failed`
        // copies the map.
        assert!(cache.wanted(&[file("a")]).is_empty());
        cache.touch(&file("a"));
        cache.clear_failed();
        assert!(Arc::ptr_eq(&first, &cache.snapshot()));
        // A change does, and leaves the old snapshot as it was.
        cache.wanted(&[file("b")]);
        assert!(!Arc::ptr_eq(&first, &cache.snapshot()));
        assert_eq!(first.len(), 1);
    }
}
