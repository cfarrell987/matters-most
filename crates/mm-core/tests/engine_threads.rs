//! Engine tests for threads: the thread pane, replies, the Threads inbox and
//! switching the reply mode.

mod support;

use std::sync::Arc;

use mm_api::{ChannelMember, Post, UserThread, UserThreadList};
use mm_core::{Intent, ModeScope, Output, ReplyMode, SettingsStore, ViewModel};
use serde_json::json;
use support::harness::*;
use support::{Step, WsScript};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use wiremock::matchers::{body_json, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const THREADS_PATH: &str = "/api/v4/users/u_me/teams/t_acme/threads";
const PREFS_PATH: &str = "/api/v4/users/u_me/preferences";
const POSTS_PATH: &str = "/api/v4/channels/c_off/posts";

/// Serves this `CollapsedThreads` value in the client config.
async fn mount_crt(server: &MockServer, value: &str) {
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ok_json(json!({ "CollapsedThreads": value })))
        .with_priority(1)
        .mount(server)
        .await;
}

fn reply(id: &str, root: &str, user_id: &str, at: i64) -> Post {
    Post {
        root_id: root.into(),
        ..post(id, user_id, at, id)
    }
}

/// Serves `GET /posts/{root}/thread` and any mark-thread-read call.
async fn mount_thread(server: &MockServer, root: &Post, replies: &[Post]) {
    let mut all = vec![root.clone()];
    all.extend_from_slice(replies);
    Mock::given(method("GET"))
        .and(path(format!("/api/v4/posts/{}/thread", root.id)))
        .respond_with(ok_json(post_list(&all)))
        .mount(server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(
            r"^/api/v4/users/u_me/teams/t_acme/threads/[^/]+/read/\d+$",
        ))
        .respond_with(ok_json(UserThread::default()))
        .mount(server)
        .await;
}

fn read_of(root: &'static str) -> impl Fn(&Request) -> bool {
    move |r| {
        r.method.as_str() == "PUT"
            && r.url
                .path()
                .starts_with(&format!("{THREADS_PATH}/{root}/read/"))
    }
}

fn is_inbox_page(r: &Request) -> bool {
    r.method.as_str() == "GET" && r.url.path() == THREADS_PATH
}

fn is_prefs_put(r: &Request) -> bool {
    r.method.as_str() == "PUT" && r.url.path() == PREFS_PATH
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

/// Says hello, waits for the gate, then sends `frames`; stays open.
fn gated(frames: Vec<String>) -> (oneshot::Sender<()>, WsScript) {
    let (open, wait) = gate();
    let mut steps = vec![Step::Text(hello()), wait];
    steps.extend(frames.into_iter().map(Step::Text));
    (open, WsScript::Accept(steps))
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

fn inbox(threads: Vec<UserThread>, unread_threads: i64) -> UserThreadList {
    UserThreadList {
        total: threads.len() as i64,
        total_unread_threads: unread_threads,
        total_unread_mentions: 0,
        threads,
    }
}

fn inbox_item(root: &Post, reply_count: i64, unread: i64) -> UserThread {
    UserThread {
        id: root.id.clone(),
        reply_count,
        last_reply_at: root.create_at + 100,
        unread_replies: unread,
        post: root.clone(),
        ..Default::default()
    }
}

async fn mount_inbox(server: &MockServer, list: UserThreadList) {
    Mock::given(method("GET"))
        .and(path(THREADS_PATH))
        .and(query_param("extended", "true"))
        .and(query_param("per_page", "25"))
        .respond_with(ok_json(list))
        .mount(server)
        .await;
}

fn pane_loaded(v: &ViewModel, root: &str, replies: usize) -> bool {
    v.thread_pane
        .as_ref()
        .is_some_and(|p| p.root_id == root && p.root.is_some() && p.replies.len() == replies)
}

/// Signs in and waits for the first channel.
async fn sign_in(h: &Harness) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    (tx, rx)
}

#[tokio::test]
async fn open_thread_fetches_and_marks_read_when_focused() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let root = post("r1", "u_alice", 100, "root");
    mount_thread(&h.server, &root, &[reply("x1", "r1", "u_bob", 150)]).await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::OpenThread("r1".into())).unwrap();
    let v = until_view(&mut rx, |v| pane_loaded(v, "r1", 1)).await;
    let pane = v.thread_pane.as_ref().unwrap();
    assert_eq!(pane.root.as_ref().unwrap().author, "alice");
    assert_eq!(pane.replies[0].id, "x1");
    assert_eq!(pane.channel_label, "Off-Topic");
    wait_requests(&h.server, 1, read_of("r1")).await;

    tx.send(Intent::CloseThread).unwrap();
    let v = until_view(&mut rx, |v| v.thread_pane.is_none()).await;
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
}

