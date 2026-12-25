//! Engine tests for interactions: reactions, editing, deleting, typing and
//! the custom emoji list.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use mm_api::{CustomEmoji, Post, PostMetadata, Reaction};
use mm_core::{Intent, Output, ViewModel};
use serde_json::json;
use support::harness::*;
use support::{Step, WsScript};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const REACTIONS_PATH: &str = "/api/v4/reactions";
const PREFS_PATH: &str = "/api/v4/users/u_me/preferences";
const TYPING_PATH: &str = "/api/v4/users/u_me/typing";
const EMOJI_PATH: &str = "/api/v4/emoji";

/// Signs in and waits for the first channel; returns its view too.
async fn sign_in_view(
    h: &Harness,
) -> (
    UnboundedSender<Intent>,
    UnboundedReceiver<Output>,
    Arc<ViewModel>,
) {
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, loaded).await;
    (tx, rx, v)
}

async fn sign_in(h: &Harness) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
    let (tx, rx, _) = sign_in_view(h).await;
    (tx, rx)
}

/// Waits until the engine has handled everything sent before: a send to a
/// channel the server doesn't know fails. Returns the last view seen, if any.
async fn settle(
    tx: &UnboundedSender<Intent>,
    rx: &mut UnboundedReceiver<Output>,
) -> Option<Arc<ViewModel>> {
    tx.send(Intent::Send {
        channel_id: "c_sync".into(),
        text: "sync".into(),
        root_id: None,
    })
    .unwrap();
    let (_, seen) = until(rx, |o| matches!(o, Output::SendFailed { .. })).await;
    seen.into_iter().rev().find_map(|o| match o {
        Output::View(v) => Some(v),
        _ => None,
    })
}

async fn count(server: &MockServer, pred: impl Fn(&Request) -> bool) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| pred(r))
        .count()
}

fn gate() -> (oneshot::Sender<()>, Step) {
    let (tx, rx) = oneshot::channel();
    (tx, Step::Wait(rx))
}

fn reaction(user: &str, post: &str, name: &str, at: i64) -> Reaction {
    Reaction {
        user_id: user.into(),
        post_id: post.into(),
        emoji_name: name.into(),
        channel_id: "c_off".into(),
        create_at: at,
    }
}

fn reaction_frame(event: &str, r: &Reaction) -> String {
    frame(
        event,
        json!({ "reaction": serde_json::to_string(r).unwrap() }),
        json!({ "channel_id": "c_off" }),
    )
}

fn typing_frame(user: &str, parent: &str) -> String {
    frame(
        "typing",
        json!({ "user_id": user, "parent_id": parent }),
        json!({ "channel_id": "c_off", "omit_users": { "u_me": true } }),
    )
}

/// The count of `name` on `post` in the channel list; 0 without a chip.
fn chip_count(v: &ViewModel, post: &str, name: &str) -> usize {
    v.posts
        .iter()
        .find(|p| p.id == post)
        .and_then(|p| p.reactions.iter().find(|c| c.name == name))
        .map_or(0, |c| c.count)
}

fn body_text(v: &ViewModel, post: &str) -> String {
    let p = v.posts.iter().find(|p| p.id == post).unwrap();
    let mm_core::markdown::Block::Paragraph(inlines) = &p.body.blocks[0] else {
        panic!("expected a paragraph");
    };
    inlines.iter().map(|i| i.text.as_str()).collect()
}

/// Serves page 0 of Off-Topic as `posts`.
async fn mount_page(server: &MockServer, posts: &[Post]) {
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/c_off/posts"))
        .and(query_param("page", "0"))
        .respond_with(ok_json(post_list(posts)))
        .with_priority(1)
        .mount(server)
        .await;
}

async fn mount_config(server: &MockServer, extra: serde_json::Value) {
    let mut config = json!({ "CollapsedThreads": "disabled" });
    config
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ok_json(config))
        .with_priority(1)
        .mount(server)
        .await;
}

