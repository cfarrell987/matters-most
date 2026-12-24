mod support;

use std::sync::Arc;
use std::time::Duration;

use mm_api::{
    CategoryType, Channel, ChannelMember, ChannelType, Post, PostList, SidebarCategories,
    SidebarCategory, Team, User, UserStatus, WsConfig,
};
use mm_core::{
    Backoff, ChannelItem, ConnState, EngineConfig, Intent, MediaKey, MediaState, MemoryStore,
    Output, Presence, SavedSession, SessionState, SidebarSection, TokenStore, ViewModel, spawn,
};
use serde_json::json;
use support::{Step, WsScript, spawn_ws_server_seq};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use url::Url;
use wiremock::matchers::{body_json, body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const TOKEN: &str = "tok-123";
const EXPIRED: &str = "Session expired, please sign in again";

fn user(id: &str, name: &str) -> User {
    User {
        id: id.into(),
        username: name.into(),
        ..Default::default()
    }
}

fn post(id: &str, user_id: &str, at: i64, message: &str) -> Post {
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

fn post_list(posts: &[Post]) -> PostList {
    let mut list = PostList::default();
    for p in posts.iter().rev() {
        list.order.push(p.id.clone());
    }
    for p in posts {
        list.posts.insert(p.id.clone(), p.clone());
    }
    list
}

fn hello() -> String {
    json!({"event":"hello","data":{"server_version":"11.4.0","connection_id":"x"},"seq":0})
        .to_string()
}

fn posted(p: &Post) -> String {
    json!({"event":"posted","data":{"post": serde_json::to_string(p).unwrap()},"seq":1}).to_string()
}

fn ok_json(v: impl serde::Serialize) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(v)
}

fn channel(id: &str, name: &str, kind: ChannelType) -> Channel {
    Channel {
        id: id.into(),
        team_id: "t_acme".into(),
        kind,
        display_name: name.into(),
        name: name.to_lowercase(),
        ..Default::default()
    }
}

fn workspace_channels() -> Vec<Channel> {
    vec![
        channel("c_town", "Town Square", ChannelType::Open),
        channel("c_aaa", "Aaa secret", ChannelType::Private),
        channel("c_off", "Off-Topic", ChannelType::Open),
    ]
}

/// A DM between me and `other`, listed by no team in particular.
fn dm(id: &str, other: &str) -> Channel {
    Channel {
        id: id.into(),
        kind: ChannelType::Direct,
        name: format!("{other}__u_me"),
        ..Default::default()
    }
}

fn member(channel_id: &str) -> ChannelMember {
    ChannelMember {
        channel_id: channel_id.into(),
        user_id: "u_me".into(),
        ..Default::default()
    }
}

fn category(id: &str, kind: CategoryType, title: &str, ids: &[&str]) -> SidebarCategory {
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

fn categories(cats: Vec<SidebarCategory>) -> SidebarCategories {
    SidebarCategories {
        order: cats.iter().map(|c| c.id.clone()).collect(),
        categories: cats,
    }
}

/// Channels (manual order: Off-Topic, Town Square, Aaa secret) and an empty
/// Direct Messages category.
fn workspace_categories(dms: &[&str]) -> SidebarCategories {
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

const CATEGORIES_PATH: &str = "/api/v4/users/u_me/teams/t_acme/channels/categories";
const VIEW_PATH: &str = "/api/v4/channels/members/me/view";
const STATUS_PATH: &str = "/api/v4/users/status/ids";

/// Mounts teams (Zed, Acme), Acme's channels, members and categories, page 0
/// of Off-Topic, users/ids, and empty config, preferences, unreads, statuses,
/// view and catch-up answers. All at low priority so tests can override them.
async fn mount_workspace(server: &MockServer) {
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
async fn mount_empty_page(server: &MockServer, channel: &str) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{channel}/posts")))
        .and(query_param("page", "0"))
        .respond_with(ok_json(PostList::default()))
        .mount(server)
        .await;
}

/// Polls until `server` has received at least `n` requests matching `pred`;
/// panics after 5 s.
async fn wait_requests(server: &MockServer, n: usize, pred: impl Fn(&Request) -> bool) {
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
fn view_of(channel: &'static str) -> impl Fn(&Request) -> bool {
    move |r| {
        r.url.path() == VIEW_PATH
            && serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()["channel_id"]
                == channel
    }
}

fn frame(event: &str, data: serde_json::Value, broadcast: serde_json::Value) -> String {
    json!({"event": event, "data": data, "broadcast": broadcast, "seq": 2}).to_string()
}

fn find_item<'a>(v: &'a ViewModel, id: &str) -> Option<&'a ChannelItem> {
    v.sections
        .iter()
        .flat_map(|s| &s.channels)
        .find(|c| c.id == id)
}

fn section<'a>(v: &'a ViewModel, id: &str) -> Option<&'a SidebarSection> {
    v.sections.iter().find(|s| s.id == id)
}

async fn mount_login_ok(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ok_json(user("u_me", "me")).insert_header("Token", TOKEN))
        .mount(server)
        .await;
}

struct Harness {
    server: MockServer,
    store: MemoryStore,
    ws_url: Url,
    headers: UnboundedReceiver<tokio_tungstenite::tungstenite::http::HeaderMap>,
    backoff: Backoff,
    ws: WsConfig,
}

impl Harness {
    async fn new(scripts: Vec<WsScript>) -> Harness {
        let server = MockServer::start().await;
        let (addr, headers) = spawn_ws_server_seq(scripts).await;
        Harness {
            server,
            store: MemoryStore::default(),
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
    async fn quiet() -> Harness {
        Harness::new(vec![WsScript::frames(vec![hello()], false)]).await
    }

    fn config(&self) -> EngineConfig {
        let mut config = EngineConfig::new(Arc::new(self.store.clone()));
        config.backoff = self.backoff;
        config.ws = self.ws;
        config.ws_url_override = Some(self.ws_url.clone());
        // No throttling, so every mark-as-read reaches the server at once.
        config.mark_viewed_interval = Duration::ZERO;
        config.team_unreads_interval = Duration::ZERO;
        config
    }

    fn start(&self) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
        self.start_with(self.config())
    }

    fn start_with(
        &self,
        config: EngineConfig,
    ) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
        spawn(config)
    }

    fn save_session(&self) {
        self.store
            .save(&SavedSession {
                server: self.server.uri(),
                token: TOKEN.into(),
            })
            .unwrap();
    }