#[tokio::test]
async fn open_thread_unfocused_does_not_mark_read_until_focus() {
    let live = reply("x2", "r1", "u_bob", 200);
    let (open, script) = gated(vec![posted(&live)]);
    let h = Harness::new(vec![script]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let root = post("r1", "u_alice", 100, "root");
    mount_thread(&h.server, &root, &[reply("x1", "r1", "u_bob", 150)]).await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::WindowFocused(false)).unwrap();
    tx.send(Intent::OpenThread("r1".into())).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 1)).await;
    open.send(()).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 2)).await;
    settle(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 0);

    tx.send(Intent::WindowFocused(true)).unwrap();
    wait_requests(&h.server, 1, read_of("r1")).await;
    // Focus coming and going again marks nothing more.
    tx.send(Intent::WindowFocused(false)).unwrap();
    tx.send(Intent::WindowFocused(true)).unwrap();
    settle(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 1);
}

#[tokio::test]
async fn reply_send_posts_with_root_and_reports_root_on_ok() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    Mock::given(method("POST"))
        .and(path("/api/v4/posts"))
        .and(body_json(
            json!({"channel_id": "c_off", "message": "re", "root_id": "p1"}),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(reply("p9", "p1", "u_me", 900)))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "re".into(),
        root_id: Some("p1".into()),
    })
    .unwrap();
    let (out, seen) = until(&mut rx, |o| matches!(o, Output::SendOk { .. })).await;
    let Output::SendOk { root_id } = out else {
        unreachable!()
    };
    assert_eq!(root_id.as_deref(), Some("p1"));
    let v = seen
        .iter()
        .rev()
        .find_map(|o| match o {
            Output::View(v) => Some(v.clone()),
            _ => None,
        })
        .unwrap();
    // Collapsed: the reply stays out of the channel, and my own reply
    // counts toward the root's summary before its WebSocket event arrives.
    assert_eq!(post_ids(&v), ["p1"]);
    let summary = v.posts[0].thread.as_ref().unwrap();
    assert_eq!(summary.reply_count, 1);
    assert_eq!(summary.participants, ["me"]);
}

#[tokio::test]
async fn reply_send_failure_returns_text_and_root() {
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
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::Send {
        channel_id: "c_off".into(),
        text: "my reply".into(),
        root_id: Some("p1".into()),
    })
    .unwrap();
    let (out, _) = until(&mut rx, |o| matches!(o, Output::SendFailed { .. })).await;
    let Output::SendFailed {
        text,
        error,
        root_id,
    } = out
    else {
        unreachable!()
    };
    assert_eq!(text, "my reply");
    assert_eq!(error, "You can't post in this channel");
    assert_eq!(root_id.as_deref(), Some("p1"));
}

fn collapsed_flag(r: &Request) -> bool {
    r.url
        .query_pairs()
        .any(|(k, v)| k == "collapsedThreads" && v == "true")
}

