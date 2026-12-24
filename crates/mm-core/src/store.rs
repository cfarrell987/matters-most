//! Normalised client state with the ordering and merge rules for posts.

use std::collections::{HashMap, HashSet};

use mm_api::{Channel, ChannelType, Post, PostList, Team, User};

#[derive(Default)]
pub struct Store {
    pub me: Option<User>,
    pub teams: Vec<Team>,
    pub current_team: Option<String>,
    pub channels: HashMap<String, Channel>,
    pub team_channels: HashMap<String, Vec<String>>,
    pub users: HashMap<String, User>,
    pub posts: HashMap<String, Post>,
    pub channel_posts: HashMap<String, Vec<String>>,
    pub open_channel: Option<String>,
    pub newest_seen_at: i64,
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
        let ids = channels.iter().map(|c| c.id.clone()).collect();
        for channel in channels {
            self.channels.insert(channel.id.clone(), channel);
        }
        self.team_channels.insert(team_id.to_string(), ids);
    }

    pub fn merge_post_list(&mut self, channel_id: &str, list: PostList) {
        for (_, post) in list.posts {
            self.upsert_into(channel_id, post);
        }
    }

    pub fn upsert_post(&mut self, post: Post) {
        let channel_id = post.channel_id.clone();
        self.upsert_into(&channel_id, post);
    }

    fn upsert_into(&mut self, channel_id: &str, post: Post) {
        self.newest_seen_at = self.newest_seen_at.max(post.create_at).max(post.update_at);

        if let Some(existing) = self.posts.get(&post.id)
            && post.update_at < existing.update_at
        {
            return;
        }

        let id = post.id.clone();
        let create_at = post.create_at;
        let deleted = post.delete_at > 0;
        self.posts.insert(id.clone(), post);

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
