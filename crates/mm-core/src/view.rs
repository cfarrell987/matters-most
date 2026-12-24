//! The immutable snapshot the UI renders.

use mm_api::ChannelType;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostItem {
    pub id: String,
    pub author: String,
    pub create_at: i64,
    pub message: String,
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
}

/// Builds a snapshot from the store. Posts are those of the open channel, in
/// order, replies included.
pub fn build_view(
    store: &Store,
    session: &SessionState,
    conn: &ConnState,
    error: Option<&str>,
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

    let posts = store
        .open_channel
        .as_ref()
        .and_then(|c| store.channel_posts.get(c))
        .map(|ids| {
            ids.iter()
                .filter_map(|id| store.posts.get(id))
                .map(|p| PostItem {
                    id: p.id.clone(),
                    author: store
                        .users
                        .get(&p.user_id)
                        .map_or_else(|| "…".to_string(), |u| u.username.clone()),
                    create_at: p.create_at,
                    message: p.message.clone(),
                    is_system: p.kind.starts_with("system_"),
                })
                .collect()
        })
        .unwrap_or_default();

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
        let view = build_view(&store, &SessionState::Starting, &ConnState::Offline, None);
        let ids: Vec<&str> = view
            .sections
            .iter()
            .flat_map(|s| &s.channels)
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(ids, ["a"]);
    }
}