#[tokio::test]
async fn switch_mode_mid_paging_restarts_with_new_flag() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let page = |n: &str, collapsed: bool, posts: &[Post]| {
        Mock::given(method("GET"))
            .and(path(POSTS_PATH))
            .and(query_param("page", n))
            .and(move |r: &Request| collapsed_flag(r) == collapsed)
            .respond_with(ok_json(post_list(posts)))
            .with_priority(1)
    };
    let p1 = post("p1", "u_alice", 100, "root");
    page("0", false, &[p1.clone(), reply("x1", "p1", "u_bob", 150)])
        .mount(&h.server)
        .await;
    page("1", false, &[post("p0", "u_alice", 50, "older")])
        .mount(&h.server)
        .await;
    let summarised = Post {
        reply_count: 1,
        last_reply_at: 150,
        ..p1
    };
    Mock::given(method("GET"))
        .and(path(POSTS_PATH))
        .and(query_param("page", "0"))
        .and(query_param("collapsedThreads", "true"))
        .and(query_param("collapsedThreadsExtended", "true"))
        .respond_with(ok_json(post_list(&[summarised])))
        .with_priority(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::LoadOlder).unwrap();
    let v = until_view(&mut rx, |v| post_ids(v) == ["p0", "p1", "x1"]).await;
    assert_eq!(v.reply_mode, ReplyMode::Inline);
    assert!(v.posts[2].reply_to.is_some());

    tx.send(Intent::SetReplyMode(ReplyMode::Collapsed)).unwrap();
    let (out, seen) = until(&mut rx, |o| {
        matches!(o, Output::View(v) if v.reply_mode == ReplyMode::Collapsed && !v.posts.is_empty())
    })
    .await;
    let Output::View(v) = out else { unreachable!() };
    // Never a mixture: no view in the new mode shows the old mode's rows.
    for o in &seen {
        if let Output::View(v) = o
            && v.reply_mode == ReplyMode::Collapsed
        {
            assert!(v.posts.is_empty(), "{:?}", post_ids(v));
        }
    }
    assert_eq!(post_ids(&v), ["p1"]);
    assert!(v.posts.iter().all(|p| p.root_id.is_empty()));
    assert_eq!(v.posts[0].thread.as_ref().unwrap().reply_count, 1);
    let pages: Vec<(String, bool)> = h
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == POSTS_PATH)
        .filter_map(|r| {
            let page = r
                .url
                .query_pairs()
                .find(|(k, _)| k == "page")?
                .1
                .to_string();
            Some((page, collapsed_flag(r)))
        })
        .collect();
    assert_eq!(
        pages,
        [
            ("0".to_string(), false),
            ("1".to_string(), false),
            ("0".to_string(), true)
        ]
    );
    let v = settle(&tx, &mut rx).await.unwrap_or(v);
    assert_eq!(v.error, None);
}

#[tokio::test]
async fn switch_mode_under_default_on_saves_preference_and_local() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "default_on").await;
    Mock::given(method("PUT"))
        .and(path(PREFS_PATH))
        .and(body_json(json!([{
            "user_id": "u_me",
            "category": "display_settings",
            "name": "collapsed_reply_threads",
            "value": "off"
        }])))
        .respond_with(ok_json(json!({"status": "OK"})))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| {
        loaded(v) && v.reply_mode == ReplyMode::Collapsed
    })
    .await;
    assert_eq!(v.reply_mode_scope, ModeScope::Account);

    tx.send(Intent::SetReplyMode(ReplyMode::Inline)).unwrap();
    until_view(&mut rx, |v| v.reply_mode == ReplyMode::Inline).await;
    wait_requests(&h.server, 1, is_prefs_put).await;
    let v = settle(&tx, &mut rx).await.unwrap();
    assert_eq!(v.reply_mode, ReplyMode::Inline);
    assert_eq!(v.error, None);
    assert_eq!(
        h.settings.load().reply_mode(&h.server.uri(), "u_me"),
        Some(ReplyMode::Inline)
    );
}

#[tokio::test]
async fn switch_mode_under_default_on_keeps_choice_when_preference_save_fails() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "default_on").await;
    Mock::given(method("PUT"))
        .and(path(PREFS_PATH))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "id": "x", "message": "Preferences unavailable"
        })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::SetReplyMode(ReplyMode::Inline)).unwrap();
    let v = until_view(&mut rx, |v| v.error.is_some()).await;
    assert_eq!(v.reply_mode, ReplyMode::Inline);
    assert_eq!(v.error.as_deref(), Some("Preferences unavailable"));
    assert_eq!(
        h.settings.load().reply_mode(&h.server.uri(), "u_me"),
        Some(ReplyMode::Inline)
    );
}

#[tokio::test]
async fn switch_mode_under_always_on_saves_local_only() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| {
        loaded(v) && v.reply_mode == ReplyMode::Collapsed
    })
    .await;
    assert_eq!(v.reply_mode_scope, ModeScope::ThisApp);

    tx.send(Intent::SetReplyMode(ReplyMode::Inline)).unwrap();
    until_view(&mut rx, |v| v.reply_mode == ReplyMode::Inline && loaded(v)).await;
    settle(&tx, &mut rx).await;
    assert_eq!(count(&h.server, is_prefs_put).await, 0);
    assert_eq!(
        h.settings.load().reply_mode(&h.server.uri(), "u_me"),
        Some(ReplyMode::Inline)
    );
}

