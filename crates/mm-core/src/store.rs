//! Normalised client state with the ordering and merge rules for posts.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use crate::interactions::{RecentEmoji, TypingState};
use crate::rich::{RichPost, rich_post};
use crate::settings::ReplyMode;
use crate::threads::{Inbox, ThreadInfo};
use mm_api::{
    Channel, ChannelMember, ChannelType, CustomEmoji, Post, PostList, SidebarCategories, Team,
    TeamUnread, User,
};

pub struct Store {
    pub me: Option<User>,
    pub teams: Vec<Team>,
    pub current_team: Option<String>,
    pub channels: HashMap<String, Channel>,
    pub team_channels: HashMap<String, Vec<String>>,
    pub users: HashMap<String, User>,
    pub posts: HashMap<String, Post>,
    /// Parsed once on ingest; same keys as `posts`, minus deleted posts.
    pub rich: HashMap<String, Arc<RichPost>>,
    pub channel_posts: HashMap<String, Vec<String>>,
    pub open_channel: Option<String>,
    pub newest_seen_at: i64,
    pub categories: HashMap<String, SidebarCategories>,
    pub members: HashMap<String, ChannelMember>,
    pub statuses: HashMap<String, String>,
    pub preferences: HashMap<(String, String), String>,
    /// The server's `CollapsedThreads` client-config value.
    pub crt_server: String,
    pub team_unreads: HashMap<String, TeamUnread>,
    /// Whether the app window has focus.
    pub focused: bool,
    /// Ids of posts already counted by `apply_posted`.
    pub(crate) counted_posts: HashSet<String>,
    /// This app's reply-mode choice for the signed-in account, if any.
    pub local_reply_mode: Option<ReplyMode>,
    /// Summaries of threads, keyed by root id.
    pub threads: HashMap<String, ThreadInfo>,
    /// Loaded replies of a thread, keyed by root id, oldest first.
    pub thread_posts: HashMap<String, Vec<String>>,
    pub inbox: Option<Inbox>,
    /// Root id of the thread shown in the side pane.
    pub open_thread: Option<String>,
    /// Whether the Threads inbox is shown instead of a channel.
    pub threads_view: bool,
    /// Who is typing, by channel and thread.
    pub typing: TypingState,
    /// The server's custom emoji; empty until the picker first opens.
    pub custom_emoji: Arc<Vec<CustomEmoji>>,
    /// My `recent_emojis` preference, most recent first.
    pub recent_emoji: Vec<RecentEmoji>,
    /// Seconds a post stays editable; 0 or less means no limit.
    pub edit_limit_secs: i64,
    pub typing_enabled: bool,
    pub typing_interval: Duration,
    /// The server's `EnablePostUsernameOverride`: webhook posts may name
    /// themselves.
    pub username_override: bool,
}

impl Default for Store {
    fn default() -> Self {
        Store {
            me: None,
            teams: Vec::new(),
            current_team: None,
            channels: HashMap::new(),
            team_channels: HashMap::new(),
            users: HashMap::new(),
            posts: HashMap::new(),
            rich: HashMap::new(),
            channel_posts: HashMap::new(),
            open_channel: None,
            newest_seen_at: 0,
            categories: HashMap::new(),
            members: HashMap::new(),
            statuses: HashMap::new(),
            preferences: HashMap::new(),
            crt_server: String::new(),
            team_unreads: HashMap::new(),
            focused: true,
            counted_posts: HashSet::new(),
            local_reply_mode: None,
            threads: HashMap::new(),
            thread_posts: HashMap::new(),
            inbox: None,
            open_thread: None,
            threads_view: false,
            typing: TypingState::default(),
            custom_emoji: Arc::new(Vec::new()),
            recent_emoji: Vec::new(),
            edit_limit_secs: -1,
            typing_enabled: true,
            typing_interval: crate::interactions::DEFAULT_TYPING_INTERVAL,
            username_override: false,
        }
    }
}