    fn login(&self) -> Intent {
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
async fn until(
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

async fn until_view(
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

fn logged_in(v: &ViewModel) -> bool {
    matches!(v.session, SessionState::LoggedIn { .. })
}

fn loaded(v: &ViewModel) -> bool {
    logged_in(v) && v.connection == ConnState::Connected && !v.posts.is_empty()
}

fn post_ids(v: &ViewModel) -> Vec<&str> {
    v.posts.iter().map(|p| p.id.as_str()).collect()
}

#[tokio::test]
async fn no_saved_session_shows_login() {
    let h = Harness::quiet().await;
    let (_tx, mut rx) = h.start();
    let v = until_view(&mut rx, |v| v.session != SessionState::Starting).await;
    assert_eq!(v.session, SessionState::LoggedOut { notice: None });
    assert_eq!(v.connection, ConnState::Offline);
}

#[tokio::test]
async fn login_success_saves_token_and_loads_first_channel() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    until_view(&mut rx, |v| {
        matches!(v.session, SessionState::LoggedOut { .. })
    })
    .await;
    tx.send(h.login()).unwrap();

    let v = until_view(&mut rx, loaded).await;
    assert_eq!(
        v.session,
        SessionState::LoggedIn {
            username: "me".into()
        }
    );
    assert_eq!(v.current_team.as_deref(), Some("t_acme"));
    assert_eq!(v.teams[0].display_name, "Acme");
    // First Open channel by name; the Private one sorts earlier but is skipped.
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
    assert_eq!(
        v.sections.iter().map(|s| s.channels.len()).sum::<usize>(),
        3
    );
    assert_eq!(post_ids(&v), ["p1"]);
    assert_eq!(v.posts[0].author, "alice");
    assert_eq!(
        h.store.load(),
        Some(SavedSession {
            server: format!("{}/", h.server.uri()),
            token: TOKEN.into()
        })
    );
}

#[tokio::test]
async fn login_shows_logging_in_first() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    until_view(&mut rx, |v| {
        matches!(v.session, SessionState::LoggedOut { .. })
    })
    .await;
    tx.send(h.login()).unwrap();
    let (_, seen) = until(&mut rx, |o| matches!(o, Output::View(v) if logged_in(v))).await;
    assert!(
        seen.iter()
            .any(|o| matches!(o, Output::View(v) if v.session == SessionState::LoggingIn))
    );
}

#[tokio::test]
async fn login_mfa_required_sets_mfa_needed() {
    let h = Harness::quiet().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "id": "mfa.validate_token.authenticate.app_error",
            "message": "Invalid MFA token."
        })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| v.session == SessionState::MfaNeeded).await;
    assert_eq!(v.connection, ConnState::Offline);
    assert_eq!(h.store.load(), None);
}

#[tokio::test]
async fn login_wrong_password_notice() {
    let h = Harness::quiet().await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "id": "api.user.login.invalid_credentials_email_username",
            "message": "Enter a valid email or username and/or password."
        })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    until_view(&mut rx, |v| {
        matches!(v.session, SessionState::LoggedOut { .. })
    })
    .await;
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| {
        v.session
            == SessionState::LoggedOut {
                notice: Some("Wrong username or password".into()),
            }
    })
    .await;
    assert_eq!(h.store.load(), None);
}

#[tokio::test]
async fn resume_with_saved_token_skips_login() {
    let mut h = Harness::quiet().await;
    h.save_session();
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me"))
        .and(header("Authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ok_json(user("u_me", "me")))
        .mount(&h.server)
        .await;
    mount_workspace(&h.server).await;
    let (_tx, mut rx) = h.start();
    let (out, seen) = until(&mut rx, |o| matches!(o, Output::View(v) if loaded(v))).await;
    let Output::View(v) = out else { unreachable!() };
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
    assert_eq!(v.last_server, Some(h.server.uri()));
    assert!(!seen.iter().any(|o| matches!(
        o,
        Output::View(v) if matches!(v.session, SessionState::LoggedOut { .. } | SessionState::LoggingIn)
    )));
    let ws_headers = h.headers.recv().await.unwrap();
    assert_eq!(ws_headers["authorization"], format!("Bearer {TOKEN}"));
}

#[tokio::test]
async fn resume_with_revoked_token_clears_and_asks_login() {
    let h = Harness::quiet().await;
    h.save_session();
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "id": "api.context.session_expired.app_error",
            "message": "Invalid or expired session, please login again."
        })))
        .mount(&h.server)
        .await;
    let (_tx, mut rx) = h.start();
    until_view(&mut rx, |v| {
        v.session
            == SessionState::LoggedOut {
                notice: Some(EXPIRED.into()),
            }
    })
    .await;
    assert_eq!(h.store.load(), None);
}

#[tokio::test]
async fn unreachable_server_keeps_retrying_while_starting() {
    let h = Harness::quiet().await;
    // A port with nothing listening.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    h.store
        .save(&SavedSession {
            server: format!("http://{closed}/"),
            token: TOKEN.into(),
        })
        .unwrap();
    let (_tx, mut rx) = h.start();
    let v = until_view(&mut rx, |v| v.error.is_some()).await;
    assert_eq!(v.session, SessionState::Starting);
    assert_eq!(v.error.as_deref(), Some("Can't reach server"));
    // Session is kept so a later retry can succeed.
    assert!(h.store.load().is_some());
}

#[tokio::test]
async fn websocket_posted_appears_in_view() {
    let live = post("p2", "u_bob", 200, "live!");
    let h = Harness::new(vec![WsScript::frames(vec![hello(), posted(&live)], false)]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| post_ids(v) == ["p1", "p2"]).await;
    assert_eq!(v.posts[1].author, "bob");
    let mm_core::markdown::Block::Paragraph(inlines) = &v.posts[1].body.blocks[0] else {
        panic!("expected a paragraph");
    };
    assert_eq!(inlines[0].text, "live!");
}

#[tokio::test]
async fn reconnect_catches_up_missed_posts() {
    let h = Harness::new(vec![
        WsScript::frames(vec![hello()], true),
        WsScript::frames(vec![hello()], false),
    ])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    // The first hello catches up the startup gap: nothing missed yet.
    mount_since_once(
        &h.server,
        "c_off",
        100,
        &[post("p1", "u_alice", 100, "hello")],
    )
    .await;
    let missed = post("p_missed", "u_bob", 300, "while you were away");
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("since", "100"))
        .respond_with(ok_json(post_list(&[
            post("p1", "u_alice", 100, "hello"),
            missed.clone(),
        ])))
        .expect(1..)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let (out, seen) = until(&mut rx, |o| {
        matches!(o, Output::View(v)
            if v.connection == ConnState::Connected
                && v.posts.iter().any(|p| p.id == "p_missed"))
    })
    .await;
    assert!(seen.iter().any(|o| matches!(
        o,
        Output::View(v) if matches!(v.connection, ConnState::Reconnecting { attempt: 1 })
    )));
    let Output::View(v) = out else { unreachable!() };
    assert_eq!(post_ids(&v), ["p1", "p_missed"]);
    assert_eq!(v.posts[1].author, "bob");
}

#[tokio::test]
async fn send_success_emits_send_ok() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .and(body_json(json!({"channel_id": "c_off", "message": "yo"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(post("p9", "u_me", 900, "yo")))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "yo".into(),
    })
    .unwrap();
    let (_, seen) = until(&mut rx, |o| matches!(o, Output::SendOk)).await;
    let last_view = seen
        .iter()
        .rev()
        .find_map(|o| match o {
            Output::View(v) => Some(v.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(post_ids(&last_view), ["p1", "p9"]);
    assert_eq!(last_view.posts[1].author, "me");
}

#[tokio::test]
async fn send_failure_reports_error_and_returns_text() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "id": "api.context.permissions.app_error",
            "message": "You do not have the appropriate permissions."
        })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "my draft".into(),
    })
    .unwrap();
    let (out, _) = until(&mut rx, |o| matches!(o, Output::SendFailed { .. })).await;
    let Output::SendFailed { text, error } = out else {
        unreachable!()
    };
    assert_eq!(text, "my draft");
    assert_eq!(error, "You can't post in this channel");
}

#[tokio::test]
async fn load_older_fetches_next_page_until_empty() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "60"))
        .respond_with(ok_json(post_list(&[post("p0", "u_alice", 50, "older")])))
        .expect(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("page", "2"))
        .respond_with(ok_json(PostList::default()))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    for _ in 0..3 {
        tx.send(Intent::LoadOlder).unwrap();
    }
    until_view(&mut rx, |v| post_ids(v) == ["p0", "p1"]).await;
    // Let the remaining intents run; page 2 is empty so a third call fetches
    // nothing (the `expect` counts are checked when the server drops).
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "sync".into(),
    })
    .unwrap();
    until(&mut rx, |o| matches!(o, Output::SendFailed { .. })).await;
}