#[tokio::test]
async fn local_mode_restored_on_restart_for_same_user_only() {
    let quiet = || WsScript::frames(vec![hello()], false);
    let h = Harness::new(vec![quiet(), quiet(), quiet()]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me"))
        .respond_with(ok_json(user("u_me", "me")))
        .mount(&h.server)
        .await;

    // First run: choose Inline.
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::SetReplyMode(ReplyMode::Inline)).unwrap();
    until_view(&mut rx, |v| v.reply_mode == ReplyMode::Inline).await;
    settle(&tx, &mut rx).await;
    drop(tx);

    // Restart from the saved session: the same user gets the choice back.
    let (tx, mut rx) = h.start();
    let v = until_view(&mut rx, loaded).await;
    assert_eq!(v.reply_mode, ReplyMode::Inline);

    // Another account on the same server does not inherit it.
    tx.send(Intent::Logout).unwrap();
    until_view(&mut rx, |v| !logged_in(v)).await;
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ok_json(user("u_other", "other")).insert_header("Token", TOKEN))
        .with_priority(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v4/users/u_other/teams/t_acme/channels/categories",
        ))
        .respond_with(ok_json(workspace_categories(&[])))
        .mount(&h.server)
        .await;
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, loaded).await;
    assert_eq!(v.me_username, "other");
    assert_eq!(v.reply_mode, ReplyMode::Collapsed);
}

#[tokio::test]
async fn inbox_fetched_on_first_hello_in_collapsed_mode_only() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    let root = post("r1", "u_alice", 100, "a thread");
    mount_inbox(&h.server, inbox(vec![inbox_item(&root, 2, 2)], 1)).await;
    let (tx, mut rx) = sign_in(&h).await;
    let v = until_view(&mut rx, |v| v.threads_entry.is_some()).await;
    let entry = v.threads_entry.as_ref().unwrap();
    assert!(entry.unread && !entry.selected);
    assert_eq!(count(&h.server, is_inbox_page).await, 1);

    tx.send(Intent::ShowThreads).unwrap();
    let v = until_view(&mut rx, |v| v.threads_view.is_some()).await;
    let items = &v.threads_view.as_ref().unwrap().items;
    assert_eq!(items.len(), 1);
    assert_eq!((items[0].root_id.as_str(), items[0].reply_count), ("r1", 2));
    assert!(v.threads_entry.as_ref().unwrap().selected);
    // Opening a channel leaves the inbox.
    tx.send(Intent::OpenChannel("c_town".into())).unwrap();
    let v = until_view(&mut rx, |v| v.open_channel.as_deref() == Some("c_town")).await;
    assert!(v.threads_view.is_none());

    // Inline mode never asks for the inbox.
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_inbox(&h.server, inbox(vec![inbox_item(&root, 2, 2)], 1)).await;
    let (tx, mut rx) = sign_in(&h).await;
    let v = settle(&tx, &mut rx).await;
    assert!(v.is_none_or(|v| v.threads_entry.is_none()));
    assert_eq!(count(&h.server, is_inbox_page).await, 0);
}

#[tokio::test]
async fn inbox_error_hides_entry_without_banner() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    Mock::given(method("GET"))
        .and(path(THREADS_PATH))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({
            "id": "x", "message": "Threads unavailable"
        })))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let mut v = until_view(&mut rx, loaded).await;
    wait_requests(&h.server, 1, is_inbox_page).await;
    if let Some(latest) = settle(&tx, &mut rx).await {
        v = latest;
    }
    assert_eq!(v.reply_mode, ReplyMode::Collapsed);
    assert!(v.threads_entry.is_none());
    assert_eq!(v.error, None);
}

