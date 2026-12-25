//! Engine tests for desktop notifications.

mod support;

use mm_api::{Channel, ChannelType, PostList, SidebarCategories, User, UserNotifyProps};
use mm_core::{Intent, Notice, Output};
use serde_json::json;
use support::harness::*;
use support::{Step, WsScript};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request};

fn gate() -> (oneshot::Sender<()>, Step) {
    let (tx, rx) = oneshot::channel();
    (tx, Step::Wait(rx))
}

/// Signs in as `me` with my desktop level `desktop` ("" for the default).
async fn mount_login_as(server: &MockServer, desktop: &str) {
    let me = User {
        notify_props: UserNotifyProps {
            desktop: desktop.into(),
            ..Default::default()
        },
        ..user("u_me", "me")
    };
    Mock::given(method("POST"))
        .and(path("/api/v4/users/login"))
        .respond_with(ok_json(me).insert_header("Token", TOKEN))
        .mount(server)
        .await;
}

async fn sign_in(h: &Harness) -> (UnboundedSender<Intent>, UnboundedReceiver<Output>) {
    let (tx, mut rx) = h.start();
    tx.send(h.login()).unwrap();
    until_view(&mut rx, loaded).await;
    (tx, rx)
}

/// Waits until the engine handled everything sent before.
async fn settle(tx: &UnboundedSender<Intent>, rx: &mut UnboundedReceiver<Output>) {
    tx.send(Intent::Send {
        channel_id: "c_sync".into(),
        text: "sync".into(),
        root_id: None,
    })
    .unwrap();
    until(rx, |o| matches!(o, Output::SendFailed { .. })).await;
}

fn at(id: &str, channel: &str, user: &str, at: i64, message: &str) -> mm_api::Post {
    mm_api::Post {
        channel_id: channel.into(),
        ..post(id, user, at, message)
    }
}

/// A post that always notifies (a mention in Town Square), to end a test.
fn marker() -> String {
    posted_with(
        &at("marker", "c_town", "u_bob", 9_000, "@me end"),
        json!({"mentions": "[\"u_me\"]", "channel_type": "O"}),
    )
}

/// The notices before the marker's.
async fn notices_until_marker(rx: &mut UnboundedReceiver<Output>) -> Vec<Notice> {
    let (_, seen) = until(
        rx,
        |o| matches!(o, Output::Notify(n) if n.post_id == "marker"),
    )
    .await;
    seen.into_iter()
        .filter_map(|o| match o {
            Output::Notify(n) => Some(n),
            _ => None,
        })
        .collect()
}

fn ids(notices: &[Notice]) -> Vec<&str> {
    notices.iter().map(|n| n.post_id.as_str()).collect()
}

fn mention(p: &mm_api::Post) -> String {
    posted_with(p, json!({"mentions": "[\"u_me\"]", "channel_type": "O"}))
}

async fn harness(steps: Vec<Step>, desktop: &str) -> Harness {
    let mut all = vec![Step::Text(hello())];
    all.extend(steps);
    let h = Harness::new(vec![WsScript::Accept(all)]).await;
    mount_login_as(&h.server, desktop).await;
    mount_workspace(&h.server).await;
    h
}

#[tokio::test]
async fn mention_in_other_channel_notifies() {
    let (open, wait) = gate();
    let h = harness(
        vec![
            wait,
            Step::Text(posted(&at("p_plain", "c_town", "u_bob", 500, "plain"))),
            Step::Text(mention(&at("p_at", "c_town", "u_bob", 501, "hi **@me**"))),
            Step::Text(marker()),
        ],
        "mention",
    )
    .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    let notices = notices_until_marker(&mut rx).await;
    assert_eq!(
        notices,
        [Notice {
            post_id: "p_at".into(),
            channel_id: "c_town".into(),
            team_id: "t_acme".into(),
            root_id: None,
            title: "Town Square".into(),
            body: "@bob: hi @me".into(),
            silent: false,
        }]
    );
}

