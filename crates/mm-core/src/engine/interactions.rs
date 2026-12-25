//! Reactions, editing, deleting, typing and the custom emoji list.

use mm_api::{ApiError, Client, Post, Reaction, WsEvent};
use tokio::time::Instant;

use super::effects::{Throttle, now_ms};
use super::{Engine, Output, describe};
use crate::events::apply_event;
use crate::interactions::DEFAULT_TYPING_INTERVAL;
use crate::view::ConnState;

const ADD_FAILED: &str = "Couldn't add the reaction";
const REMOVE_FAILED: &str = "Couldn't remove the reaction";
const DELETE_FAILED: &str = "Couldn't delete the message";
const EMOJI_PAGE: u32 = 200;
const EMOJI_MAX_PAGES: u32 = 5;

/// The engine's interaction state.
pub(super) struct Interactions {
    /// Typing notices sent, per (channel, parent id).
    typing: Throttle<(String, String)>,
    /// The custom emoji list has been fetched.
    emoji_loaded: bool,
}

impl Default for Interactions {
    fn default() -> Self {
        Interactions {
            typing: Throttle::new(DEFAULT_TYPING_INTERVAL),
            emoji_loaded: false,
        }
    }
}

impl Engine {
    fn signed_in(&self) -> Option<(Client, String)> {
        let client = self.client.clone()?;
        let me = self.store.me.as_ref()?.id.clone();
        Some((client, me))
    }

    /// Adds (or removes) my reaction locally, shows it, then tells the
    /// server; undoes it if the server refuses. A change that is already
    /// in place, or a post not loaded, does nothing.
    pub(super) async fn react(&mut self, post_id: String, emoji: String, add: bool) {
        let Some((client, me)) = self.signed_in() else {
            return;
        };
        // Removing keeps the original, so an undo restores its place.
        let existing = self.store.posts.get(&post_id).and_then(|p| {
            p.metadata
                .reactions
                .iter()
                .find(|r| r.user_id == me && r.emoji_name == emoji)
                .cloned()
        });
        let reaction = existing.unwrap_or_else(|| Reaction {
            user_id: me.clone(),
            post_id,
            emoji_name: emoji,
            channel_id: String::new(),
            create_at: now_ms(),
        });
        if !self.store.apply_reaction(&reaction, add) {
            return;
        }
        self.emit();
        let (post_id, name) = (&reaction.post_id, &reaction.emoji_name);
        let result = if add {
            client.add_reaction(&me, post_id, name).await.map(|_| ())
        } else {
            client.remove_reaction(&me, post_id, name).await
        };
        if let Err(error) = result {
            tracing::warn!(%error, add, "reaction failed");
            self.store.apply_reaction(&reaction, !add);
            if error == ApiError::Unauthorized {
                return self.expire();
            }
            self.error = Some(if add { ADD_FAILED } else { REMOVE_FAILED }.to_string());
            return self.emit();
        }
        self.error = None;
        if add {
            self.save_recent_emoji(&client, &me, name).await;
        }
    }

    /// Puts `name` first among my recent emoji and saves the list. A failed
    /// save only logs: the local list stands for this session.
    async fn save_recent_emoji(&mut self, client: &Client, me: &str, name: &str) {
        let pref = self.store.note_recent_emoji(name);
        self.store.preferences.insert(
            (pref.category.clone(), pref.name.clone()),
            pref.value.clone(),
        );
        self.emit();
        // In the background: the loop must not wait on the server for it.
        let (client, me) = (client.clone(), me.to_string());
        tokio::spawn(async move {
            if let Err(error) = client.save_preferences(&me, &[pref]).await {
                tracing::warn!(%error, "could not save recent emoji");
            }
        });
    }

    /// Saves an edit. The UI hears `EditOk`, or `EditFailed` with the text
    /// it tried, so the editor can stay open.
    pub(super) async fn edit_post(&mut self, post_id: String, text: String) {
        let Some(client) = self.client.clone() else {
            let error = "Not signed in".to_string();
            let _ = self.out.send(Output::EditFailed {
                post_id,
                text,
                error,
            });
            return;
        };
        match client.patch_post(&post_id, &text).await {
            Ok(post) => {
                // The same path as the server's `post_edited` event.
                apply_event(&mut self.store, WsEvent::PostEdited(post));
                self.error = None;
                self.emit();
                let _ = self.out.send(Output::EditOk { post_id });
            }
            Err(error) => {
                tracing::warn!(%error, "edit failed");
                let message = describe(&error);
                if error == ApiError::Unauthorized {
                    self.expire();
                }
                let _ = self.out.send(Output::EditFailed {
                    post_id,
                    text,
                    error: message,
                });
            }
        }
    }

    /// Deletes a post on the server, then everywhere locally at once.
    pub(super) async fn delete_post(&mut self, post_id: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        if let Err(error) = client.delete_post(&post_id).await {
            tracing::warn!(%error, "delete failed");
            if error == ApiError::Unauthorized {
                return self.expire();
            }
            self.error = Some(DELETE_FAILED.to_string());
            return self.emit();
        }
        let post = self.store.posts.get(&post_id).cloned();
        let post = post.unwrap_or_else(|| Post {
            id: post_id,
            ..Default::default()
        });
        // The same path as the server's `post_deleted` event, which then
        // finds it gone and changes nothing.
        apply_event(&mut self.store, WsEvent::PostDeleted(post));
        self.error = None;
    }

    /// Tells the server I'm typing, at most once per typing interval per
    /// (channel, thread). A failure only logs.
    pub(super) async fn typing(&mut self, channel_id: String, root_id: Option<String>) {
        if !self.store.typing_enabled || self.conn != ConnState::Connected {
            return;
        }
        let Some((client, me)) = self.signed_in() else {
            return;
        };
        let parent = root_id.unwrap_or_default();
        let throttle = &mut self.interactions.typing;
        throttle.set_window(self.store.typing_interval);
        if !throttle.admit_or_drop((channel_id.clone(), parent.clone()), Instant::now()) {
            return;
        }
        // In the background, so a slow server never holds up the loop.
        tokio::spawn(async move {
            if let Err(error) = client.publish_typing(&me, &channel_id, &parent).await {
                tracing::warn!(%error, "typing notice failed");
            }
        });
    }

    /// Fetches the custom emoji list once: pages of 200, at most 5. A
    /// failure only logs, and the next call tries again.
    pub(super) async fn load_custom_emoji(&mut self) {
        if self.interactions.emoji_loaded {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        let mut all = Vec::new();
        for page in 0..EMOJI_MAX_PAGES {
            match client.custom_emoji(page, EMOJI_PAGE).await {
                Ok(list) => {
                    let last = list.len() < EMOJI_PAGE as usize;
                    all.extend(list);
                    if last {
                        break;
                    }
                }
                Err(ApiError::Unauthorized) => return self.expire(),
                Err(error) => {
                    tracing::warn!(%error, "could not load custom emoji");
                    return;
                }
            }
        }
        self.interactions.emoji_loaded = true;
        self.store.set_custom_emoji(all);
    }
}