#[tokio::test]
async fn thread_event_for_unknown_root_fetches_it() {
    let follow = frame(
        "thread_follow_changed",
        json!({"thread_id": "r_old", "state": true, "reply_count": 3}),
        json!({"team_id": "t_acme"}),
    );
    let (open, script) = gated(vec![follow]);
    let h = Harness::new(vec![script]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    mount_inbox(&h.server, inbox(vec![], 0)).await;
    let old_root = post("r_old", "u_alice", 90, "an old thread");
    Mock::given(method("GET"))
        .and(path(format!("{THREADS_PATH}/r_old")))
        .respond_with(ok_json(inbox_item(&old_root, 3, 0)))
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::ShowThreads).unwrap();
    until_view(&mut rx, |v| v.threads_view.is_some()).await;

    open.send(()).unwrap();
    let v = until_view(&mut rx, |v| {
        v.threads_view
            .as_ref()
            .is_some_and(|t| t.items.iter().any(|i| i.author == "alice"))
    })
    .await;
    let item = &v.threads_view.as_ref().unwrap().items[0];
    assert_eq!(item.root_id, "r_old");
    assert_eq!(item.reply_count, 3);
    assert_eq!(item.snippet, "an old thread");
    // The root is not a row of the channel.
    assert_eq!(post_ids(&v), ["p1"]);
}

#[tokio::test]
async fn deleting_open_root_closes_pane() {
    let root = post("r1", "u_alice", 100, "root");
    let deleted = Post {
        update_at: 500,
        delete_at: 500,
        ..root.clone()
    };
    let gone = json!({
        "event": "post_deleted",
        "data": {"post": serde_json::to_string(&deleted).unwrap()},
        "seq": 3
    })
    .to_string();
    let (open, script) = gated(vec![gone]);
    let h = Harness::new(vec![script]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_thread(&h.server, &root, &[reply("x1", "r1", "u_bob", 150)]).await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::OpenThread("r1".into())).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 1)).await;
    open.send(()).unwrap();
    let v = until_view(&mut rx, |v| v.thread_pane.is_none()).await;
    assert_eq!(v.open_channel.as_deref(), Some("c_off"));
}

#[tokio::test]
async fn follow_button_calls_put_then_delete() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let root = post("r1", "u_alice", 100, "root");
    mount_thread(&h.server, &root, &[]).await;
    let following = format!("{THREADS_PATH}/r1/following");
    for verb in ["PUT", "DELETE"] {
        Mock::given(method(verb))
            .and(path(following.as_str()))
            .respond_with(ok_json(json!({"status": "OK"})))
            .expect(1)
            .mount(&h.server)
            .await;
    }
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::OpenThread("r1".into())).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 0)).await;

    tx.send(Intent::FollowThread {
        root_id: "r1".into(),
        follow: true,
    })
    .unwrap();
    until_view(&mut rx, |v| {
        v.thread_pane.as_ref().and_then(|p| p.following) == Some(true)
    })
    .await;
    tx.send(Intent::FollowThread {
        root_id: "r1".into(),
        follow: false,
    })
    .unwrap();
    until_view(&mut rx, |v| {
        v.thread_pane.as_ref().and_then(|p| p.following) == Some(false)
    })
    .await;
    let verbs: Vec<String> = h
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == following)
        .map(|r| r.method.to_string())
        .collect();
    assert_eq!(verbs, ["PUT", "DELETE"]);
}

#[tokio::test]
async fn logout_clears_thread_state() {
    let quiet = || WsScript::frames(vec![hello()], false);
    let h = Harness::new(vec![quiet(), quiet()]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    let root = post("r1", "u_alice", 100, "root");
    mount_inbox(&h.server, inbox(vec![inbox_item(&root, 1, 1)], 1)).await;
    mount_thread(&h.server, &root, &[reply("x1", "r1", "u_bob", 150)]).await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::ShowThreads).unwrap();
    tx.send(Intent::OpenThread("r1".into())).unwrap();
    until_view(&mut rx, |v| {
        v.threads_view.is_some() && pane_loaded(v, "r1", 1)
    })
    .await;

    tx.send(Intent::Logout).unwrap();
    let v = until_view(&mut rx, |v| !logged_in(v)).await;
    assert!(v.thread_pane.is_none() && v.threads_view.is_none() && v.threads_entry.is_none());

    // Signing back in starts with no pane and the inbox closed.
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| loaded(v) && v.threads_entry.is_some()).await;
    assert!(v.thread_pane.is_none() && v.threads_view.is_none());
    assert!(!v.threads_entry.as_ref().unwrap().selected);
}

