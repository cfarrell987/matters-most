//! The engine test harness: a wiremock REST server, a scripted WebSocket and
//! helpers shared by the engine test files.

use std::sync::Arc;
use std::time::Duration;

use mm_api::{
    CategoryType, Channel, ChannelMember, ChannelType, Post, PostList, SidebarCategories,
    SidebarCategory, Team, User, WsConfig,
};
use mm_core::{
    Backoff, ChannelItem, ConnState, EngineConfig, Intent, MemorySettings, MemoryStore, Output,
    SavedSession, SessionState, SidebarSection, TokenStore, ViewModel, spawn,
};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use url::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::{WsScript, spawn_ws_server_seq};

pub const TOKEN: &str = "tok-123";
pub const EXPIRED: &str = "Session expired, please sign in again";

pub fn user(id: &str, name: &str) -> User {
    User {
        id: id.into(),
        username: name.into(),
        ..Default::default()
    }
}

pub fn post(id: &str, user_id: &str, at: i64, message: &str) -> Post {
    Post {
        id: id.into(),
        user_id: user_id.into(),
        channel_id: "c_off".into(),
        create_at: at,
        update_at: at,
        message: message.into(),
        ..Default::default()
    }
}

pub fn post_list(posts: &[Post]) -> PostList {
    let mut list = PostList::default();
    for p in posts.iter().rev() {
        list.order.push(p.id.clone());
    }
    for p in posts {
        list.posts.insert(p.id.clone(), p.clone());
    }
    list
}

pub fn hello() -> String {
    json!({"event":"hello","data":{"server_version":"11.4.0","connection_id":"x"},"seq":0})
        .to_string()
}

pub fn posted(p: &Post) -> String {
    json!({"event":"posted","data":{"post": serde_json::to_string(p).unwrap()},"seq":1}).to_string()
}

/// A `posted` frame with extra `data` fields (`mentions`, `channel_type`, …).
pub fn posted_with(p: &Post, extra: serde_json::Value) -> String {
    let mut data = json!({"post": serde_json::to_string(p).unwrap()});
    if let (Some(data), Some(extra)) = (data.as_object_mut(), extra.as_object()) {
        data.extend(extra.clone());
    }
    json!({"event":"posted","data":data,"seq":1}).to_string()
}

pub fn ok_json(v: impl serde::Serialize) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(v)
}

pub fn channel(id: &str, name: &str, kind: ChannelType) -> Channel {
    Channel {
        id: id.into(),
        team_id: "t_acme".into(),
        kind,
        display_name: name.into(),
        name: name.to_lowercase(),
        ..Default::default()
    }
}

pub fn workspace_channels() -> Vec<Channel> {
    vec![
        channel("c_town", "Town Square", ChannelType::Open),
        channel("c_aaa", "Aaa secret", ChannelType::Private),
        channel("c_off", "Off-Topic", ChannelType::Open),
    ]
}

/// A DM between me and `other`, listed by no team in particular.
pub fn dm(id: &str, other: &str) -> Channel {
    Channel {
        id: id.into(),
        kind: ChannelType::Direct,
        name: format!("{other}__u_me"),
        ..Default::default()
    }
}

pub fn member(channel_id: &str) -> ChannelMember {
    ChannelMember {
        channel_id: channel_id.into(),
        user_id: "u_me".into(),
        ..Default::default()
    }
}

