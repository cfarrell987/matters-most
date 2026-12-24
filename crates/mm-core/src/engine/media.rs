//! Image fetching for the engine: one spawned task per wanted key, at most
//! `MAX_FETCHES` downloads and `MAX_DECODES` decodes at once, decoding off
//! the async threads. Results come back to the engine loop as `Event::Media`.

use std::sync::Arc;

use mm_api::{Client, ExternalFetcher};
use tokio::sync::{Semaphore, mpsc};

use super::Engine;
use crate::media::{Image, MediaCache, decode};
use crate::rich::MediaKey;

/// Decoded RGBA kept in memory.
const MEDIA_BUDGET: usize = 48 * 1024 * 1024;
/// Downloads running at once.
const MAX_FETCHES: usize = 4;
/// Decodes running at once. Each may allocate up to `media::MAX_ALLOC`, so
/// this is what bounds decode memory.
const MAX_DECODES: usize = 1;
/// Decode box for pictures: 400 x 300 logical px at 2x.
const PICTURE_BOX: (u32, u32) = (800, 600);
const EMOJI_BOX: (u32, u32) = (64, 64);

/// A finished fetch: the session generation it was started in, the key and
/// the decoded image or why it failed.
pub(super) type Done = (u64, MediaKey, Result<Image, String>);

pub(super) struct Media {
    pub(super) cache: MediaCache,
    /// `None` if the client could not be built: external images then fail.
    fetcher: Option<ExternalFetcher>,
    fetches: Arc<Semaphore>,
    /// Kept across resets, so an earlier session's decode still counts.
    decodes: Arc<Semaphore>,
    tx: mpsc::UnboundedSender<Done>,
    pub(super) rx: mpsc::UnboundedReceiver<Done>,
    /// Bumped on every reset, so results of an earlier session are dropped.
    generation: u64,
}

impl Media {
    pub(super) fn new() -> Media {
        let fetcher = ExternalFetcher::new()
            .inspect_err(|error| tracing::warn!(%error, "no external image client"))
            .ok();
        let (tx, rx) = mpsc::unbounded_channel();
        Media {
            cache: MediaCache::new(MEDIA_BUDGET),
            fetcher,
            fetches: Arc::new(Semaphore::new(MAX_FETCHES)),
            decodes: Arc::new(Semaphore::new(MAX_DECODES)),
            tx,
            rx,
            generation: 0,
        }
    }

    /// Forgets every image; results still in flight will be ignored, and
    /// their downloads no longer hold up the next session's.
    pub(super) fn reset(&mut self) {
        self.cache.clear();
        self.generation += 1;
        self.fetches = Arc::new(Semaphore::new(MAX_FETCHES));
    }

    /// Takes in a finished fetch unless it belongs to an earlier session.
    pub(super) fn done(&mut self, (generation, key, result): Done) {
        if generation == self.generation {
            self.cache.finish(key, result);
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
        for key in media.cache.wanted(keys) {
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

/// Fetches `key` under a download permit, then decodes it under a decode
/// permit. The download permit is released first, so downloads keep flowing
/// while a decode runs.
async fn load(
    client: &Client,
    fetcher: Option<&ExternalFetcher>,
    key: &MediaKey,
    fetches: &Semaphore,
    decodes: &Semaphore,
) -> Result<Image, String> {
    let (bytes, (max_w, max_h)) = {
        let _permit = fetches.acquire().await.map_err(|e| e.to_string())?;
        fetch(client, fetcher, key).await?
    };
    limited(decodes, move || decode(&bytes, max_w, max_h)).await
}

/// Runs `work` on a blocking thread once a permit of `permits` is free.
async fn limited<T: Send + 'static>(
    permits: &Semaphore,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let _permit = permits.acquire().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(work)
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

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
                    limited(&decodes, move || {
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
}