#[tokio::test]
async fn open_thread_catches_up_replies_missed_while_disconnected() {
    let (open, wait) = gate();
    let h = Harness::new(vec![
        WsScript::Accept(vec![Step::Text(hello()), wait, Step::Close]),
        WsScript::frames(vec![hello()], false),
    ])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    let root = post("r1", "u_alice", 100, "root");
    let x1 = reply("x1", "r1", "u_bob", 150);
    // The first fetch (opening the pane) has one reply; later ones also
    // have the reply posted while the socket was down.
    Mock::given(method("GET"))
        .and(path("/api/v4/posts/r1/thread"))
        .respond_with(ok_json(post_list(&[root.clone(), x1.clone()])))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&h.server)
        .await;
    mount_thread(&h.server, &root, &[x1, reply("x2", "r1", "u_alice", 300)]).await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::OpenThread("r1".into())).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 1)).await;

    open.send(()).unwrap();
    let v = until_view(&mut rx, |v| pane_loaded(v, "r1", 2)).await;
    assert_eq!(v.thread_pane.as_ref().unwrap().replies[1].id, "x2");
}

/// Page 0 of Off-Topic: `p1` with its reply `x1` in Inline mode, `p1`
/// summarised in Collapsed mode.
async fn mount_both_modes(server: &MockServer) {
    let p1 = post("p1", "u_alice", 100, "root");
    let summarised = Post {
        reply_count: 1,
        last_reply_at: 150,
        ..p1.clone()
    };
    for (collapsed, posts) in [
        (false, vec![p1, reply("x1", "p1", "u_bob", 150)]),
        (true, vec![summarised]),
    ] {
        Mock::given(method("GET"))
            .and(path(POSTS_PATH))
            .and(query_param("page", "0"))
            .and(move |r: &Request| collapsed_flag(r) == collapsed)
            .respond_with(ok_json(post_list(&posts)))
            .with_priority(1)
            .mount(server)
            .await;
    }
}

/// Every view in `mode` shows either nothing yet or `want`.
fn assert_no_mixture(seen: &[Output], mode: ReplyMode, want: &[&str]) {
    for o in seen {
        if let Output::View(v) = o
            && v.reply_mode == mode
            && !v.posts.is_empty()
        {
            assert_eq!(post_ids(v), want);
        }
    }
}

fn last_page_flag(requests: &[Request]) -> Option<bool> {
    requests
        .iter()
        .filter(|r| r.url.path() == POSTS_PATH)
        .filter(|r| r.url.query_pairs().any(|(k, _)| k == "page"))
        .map(collapsed_flag)
        .next_back()
}

#[tokio::test]
async fn preference_changed_elsewhere_switches_mode_without_mixture() {
    let prefs = serde_json::to_string(&[mm_api::Preference {
        user_id: "u_me".into(),
        category: "display_settings".into(),
        name: "collapsed_reply_threads".into(),
        value: "off".into(),
    }])
    .unwrap();
    let changed = frame(
        "preferences_changed",
        json!({ "preferences": prefs }),
        json!({}),
    );
    let (open, script) = gated(vec![changed]);
    let h = Harness::new(vec![script]).await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "default_on").await;
    mount_both_modes(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let v = until_view(&mut rx, |v| {
        loaded(v) && v.reply_mode == ReplyMode::Collapsed
    })
    .await;
    assert_eq!(post_ids(&v), ["p1"]);

    open.send(()).unwrap();
    let (_, seen) = until(&mut rx, |o| {
        matches!(o, Output::View(v) if v.reply_mode == ReplyMode::Inline && !v.posts.is_empty())
    })
    .await;
    let mut seen = seen;
    if let Some(v) = settle(&tx, &mut rx).await {
        seen.push(Output::View(v));
    }
    assert_no_mixture(&seen, ReplyMode::Inline, &["p1", "x1"]);
    let requests = h.server.received_requests().await.unwrap();
    assert_eq!(last_page_flag(&requests), Some(false));
    // No preference was written back: the change came from the server.
    assert_eq!(count(&h.server, is_prefs_put).await, 0);
}

