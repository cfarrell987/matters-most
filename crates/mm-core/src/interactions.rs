//! Reactions, typing, recent emoji and the edit permission rule.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mm_api::{ClientConfig, CustomEmoji, Post, Preference, Reaction};
use serde::{Deserialize, Serialize};

use crate::store::Store;

/// The server's default typing interval, used when its value is unusable.
pub const DEFAULT_TYPING_INTERVAL: Duration = Duration::from_secs(5);
const RECENT_EMOJI_CATEGORY: &str = "recent_emojis";
const RECENT_EMOJI_MAX: usize = 20;
const DEFAULT_QUICK_REACTIONS: [&str; 3] = ["+1", "smile", "white_check_mark"];

/// One entry of the webapp's `recent_emojis` preference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEmoji {
    pub name: String,
    #[serde(rename = "usageCount")]
    pub usage_count: i64,
}

#[derive(Debug, Clone)]
struct TypingEntry {
    channel: String,
    parent: String,
    user: String,
    expires: Instant,
}

/// Who is typing where. Entries stay in order of their first event.
#[derive(Debug, Clone, Default)]
pub struct TypingState {
    entries: Vec<TypingEntry>,
}

impl TypingState {
    /// Notes a typing event; the entry lasts `ttl` from `now`.
    pub fn apply(&mut self, channel: &str, parent: &str, user: &str, now: Instant, ttl: Duration) {
        let expires = now + ttl;
        match self.find(channel, parent, user) {
            Some(i) => self.entries[i].expires = expires,
            None => self.entries.push(TypingEntry {
                channel: channel.into(),
                parent: parent.into(),
                user: user.into(),
                expires,
            }),
        }
    }

    pub fn clear_user(&mut self, channel: &str, parent: &str, user: &str) {
        if let Some(i) = self.find(channel, parent, user) {
            self.entries.remove(i);
        }
    }

    /// Drops expired entries; true when any went.
    pub fn prune(&mut self, now: Instant) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.expires > now);
        self.entries.len() != before
    }

    pub fn next_expiry(&self) -> Option<Instant> {
        self.entries.iter().map(|e| e.expires).min()
    }

    /// User ids typing in a channel, by first event. `None` covers every
    /// parent of the channel, `Some("")` the channel itself.
    pub fn users(&self, channel: &str, parent: Option<&str>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            if e.channel == channel
                && parent.is_none_or(|p| p == e.parent)
                && !out.contains(&e.user)
            {
                out.push(e.user.clone());
            }
        }
        out
    }

    fn find(&self, channel: &str, parent: &str, user: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.channel == channel && e.parent == parent && e.user == user)
    }
}

fn parse_recent(value: &str) -> Option<Vec<RecentEmoji>> {
    serde_json::from_str(value).ok()
}

impl Store {
    /// Takes the interaction settings from the server's client config.
    pub fn apply_client_config(&mut self, config: &ClientConfig) {
        self.edit_limit_secs = config.post_edit_time_limit.trim().parse().unwrap_or(-1);
        self.typing_enabled = config.enable_user_typing_messages != "false";
        self.username_override = config.enable_post_username_override == "true";
        self.typing_interval = match config.typing_interval_ms.trim().parse::<u64>() {
            Ok(ms) if ms > 0 => Duration::from_millis(ms),
            _ => DEFAULT_TYPING_INTERVAL,
        };
    }

    /// Adds or removes one reaction on a loaded post. Idempotent: true only
    /// when a loaded post changed.
    pub fn apply_reaction(&mut self, r: &Reaction, added: bool) -> bool {
        let Some(post) = self.posts.get_mut(&r.post_id) else {
            return false;
        };
        let list = &mut post.metadata.reactions;
        let same = |x: &Reaction| x.user_id == r.user_id && x.emoji_name == r.emoji_name;
        if added {
            if list.iter().any(same) {
                return false;
            }
            list.push(Reaction {
                channel_id: String::new(),
                ..r.clone()
            });
            true
        } else {
            let before = list.len();
            list.retain(|x| !same(x));
            list.len() != before
        }
    }

    /// A typing event from another user.
    pub fn apply_typing(&mut self, channel: &str, parent: &str, user: &str) {
        if self.me.as_ref().is_some_and(|me| me.id == user) {
            return;
        }
        let (now, ttl) = (Instant::now(), self.typing_interval);
        self.typing.apply(channel, parent, user, now, ttl);
    }

    fn is_own_plain(&self, post: &Post) -> bool {
        post.delete_at == 0
            && !post.kind.starts_with("system_")
            && self.me.as_ref().is_some_and(|me| me.id == post.user_id)
    }

    pub fn can_edit(&self, post: &Post, now_ms: i64) -> bool {
        self.is_own_plain(post)
            && (self.edit_limit_secs <= 0
                || now_ms - post.create_at < self.edit_limit_secs.saturating_mul(1000))
    }

    pub fn can_delete(&self, post: &Post) -> bool {
        self.is_own_plain(post)
    }

    /// Moves `name` to the front of the recent list, counting one more use.
    /// Returns the preference to save.
    pub fn note_recent_emoji(&mut self, name: &str) -> Preference {
        let count = match self.recent_emoji.iter().position(|e| e.name == name) {
            Some(i) => self.recent_emoji.remove(i).usage_count,
            None => 0,
        };
        self.recent_emoji.insert(
            0,
            RecentEmoji {
                name: name.to_string(),
                usage_count: count + 1,
            },
        );
        self.recent_emoji.truncate(RECENT_EMOJI_MAX);
        let me = self.me.as_ref().map(|m| m.id.clone()).unwrap_or_default();
        Preference {
            user_id: me.clone(),
            category: RECENT_EMOJI_CATEGORY.into(),
            name: me,
            value: serde_json::to_string(&self.recent_emoji).unwrap_or_default(),
        }
    }

    /// Every recent emoji name, most recent first.
    pub fn recent_emoji_names(&self) -> Vec<String> {
        self.recent_emoji.iter().map(|e| e.name.clone()).collect()
    }

    /// The first three recent emoji, else the default set.
    pub fn quick_reactions(&self) -> Vec<String> {
        if self.recent_emoji.is_empty() {
            return DEFAULT_QUICK_REACTIONS.map(String::from).to_vec();
        }
        self.recent_emoji
            .iter()
            .take(3)
            .map(|e| e.name.clone())
            .collect()
    }

    /// Takes my `recent_emojis` preference, when present and valid.
    pub fn apply_recent_emoji_pref(&mut self, prefs: &[Preference]) {
        let me = self.me.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
        let found = prefs
            .iter()
            .rev()
            .find(|p| p.category == RECENT_EMOJI_CATEGORY && p.name == me);
        if let Some(mut list) = found.and_then(|p| parse_recent(&p.value)) {
            list.truncate(RECENT_EMOJI_MAX);
            self.recent_emoji = list;
        }
    }

    /// The server's custom emoji, fetched when the picker first opens.
    pub fn set_custom_emoji(&mut self, list: Vec<CustomEmoji>) {
        self.custom_emoji = Arc::new(list);
    }
}

#[cfg(test)]
mod tests;