#[tokio::test]
async fn open_channel_focused_is_silent_unfocused_notifies() {
    let (first, wait1) = gate();
    let (second, wait2) = gate();
    let h = harness(
        vec![
            wait1,
            Step::Text(posted(&at("p_seen", "c_off", "u_bob", 500, "hi"))),
            Step::Text(marker()),
            wait2,
            Step::Text(posted(&at("p_away", "c_off", "u_bob", 501, "hi again"))),
        ],
        "",
    )
    .await;
    let (tx, mut rx) = sign_in(&h).await;
    first.send(()).unwrap();
    assert!(notices_until_marker(&mut rx).await.is_empty());
    tx.send(Intent::WindowFocused(false)).unwrap();
    settle(&tx, &mut rx).await;
    second.send(()).unwrap();
    let (got, _) = until(&mut rx, |o| matches!(o, Output::Notify(_))).await;
    assert!(matches!(got, Output::Notify(n) if n.post_id == "p_away" && n.title == "Off-Topic"));
}

#[tokio::test]
async fn duplicate_posted_notifies_once() {
    let (open, wait) = gate();
    let p = at("p_dup", "c_town", "u_bob", 500, "hi");
    let h = harness(
        vec![
            wait,
            Step::Text(posted(&p)),
            Step::Text(posted(&p)),
            Step::Text(marker()),
        ],
        "",
    )
    .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    assert_eq!(ids(&notices_until_marker(&mut rx).await), ["p_dup"]);
}

#[tokio::test]
async fn caught_up_post_does_not_notify() {
    let (open, wait) = gate();
    let h = harness(
        vec![
            wait,
            Step::Text(posted(&at("p_old", "c_aaa", "u_bob", 500, "old news"))),
            Step::Text(marker()),
        ],
        "",
    )
    .await;
    // The channel list already counts a post at 1000.
    let mut channels = workspace_channels();
    channels[1].last_post_at = 1_000;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/me/teams/t_acme/channels"))
        .respond_with(ok_json(channels))
        .with_priority(1)
        .mount(&h.server)
        .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    assert!(notices_until_marker(&mut rx).await.is_empty());
}

#[tokio::test]
async fn new_dm_notifies_after_member_fetch() {
    let (open, wait) = gate();
    let h = harness(
        vec![
            wait,
            Step::Text(posted_with(
                &at("p_dm", "dm_new", "u_bob", 500, "yo"),
                json!({"channel_type": "D", "channel_display_name": "@bob",
                       "sender_name": "@bob", "team_id": ""}),
            )),
        ],
        "mention",
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/dm_new"))
        .respond_with(ok_json(dm("dm_new", "u_bob")))
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/channels/dm_new/members/me"))
        .respond_with(ok_json(member("dm_new")))
        .mount(&h.server)
        .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    let (got, _) = until(&mut rx, |o| matches!(o, Output::Notify(_))).await;
    let Output::Notify(n) = got else {
        unreachable!()
    };
    assert_eq!(
        (n.title.as_str(), n.body.as_str(), n.team_id.as_str()),
        ("Direct Message", "@bob: yo", "")
    );
}

#[tokio::test]
async fn other_team_muted_channel_stays_silent() {
    let (open, wait) = gate();
    let zed =
        json!({"channel_type": "O", "channel_display_name": "Zed General", "team_id": "t_zed"});
    let h = harness(
        vec![
            wait,
            Step::Text(posted_with(
                &at("p_muted", "z_muted", "u_bob", 500, "x"),
                zed.clone(),
            )),
            Step::Text(posted_with(&at("p_zed", "z_gen", "u_bob", 501, "y"), zed)),
            Step::Text(marker()),
        ],
        "",
    )
    .await;
    let mut muted = member("z_muted");
    muted.notify_props.mark_unread = "mention".into();
    for (id, m) in [("z_muted", muted), ("z_gen", member("z_gen"))] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v4/channels/{id}/members/me")))
            .respond_with(ok_json(m))
            .mount(&h.server)
            .await;
    }
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    let notices = notices_until_marker(&mut rx).await;
    assert_eq!(ids(&notices), ["p_zed"]);
    assert_eq!(notices[0].team_id, "t_zed");
    assert_eq!(notices[0].title, "Zed General");
}