#[tokio::test]
async fn late_collapsed_threads_setting_on_hello_reloads_in_its_mode() {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    // The client config fails at startup and arrives on the first Hello.
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/config/client"))
        .respond_with(ok_json(json!({ "CollapsedThreads": "always_on" })))
        .with_priority(2)
        .mount(&h.server)
        .await;
    mount_both_modes(&h.server).await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    let (_, mut seen) = until(&mut rx, |o| {
        matches!(o, Output::View(v)
            if v.reply_mode == ReplyMode::Collapsed && !v.posts.is_empty())
    })
    .await;
    if let Some(v) = settle(&tx, &mut rx).await {
        seen.push(Output::View(v));
    }
    // Before the Hello it was Inline, with the reply among the rows.
    assert!(seen.iter().any(|o| matches!(o, Output::View(v)
        if v.reply_mode == ReplyMode::Inline && post_ids(v) == ["p1", "x1"])));
    assert_no_mixture(&seen, ReplyMode::Collapsed, &["p1"]);
    let requests = h.server.received_requests().await.unwrap();
    assert_eq!(last_page_flag(&requests), Some(true));
}

/// A thread opened in Inline mode, from a root without `is_following`.
async fn open_unknown_follow_state(record: ResponseTemplate) -> Option<bool> {
    let h = Harness::quiet().await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let root = post("r1", "u_alice", 100, "root");
    mount_thread(&h.server, &root, &[reply("x1", "r1", "u_bob", 150)]).await;
    Mock::given(method("GET"))
        .and(path(format!("{THREADS_PATH}/r1")))
        .respond_with(record)
        .expect(1)
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;

    tx.send(Intent::OpenThread("r1".into())).unwrap();
    let v = until_view(&mut rx, |v| {
        pane_loaded(v, "r1", 1) && v.thread_pane.as_ref().unwrap().following.is_some()
    })
    .await;
    let following = v.thread_pane.as_ref().unwrap().following;
    // Asked once (the mock expects one call, checked when it drops).
    settle(&tx, &mut rx).await;
    // Inline mode: the inbox never shows up.
    assert_eq!(v.reply_mode, ReplyMode::Inline);
    assert!(v.threads_entry.is_none());
    following
}

#[tokio::test]
async fn open_thread_fetches_unknown_follow_state() {
    let root = post("r1", "u_alice", 100, "root");
    let following = open_unknown_follow_state(ok_json(inbox_item(&root, 1, 0))).await;
    assert_eq!(following, Some(true));
}

#[tokio::test]
async fn open_thread_without_membership_is_not_following() {
    let missing = ResponseTemplate::new(404).set_body_json(json!({
        "id": "app.thread.get_thread_for_user.app_error",
        "message": "not found",
        "status_code": 404
    }));
    assert_eq!(open_unknown_follow_state(missing).await, Some(false));
}

const READ_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1000);

/// Signs in with a 1 s mark-thread-read throttle, opens `r1` focused and
/// waits for its first read. The socket sends `x2` at the first gate and
/// `x3` at the second, both replies to `r1` from someone else.
async fn throttled_pane() -> (
    Harness,
    UnboundedSender<Intent>,
    UnboundedReceiver<Output>,
    oneshot::Sender<()>,
    oneshot::Sender<()>,
) {
    let (first, wait_first) = gate();
    let (second, wait_second) = gate();
    let h = Harness::new(vec![WsScript::Accept(vec![
        Step::Text(hello()),
        wait_first,
        Step::Text(posted(&reply("x2", "r1", "u_bob", 200))),
        wait_second,
        Step::Text(posted(&reply("x3", "r1", "u_bob", 300))),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    let root = post("r1", "u_alice", 100, "root");
    mount_thread(&h.server, &root, &[reply("x1", "r1", "u_bob", 150)]).await;
    let mut config = h.config();
    config.thread_read_interval = READ_INTERVAL;
    let (tx, mut rx) = h.start_with(config);
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    tx.send(Intent::OpenThread("r1".into())).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 1)).await;
    wait_requests(&h.server, 1, read_of("r1")).await;
    (h, tx, rx, first, second)
}

/// Waits past the throttle window, then for the engine to catch up.
async fn past_read_interval(tx: &UnboundedSender<Intent>, rx: &mut UnboundedReceiver<Output>) {
    tokio::time::sleep(READ_INTERVAL + std::time::Duration::from_millis(500)).await;
    settle(tx, rx).await;
}

#[tokio::test]
async fn deferred_thread_read_waits_for_focus() {
    let (h, tx, mut rx, first, second) = throttled_pane().await;
    // A reply seen while focused, inside the window: deferred.
    first.send(()).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 2)).await;
    // Unfocused, another reply arrives that the user never sees.
    tx.send(Intent::WindowFocused(false)).unwrap();
    second.send(()).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 3)).await;
    past_read_interval(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 1);

    // Focus coming back marks it read, once.
    tx.send(Intent::WindowFocused(true)).unwrap();
    wait_requests(&h.server, 2, read_of("r1")).await;
    past_read_interval(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 2);
}

