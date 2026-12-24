//! The immutable snapshot the UI renders.

use mm_api::ChannelType;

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelItem {
    pub id: String,
    pub label: String,
    pub kind: ChannelType,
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
    pub channels: Vec<ChannelItem>,
    pub open_channel: Option<String>,
    pub posts: Vec<PostItem>,
    pub error: Option<String>,
}

/// Builds a snapshot from the store. Posts are those of the open channel, in
/// order, replies included.
pub fn build_view(
    store: &Store,
    session: &SessionState,
    conn: &ConnState,
    error: Option<&str>,
) -> ViewModel {
    let teams = store
        .teams
        .iter()
        .map(|t| TeamItem {
            id: t.id.clone(),
            display_name: t.display_name.clone(),
        })
        .collect();

    let channels = store
        .current_team
        .as_ref()
        .and_then(|team| store.team_channels.get(team))
        .map(|ids| {
            ids.iter()
                .filter_map(|id| store.channels.get(id))
                .filter(|c| c.kind != ChannelType::Unknown)
                .map(|c| ChannelItem {
                    id: c.id.clone(),
                    label: store.channel_label(c),
                    kind: c.kind,
                })
                .collect()
        })
        .unwrap_or_default();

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
        channels,
        open_channel: store.open_channel.clone(),
        posts,
        error: error.map(str::to_string),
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
        assert_eq!(view.channels.len(), 1);
        assert_eq!(view.channels[0].label, "Town Square");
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
        let ids: Vec<&str> = view.channels.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a"]);
    }
}