#[tokio::test]
async fn logout_clears_token_and_state() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/logout"))
        .respond_with(ok_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    assert!(h.store.load().is_some());
    tx.send(Intent::Logout).unwrap();
    let v = until_view(&mut rx, |v| !logged_in(v)).await;
    assert_eq!(v.session, SessionState::LoggedOut { notice: None });
    assert_eq!(v.connection, ConnState::Offline);
    assert!(v.teams.is_empty() && v.sections.is_empty() && v.posts.is_empty());
    assert_eq!(v.open_channel, None);
    assert_eq!(h.store.load(), None);
    // Kept so the login form can prefill it.
    assert_eq!(v.last_server, Some(format!("{}/", h.server.uri())));
}

fn gate() -> (oneshot::Sender<()>, Step) {
    let (tx, rx) = oneshot::channel();
    (tx, Step::Wait(rx))
}

fn reconnecting(v: &ViewModel) -> bool {
    matches!(v.connection, ConnState::Reconnecting { .. })
}

#[tokio::test]
async fn silent_websocket_is_detected_and_reconnected() {
    let mut h = Harness::new(vec![
        WsScript::Accept(vec![Step::Text(hello()), Step::Silent]),
        WsScript::frames(vec![hello()], false),
    ])
    .await;
    h.ws = WsConfig {
        ping_interval: Duration::from_millis(50),
        idle_timeout: Duration::from_millis(200),
        connect_timeout: Duration::from_secs(2),
    };
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    until_view(&mut rx, reconnecting).await;
    until_view(&mut rx, |v| v.connection == ConnState::Connected).await;
}

#[tokio::test]
async fn websocket_upgrade_401_expires_session() {
    let h = Harness::new(vec![WsScript::Reject(401)]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, logged_in).await;
    let v = until_view(&mut rx, |v| !logged_in(v)).await;
    assert_eq!(
        v.session,
        SessionState::LoggedOut {
            notice: Some(EXPIRED.into())
        }
    );
    assert_eq!(v.connection, ConnState::Offline);
    assert_eq!(h.store.load(), None);
}

/// Mounts `channels/{channel}/posts?since={since}` returning `posts`.
async fn mount_since(server: &MockServer, channel: &str, since: i64, posts: &[Post]) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{channel}/posts")))
        .and(query_param("since", since.to_string()))
        .respond_with(ok_json(post_list(posts)))
        .mount(server)
        .await;
}

/// Like `mount_since`, but answers only once.
async fn mount_since_once(server: &MockServer, channel: &str, since: i64, posts: &[Post]) {
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/channels/{channel}/posts")))
        .and(query_param("since", since.to_string()))
        .respond_with(ok_json(post_list(posts)))
        .up_to_n_times(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn catch_up_survives_a_send_during_the_outage() {
    let (close_first, wait_close) = gate();
    let (hello_second, wait_hello) = gate();
    let h = Harness::new(vec![
        WsScript::Accept(vec![Step::Text(hello()), wait_close, Step::Close]),
        WsScript::Accept(vec![wait_hello, Step::Text(hello())]),
    ])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_town/posts"))
        .and(query_param("page", "0"))
        .respond_with(ok_json(PostList::default()))
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .respond_with(ResponseTemplate::new(201).set_body_json(post("p9", "u_me", 900, "yo")))
        .mount(&h.server)
        .await;
    let missed = Post {
        channel_id: "c_town".into(),
        ..post("p_missed", "u_bob", 300, "while you were away")
    };
    mount_since(
        &h.server,
        "c_off",
        100,
        &[post("p1", "u_alice", 100, "hello")],
    )
    .await;
    mount_since(&h.server, "c_town", 100, std::slice::from_ref(&missed)).await;

    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::OpenChannel("c_town".into())).unwrap();
    until_view(&mut rx, |v| v.open_channel.as_deref() == Some("c_town")).await;

    close_first.send(()).unwrap();
    until_view(&mut rx, reconnecting).await;
    // While offline, a send moves the newest timestamp the store has seen.
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "yo".into(),
    })
    .unwrap();
    until(&mut rx, |o| matches!(o, Output::SendOk)).await;

    hello_second.send(()).unwrap();
    let v = until_view(&mut rx, |v| post_ids(v) == ["p_missed"]).await;
    assert_eq!(v.connection, ConnState::Connected);
    assert_eq!(v.error, None);
}

#[tokio::test]
async fn failed_catch_up_is_retried_from_the_original_mark() {
    let (live_gate, wait_live) = gate();
    let live = post("p_live", "u_bob", 500, "live");
    let mut h = Harness::new(vec![
        WsScript::frames(vec![hello()], true),
        WsScript::Accept(vec![
            Step::Text(hello()),
            wait_live,
            Step::Text(posted(&live)),
        ]),
    ])
    .await;
    // Slow enough that the live post lands before the catch-up retry.
    h.backoff = Backoff {
        initial: Duration::from_millis(300),
        max: Duration::from_millis(300),
    };
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("since", "100"))
        .respond_with(ResponseTemplate::new(500))
        // The startup catch-up (first hello) and the reconnect's both fail.
        .up_to_n_times(2)
        .mount(&h.server)
        .await;
    let missed = post("p_missed", "u_bob", 300, "while you were away");
    mount_since(&h.server, "c_off", 100, std::slice::from_ref(&missed)).await;

    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| {
        v.connection == ConnState::Connected && v.error.is_some() && logged_in(v)
    })
    .await;
    live_gate.send(()).unwrap();
    let v = until_view(&mut rx, |v| {
        post_ids(v) == ["p1", "p_missed", "p_live"] && v.error.is_none()
    })
    .await;
    assert_eq!(v.connection, ConnState::Connected);
}

#[tokio::test]
async fn error_from_failed_open_channel_clears_after_next_success() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_aaa/posts"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_town/posts"))
        .and(query_param("page", "0"))
        .respond_with(ok_json(post_list(&[Post {
            channel_id: "c_town".into(),
            ..post("p_t", "u_alice", 150, "town")
        }])))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::OpenChannel("c_aaa".into())).unwrap();
    until_view(&mut rx, |v| v.error.is_some()).await;
    tx.send(Intent::OpenChannel("c_town".into())).unwrap();
    let v = until_view(&mut rx, |v| v.error.is_none()).await;
    assert_eq!(v.open_channel.as_deref(), Some("c_town"));
}

#[tokio::test]
async fn logout_while_starting_signs_out_locally() {
    let h = Harness::quiet().await;
    h.save_session();
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&h.server)
        .await;
    // A server that is up but hangs must not hold the sign-out.
    Mock::given(method("POST"))
        .and(path("/api/v4/users/logout"))
        .respond_with(ok_json(json!({"status": "OK"})).set_delay(Duration::from_secs(20)))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    until_view(&mut rx, |v| {
        v.session == SessionState::Starting && v.error.is_some()
    })
    .await;
    tx.send(Intent::Logout).unwrap();
    let v = until_view(&mut rx, |v| v.session != SessionState::Starting).await;
    assert_eq!(v.session, SessionState::LoggedOut { notice: None });
    assert_eq!(v.error, None);
    assert_eq!(h.store.load(), None);
}

fn titles(v: &ViewModel) -> Vec<&str> {
    v.sections.iter().map(|s| s.title.as_str()).collect()
}

fn item_ids(s: &SidebarSection) -> Vec<&str> {
    s.channels.iter().map(|c| c.id.as_str()).collect()
}