#[tokio::test]
async fn deferred_thread_read_sent_after_pane_closes() {
    let (h, tx, mut rx, first, _second) = throttled_pane().await;
    first.send(()).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 2)).await;
    tx.send(Intent::CloseThread).unwrap();
    until_view(&mut rx, |v| v.thread_pane.is_none()).await;
    // The reply was seen while focused: its read still reaches the server.
    wait_requests(&h.server, 2, read_of("r1")).await;
    past_read_interval(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 2);
}

#[tokio::test]
async fn deferred_read_of_closed_pane_waits_for_focus_then_is_sent() {
    let (h, tx, mut rx, first, _second) = throttled_pane().await;
    first.send(()).unwrap();
    until_view(&mut rx, |v| pane_loaded(v, "r1", 2)).await;
    tx.send(Intent::CloseThread).unwrap();
    tx.send(Intent::WindowFocused(false)).unwrap();
    past_read_interval(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 1);

    // Focus back, pane closed: the read seen while focused is sent once.
    tx.send(Intent::WindowFocused(true)).unwrap();
    wait_requests(&h.server, 2, read_of("r1")).await;
    past_read_interval(&tx, &mut rx).await;
    assert_eq!(count(&h.server, read_of("r1")).await, 2);
}

/// Collapsed, with a counted reply the server reports in the open channel
/// (full count behind, root count read), then the switch to Inline.
async fn counted_reply_then_inline(focused: bool) -> (Harness, Option<Arc<ViewModel>>) {
    let (send_hello, wait_hello) = gate();
    let h = Harness::new(vec![WsScript::Accept(vec![
        wait_hello,
        Step::Text(hello()),
    ])])
    .await;
    mount_login_ok(&h.server).await;
    mount_workspace(&h.server).await;
    mount_crt(&h.server, "always_on").await;
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, |v| logged_in(v) && !v.posts.is_empty()).await;
    wait_requests(&h.server, 1, view_of("c_off")).await;
    if !focused {
        tx.send(Intent::WindowFocused(false)).unwrap();
    }
    let mut chans = workspace_channels();
    for c in chans.iter_mut().filter(|c| c.id == "c_off") {
        c.total_msg_count = 2;
        c.total_msg_count_root = 1;
    }
    let behind = ChannelMember {
        msg_count: 1,
        msg_count_root: 1,
        ..member("c_off")
    };
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(chans))
        .with_priority(5)
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels/members"))
        .respond_with(ok_json(vec![member("c_town"), member("c_aaa"), behind]))
        .with_priority(5)
        .mount(&h.server)
        .await;
    send_hello.send(()).unwrap();
    settle(&tx, &mut rx).await;
    // Collapsed ignores the reply: nothing is marked viewed for it.
    assert_eq!(count(&h.server, view_of("c_off")).await, 1);

    tx.send(Intent::SetReplyMode(ReplyMode::Inline)).unwrap();
    until_view(&mut rx, |v| v.reply_mode == ReplyMode::Inline).await;
    let v = settle(&tx, &mut rx).await;
    (h, v)
}

#[tokio::test]
async fn mode_switch_marks_focused_open_channel_viewed() {
    let (h, v) = counted_reply_then_inline(true).await;
    wait_requests(&h.server, 2, view_of("c_off")).await;
    let v = v.unwrap();
    let off = find_item(&v, "c_off").unwrap();
    assert!(!off.unread && off.mentions == 0, "{off:?}");
}

#[tokio::test]
async fn mode_switch_unfocused_does_not_mark_viewed() {
    let (h, v) = counted_reply_then_inline(false).await;
    assert_eq!(count(&h.server, view_of("c_off")).await, 1);
    let off = find_item(v.as_ref().unwrap(), "c_off").unwrap();
    assert!(off.unread, "{off:?}");
}