pub fn category(id: &str, kind: CategoryType, title: &str, ids: &[&str]) -> SidebarCategory {
    SidebarCategory {
        id: id.into(),
        user_id: "u_me".into(),
        team_id: "t_acme".into(),
        kind,
        display_name: title.into(),
        channel_ids: ids.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

pub fn categories(cats: Vec<SidebarCategory>) -> SidebarCategories {
    SidebarCategories {
        order: cats.iter().map(|c| c.id.clone()).collect(),
        categories: cats,
    }
}

/// Channels (manual order: Off-Topic, Town Square, Aaa secret) and an empty
/// Direct Messages category.
pub fn workspace_categories(dms: &[&str]) -> SidebarCategories {
    let mut dm_cat = category(
        "cat_dms",
        CategoryType::DirectMessages,
        "Direct Messages",
        dms,
    );
    dm_cat.sorting = "recent".into();
    categories(vec![
        category(
            "cat_chans",
            CategoryType::Channels,
            "Channels",
            &["c_off", "c_town", "c_aaa"],
        ),
        dm_cat,
    ])
}

pub const CATEGORIES_PATH: &str = "/api/v4/users/u_me/teams/t_acme/channels/categories";
pub const VIEW_PATH: &str = "/api/v4/channels/members/me/view";
pub const STATUS_PATH: &str = "/api/v4/users/status/ids";

/// Mounts teams (Zed, Acme), Acme's channels, members and categories, page 0
/// of Off-Topic, users/ids, and empty config, preferences, unreads, statuses,
/// view and catch-up answers. All at low priority so tests can override them.
pub async fn mount_workspace(server: &MockServer) {
    let low = |m: Mock| m.with_priority(10);
    low(Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams"))
        .respond_with(ok_json(vec![
            Team {
                id: "t_zed".into(),
                display_name: "Zed".into(),
                ..Default::default()
            },
            Team {
                id: "t_acme".into(),
                display_name: "Acme".into(),
                ..Default::default()
            },
        ])))
    .mount(server)
    .await;
    low(Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(workspace_channels())))
    .mount(server)
    .await;
    low(Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels/members"))
        .respond_with(ok_json(vec![
            member("c_town"),
            member("c_aaa"),
            member("c_off"),
        ])))
    .mount(server)
    .await;
    low(Mock::given(method("GET"))
        .and(path(CATEGORIES_PATH))
        .respond_with(ok_json(workspace_categories(&[]))))
    .mount(server)
    .await;
    low(Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ok_json(json!({"CollapsedThreads": "disabled"}))))
    .mount(server)
    .await;
    for p in [
        "/api/v4/users/me/preferences",
        "/api/v4/users/me/teams/unread",
    ] {
        low(Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ok_json(json!([]))))
        .mount(server)
        .await;
    }
    low(Mock::given(method("POST"))
        .and(path(STATUS_PATH))
        .respond_with(ok_json(json!([]))))
    .mount(server)
    .await;
    low(Mock::given(method("POST"))
        .and(path(VIEW_PATH))
        .respond_with(ok_json(json!({"status": "OK"}))))
    .mount(server)
    .await;
    low(Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("page", "0"))
        .respond_with(ok_json(post_list(&[post("p1", "u_alice", 100, "hello")]))))
    .mount(server)
    .await;
    // Catch-up for any channel: nothing new.
    low(Mock::given(method("GET"))
        .and(|r: &Request| r.url.query_pairs().any(|(k, _)| k == "since"))
        .respond_with(ok_json(PostList::default())))
    .mount(server)
    .await;
    low(Mock::given(method("POST"))
        .and(path("/api/v4/users/ids"))
        .respond_with(ok_json(vec![
            user("u_alice", "alice"),
            user("u_bob", "bob"),
        ])))
    .mount(server)
    .await;
}

/// Mounts page 0 of `channel` as empty.
pub async fn mount_empty_page(server: &MockServer, channel: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{channel}/posts")))
        .and(query_param("page", "0"))
        .respond_with(ok_json(PostList::default()))
        .mount(server)
        .await;
}

/// Polls until `server` has received at least `n` requests matching `pred`;
/// panics after 5 s.
pub async fn wait_requests(server: &MockServer, n: usize, pred: impl Fn(&Request) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let got = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| pred(r))
            .count();
        if got >= n {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {got} of {n} requests"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A `channels/members/me/view` request for `channel`.
pub fn view_of(channel: &'static str) -> impl Fn(&Request) -> bool {
    move |r| {
        r.url.path() == VIEW_PATH
            && serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["channel_id"]
                == channel
    }
}

pub fn frame(event: &str, data: serde_json::Value, broadcast: serde_json::Value) -> String {
    json!({"event": event, "data": data, "broadcast": broadcast, "seq": 2}).to_string()
}

pub fn find_item<'a>(v: &'a ViewModel, id: &str) -> Option<&'a ChannelItem> {
    v.sections
        .iter()
        .flat_map(|s| &s.channels)
        .find(|c| c.id == id)
}

