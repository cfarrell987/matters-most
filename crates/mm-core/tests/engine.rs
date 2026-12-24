mod support;

use std::sync::Arc;
use std::time::Duration;

use mm_api::{Channel, ChannelType, Post, PostList, Team, User, WsConfig};
use mm_core::{
    Backoff, ConnState, EngineConfig, Intent, MemoryStore, Output, SavedSession, SessionState,
    TokenStore, ViewModel, spawn,
};
use serde_json::json;
use support::{Step, WsScript, spawn_ws_server_seq};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use url::Url;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

/// Mounts teams (Zed, Acme), Acme's channels, page 0 of Off-Topic, users/ids.
async fn mount_workspace(server: &MockServer) {
    Mock::given(method("GET"))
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
        ]))
        .mount(server)
        .await;
    let channel = |id: &str, name: &str, kind| Channel {
        id: id.into(),
        team_id: "t_acme".into(),
        kind,
        display_name: name.into(),
        name: name.to_lowercase(),
        ..Default::default()
    };
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(vec![
            channel("c_town", "Town Square", ChannelType::Open),
            channel("c_aaa", "Aaa secret", ChannelType::Private),
            channel("c_off", "Off-Topic", ChannelType::Open),
        ]))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("page", "0"))
        .respond_with(ok_json(post_list(&[post("p1", "u_alice", 100, "hello")])))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/ids"))
        .respond_with(ok_json(vec![
            user("u_alice", "alice"),
            user("u_bob", "bob"),
        ]))
        .mount(server)
        .await;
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

    fn start(&self) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
        spawn(EngineConfig {
            token_store: Arc::new(self.store.clone()),
            page_size: 60,
            backoff: self.backoff,
            ws: self.ws,
            ws_url_override: Some(self.ws_url.clone()),
        })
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
    assert_eq!(v.posts[1].message, "live!");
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
        .up_to_n_times(1)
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