async fn mount_prefs_put(server: &MockServer) {
    Mock::given(method("PUT"))
        .and(path(PREFS_PATH))
        .respond_with(ok_json(json!({ "status": "OK" })))
        .mount(server)
        .await;
}

fn is_reaction_post(r: &Request) -> bool {
    r.method.as_str() == "POST" && r.url.path() == REACTIONS_PATH
}

fn is_typing(r: &Request) -> bool {
    r.method.as_str() == "POST" && r.url.path() == TYPING_PATH
}

#[tokio::test]
async fn add_reaction_shows_before_reply_and_once_after_echo() {
    let echo = reaction("u_me", "p1", "+1", 500);
    let (before_reply, wait1) = gate();
    let (after_reply, wait2) = gate();
    let h = Harness::new(vec![WsScript::Accept(vec![
        Step::Text(hello()),
        wait1,
        // The server echoes my reaction while the REST reply is on its way.
        Step::Text(reaction_frame("reaction_added", &echo)),
        Step::Text(typing_frame("u_bob", "")),
        wait2,
        // And again, after the reply: still one.
        Step::Text(reaction_frame("reaction_added", &echo)),
        Step::Text(typing_frame("u_alice", "")),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_prefs_put(&h.server).await;
    Mock::given(method("POST"))
        .and(path(REACTIONS_PATH))
        .respond_with(ok_json(&echo).set_delay(Duration::from_millis(300)))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    let started = Instant::now();
    tx.send(Intent::AddReaction {
        post_id: "p1".into(),
        emoji: "+1".into(),
    })
    .unwrap();
    let v = until_view(&mut rx, |v| chip_count(v, "p1", "+1") == 1).await;
    assert!(started.elapsed() < Duration::from_millis(300));
    assert!(v.posts[0].reactions[0].mine);
    before_reply.send(()).unwrap();
    let v = until_view(&mut rx, |v| v.typing.is_some()).await;
    assert_eq!(chip_count(&v, "p1", "+1"), 1);
    after_reply.send(()).unwrap();
    let v = until_view(&mut rx, |v| {
        v.typing.as_deref() == Some("bob and alice are typing…")
    })
    .await;
    assert_eq!(chip_count(&v, "p1", "+1"), 1);
    assert_eq!(count(&h.server, is_reaction_post).await, 1);
}

#[tokio::test]
async fn remove_reaction_echo_never_negative() {
    let mine = reaction("u_me", "p1", "+1", 500);
    let (open, wait) = gate();
    let h = Harness::new(vec![WsScript::Accept(vec![
        Step::Text(hello()),
        wait,
        Step::Text(reaction_frame("reaction_removed", &mine)),
        Step::Text(reaction_frame("reaction_removed", &mine)),
        Step::Text(typing_frame("u_bob", "")),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let mut p1 = post("p1", "u_alice", 100, "hello");
    p1.metadata = PostMetadata {
        reactions: vec![mine.clone(), reaction("u_bob", "p1", "smile", 600)],
        ..Default::default()
    };
    mount_page(&h.server, &[p1]).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v4/users/u_me/posts/p1/reactions/%2B1"))
        .respond_with(ok_json(json!({ "status": "OK" })))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx, v) = sign_in_view(&h).await;
    assert_eq!(chip_count(&v, "p1", "+1"), 1);
    assert_eq!(v.posts[0].reactions.len(), 2);

    tx.send(Intent::RemoveReaction {
        post_id: "p1".into(),
        emoji: "+1".into(),
    })
    .unwrap();
    // A second click before anything else lands changes nothing.
    tx.send(Intent::RemoveReaction {
        post_id: "p1".into(),
        emoji: "+1".into(),
    })
    .unwrap();
    let v = until_view(&mut rx, |v| chip_count(v, "p1", "+1") == 0).await;
    assert_eq!(v.posts[0].reactions.len(), 1);
    open.send(()).unwrap();
    let v = until_view(&mut rx, |v| v.typing.is_some()).await;
    let chips: Vec<_> = v.posts[0].reactions.iter().map(|c| &c.name).collect();
    assert_eq!(chips, ["smile"]);
    assert_eq!(chip_count(&v, "p1", "smile"), 1);
}

#[tokio::test]
async fn add_reaction_failure_reverts_and_banners() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_prefs_put(&h.server).await;
    Mock::given(method("POST"))
        .and(path(REACTIONS_PATH))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::AddReaction {
        post_id: "p1".into(),
        emoji: "smile".into(),
    })
    .unwrap();
    until_view(&mut rx, |v| chip_count(v, "p1", "smile") == 1).await;
    let v = until_view(&mut rx, |v| v.error.is_some()).await;
    assert_eq!(v.error.as_deref(), Some("Couldn't add the reaction"));
    assert_eq!(chip_count(&v, "p1", "smile"), 0);
    assert!(v.posts[0].reactions.is_empty());
    // A failed add is not a recent emoji.
    assert_eq!(
        count(&h.server, |r| r.method.as_str() == "PUT"
            && r.url.path() == PREFS_PATH)
        .await,
        0
    );
}

#[tokio::test]
async fn add_reaction_saves_recent_pref() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_prefs_put(&h.server).await;
    Mock::given(method("POST"))
        .and(path(REACTIONS_PATH))
        .respond_with(ok_json(reaction("u_me", "p1", "tada", 500)))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::AddReaction {
        post_id: "p1".into(),
        emoji: "tada".into(),
    })
    .unwrap();
    let put = |r: &Request| r.method.as_str() == "PUT" && r.url.path() == PREFS_PATH;
    wait_requests(&h.server, 1, put).await;
    let requests = h.server.received_requests().await.unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(&requests.iter().find(|r| put(r)).unwrap().body).unwrap();
    assert_eq!(body[0]["category"], "recent_emojis");
    assert_eq!(body[0]["name"], "u_me");
    assert_eq!(body[0]["user_id"], "u_me");
    let value: serde_json::Value =
        serde_json::from_str(body[0]["value"].as_str().unwrap()).unwrap();
    assert_eq!(value[0]["name"], "tada");
    assert_eq!(value[0]["usageCount"], 1);
    let v = until_view(&mut rx, |v| {
        v.quick_reactions.first().map(String::as_str) == Some("tada")
    })
    .await;
    assert_eq!(chip_count(&v, "p1", "tada"), 1);
}

#[tokio::test]
async fn edit_ok_updates_body_and_marks_edited() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_page(&h.server, &[post("p1", "u_me", 100, "old")]).await;
    let edited = Post {
        edit_at: 900,
        update_at: 900,
        ..post("p1", "u_me", 100, "new")
    };
    Mock::given(method("PUT"))
        .and(path("/api/v4/posts/p1/patch"))
        .and(wiremock::matchers::body_json(json!({ "message": "new" })))
        .respond_with(ok_json(&edited))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::EditPost {
        post_id: "p1".into(),
        text: "new".into(),
    })
    .unwrap();
    let (out, seen) = until(&mut rx, |o| matches!(o, Output::EditOk { .. })).await;
    let Output::EditOk { post_id } = out else {
        unreachable!()
    };
    assert_eq!(post_id, "p1");
    // The view went out before the reply to the UI.
    let v = seen
        .iter()
        .rev()
        .find_map(|o| match o {
            Output::View(v) => Some(v.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(body_text(&v, "p1"), "new");
    assert!(v.posts[0].edited);
}

#[tokio::test]
async fn edit_403_returns_failed_with_text() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_page(&h.server, &[post("p1", "u_me", 100, "old")]).await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/posts/p1/patch"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "id": "api.post.update_post.permissions_time_limit.app_error",
            "message": "Editing is no longer allowed."
        })))
        .mount(&h.server)
        .await;
    let (tx, mut rx, signed_in) = sign_in_view(&h).await;

    tx.send(Intent::EditPost {
        post_id: "p1".into(),
        text: "new".into(),
    })
    .unwrap();
    let (out, _) = until(&mut rx, |o| matches!(o, Output::EditFailed { .. })).await;
    let Output::EditFailed {
        post_id,
        text,
        error,
    } = out
    else {
        unreachable!()
    };
    assert_eq!((post_id.as_str(), text.as_str()), ("p1", "new"));
    assert_eq!(error, "Editing is no longer allowed.");
    // Nothing changed, so no new view need have gone out.
    let v = settle(&tx, &mut rx).await.unwrap_or(signed_in);
    let v = v.as_ref();
    assert_eq!(body_text(v, "p1"), "old");
    assert!(!v.posts[0].edited);
    assert!(logged_in(v));
}