#[tokio::test]
async fn initial_load_builds_sections_from_categories() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let mut channels = workspace_channels();
    channels.push(dm("d_bob", "u_bob"));
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(channels))
        .mount(&h.server)
        .await;
    let mut dms = category(
        "cat_dms",
        CategoryType::DirectMessages,
        "Direct Messages",
        &["d_bob"],
    );
    dms.sorting = "recent".into();
    Mock::given(method("GET"))
        .and(path(CATEGORIES_PATH))
        .respond_with(ok_json(categories(vec![
            category(
                "cat_favs",
                CategoryType::Favorites,
                "Favorites",
                &["c_town"],
            ),
            category(
                "cat_chans",
                CategoryType::Channels,
                "Channels",
                &["c_off", "c_aaa"],
            ),
            dms,
        ])))
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path(STATUS_PATH))
        .and(body_json(json!(["u_bob"])))
        .respond_with(ok_json(vec![UserStatus {
            user_id: "u_bob".into(),
            status: "away".into(),
        }]))
        .mount(&h.server)
        .await;
    mount_empty_page(&h.server, "c_town").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();

    let v = until_view(&mut rx, |v| {
        v.connection == ConnState::Connected && v.open_channel.is_some()
    })
    .await;
    assert_eq!(titles(&v), ["Favorites", "Channels", "Direct Messages"]);
    assert_eq!(item_ids(&v.sections[0]), ["c_town"]);
    assert_eq!(item_ids(&v.sections[1]), ["c_off", "c_aaa"]);
    let bob = &v.sections[2].channels[0];
    assert_eq!(
        (bob.label.as_str(), bob.presence),
        ("bob", Some(Presence::Away))
    );
    // The default channel is the first one of the first section.
    assert_eq!(v.open_channel.as_deref(), Some("c_town"));

    // All sidebar data loads, in order, before the WebSocket connects.
    let requests = h.server.received_requests().await.unwrap();
    let index = |p: &str| {
        requests
            .iter()
            .position(|r| r.url.path() == p)
            .unwrap_or_else(|| panic!("no request to {p}"))
    };
    let order = [
        "/api/v4/config/client",
        "/api/v4/users/me/preferences",
        "/api/v4/users/me/teams/t_acme/channels",
        "/api/v4/users/me/teams/t_acme/channels/members",
        CATEGORIES_PATH,
        "/api/v4/users/me/teams/unread",
        STATUS_PATH,
    ]
    .map(index);
    assert!(order.is_sorted(), "{order:?}");
    let config = &requests[order[0]];
    assert_eq!(config.headers["authorization"], format!("Bearer {TOKEN}"));
}

#[tokio::test]
async fn opening_channel_calls_view_with_prev() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_empty_page(&h.server, "c_town").await;
    for (channel, prev) in [("c_off", ""), ("c_town", "c_off")] {
        Mock::given(method("POST"))
            .and(path(VIEW_PATH))
            .and(body_json(json!({
                "channel_id": channel,
                "prev_channel_id": prev,
                "collapsed_threads_supported": true,
            })))
            .respond_with(ok_json(json!({"status": "OK"})))
            .expect(1)
            .mount(&h.server)
            .await;
    }
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::OpenChannel("c_town".into())).unwrap();
    until_view(&mut rx, |v| v.open_channel.as_deref() == Some("c_town")).await;
    wait_requests(&h.server, 1, view_of("c_town")).await;
}

#[tokio::test]
async fn posted_in_open_channel_while_unfocused_stays_unread_until_focus() {
    let (post_gate, wait_post) = gate();
    let live = post("p2", "u_bob", 200, "while you were out");
    let h = Harness::new(vec![WsScript::Accept(vec![
        Step::Text(hello()),
        wait_post,
        Step::Text(posted(&live)),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    wait_requests(&h.server, 1, view_of("c_off")).await;

    tx.send(Intent::WindowFocused(false)).unwrap();
    // A failing send: its reply shows the focus change was handled.
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "sync".into(),
    })
    .unwrap();
    until(&mut rx, |o| matches!(o, Output::SendFailed { .. })).await;
    post_gate.send(()).unwrap();
    let v = until_view(&mut rx, |v| post_ids(v) == ["p1", "p2"]).await;
    let off = find_item(&v, "c_off").unwrap();
    assert!(off.unread, "{off:?}");
    assert!(v.teams.iter().find(|t| t.id == "t_acme").unwrap().unread);

    tx.send(Intent::WindowFocused(true)).unwrap();
    until_view(&mut rx, |v| {
        find_item(v, "c_off").is_some_and(|c| !c.unread)
    })
    .await;
    wait_requests(&h.server, 2, view_of("c_off")).await;
}

#[tokio::test]
async fn direct_added_shows_new_dm_with_label_and_badge() {
    let new_post = Post {
        channel_id: "d_admin".into(),
        ..post("p_dm", "u_admin", 500, "hi there")
    };
    let h = Harness::new(vec![WsScript::frames(
        vec![
            hello(),
            frame(
                "direct_added",
                json!({"teammate_id": "u_admin"}),
                json!({"channel_id": "d_admin"}),
            ),
            frame(
                "posted",
                json!({
                    "post": serde_json::to_string(&new_post).unwrap(),
                    "mentions": "[\"u_me\"]",
                    "team_id": "",
                }),
                json!({"channel_id": "d_admin"}),
            ),
        ],
        false,
    )])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    // Fetched after the post was created, as on the live server.
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/d_admin"))
        .respond_with(ok_json(Channel {
            id: "d_admin".into(),
            kind: ChannelType::Direct,
            name: "u_admin__u_me".into(),
            last_post_at: 500,
            last_root_post_at: 500,
            total_msg_count: 1,
            total_msg_count_root: 1,
            ..Default::default()
        }))
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/d_admin/members/me"))
        .respond_with(ok_json(ChannelMember {
            mention_count: 1,
            mention_count_root: 1,
            ..member("d_admin")
        }))
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/ids"))
        .and(body_json(json!(["u_admin"])))
        .respond_with(ok_json(vec![user("u_admin", "admin")]))
        .mount(&h.server)
        .await;
    // The initial load sees no DM; refetches list it.
    Mock::given(method("GET"))
        .and(path(CATEGORIES_PATH))
        .respond_with(ok_json(workspace_categories(&[])))
        .up_to_n_times(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path(CATEGORIES_PATH))
        .respond_with(ok_json(workspace_categories(&["d_admin"])))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();

    let v = until_view(&mut rx, |v| {
        section(v, "cat_dms").is_some_and(|s| s.channels.iter().any(|c| c.label == "admin"))
    })
    .await;
    let dm = &section(&v, "cat_dms").unwrap().channels[0];
    assert_eq!(dm.id, "d_admin");
    assert!(dm.unread);
    assert_eq!(dm.mentions, 1);
    assert_eq!(dm.presence, Some(Presence::Offline));
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
    assert_eq!(v.error, None);
}

#[tokio::test]
async fn removed_from_open_channel_moves_to_first_channel() {
    let h = Harness::new(vec![WsScript::frames(
        vec![
            hello(),
            frame(
                "user_removed",
                json!({"channel_id": "c_off", "remover_id": "u_admin"}),
                json!({"user_id": "u_me"}),
            ),
        ],
        false,
    )])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_empty_page(&h.server, "c_town").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    let v = until_view(&mut rx, |v| v.open_channel.as_deref() == Some("c_town")).await;
    assert!(find_item(&v, "c_off").is_none());
    assert_eq!(
        item_ids(section(&v, "cat_chans").unwrap()),
        ["c_town", "c_aaa"]
    );
    assert!(v.posts.is_empty());
    assert_eq!(v.error, None);
    wait_requests(&h.server, 1, view_of("c_town")).await;
}

#[tokio::test]
async fn toggle_category_puts_collapsed_and_reverts_on_error() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let put_path = format!("{CATEGORIES_PATH}/cat_chans");
    let mut collapsed = category(
        "cat_chans",
        CategoryType::Channels,
        "Channels",
        &["c_off", "c_town", "c_aaa"],
    );
    collapsed.collapsed = true;
    Mock::given(method("PUT"))
        .and(path(put_path.as_str()))
        .and(body_partial_json(
            json!({"id": "cat_chans", "collapsed": true}),
        ))
        .respond_with(ok_json(&collapsed))
        .expect(1)
        .mount(&h.server)
        .await;
    Mock::given(method("PUT"))
        .and(path(put_path.as_str()))
        .and(body_partial_json(json!({"collapsed": false})))
        .respond_with(ResponseTemplate::new(500))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;

    tx.send(Intent::ToggleCategory("cat_chans".into())).unwrap();
    let v = until_view(&mut rx, |v| section(v, "cat_chans").unwrap().collapsed).await;
    // Collapsed: only the open channel stays listed.
    assert_eq!(item_ids(section(&v, "cat_chans").unwrap()), ["c_off"]);
    wait_requests(&h.server, 1, |r| r.method.as_str() == "PUT").await;

    tx.send(Intent::ToggleCategory("cat_chans".into())).unwrap();
    let (out, seen) = until(
        &mut rx,
        |o| matches!(o, Output::View(v) if v.error.is_some()),
    )
    .await;
    assert!(seen.iter().any(|o| matches!(
        o,
        Output::View(v) if !section(v, "cat_chans").unwrap().collapsed
    )));
    let Output::View(v) = out else { unreachable!() };
    assert!(section(&v, "cat_chans").unwrap().collapsed);
}

#[tokio::test]
async fn presence_polled_every_interval() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let mut channels = workspace_channels();
    channels.push(dm("d_bob", "u_bob"));
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(channels))
        .mount(&h.server)
        .await;
    let status = |s: &str| {
        ok_json(vec![UserStatus {
            user_id: "u_bob".into(),
            status: s.into(),
        }])
    };
    Mock::given(method("POST"))
        .and(path(STATUS_PATH))
        .respond_with(status("offline"))
        .up_to_n_times(1)
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path(STATUS_PATH))
        .respond_with(status("online"))
        .mount(&h.server)
        .await;
    let mut config = h.config();
    config.presence_interval = Duration::from_millis(100);
    let (tx, mut rx) = h.start_with(config);
    tx.send(h.login()).unwrap();
    let (_, seen) = until(&mut rx, |o| {
        matches!(o, Output::View(v)
            if find_item(v, "d_bob").is_some_and(|c| c.presence == Some(Presence::Online)))
    })
    .await;
    assert!(seen.iter().any(|o| matches!(
        o,
        Output::View(v) if find_item(v, "d_bob").is_some_and(|c| c.presence == Some(Presence::Offline))
    )));
    wait_requests(&h.server, 3, |r| r.url.path() == STATUS_PATH).await;
}

