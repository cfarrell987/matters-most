//! The immutable snapshot the UI renders.

use std::collections::HashMap;
use std::sync::Arc;

use mm_api::ChannelType;

use crate::media::MediaState;
use crate::rich::{MediaKey, RichPost};
use crate::sidebar::{
    Presence, SidebarSection, build_sidebar, current_team_badge, other_team_badge,
};
use crate::store::Store;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Starting,
    LoggedOut { notice: Option<String> },
    MfaNeeded,
    LoggingIn,
    LoggedIn { username: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Offline,
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamItem {
    pub id: String,
    pub display_name: String,
    pub unread: bool,
    pub mentions: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelItem {
    pub id: String,
    pub label: String,
    pub kind: ChannelType,
    pub unread: bool,
    pub mentions: i64,
    pub muted: bool,
    pub presence: Option<Presence>,
}

/// Posts closer than this by the same author share a header.
const CONTINUATION_MS: i64 = 300_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostItem {
    pub id: String,
    pub author: String,
    pub create_at: i64,
    pub body: Arc<RichPost>,
    /// Same author as the previous post, both non-system, under 5 minutes
    /// apart: the row may drop its header.
    pub continuation: bool,
    pub is_system: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewModel {
    pub session: SessionState,
    pub connection: ConnState,
    pub teams: Vec<TeamItem>,
    pub current_team: Option<String>,
    pub sections: Vec<SidebarSection>,
    pub open_channel: Option<String>,
    pub posts: Vec<PostItem>,
    pub error: Option<String>,
    /// Server URL to prefill on the login form (set by the engine).
    pub last_server: Option<String>,
    /// Fetched images by key (set by the engine); a shared snapshot.
    pub media: Arc<HashMap<MediaKey, MediaState>>,
    /// The signed-in user's username; empty when signed out.
    pub me_username: String,
}

/// Builds a snapshot from the store and the shared `media` snapshot. Posts
/// are those of the open channel, in order, replies included.
pub fn build_view(
    store: &Store,
    session: &SessionState,
    conn: &ConnState,
    error: Option<&str>,
    media: Arc<HashMap<MediaKey, MediaState>>,
) -> ViewModel {
    let sections = store
        .current_team
        .as_deref()
        .map(|team| build_sidebar(store, team))
        .unwrap_or_default();

    let teams = store
        .teams
        .iter()
        .map(|t| {
            let (unread, mentions) = if store.current_team.as_deref() == Some(t.id.as_str()) {
                current_team_badge(&sections)
            } else {
                other_team_badge(store, &t.id)
            };
            TeamItem {
                id: t.id.clone(),
                display_name: t.display_name.clone(),
                unread,
                mentions,
            }
        })
        .collect();

    let mut posts: Vec<PostItem> = Vec::new();
    let mut prev: Option<(&str, i64, bool)> = None;
    let ids = store
        .open_channel
        .as_ref()
        .and_then(|c| store.channel_posts.get(c));
    for p in ids
        .into_iter()
        .flatten()
        .filter_map(|id| store.posts.get(id))
    {
        let is_system = p.kind.starts_with("system_");
        let continuation = prev.is_some_and(|(user, at, prev_system)| {
            !is_system && !prev_system && user == p.user_id && p.create_at - at < CONTINUATION_MS
        });
        prev = Some((p.user_id.as_str(), p.create_at, is_system));
        let Some(body) = store.rich.get(&p.id) else {
            continue;
        };
        posts.push(PostItem {
            id: p.id.clone(),
            author: store
                .users
                .get(&p.user_id)
                .map_or_else(|| "…".to_string(), |u| u.username.clone()),
            create_at: p.create_at,
            body: Arc::clone(body),
            continuation,
            is_system,
        });
    }

    ViewModel {
        session: session.clone(),
        connection: conn.clone(),
        teams,
        current_team: store.current_team.clone(),
        sections,
        open_channel: store.open_channel.clone(),
        posts,
        error: error.map(str::to_string),
        last_server: None,
        media,
        me_username: store
            .me
            .as_ref()
            .map(|u| u.username.clone())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_api::{Channel, Post, User};

    #[test]
    fn build_view_shows_open_channel_posts_with_authors() {
        let mut store = Store {
            current_team: Some("t1".into()),
            ..Default::default()
        };
        store.users.insert(
            "u1".into(),
            User {
                id: "u1".into(),
                username: "alice".into(),
                ..Default::default()
            },
        );
        store.set_channels(
            "t1",
            vec![Channel {
                id: "c1".into(),
                team_id: "t1".into(),
                display_name: "Town Square".into(),
                ..Default::default()
            }],
        );
        store.open_channel = Some("c1".into());
        let post = |id: &str, user: &str, at: i64, kind: &str| Post {
            id: id.into(),
            user_id: user.into(),
            channel_id: "c1".into(),
            create_at: at,
            update_at: at,
            message: format!("msg {id}"),
            kind: kind.into(),
            ..Default::default()
        };
        store.upsert_post(post("p2", "ghost", 20, "system_join_channel"));
        store.upsert_post(post("p1", "u1", 10, ""));

        let view = build_view(
            &store,
            &SessionState::LoggedIn {
                username: "me".into(),
            },
            &ConnState::Connected,
            Some("oops"),
            Arc::default(),
        );
        assert_eq!(view.error.as_deref(), Some("oops"));
        assert_eq!(
            view.sections
                .iter()
                .map(|s| s.channels.len())
                .sum::<usize>(),
            1
        );
        assert_eq!(view.sections[0].channels[0].label, "Town Square");
        assert_eq!(view.posts.len(), 2);
        assert_eq!(view.posts[0].id, "p1");
        assert_eq!(view.posts[0].author, "alice");
        assert!(!view.posts[0].is_system);
        assert_eq!(view.posts[1].author, "…");
        assert!(view.posts[1].is_system);
    }

    fn view_of(posts: Vec<Post>) -> ViewModel {
        let mut store = Store {
            open_channel: Some("c1".into()),
            ..Default::default()
        };
        for p in posts {
            store.upsert_post(p);
        }
        build_view(
            &store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::default(),
        )
    }

    fn post_at(id: &str, user: &str, at: i64, kind: &str) -> Post {
        Post {
            id: id.into(),
            user_id: user.into(),
            channel_id: "c1".into(),
            create_at: at,
            update_at: at,
            message: id.into(),
            kind: kind.into(),
            ..Default::default()
        }
    }

    #[test]
    fn continuation_rules() {
        let view = view_of(vec![
            post_at("a", "u1", 1_000, ""),
            post_at("b", "u1", 2_000, ""),
            post_at("c", "u1", 2_000 + 299_999, ""),
            post_at("d", "u1", 2_000 + 299_999 + 300_000, ""),
            post_at("e", "u2", 2_000 + 299_999 + 300_001, ""),
            post_at("f", "u2", 2_000 + 299_999 + 300_002, "system_join_channel"),
            post_at("g", "u2", 2_000 + 299_999 + 300_003, ""),
        ]);
        let flags: Vec<bool> = view.posts.iter().map(|p| p.continuation).collect();
        assert_eq!(flags, [false, true, true, false, false, false, false]);
    }

    #[test]
    fn continuation_false_at_exactly_five_minutes() {
        let view = view_of(vec![
            post_at("a", "u1", 0, ""),
            post_at("b", "u1", 300_000, ""),
        ]);
        assert!(!view.posts[1].continuation);
    }

    #[test]
    fn build_view_does_not_reparse() {
        let mut store = Store {
            open_channel: Some("c1".into()),
            ..Default::default()
        };
        store.upsert_post(post_at("a", "u1", 1, ""));
        let build = || {
            build_view(
                &store,
                &SessionState::Starting,
                &ConnState::Offline,
                None,
                Arc::default(),
            )
        };
        let (one, two) = (build(), build());
        assert!(Arc::ptr_eq(&one.posts[0].body, &two.posts[0].body));
        assert!(Arc::ptr_eq(&one.posts[0].body, &store.rich["a"]));
    }

    #[test]
    fn build_view_shares_the_media_snapshot() {
        let store = Store::default();
        let media: Arc<HashMap<MediaKey, MediaState>> = Arc::default();
        let view = build_view(
            &store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::clone(&media),
        );
        assert!(Arc::ptr_eq(&view.media, &media));
    }

    #[test]
    fn post_item_carries_media_keys() {
        let mut with_image = post_at("a", "u1", 1, "");
        with_image.message = "![x](https://e.com/i.png)".into();
        let view = view_of(vec![with_image, post_at("b", "u1", 2, "")]);
        assert_eq!(
            view.posts[0].body.media,
            [MediaKey::External("https://e.com/i.png".into())]
        );
        assert!(view.posts[1].body.media.is_empty());
    }

    #[test]
    fn unknown_channels_are_not_listed() {
        let mut store = Store {
            current_team: Some("t1".into()),
            ..Default::default()
        };
        let channel = |id: &str, kind| Channel {
            id: id.into(),
            team_id: "t1".into(),
            display_name: id.into(),
            kind,
            ..Default::default()
        };
        store.set_channels(
            "t1",
            vec![
                channel("a", ChannelType::Open),
                channel("weird", ChannelType::Unknown),
            ],
        );
        let view = build_view(
            &store,
            &SessionState::Starting,
            &ConnState::Offline,
            None,
            Arc::default(),
        );
        let ids: Vec<&str> = view
            .sections
            .iter()
            .flat_map(|s| &s.channels)
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["a"]);
    }
}