#[tokio::test]
async fn edit_401_expires_the_session() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("PUT"))
        .and(path("/api/v4/posts/p1/patch"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::EditPost {
        post_id: "p1".into(),
        text: "new".into(),
    })
    .unwrap();
    let (out, seen) = until(&mut rx, |o| matches!(o, Output::EditFailed { .. })).await;
    let Output::EditFailed { error, .. } = out else {
        unreachable!()
    };
    assert_eq!(error, EXPIRED);
    // Signed out as the reply went back.
    assert!(
        seen.iter()
            .any(|o| matches!(o, Output::View(v) if !logged_in(v)))
    );
}

#[tokio::test]
async fn delete_removes_post_and_closes_open_thread() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let root = post("p1", "u_me", 100, "root");
    mount_page(
        &h.server,
        &[post("p0", "u_alice", 50, "first"), root.clone()],
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/posts/p1/thread"))
        .respond_with(ok_json(post_list(&[root])))
        .mount(&h.server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v4/posts/p1"))
        .respond_with(ok_json(json!({ "status": "OK" })))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::OpenThread("p1".into())).unwrap();
    until_view(&mut rx, |v| {
        v.thread_pane
            .as_ref()
            .is_some_and(|p| p.root.is_some() && !p.loading)
    })
    .await;

    tx.send(Intent::DeletePost("p1".into())).unwrap();
    let v = until_view(&mut rx, |v| v.thread_pane.is_none()).await;
    assert_eq!(post_ids(&v), ["p0"]);
    assert_eq!(v.error, None);
}