#[tokio::test]
async fn three_drops_before_hello_probe_me_and_expire_on_401() {
    let h = Harness::new(vec![
        WsScript::frames(vec![], true),
        WsScript::frames(vec![], true),
        WsScript::frames(vec![], true),
    ])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me"))
        .respond_with(ResponseTemplate::new(401))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, logged_in).await;
    let v = until_view(&mut rx, |v| !logged_in(v)).await;
    assert_eq!(
        v.session,
        SessionState::LoggedOut {
            notice: Some(EXPIRED.into())
        }
    );
    assert_eq!(h.store.load(), None);
    assert!(v.last_server.is_some());
}

#[tokio::test]
async fn first_hello_catches_up_posts_since_initial_load() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let gap = post("p_gap", "u_bob", 150, "between load and connect");
    mount_since(
        &h.server,
        "c_off",
        100,
        &[post("p1", "u_alice", 100, "hello"), gap],
    )
    .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let (out, seen) = until(
        &mut rx,
        |o| matches!(o, Output::View(v) if post_ids(v) == ["p1", "p_gap"]),
    )
    .await;
    let Output::View(v) = out else { unreachable!() };
    assert_eq!(v.connection, ConnState::Connected);
    assert!(
        !seen
            .iter()
            .any(|o| matches!(o, Output::View(v) if reconnecting(v)))
    );
}

#[tokio::test]
async fn select_team_loads_its_sidebar_and_refreshes_team_unreads() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let zed = |p: &str| format!("/api/v4/users/me/teams/t_zed/channels{p}");
    Mock::given(method("GET"))
        .and(path(zed("")))
        .respond_with(ok_json(vec![Channel {
            team_id: "t_zed".into(),
            ..channel("z_gen", "General", ChannelType::Open)
        }]))
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path(zed("/members")))
        .respond_with(ok_json(vec![member("z_gen")]))
        .expect(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/u_me/teams/t_zed/channels/categories"))
        .respond_with(ok_json(SidebarCategories::default()))
        .expect(1)
        .mount(&h.server)
        .await;
    mount_empty_page(&h.server, "z_gen").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    let unread_path = "/api/v4/users/me/teams/unread";
    // The initial load and the first `Hello` read them; nothing else since.
    wait_requests(&h.server, 2, |r| r.url.path() == unread_path).await;
    let before = h
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == unread_path)
        .count();
    tx.send(Intent::SelectTeam("t_zed".into())).unwrap();
    let v = until_view(&mut rx, |v| v.open_channel.as_deref() == Some("z_gen")).await;
    assert_eq!(v.current_team.as_deref(), Some("t_zed"));
    assert_eq!(titles(&v), ["Channels", "Direct Messages"]);
    wait_requests(&h.server, before + 1, |r| r.url.path() == unread_path).await;
}

/// Answers `GET users/me/teams/t_acme/channels[/members]` with these, above
/// the workspace defaults.
async fn mount_team_state(
    server: &MockServer,
    channels: Vec<Channel>,
    members: Vec<ChannelMember>,
) {
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(channels))
        .with_priority(5)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels/members"))
        .respond_with(ok_json(members))
        .with_priority(5)
        .mount(server)
        .await;
}

const MEMBERS_PATH: &str = "/api/v4/users/me/teams/t_acme/channels/members";