pub fn section<'a>(v: &'a ViewModel, id: &str) -> Option<&'a SidebarSection> {
    v.sections.iter().find(|s| s.id == id)
}

pub async fn mount_login_ok(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ok_json(user("u_me", "me")).insert_header("Token", TOKEN))
        .mount(server)
        .await;
}

pub struct Harness {
    pub server: MockServer,
    pub store: MemoryStore,
    /// The engine's local settings; clones share them across restarts.
    pub settings: MemorySettings,
    pub ws_url: Url,
    pub headers: UnboundedReceiver<tokio_tungstenite::tungstenite::http::HeaderMap>,
    pub backoff: Backoff,
    pub ws: WsConfig,
}

impl Harness {
    pub async fn new(scripts: Vec<WsScript>) -> Harness {
        let server = MockServer::start().await;
        let (addr, headers) = spawn_ws_server_seq(scripts).await;
        Harness {
            server,
            store: MemoryStore::default(),
            settings: MemorySettings::default(),
            ws_url: Url::parse(&format!("ws://{addr}/api/v4/websocket")).unwrap(),
            headers,
            backoff: Backoff {
                initial: Duration::from_millis(10),
                max: Duration::from_millis(50),
            },
            // Scripted servers may stop reading while they wait on a gate, so
            // the heartbeat is off unless a test opts in.
            ws: WsConfig {
                connect_timeout: Duration::from_secs(2),
                ..WsConfig::default()
            },
        }
    }

    /// A WebSocket that says hello and stays open.
    pub async fn quiet() -> Harness {
        Harness::new(vec![WsScript::frames(vec![hello()], false)]).await
    }

    pub fn config(&self) -> EngineConfig {
        let mut config = EngineConfig::new(
            Arc::new(self.store.clone()),
            Arc::new(self.settings.clone()),
        );
        config.backoff = self.backoff;
        config.ws = self.ws;
        config.ws_url_override = Some(self.ws_url.clone());
        // No throttling, so every mark-as-read reaches the server at once.
        config.mark_viewed_interval = Duration::ZERO;
        config.team_unreads_interval = Duration::ZERO;
        config.thread_read_interval = Duration::ZERO;
        config.thread_totals_interval = Duration::ZERO;
        config
    }

    pub fn start(&self) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
        self.start_with(self.config())
    }

    pub fn start_with(
        &self,
        config: EngineConfig,
    ) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
        spawn(config)
    }

    pub fn save_session(&self) {
        self.store
            .save(&SavedSession {
                server: self.server.uri(),
                token: TOKEN.into(),
            })
            .unwrap();
    }

    pub fn login(&self) -> Intent {
        Intent::Login {
            server: self.server.uri(),
            login_id: "me".into(),
            password: "pw".into(),
            mfa: None,
        }
    }
}

/// Reads outputs until one satisfies `pred`; panics after 5 s. Returns the
/// match and every output seen before it.
pub async fn until(
    rx: &mut UnboundedReceiver<Output>,
    mut pred: impl FnMut(&Output) -> bool,
) -> (Output, Vec<Output>) {
    let mut seen = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(out) = rx.recv().await {
            if pred(&out) {
                return out;
            }
            seen.push(out);
        }
        panic!("engine stopped; seen: {seen:#?}");
    })
    .await;
    match result {
        Ok(out) => (out, seen),
        Err(_) => panic!("timed out; seen: {seen:#?}"),
    }
}

pub async fn until_view(
    rx: &mut UnboundedReceiver<Output>,
    mut pred: impl FnMut(&ViewModel) -> bool,
) -> Arc<ViewModel> {
    match until(rx, |o| matches!(o, Output::View(v) if pred(v)))
        .await
        .0
    {
        Output::View(v) => v,
        _ => unreachable!(),
    }
}

pub fn logged_in(v: &ViewModel) -> bool {
    matches!(v.session, SessionState::LoggedIn { .. })
}

pub fn loaded(v: &ViewModel) -> bool {
    logged_in(v) && v.connection == ConnState::Connected && !v.posts.is_empty()
}

pub fn post_ids(v: &ViewModel) -> Vec<&str> {
    v.posts.iter().map(|p| p.id.as_str()).collect()
}