#[tokio::test]
async fn delete_failure_banners_and_keeps_post() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("DELETE"))
        .and(path("/api/v4/posts/p1"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::DeletePost("p1".into())).unwrap();
    let v = until_view(&mut rx, |v| v.error.is_some()).await;
    assert_eq!(v.error.as_deref(), Some("Couldn't delete the message"));
    assert_eq!(post_ids(&v), ["p1"]);
}

fn typing_intent(root: Option<&str>) -> Intent {
    Intent::Typing {
        channel_id: "c_off".into(),
        root_id: root.map(String::from),
    }
}

#[tokio::test]
async fn typing_throttled_per_channel_and_root() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path(TYPING_PATH))
        .respond_with(ok_json(json!({ "status": "OK" })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    for _ in 0..3 {
        tx.send(typing_intent(None)).unwrap();
    }
    settle(&tx, &mut rx).await;
    wait_requests(&h.server, 1, is_typing).await;
    assert_eq!(count(&h.server, is_typing).await, 1);
    tx.send(typing_intent(Some("r1"))).unwrap();
    settle(&tx, &mut rx).await;
    wait_requests(&h.server, 2, is_typing).await;
    assert_eq!(count(&h.server, is_typing).await, 2);

    let bodies: Vec<serde_json::Value> = h
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| is_typing(r))
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(bodies[0], json!({ "channel_id": "c_off", "parent_id": "" }));
    assert_eq!(
        bodies[1],
        json!({ "channel_id": "c_off", "parent_id": "r1" })
    );
}