#[tokio::test]
async fn first_hello_refreshes_unreads_not_categories() {
    let (send_hello, wait_hello) = gate();
    let h = Harness::new(vec![WsScript::Accept(vec![
        wait_hello,
        Step::Text(hello()),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    // Loaded, but the socket has not said `Hello` yet.
    let v = until_view(&mut rx, |v| logged_in(v) && !v.posts.is_empty()).await;
    assert_ne!(v.connection, ConnState::Connected);
    let town = find_item(&v, "c_town").unwrap();
    assert!(!town.unread && town.mentions == 0, "{town:?}");
    assert!(!find_item(&v, "c_aaa").unwrap().unread);
    let zed = v.teams.iter().find(|t| t.id == "t_zed").unwrap();
    assert!(!zed.unread && zed.mentions == 0, "{zed:?}");

    // Between the load and the `Hello`: a mention in Town Square, a plain
    // post in the unopened Aaa secret, and a mention in team Zed.
    let mut chans = workspace_channels();
    for c in chans.iter_mut().filter(|c| c.id != "c_off") {
        c.total_msg_count = 1;
        c.total_msg_count_root = 1;
        c.last_post_at = 400;
    }
    let mut town = member("c_town");
    town.mention_count = 1;
    town.mention_count_root = 1;
    mount_team_state(
        &h.server,
        chans,
        vec![town, member("c_aaa"), member("c_off")],
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/unread"))
        .respond_with(ok_json(json!([{
            "team_id": "t_zed",
            "msg_count": 2,
            "mention_count": 1,
            "msg_count_root": 2,
            "mention_count_root": 1,
        }])))
        .with_priority(5)
        .mount(&h.server)
        .await;
    send_hello.send(()).unwrap();
    let v = until_view(&mut rx, |v| {
        v.connection == ConnState::Connected
            && find_item(v, "c_town").is_some_and(|c| c.mentions == 1)
            && find_item(v, "c_aaa").is_some_and(|c| c.unread)
            && v.teams.iter().any(|t| t.id == "t_zed" && t.mentions == 1)
    })
    .await;
    assert!(find_item(&v, "c_town").unwrap().unread);
    assert!(v.teams.iter().find(|t| t.id == "t_zed").unwrap().unread);
    assert_eq!(
        v.teams.iter().find(|t| t.id == "t_acme").unwrap().mentions,
        1
    );
    // The catch-up of posts since the load runs after the counts.
    wait_requests(&h.server, 1, |r| {
        r.url.query_pairs().any(|(k, _)| k == "since")
    })
    .await;
    let reqs = h.server.received_requests().await.unwrap();
    let count = |path: &str| reqs.iter().filter(|r| r.url.path() == path).count();
    // Load and `Hello` each read the counts; categories only the load.
    assert_eq!(count("/api/v4/users/me/teams/t_acme/channels"), 2);
    assert_eq!(count(MEMBERS_PATH), 2);
    assert_eq!(count("/api/v4/users/me/teams/unread"), 2);
    assert_eq!(count(CATEGORIES_PATH), 1);
}

#[tokio::test]
async fn reconnect_resyncs_unreads_of_unopened_channels() {
    let (close_first, wait_close) = gate();
    let h = Harness::new(vec![
        WsScript::Accept(vec![Step::Text(hello()), wait_close, Step::Close]),
        WsScript::frames(vec![hello()], false),
    ])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, loaded).await;
    assert!(!find_item(&v, "c_town").unwrap().unread);
    // The initial load and the first `Hello` read the members.
    wait_requests(&h.server, 2, |r| r.url.path() == MEMBERS_PATH).await;
    wait_requests(&h.server, 1, view_of("c_off")).await;

    // While the socket is down, messages land in Town Square (one mentions
    // me) and in the open Off-Topic.
    let mut chans = workspace_channels();
    for c in &mut chans {
        c.total_msg_count = 3;
        c.total_msg_count_root = 3;
        c.last_post_at = 400;
    }
    let mut town = member("c_town");
    town.msg_count = 1;
    town.msg_count_root = 1;
    town.mention_count = 1;
    town.mention_count_root = 1;
    let read = |id: &str| ChannelMember {
        msg_count: 3,
        msg_count_root: 3,
        ..member(id)
    };
    mount_team_state(&h.server, chans, vec![town, read("c_aaa"), member("c_off")]).await;
    close_first.send(()).unwrap();

    let v = until_view(&mut rx, |v| {
        v.connection == ConnState::Connected && find_item(v, "c_town").is_some_and(|c| c.unread)
    })
    .await;
    let town = find_item(&v, "c_town").unwrap();
    assert_eq!(town.mentions, 1, "{town:?}");
    assert!(v.teams.iter().find(|t| t.id == "t_acme").unwrap().mentions == 1);
    assert!(!find_item(&v, "c_aaa").unwrap().unread);
    // The open channel, focused, is marked read on the server too.
    let v = until_view(&mut rx, |v| {
        find_item(v, "c_off").is_some_and(|c| !c.unread)
    })
    .await;
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
    wait_requests(&h.server, 2, view_of("c_off")).await;
    wait_requests(&h.server, 2, |r| r.url.path() == CATEGORIES_PATH).await;
}

#[tokio::test]
async fn hello_runs_even_if_catch_up_fails() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    // The initial load reads the members; every resync after that fails.
    Mock::given(method("GET"))
        .and(path(MEMBERS_PATH))
        .respond_with(ResponseTemplate::new(500))
        .with_priority(5)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path(MEMBERS_PATH))
        .respond_with(ok_json(vec![
            member("c_town"),
            member("c_aaa"),
            member("c_off"),
        ]))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("since", "100"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| {
        logged_in(v) && v.connection == ConnState::Connected
    })
    .await;
    // The initial load's refresh, then the one `Hello` asks for.
    wait_requests(&h.server, 2, |r| {
        r.url.path() == "/api/v4/users/me/teams/unread"
    })
    .await;
}

#[tokio::test]
async fn failing_presence_does_not_block_sign_in() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let mut channels = workspace_channels();
    channels.push(dm("d_bob", "u_bob"));
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(channels))
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path(STATUS_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, loaded).await;
    assert_eq!(titles(&v), ["Channels", "Direct Messages"]);
    assert!(find_item(&v, "d_bob").is_some());
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
}

#[tokio::test]
async fn failing_client_config_is_retried_on_hello_and_401_still_expires() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| v.connection == ConnState::Connected).await;
    // The retry on `Hello` gets a 401: the session expires.
    let v = until_view(&mut rx, |v| !logged_in(v)).await;
    assert_eq!(
        v.session,
        SessionState::LoggedOut {
            notice: Some(EXPIRED.into())
        }
    );
}

#[tokio::test]
async fn failed_page_fetch_still_marks_channel_viewed() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_aaa/posts"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::OpenChannel("c_aaa".into())).unwrap();
    until_view(&mut rx, |v| v.error.is_some()).await;
    wait_requests(&h.server, 1, view_of("c_aaa")).await;
}

#[tokio::test]
async fn failed_throttled_mark_viewed_is_retried() {
    let live = Post {
        channel_id: "c_off".into(),
        ..post("p2", "u_bob", 200, "new")
    };
    let h = Harness::new(vec![WsScript::frames(vec![hello(), posted(&live)], false)]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    // Opening Off-Topic succeeds, the throttled flush fails, its retry works.
    for (priority, status) in [(1, 200), (2, 500)] {
        Mock::given(method("POST"))
            .and(path(VIEW_PATH))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({"status": "OK"})))
            .with_priority(priority)
            .up_to_n_times(1)
            .mount(&h.server)
            .await;
    }
    let mut config = h.config();
    config.mark_viewed_interval = Duration::from_millis(150);
    let (tx, mut rx) = h.start_with(config);
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| post_ids(v) == ["p1", "p2"]).await;
    wait_requests(&h.server, 3, view_of("c_off")).await;
}

