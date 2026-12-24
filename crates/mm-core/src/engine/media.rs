//! Image fetching for the engine: one spawned task per wanted key, at most
//! `MAX_FETCHES` at once, decoding off the async threads. Results come back
//! to the engine loop as `Event::Media`.

use std::sync::Arc;

use mm_api::{Client, ExternalFetcher};
use tokio::sync::{Semaphore, mpsc};

use super::Engine;
use crate::media::{Image, MediaCache, decode};
use crate::rich::MediaKey;

/// Decoded RGBA kept in memory.
const MEDIA_BUDGET: usize = 48 * 1024 * 1024;
/// Fetches (and decodes) running at once.
const MAX_FETCHES: usize = 4;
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
    permits: Arc<Semaphore>,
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
            permits: Arc::new(Semaphore::new(MAX_FETCHES)),
            tx,
            rx,
            generation: 0,
        }
    }

    /// Forgets every image; results still in flight will be ignored.
    pub(super) fn reset(&mut self) {
        self.cache.clear();
        self.generation += 1;
    }

    /// Takes in a finished fetch unless it belongs to an earlier session.
    pub(super) fn done(&mut self, (generation, key, result): Done) {
        if generation == self.generation {
            self.cache.finish(key, result);
        }
    }
}

impl Engine {
    /// Starts fetching the keys that are not cached or loading yet.
    pub(super) fn load_media(&mut self, keys: &[MediaKey]) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let media = &mut self.media;
        for key in media.cache.wanted(keys) {
            let client = client.clone();
            let fetcher = media.fetcher.clone();
            let permits = Arc::clone(&media.permits);
            let tx = media.tx.clone();
            let generation = media.generation;
            tokio::spawn(async move {
                let result = match permits.acquire_owned().await {
                    // Held through the decode too, bounding memory as well.
                    Ok(_permit) => fetch(&client, fetcher.as_ref(), &key).await,
                    Err(error) => Err(error.to_string()),
                };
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

/// Fetches `key` through the right client and decodes it on a blocking
/// thread into its display box.
async fn fetch(
    client: &Client,
    fetcher: Option<&ExternalFetcher>,
    key: &MediaKey,
) -> Result<Image, String> {
    let (bytes, (max_w, max_h)) = match key {
        MediaKey::FilePreview(id) => (client.file_preview(id).await, PICTURE_BOX),
        MediaKey::Emoji(id) => (client.emoji_image(id).await, EMOJI_BOX),
        MediaKey::External(url) => match fetcher {
            Some(fetcher) => (fetcher.fetch(url).await, PICTURE_BOX),
            None => return Err("no external image client".to_string()),
        },
    };
    let bytes = bytes.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || decode(&bytes, max_w, max_h))
        .await
        .map_err(|e| e.to_string())?
}