#[tokio::test]
async fn typing_disabled_sends_nothing() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_config(&h.server, json!({ "EnableUserTypingMessages": "false" })).await;
    Mock::given(method("POST"))
        .and(path(TYPING_PATH))
        .respond_with(ok_json(json!({ "status": "OK" })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(typing_intent(None)).unwrap();
    tx.send(typing_intent(Some("r1"))).unwrap();
    settle(&tx, &mut rx).await;
    assert_eq!(count(&h.server, is_typing).await, 0);
}

#[tokio::test]
async fn typing_event_expires_via_tick() {
    let h = Harness::new(vec![WsScript::frames(
        vec![hello(), typing_frame("u_bob", "")],
        false,
    )])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_config(
        &h.server,
        json!({ "TimeBetweenUserTypingUpdatesMilliseconds": "300" }),
    )
    .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| v.typing.is_some()).await;
    assert_eq!(v.typing.as_deref(), Some("bob is typing…"));
    let shown = Instant::now();
    // No other event arrives: the tick alone clears it.
    let v = until_view(&mut rx, |v| v.typing.is_none()).await;
    assert!(shown.elapsed() < Duration::from_secs(2));
    assert!(loaded(&v));
}

#[tokio::test]
async fn custom_emoji_loaded_once() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let list = vec![
        CustomEmoji {
            id: "e1".into(),
            name: "parrot".into(),
        },
        CustomEmoji {
            id: "e2".into(),
            name: "shipit".into(),
        },
    ];
    Mock::given(method("GET"))
        .and(path(EMOJI_PATH))
        .and(query_param("page", "0"))
        .and(query_param("per_page", "200"))
        .respond_with(ok_json(&list))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::LoadCustomEmoji).unwrap();
    tx.send(Intent::LoadCustomEmoji).unwrap();
    let v = until_view(&mut rx, |v| !v.custom_emoji.is_empty()).await;
    assert_eq!(*v.custom_emoji, list);
    settle(&tx, &mut rx).await;
    let is_emoji = |r: &Request| r.method.as_str() == "GET" && r.url.path() == EMOJI_PATH;
    assert_eq!(count(&h.server, is_emoji).await, 1);
}

#[tokio::test]
async fn typing_intent_emits_no_view() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path(TYPING_PATH))
        .respond_with(ok_json(json!({ "status": "OK" })))
        .mount(&h.server)
        .await;
    let (tx, mut rx, v) = sign_in_view(&h).await;
    // Let the connection settle, then drain everything already queued.
    if v.connection != mm_core::ConnState::Connected {
        until_view(&mut rx, |v| v.connection == mm_core::ConnState::Connected).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    while rx.try_recv().is_ok() {}

    tx.send(typing_intent(None)).unwrap();
    wait_requests(&h.server, 1, is_typing).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rx.try_recv().is_err(), "typing must not emit an Output");
}

#[tokio::test]
async fn slow_typing_post_does_not_delay_send() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    Mock::given(method("POST"))
        .and(path(TYPING_PATH))
        .respond_with(ok_json(json!({ "status": "OK" })).set_delay(Duration::from_secs(2)))
        .mount(&h.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .respond_with(ok_json(post("p_new", "u_me", 900, "hi")))
        .mount(&h.server)
        .await;
    let (tx, mut rx, v) = sign_in_view(&h).await;
    if v.connection != mm_core::ConnState::Connected {
        until_view(&mut rx, |v| v.connection == mm_core::ConnState::Connected).await;
    }

    let started = Instant::now();
    tx.send(typing_intent(None)).unwrap();
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "hi".into(),
        root_id: None,
    })
    .unwrap();
    let send = |r: &Request| r.method.as_str() == "POST" && r.url.path() == "/api/v4/posts";
    wait_requests(&h.server, 1, send).await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "send waited behind the typing notice"
    );
}