#[tokio::test]
async fn background_channel_switch_while_unfocused_is_not_marked_read() {
    let (remove_gate, wait_remove) = gate();
    let h = Harness::new(vec![WsScript::Accept(vec![
        Step::Text(hello()),
        wait_remove,
        Step::Text(frame(
            "user_removed",
            json!({"channel_id": "c_off", "remover_id": "u_admin"}),
            json!({"user_id": "u_me"}),
        )),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_empty_page(&h.server, "c_town").await;
    let mut chans = workspace_channels();
    chans[0].total_msg_count = 2; // Town Square has unread messages.
    mount_team_state(
        &h.server,
        chans,
        vec![member("c_town"), member("c_aaa"), member("c_off")],
    )
    .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| loaded(v) && v.error.is_none()).await;
    tx.send(Intent::WindowFocused(false)).unwrap();
    // A failing send: its reply shows the focus change was handled.
    let sync = || Intent::Send {
        channel_id: "c_off".into(),
        text: "sync".into(),
    };
    tx.send(sync()).unwrap();
    until(&mut rx, |o| matches!(o, Output::SendFailed { .. })).await;
    remove_gate.send(()).unwrap();
    let v = until_view(&mut rx, |v| v.open_channel.as_deref() == Some("c_town")).await;
    assert!(find_item(&v, "c_town").unwrap().unread);
    // Its reply shows the switch has finished.
    tx.send(sync()).unwrap();
    until(&mut rx, |o| matches!(o, Output::SendFailed { .. })).await;
    let views = h.server.received_requests().await.unwrap();
    assert!(!views.iter().any(view_of("c_town")));

    // Focus comes back: now it is read.
    tx.send(Intent::WindowFocused(true)).unwrap();
    until_view(&mut rx, |v| {
        find_item(v, "c_town").is_some_and(|c| !c.unread)
    })
    .await;
    wait_requests(&h.server, 1, view_of("c_town")).await;
}

#[tokio::test]
async fn toggle_category_saves_onto_a_fresh_copy() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    // The initial load has read the categories.
    wait_requests(&h.server, 1, |r| r.url.path() == CATEGORIES_PATH).await;
    // Meanwhile another client moved Aaa secret to the top.
    let mut fresh = workspace_categories(&[]);
    fresh.categories[0].channel_ids = vec!["c_aaa".into(), "c_off".into(), "c_town".into()];
    Mock::given(method("GET"))
        .and(path(CATEGORIES_PATH))
        .respond_with(ok_json(&fresh))
        .mount(&h.server)
        .await;
    let mut saved = fresh.categories[0].clone();
    saved.collapsed = true;
    Mock::given(method("PUT"))
        .and(path(format!("{CATEGORIES_PATH}/cat_chans")))
        .and(body_json(&saved))
        .respond_with(ok_json(&saved))
        .expect(1)
        .mount(&h.server)
        .await;
    tx.send(Intent::ToggleCategory("cat_chans".into())).unwrap();
    until_view(&mut rx, |v| section(v, "cat_chans").unwrap().collapsed).await;
    wait_requests(&h.server, 1, |r| r.method.as_str() == "PUT").await;
    tx.send(Intent::ToggleCategory("cat_chans".into())).unwrap();
    // The second PUT (collapsed: false) has no mock: it fails and reverts.
    let v = until_view(&mut rx, |v| v.error.is_some()).await;
    assert!(section(&v, "cat_chans").unwrap().collapsed);
}

/// A solid `width` x `height` PNG.
fn png(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba([1, 2, 3, 255]));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn png_response(width: u32, height: u32) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(png(width, height), "image/png")
}

fn file_key(id: &str) -> MediaKey {
    MediaKey::FilePreview(id.into())
}

fn media_of<'a>(v: &'a ViewModel, key: &MediaKey) -> Option<&'a MediaState> {
    v.media.get(key)
}

/// The dimensions of `key` once it is `Ready`.
fn ready_size(v: &ViewModel, key: &MediaKey) -> Option<(u32, u32)> {
    match media_of(v, key) {
        Some(MediaState::Ready(img)) => Some((img.width, img.height)),
        _ => None,
    }
}

#[tokio::test]
async fn load_media_fetches_file_preview_and_reports_ready() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/files/f1/preview"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(png_response(1600, 1200))
        .expect(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/emoji/e1/image"))
        .respond_with(png_response(128, 128))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, loaded).await;
    assert_eq!(v.me_username, "me");
    let emoji = MediaKey::Emoji("e1".into());
    tx.send(Intent::LoadMedia(vec![file_key("f1"), emoji.clone()]))
        .unwrap();
    let v = until_view(&mut rx, |v| {
        media_of(v, &file_key("f1")) == Some(&MediaState::Loading)
    })
    .await;
    assert!(media_of(&v, &emoji).is_some());
    let v = until_view(&mut rx, |v| {
        ready_size(v, &file_key("f1")).is_some() && ready_size(v, &emoji).is_some()
    })
    .await;
    // Pictures fit 800x600, custom emoji 64x64.
    assert_eq!(ready_size(&v, &file_key("f1")), Some((800, 600)));
    assert_eq!(ready_size(&v, &emoji), Some((64, 64)));
}

#[tokio::test]
async fn load_media_failure_marks_failed() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/files/f404/preview"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&h.server)
        .await;
    // HTML served as an image.
    Mock::given(method("GET"))
        .and(path("/api/v4/files/fhtml/preview"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("<html></html>", "image/png"))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    let keys = [file_key("f404"), file_key("fhtml")];
    tx.send(Intent::LoadMedia(keys.to_vec())).unwrap();
    let v = until_view(&mut rx, |v| {
        keys.iter()
            .all(|k| media_of(v, k) == Some(&MediaState::Failed))
    })
    .await;
    // A failure is a view state, not an error banner.
    assert_eq!(v.error, None);
}

#[tokio::test]
async fn duplicate_load_media_fetches_once() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    for id in ["f1", "f2"] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/files/{id}/preview")))
            .respond_with(png_response(4, 4))
            .mount(&h.server)
            .await;
    }
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::LoadMedia(vec![file_key("f1"), file_key("f1")]))
        .unwrap();
    tx.send(Intent::LoadMedia(vec![file_key("f1")])).unwrap();
    until_view(&mut rx, |v| ready_size(v, &file_key("f1")).is_some()).await;
    // Ready already: asking again fetches nothing. `f2` marks the point
    // where the engine has handled this intent.
    tx.send(Intent::LoadMedia(vec![file_key("f1"), file_key("f2")]))
        .unwrap();
    until_view(&mut rx, |v| ready_size(v, &file_key("f2")).is_some()).await;
    let fetched = h
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/api/v4/files/f1/preview")
        .count();
    assert_eq!(fetched, 1);
}

/// One connection to `gated_image_server`.
struct Gated {
    /// Fires when the request has been read.
    arrived: oneshot::Receiver<()>,
    /// Fire to send the response.
    release: oneshot::Sender<()>,
    /// Fires once the client has read the response and hung up.
    consumed: oneshot::Receiver<()>,
}

/// An HTTP server on 127.0.0.1 answering its i-th connection with
/// `bodies[i]` (a PNG), each only once released, so a test orders responses
/// explicitly. Returns its base URL.
fn gated_image_server(bodies: Vec<Vec<u8>>) -> (String, Vec<Gated>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut gates = Vec::new();
    let mut ends = Vec::new();
    for body in bodies {
        let (arrived_tx, arrived) = oneshot::channel();
        let (release, release_rx) = oneshot::channel::<()>();
        let (consumed_tx, consumed) = oneshot::channel();
        gates.push(Gated {
            arrived,
            release,
            consumed,
        });
        ends.push((body, arrived_tx, release_rx, consumed_tx));
    }
    std::thread::spawn(move || {
        for (body, arrived, release, consumed) in ends {
            let Ok((mut tcp, _)) = listener.accept() else {
                return;
            };
            // Each connection waits on its own thread, so the next is
            // accepted meanwhile.
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = tcp.read(&mut buf).unwrap();
                    assert!(n > 0, "request cut short");
                    request.extend_from_slice(&buf[..n]);
                }
                let _ = arrived.send(());
                if release.blocking_recv().is_err() {
                    return;
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                tcp.write_all(head.as_bytes()).unwrap();
                tcp.write_all(&body).unwrap();
                let _ = tcp.shutdown(std::net::Shutdown::Write);
                while tcp.read(&mut buf).is_ok_and(|n| n > 0) {}
                let _ = consumed.send(());
            });
        }
    });
    (base, gates)
}