fn is_named(kind: ChannelType) -> bool {
    matches!(kind, ChannelType::Open | ChannelType::Private)
}

impl Store {
    /// Stores the channels of a team. Open/Private channels come first by
    /// display name (case-insensitive), then Direct/Group by recency.
    pub fn set_channels(&mut self, team_id: &str, mut channels: Vec<Channel>) {
        channels.sort_by(|a, b| match (is_named(a.kind), is_named(b.kind)) {
            (true, true) => a
                .display_name
                .to_lowercase()
                .cmp(&b.display_name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id)),
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (false, false) => b
                .last_post_at
                .cmp(&a.last_post_at)
                .then_with(|| a.id.cmp(&b.id)),
        });
        let ids: Vec<String> = channels.iter().map(|c| c.id.clone()).collect();
        for channel in channels {
            self.channels.insert(channel.id.clone(), channel);
        }
        let old = self.team_channels.insert(team_id.to_string(), ids.clone());
        for id in old.unwrap_or_default() {
            if ids.contains(&id) {
                continue;
            }
            // Direct/Group channels are shared across teams.
            let shared = self.channels.get(&id).is_some_and(|c| !is_named(c.kind))
                && self.team_channels.values().any(|list| list.contains(&id));
            if !shared {
                self.drop_channel_data(&id);
            }
        }
    }

    fn drop_channel_data(&mut self, channel_id: &str) {
        self.channels.remove(channel_id);
        self.members.remove(channel_id);
        if let Some(post_ids) = self.channel_posts.remove(channel_id) {
            for id in post_ids {
                self.posts.remove(&id);
                self.rich.remove(&id);
                self.counted_posts.remove(&id);
            }
        }
    }

    /// Removes a channel everywhere: lists, members, posts and categories.
    pub fn remove_channel(&mut self, channel_id: &str) {
        self.drop_channel_data(channel_id);
        for list in self.team_channels.values_mut() {
            list.retain(|id| id != channel_id);
        }
        for categories in self.categories.values_mut() {
            for category in &mut categories.categories {
                category.channel_ids.retain(|id| id != channel_id);
            }
        }
        if self.open_channel.as_deref() == Some(channel_id) {
            self.open_channel = None;
        }
    }

    pub fn merge_post_list(&mut self, channel_id: &str, list: PostList) {
        for (_, post) in list.posts {
            if post.root_id.is_empty() {
                self.apply_thread_fields(&post);
            }
            self.upsert_into(channel_id, post);
        }
    }

    /// Stores a post. Returns true when the post was new to the store.
    pub fn upsert_post(&mut self, post: Post) -> bool {
        let channel_id = post.channel_id.clone();
        let is_new = !self.posts.contains_key(&post.id);
        self.upsert_into(&channel_id, post);
        is_new
    }

    fn upsert_into(&mut self, channel_id: &str, post: Post) {
        let Some((id, create_at, deleted)) = self.store_post(post) else {
            return;
        };
        let list = self
            .channel_posts
            .entry(channel_id.to_string())
            .or_default();
        list.retain(|existing| *existing != id);
        if deleted {
            return;
        }
        let posts = &self.posts;
        let pos = list.partition_point(|other| {
            let other_at = posts.get(other).map_or(0, |p| p.create_at);
            (other_at, other.as_str()) < (create_at, id.as_str())
        });
        list.insert(pos, id);
    }

    /// Stores a post in `posts` and `rich` without placing it in any list.
    /// Returns its id, `create_at` and whether it is deleted, or `None` when
    /// the stored copy is newer.
    pub(crate) fn store_post(&mut self, post: Post) -> Option<(String, i64, bool)> {
        self.newest_seen_at = self.newest_seen_at.max(post.create_at).max(post.update_at);

        if let Some(existing) = self.posts.get(&post.id)
            && post.update_at < existing.update_at
        {
            return None;
        }

        let id = post.id.clone();
        let create_at = post.create_at;
        let deleted = post.delete_at > 0;
        let unchanged = self.posts.get(&id).is_some_and(|old| *old == post);
        if deleted {
            self.rich.remove(&id);
        } else if !(unchanged && self.rich.contains_key(&id)) {
            self.rich.insert(id.clone(), Arc::new(rich_post(&post)));
        }
        self.posts.insert(id.clone(), post);
        Some((id, create_at, deleted))
    }

    /// Author ids of stored posts and DM partners that have no entry in `users`.
    pub fn missing_user_ids(&self) -> Vec<String> {
        let mut missing: HashSet<String> = self
            .posts
            .values()
            .map(|p| p.user_id.clone())
            .filter(|id| !id.is_empty())
            .collect();
        for channel in self.channels.values() {
            if channel.kind == ChannelType::Direct {
                missing.extend(channel.name.split("__").map(str::to_string));
            }
        }
        let mut missing: Vec<String> = missing
            .into_iter()
            .filter(|id| !id.is_empty() && !self.users.contains_key(id))
            .collect();
        missing.sort();
        missing
    }

    pub fn channel_label(&self, channel: &Channel) -> String {
        if channel.kind != ChannelType::Direct {
            return channel.display_name.clone();
        }
        let me = self.me.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
        let mut parts = channel.name.split("__");
        let (Some(a), Some(b)) = (parts.next(), parts.next()) else {
            return "Direct message".to_string();
        };
        let other = if a != me { a } else { b };
        match self.users.get(other) {
            Some(user) if other == me => format!("{} (you)", user.username),
            Some(user) => user.username.clone(),
            None => "Direct message".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_api::SidebarCategory;

    #[test]
    fn default_store_is_focused() {
        assert!(Store::default().focused);
    }

    fn named(id: &str) -> Channel {
        Channel {
            id: id.into(),
            kind: ChannelType::Open,
            display_name: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn set_channels_drops_channels_missing_from_team() {
        let mut s = Store::default();
        s.set_channels("t1", vec![named("a"), named("b")]);
        s.members.insert("b".into(), ChannelMember::default());
        let mut p = post("p1", 10, 10);
        p.channel_id = "b".into();
        s.upsert_post(p);
        s.set_channels("t1", vec![named("a")]);
        assert!(!s.channels.contains_key("b"));
        assert!(!s.members.contains_key("b"));
        assert!(!s.posts.contains_key("p1"));
        assert!(!s.channel_posts.contains_key("b"));
        assert!(s.channels.contains_key("a"));
    }

    #[test]
    fn set_channels_keeps_dm_listed_by_another_team() {
        let mut s = store_with_me();
        s.set_channels("t1", vec![dm("d", "me__x", 1)]);
        s.set_channels("t2", vec![dm("d", "me__x", 1)]);
        s.members.insert("d".into(), ChannelMember::default());
        s.set_channels("t1", vec![]);
        assert!(s.channels.contains_key("d"));
        assert!(s.members.contains_key("d"));
        s.set_channels("t2", vec![]);
        assert!(!s.channels.contains_key("d"));
        assert!(!s.members.contains_key("d"));
    }

    #[test]
    fn remove_channel_clears_everything_and_open() {
        let mut s = Store::default();
        s.set_channels("t1", vec![named("a"), named("c1")]);
        s.members.insert("c1".into(), ChannelMember::default());
        s.upsert_post(post("p1", 10, 10));
        s.open_channel = Some("c1".into());
        s.categories.insert(
            "t1".into(),
            SidebarCategories {
                categories: vec![SidebarCategory {
                    channel_ids: vec!["a".into(), "c1".into()],
                    ..Default::default()
                }],
                order: vec![],
            },
        );
        s.remove_channel("c1");
        assert!(!s.channels.contains_key("c1"));
        assert_eq!(s.team_channels["t1"], ["a"]);
        assert!(!s.members.contains_key("c1"));
        assert!(!s.posts.contains_key("p1"));
        assert!(!s.channel_posts.contains_key("c1"));
        assert_eq!(s.categories["t1"].categories[0].channel_ids, ["a"]);
        assert_eq!(s.open_channel, None);
    }

    fn post(id: &str, create_at: i64, update_at: i64) -> Post {
        Post {
            id: id.into(),
            channel_id: "c1".into(),
            user_id: "u1".into(),
            create_at,
            update_at,
            message: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn upsert_parses_once() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        let first = s.rich["p1"].clone();
        s.upsert_post(post("p1", 10, 10));
        assert!(Arc::ptr_eq(&first, &s.rich["p1"]));
    }

    #[test]
    fn edited_post_is_reparsed() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        let first = s.rich["p1"].clone();
        let mut edited = post("p1", 10, 20);
        edited.message = "new text".into();
        s.upsert_post(edited);
        assert!(!Arc::ptr_eq(&first, &s.rich["p1"]));
        assert_ne!(first.blocks, s.rich["p1"].blocks);
        // An older update does not replace it.
        let kept = s.rich["p1"].clone();
        s.upsert_post(post("p1", 10, 15));
        assert!(Arc::ptr_eq(&kept, &s.rich["p1"]));
    }

    #[test]
    fn same_update_at_new_metadata_is_reparsed() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        let first = s.rich["p1"].clone();
        let mut changed = post("p1", 10, 10);
        changed.metadata.files = vec![mm_api::FileInfo {
            id: "f1".into(),
            name: "a.png".into(),
            mime_type: "image/png".into(),
            width: 4,
            height: 4,
            ..Default::default()
        }];
        s.upsert_post(changed);
        assert!(!Arc::ptr_eq(&first, &s.rich["p1"]));
        assert_eq!(s.rich["p1"].files.len(), 1);
    }

    #[test]
    fn deleted_post_drops_rich() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        assert!(s.rich.contains_key("p1"));
        let mut gone = post("p1", 10, 20);
        gone.delete_at = 20;
        s.upsert_post(gone);
        assert!(!s.rich.contains_key("p1"));
    }

    #[test]
    fn dropping_channel_drops_rich() {
        let mut s = Store::default();
        s.set_channels("t1", vec![named("c1")]);
        s.upsert_post(post("p1", 10, 10));
        s.remove_channel("c1");
        assert!(s.rich.is_empty());
    }

    fn user(id: &str, name: &str) -> User {
        User {
            id: id.into(),
            username: name.into(),
            ..Default::default()
        }
    }

    fn ids(store: &Store) -> Vec<&str> {
        store.channel_posts["c1"]
            .iter()
            .map(String::as_str)
            .collect()
    }

    fn store_with_me() -> Store {
        let mut s = Store {
            me: Some(user("me", "meuser")),
            ..Default::default()
        };
        s.users.insert("me".into(), user("me", "meuser"));
        s
    }

    fn dm(id: &str, name: &str, last: i64) -> Channel {
        Channel {
            id: id.into(),
            kind: ChannelType::Direct,
            name: name.into(),
            last_post_at: last,
            ..Default::default()
        }
    }

    #[test]
    fn upsert_same_post_twice_keeps_one() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        s.upsert_post(post("p1", 10, 10));
        assert_eq!(ids(&s), ["p1"]);
    }

    #[test]
    fn upsert_orders_by_create_at() {
        let mut s = Store::default();
        s.upsert_post(post("b", 20, 20));
        s.upsert_post(post("a", 10, 10));
        s.upsert_post(post("d", 20, 20));
        s.upsert_post(post("c", 15, 15));
        assert_eq!(ids(&s), ["a", "c", "b", "d"]);
    }

    #[test]
    fn older_edit_does_not_overwrite_newer() {
        let mut s = Store::default();
        let mut newer = post("p1", 10, 50);
        newer.message = "new".into();
        s.upsert_post(newer);
        let mut older = post("p1", 10, 30);
        older.message = "old".into();
        s.upsert_post(older);
        assert_eq!(s.posts["p1"].message, "new");
        let mut same = post("p1", 10, 50);
        same.message = "same-time".into();
        s.upsert_post(same);
        assert_eq!(s.posts["p1"].message, "same-time");
    }

    #[test]
    fn deleted_post_removed_from_channel() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        s.upsert_post(post("p2", 20, 20));
        let mut del = post("p1", 10, 40);
        del.delete_at = 40;
        s.upsert_post(del);
        assert_eq!(ids(&s), ["p2"]);
        assert_eq!(s.posts["p1"].delete_at, 40);
        // A stale update must not resurrect it.
        s.upsert_post(post("p1", 10, 20));
        assert_eq!(ids(&s), ["p2"]);
    }

    #[test]
    fn merge_post_list_dedupes_with_existing() {
        let mut s = Store::default();
        s.upsert_post(post("p2", 20, 20));
        let mut list = PostList::default();
        for p in [post("p1", 10, 10), post("p2", 20, 20), post("p3", 30, 30)] {
            list.order.push(p.id.clone());
            list.posts.insert(p.id.clone(), p);
        }
        s.merge_post_list("c1", list);
        assert_eq!(ids(&s), ["p1", "p2", "p3"]);
    }

    #[test]
    fn newest_seen_at_tracks_max() {
        let mut s = Store::default();
        s.upsert_post(post("p1", 10, 10));
        assert_eq!(s.newest_seen_at, 10);
        s.upsert_post(post("p2", 5, 90));
        assert_eq!(s.newest_seen_at, 90);
        s.upsert_post(post("p3", 20, 20));
        assert_eq!(s.newest_seen_at, 90);
    }

    #[test]
    fn channels_sorted_named_then_dms_by_recency() {
        let mut s = store_with_me();
        let named = |id: &str, name: &str, kind| Channel {
            id: id.into(),
            kind,
            display_name: name.into(),
            ..Default::default()
        };
        s.set_channels(
            "t1",
            vec![
                dm("d_old", "me__x", 100),
                named("zeta", "zeta", ChannelType::Open),
                dm("d_new", "me__y", 200),
                named("alpha", "Alpha", ChannelType::Private),
                named("beta", "beta", ChannelType::Open),
            ],
        );
        let order: Vec<&str> = s.team_channels["t1"].iter().map(String::as_str).collect();
        assert_eq!(order, ["alpha", "beta", "zeta", "d_new", "d_old"]);
    }

    #[test]
    fn dm_label_uses_other_username() {
        let mut s = store_with_me();
        s.users.insert("bob".into(), user("bob", "bob"));
        assert_eq!(s.channel_label(&dm("d", "bob__me", 0)), "bob");
        assert_eq!(s.channel_label(&dm("d", "me__bob", 0)), "bob");
    }

    #[test]
    fn dm_label_unknown_user_placeholder() {
        let s = store_with_me();
        assert_eq!(s.channel_label(&dm("d", "me__ghost", 0)), "Direct message");
    }

    #[test]
    fn self_dm_label() {
        let s = store_with_me();
        assert_eq!(s.channel_label(&dm("d", "me__me", 0)), "meuser (you)");
    }

    #[test]
    fn missing_user_ids_includes_dm_partners() {
        let mut s = store_with_me();
        s.users.insert("known".into(), user("known", "known"));
        s.set_channels("t1", vec![dm("d1", "me__zed", 1), dm("d2", "known__me", 2)]);
        let mut p = post("p1", 10, 10);
        p.user_id = "amy".into();
        s.upsert_post(p);
        let mut p = post("p2", 11, 11);
        p.user_id = "amy".into();
        s.upsert_post(p);
        let mut p = post("p3", 12, 12);
        p.user_id = "known".into();
        s.upsert_post(p);
        assert_eq!(s.missing_user_ids(), ["amy", "zed"]);
    }
}