fn status(s: &str) -> String {
    frame(
        "status_change",
        json!({"user_id": "u_me", "status": s}),
        json!({"user_id": "u_me"}),
    )
}

#[tokio::test]
async fn status_change_dnd_silences() {
    let (open, wait) = gate();
    let h = harness(
        vec![
            wait,
            Step::Text(status("dnd")),
            Step::Text(mention(&at("p_dnd", "c_town", "u_bob", 500, "@me"))),
            Step::Text(status("online")),
            Step::Text(marker()),
        ],
        "mention",
    )
    .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    assert!(notices_until_marker(&mut rx).await.is_empty());
}

#[tokio::test]
async fn member_updated_mutes_live() {
    let (open, wait) = gate();
    let muted = json!({"channel_id": "c_aaa", "user_id": "u_me",
                       "notify_props": {"mark_unread": "mention", "desktop": "default"}});
    let h = harness(
        vec![
            wait,
            Step::Text(frame(
                "channel_member_updated",
                json!({"channelMember": muted.to_string()}),
                json!({"user_id": "u_me"}),
            )),
            Step::Text(mention(&at("p_muted", "c_aaa", "u_bob", 500, "@me"))),
            Step::Text(marker()),
        ],
        "",
    )
    .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    assert!(notices_until_marker(&mut rx).await.is_empty());
}

#[tokio::test]
async fn user_updated_changes_level_live() {
    let (open, wait) = gate();
    let all = json!({"id": "u_me", "username": "me", "notify_props": {"desktop": "all"}});
    let h = harness(
        vec![
            wait,
            Step::Text(posted(&at("p_quiet", "c_town", "u_bob", 500, "plain"))),
            Step::Text(frame("user_updated", json!({"user": all}), json!({}))),
            Step::Text(posted(&at("p_loud", "c_town", "u_bob", 501, "plain"))),
            Step::Text(marker()),
        ],
        "mention",
    )
    .await;
    let (_tx, mut rx) = sign_in(&h).await;
    open.send(()).unwrap();
    assert_eq!(ids(&notices_until_marker(&mut rx).await), ["p_loud"]);
}

#[tokio::test]
async fn open_notice_switches_team_and_opens_thread() {
    let h = Harness::quiet().await;
    mount_login_as(&h.server, "").await;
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
        .mount(&h.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v4/users/u_me/teams/t_zed/channels/categories"))
        .respond_with(ok_json(SidebarCategories::default()))
        .mount(&h.server)
        .await;
    mount_empty_page(&h.server, "z_gen").await;
    let root = at("r1", "z_gen", "u_bob", 100, "a thread");
    let mut list = PostList::default();
    list.order.push("r1".into());
    list.posts.insert("r1".into(), root);
    Mock::given(method("GET"))
        .and(path("/api/v4/posts/r1/thread"))
        .respond_with(ok_json(list))
        .mount(&h.server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/v4/users/u_me/teams/[^/]+/threads/.*$"))
        .respond_with(ok_json(json!({})))
        .mount(&h.server)
        .await;
    let (tx, mut rx) = sign_in(&h).await;
    tx.send(Intent::OpenNotice {
        channel_id: "z_gen".into(),
        team_id: "t_zed".into(),
        root_id: Some("r1".into()),
    })
    .unwrap();
    let v = until_view(&mut rx, |v| {
        v.thread_pane
            .as_ref()
            .is_some_and(|p| p.root_id == "r1" && p.root.is_some())
    })
    .await;
    assert_eq!(v.current_team.as_deref(), Some("t_zed"));
    assert_eq!(v.open_channel.as_deref(), Some("z_gen"));
}

#[tokio::test]
async fn presence_poll_includes_me() {
    let h = Harness::quiet().await;
    mount_login_as(&h.server, "").await;
    mount_workspace(&h.server).await;
    let (_tx, _rx) = sign_in(&h).await;
    let mine = |r: &Request| {
        r.url.path() == STATUS_PATH && String::from_utf8_lossy(&r.body).contains("u_me")
    };
    wait_requests(&h.server, 1, mine).await;
}