#[tokio::test]
async fn logout_drops_late_media_results() {
    // One quiet socket per session.
    let quiet = || WsScript::frames(vec![hello()], false);
    let h = Harness::new(vec![quiet(), quiet()]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/logout"))
        .respond_with(ok_json(json!({"status": "OK"})))
        .mount(&h.server)
        .await;
    // The first session's fetch answers 1600x1200 (800x600 once decoded),
    // the second session's 64x48.
    let (base, gates) = gated_image_server(vec![png(1600, 1200), png(64, 48)]);
    let [old, new]: [Gated; 2] = gates.try_into().ok().unwrap();
    let key = MediaKey::External(format!("{base}/pic.png"));
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::LoadMedia(vec![key.clone()])).unwrap();
    old.arrived.await.unwrap();
    tx.send(Intent::Logout).unwrap();
    let v = until_view(&mut rx, |v| !logged_in(v)).await;
    assert!(v.media.is_empty());
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::LoadMedia(vec![key.clone()])).unwrap();
    new.arrived.await.unwrap();
    // The old session's result arrives while this one is loading...
    old.release.send(()).unwrap();
    old.consumed.await.unwrap();
    // ...and only then this session's.
    new.release.send(()).unwrap();
    let (out, seen) = until(
        &mut rx,
        |o| matches!(o, Output::View(v) if ready_size(v, &key).is_some()),
    )
    .await;
    let Output::View(v) = out else { unreachable!() };
    assert_eq!(ready_size(&v, &key), Some((64, 48)));
    for out in seen {
        if let Output::View(v) = out {
            assert!(ready_size(&v, &key).is_none(), "old result taken");
        }
    }
}

#[tokio::test]
async fn external_media_through_engine() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/ext/pic.png"))
        .respond_with(png_response(1600, 1200))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    let key = MediaKey::External(format!("{}/ext/pic.png", h.server.uri()));
    tx.send(Intent::LoadMedia(vec![key.clone()])).unwrap();
    let v = until_view(&mut rx, |v| ready_size(v, &key).is_some()).await;
    assert_eq!(ready_size(&v, &key), Some((800, 600)));
    // External fetches never carry the session token.
    let reqs = h.server.received_requests().await.unwrap();
    let fetch = reqs
        .iter()
        .find(|r| r.url.path() == "/ext/pic.png")
        .unwrap();
    assert!(!fetch.headers.contains_key("authorization"));
}

#[tokio::test]
async fn logout_frees_fetch_slots_for_next_session() {
    let quiet = || WsScript::frames(vec![hello()], false);
    let h = Harness::new(vec![quiet(), quiet()]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/logout"))
        .respond_with(ok_json(json!({"status": "OK"})))
        .mount(&h.server)
        .await;
    // Four downloads that outlast the test's timeout fill every fetch slot.
    let slow: Vec<MediaKey> = (0..4).map(|i| file_key(&format!("slow{i}"))).collect();
    Mock::given(method("GET"))
        .and(|r: &Request| r.url.path().starts_with("/api/v4/files/slow"))
        .respond_with(png_response(4, 4).set_delay(Duration::from_secs(30)))
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/files/fast/preview"))
        .respond_with(png_response(4, 4))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::LoadMedia(slow)).unwrap();
    wait_requests(&h.server, 4, |r| {
        r.url.path().starts_with("/api/v4/files/slow")
    })
    .await;
    tx.send(Intent::Logout).unwrap();
    until_view(&mut rx, |v| !logged_in(v)).await;
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    // The old session's stuck downloads do not hold up this one.
    tx.send(Intent::LoadMedia(vec![file_key("fast")])).unwrap();
    until_view(&mut rx, |v| ready_size(v, &file_key("fast")).is_some()).await;
}

#[tokio::test]
async fn hello_clears_failed_media() {
    let (close_first, wait_close) = gate();
    let (hello_second, wait_hello) = gate();
    let h = Harness::new(vec![
        WsScript::Accept(vec![Step::Text(hello()), wait_close, Step::Close]),
        WsScript::Accept(vec![wait_hello, Step::Text(hello())]),
    ])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/files/f404/preview"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::LoadMedia(vec![file_key("f404")])).unwrap();
    until_view(&mut rx, |v| {
        media_of(v, &file_key("f404")) == Some(&MediaState::Failed)
    })
    .await;
    close_first.send(()).unwrap();
    let v = until_view(&mut rx, reconnecting).await;
    // Still failed while offline.
    assert_eq!(media_of(&v, &file_key("f404")), Some(&MediaState::Failed));
    hello_second.send(()).unwrap();
    // Back online: forgotten, so the next showing asks for it again.
    until_view(&mut rx, |v| {
        v.connection == ConnState::Connected && media_of(v, &file_key("f404")).is_none()
    })
    .await;
}

/// Moves the paused clock on by 30 s and lets the engine catch up.
async fn advance_30s() {
    tokio::time::advance(Duration::from_secs(30)).await;
    // Deterministic on the current-thread runtime: each yield runs the
    // engine task until it waits again.
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn engine_sweeps_on_interval() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("GET"))
        .and(path("/api/v4/files/f1/preview"))
        .respond_with(png_response(8, 8))
        .expect(1)
        .mount(&h.server)
        .await;
    let mut config = h.config();
    // Nothing reaches the network while the clock is paused: with pending
    // I/O a paused clock jumps ahead on its own.
    let day = Duration::from_secs(86_400);
    config.presence_interval = day;
    config.ws.ping_interval = day;
    config.ws.idle_timeout = day;
    let (tx, mut rx) = h.start_with(config);
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    let key = file_key("f1");
    tx.send(Intent::LoadMedia(vec![key.clone()])).unwrap();
    until_view(&mut rx, |v| ready_size(v, &key).is_some()).await;
    tokio::time::pause();
    // On screen: the app re-sends it every 30 s, so 20 minutes on it is
    // still there (`stale_after` is 15 min with this little ingest).
    for _ in 0..40 {
        advance_30s().await;
        tx.send(Intent::LoadMedia(vec![key.clone()])).unwrap();
    }
    advance_30s().await;
    while let Ok(out) = rx.try_recv() {
        if let Output::View(v) = out {
            assert!(ready_size(&v, &key).is_some(), "evicted while in use");
        }
    }
    // Off screen: a sweep evicts it once it has been unused for 15 min.
    for _ in 0..32 {
        advance_30s().await;
    }
    until_view(&mut rx, |v| logged_in(v) && media_of(v, &key).is_none()).await;
}

#[tokio::test]
async fn open_channel_by_name_opens_member_channel() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_empty_page(&h.server, "c_town").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, loaded).await;
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
    tx.send(Intent::OpenChannelByName("town square".into()))
        .unwrap();
    until_view(&mut rx, |v| v.open_channel.as_deref() == Some("c_town")).await;
    // Through the same path as `OpenChannel`: marked viewed on the server.
    wait_requests(&h.server, 1, view_of("c_town")).await;
}

#[tokio::test]
async fn open_channel_by_name_unknown_is_noop() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_empty_page(&h.server, "c_town").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    // Matched by name, not by id or display name.
    for name in ["nope", "c_aaa", "Town Square"] {
        tx.send(Intent::OpenChannelByName(name.into())).unwrap();
    }
    // A marker: everything before it has been handled.
    tx.send(Intent::OpenChannel("c_town".into())).unwrap();
    let (_, seen) = until(
        &mut rx,
        |o| matches!(o, Output::View(v) if v.open_channel.as_deref() == Some("c_town")),
    )
    .await;
    for out in seen {
        if let Output::View(v) = out {
            assert_eq!(v.open_channel.as_deref(), Some("c_off"));
            assert_eq!(v.error, None);
        }
    }
}
