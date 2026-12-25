use mm_api::{
    Channel, ChannelMember, ChannelNotifyProps, ChannelType, FileInfo, Post, PostedMeta, User,
    UserNotifyProps,
};
use serde_json::json;

use super::*;
use crate::settings::ReplyMode;

/// Me (`alice`, id `me`) with `user_desktop`; channel `c1` "Town Square"
/// in team `t1` with my member at `member_desktop`; bob loaded. Unfocused,
/// collapsed mode.
fn store_with(user_desktop: &str, member_desktop: &str) -> Store {
    let mut s = Store {
        me: Some(User {
            id: "me".into(),
            username: "alice".into(),
            first_name: "Alice".into(),
            notify_props: UserNotifyProps {
                desktop: user_desktop.into(),
                channel: "true".into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        focused: false,
        crt_server: "always_on".into(),
        ..Default::default()
    };
    s.users.insert(
        "bob".into(),
        User {
            id: "bob".into(),
            username: "bob".into(),
            ..Default::default()
        },
    );
    add_channel(
        &mut s,
        "c1",
        ChannelType::Open,
        "Town Square",
        member_desktop,
    );
    s
}

fn add_channel(s: &mut Store, id: &str, kind: ChannelType, name: &str, desktop: &str) {
    s.channels.insert(
        id.into(),
        Channel {
            id: id.into(),
            team_id: if matches!(kind, ChannelType::Direct | ChannelType::Group) {
                String::new()
            } else {
                "t1".into()
            },
            kind,
            display_name: name.into(),
            ..Default::default()
        },
    );
    s.members.insert(
        id.into(),
        ChannelMember {
            channel_id: id.into(),
            user_id: "me".into(),
            notify_props: ChannelNotifyProps {
                desktop: desktop.into(),
                mark_unread: "all".into(),
                ..Default::default()
            },
            ..Default::default()
        },
    );
}

fn post(channel: &str, user: &str, message: &str) -> Post {
    Post {
        id: "p1".into(),
        channel_id: channel.into(),
        user_id: user.into(),
        message: message.into(),
        ..Default::default()
    }
}

fn meta() -> PostedMeta {
    PostedMeta::default()
}

fn run(s: &Store, p: &Post, mentions: &[&str], meta: &PostedMeta) -> Result<Notice, Skip> {
    let mentions: Vec<String> = mentions.iter().map(|m| m.to_string()).collect();
    decide(s, p, &mentions, meta, s.members.get(&p.channel_id), "t1")
}

#[test]
fn own_post_skipped_unless_webhook() {
    let s = store_with("all", "default");
    let mut p = post("c1", "me", "hi");
    assert_eq!(run(&s, &p, &[], &meta()), Err(Skip::OwnPost));
    p.props = json!({"from_webhook": "true"});
    assert!(run(&s, &p, &[], &meta()).is_ok());
}

#[test]
fn system_message_skipped_except_added_me() {
    let s = store_with("all", "default");
    let mut p = post("c1", "bob", "joined");
    p.kind = "system_join_channel".into();
    assert_eq!(run(&s, &p, &[], &meta()), Err(Skip::SystemMessage));
    p.kind = "system_add_to_channel".into();
    p.props = json!({"addedUserId": "someone"});
    assert_eq!(run(&s, &p, &[], &meta()), Err(Skip::SystemMessage));
    p.props = json!({"addedUserId": "me"});
    assert!(run(&s, &p, &[], &meta()).is_ok());
}

#[test]
fn no_member_skipped() {
    let s = store_with("all", "default");
    let p = post("c1", "bob", "hi");
    assert_eq!(
        decide(&s, &p, &[], &meta(), None, "t1"),
        Err(Skip::NoMember)
    );
}

#[test]
fn muted_channel_skipped() {
    let mut s = store_with("all", "default");
    s.members.get_mut("c1").unwrap().notify_props.mark_unread = "mention".into();
    let p = post("c1", "bob", "hi @alice");
    assert_eq!(run(&s, &p, &["me"], &meta()), Err(Skip::Muted));
}

#[test]
fn dnd_and_ooo_skip_away_notifies() {
    let mut s = store_with("all", "default");
    let p = post("c1", "bob", "hi");
    for (status, skipped) in [
        ("dnd", true),
        ("ooo", true),
        ("away", false),
        ("offline", false),
    ] {
        s.statuses.insert("me".into(), status.into());
        assert_eq!(run(&s, &p, &[], &meta()).is_err(), skipped, "{status}");
    }
}

#[test]
fn level_resolution() {
    let p = post("c1", "bob", "hi");
    assert!(run(&store_with("all", "default"), &p, &[], &meta()).is_ok());
    assert_eq!(
        run(&store_with("all", "none"), &p, &[], &meta()),
        Err(Skip::LevelNone)
    );
    assert!(run(&store_with("none", "all"), &p, &[], &meta()).is_ok());
    assert!(run(&store_with("", ""), &p, &[], &meta()).is_ok());
    assert_eq!(
        run(&store_with("none", "default"), &p, &[], &meta()),
        Err(Skip::LevelNone)
    );
}

#[test]
fn mention_level_needs_my_id_or_dm() {
    let mut s = store_with("mention", "default");
    let p = post("c1", "bob", "hi");
    assert_eq!(run(&s, &p, &["bob"], &meta()), Err(Skip::NotMentioned));
    assert!(run(&s, &p, &["me"], &meta()).is_ok());
    add_channel(&mut s, "d1", ChannelType::Direct, "bob", "default");
    let dm = post("d1", "bob", "hi");
    let n = run(&s, &dm, &[], &meta()).unwrap();
    assert_eq!(n.title, "Direct Message");
    assert_eq!(n.team_id, "");
}

#[test]
fn gm_mention_level_needs_key_match() {
    let mut s = store_with("all", "default");
    add_channel(
        &mut s,
        "g1",
        ChannelType::Group,
        "alice, bob, carol",
        "mention",
    );
    let everyone = ["me", "bob", "carol"];
    let plain = post("g1", "bob", "gm hello");
    assert_eq!(run(&s, &plain, &everyone, &meta()), Err(Skip::NotMentioned));
    let mention = post("g1", "bob", "hi @Alice");
    assert!(run(&s, &mention, &everyone, &meta()).is_ok());
}

#[test]
fn gm_default_member_with_user_mention_is_all() {
    let mut s = store_with("mention", "default");
    add_channel(
        &mut s,
        "g1",
        ChannelType::Group,
        "alice, bob, carol",
        "default",
    );
    assert!(run(&s, &post("g1", "bob", "gm hello"), &[], &meta()).is_ok());
}

#[test]
fn crt_reply_all_level_needs_following() {
    let s = store_with("all", "default");
    let mut p = post("c1", "bob", "reply");
    p.root_id = "r1".into();
    let followers = |f: Option<Vec<&str>>| PostedMeta {
        followers: f.map(|f| f.into_iter().map(String::from).collect()),
        ..Default::default()
    };
    assert_eq!(
        run(&s, &p, &[], &followers(Some(vec![]))),
        Err(Skip::NotFollowing)
    );
    let n = run(&s, &p, &[], &followers(Some(vec!["me"]))).unwrap();
    assert_eq!(n.root_id.as_deref(), Some("r1"));
    assert_eq!(n.title, "Reply in Town Square");
    // The server leaves `followers` out when nobody follows.
    assert_eq!(run(&s, &p, &[], &followers(None)), Err(Skip::NotFollowing));
}

#[test]
fn crt_reply_without_server_threads_skips_follow_check() {
    let mut s = store_with("all", "default");
    s.crt_server = "disabled".into();
    s.local_reply_mode = Some(ReplyMode::Collapsed);
    let mut p = post("c1", "bob", "reply");
    p.root_id = "r1".into();
    let n = run(&s, &p, &[], &meta()).unwrap();
    assert_eq!(n.root_id.as_deref(), Some("r1"));
}

#[test]
fn inline_mode_reply_is_a_channel_post() {
    let mut s = store_with("all", "default");
    s.local_reply_mode = Some(ReplyMode::Inline);
    let mut p = post("c1", "bob", "reply");
    p.root_id = "r1".into();
    let followers = PostedMeta {
        followers: Some(vec![]),
        ..Default::default()
    };
    let n = run(&s, &p, &[], &followers).unwrap();
    assert_eq!(n.root_id, None);
    assert_eq!(n.title, "Town Square");
}

#[test]
fn focus_rules() {
    let mut s = store_with("all", "default");
    s.open_channel = Some("c1".into());
    let p = post("c1", "bob", "hi");
    assert!(run(&s, &p, &[], &meta()).is_ok(), "unfocused notifies");
    s.focused = true;
    assert_eq!(run(&s, &p, &[], &meta()), Err(Skip::ChannelOpen));
    s.threads_view = true;
    assert!(run(&s, &p, &[], &meta()).is_ok(), "threads view shown");
    s.threads_view = false;
    let mut reply = post("c1", "bob", "reply");
    reply.root_id = "r1".into();
    let following = PostedMeta {
        followers: Some(vec!["me".into()]),
        ..Default::default()
    };
    assert!(
        run(&s, &reply, &[], &following).is_ok(),
        "only its channel open"
    );
    s.open_thread = Some("r1".into());
    assert_eq!(run(&s, &reply, &[], &following), Err(Skip::ThreadOpen));
}

fn keys(list: &[(&str, bool)]) -> Vec<MentionKey> {
    list.iter()
        .map(|(k, cs)| MentionKey {
            key: k.to_string(),
            case_sensitive: *cs,
        })
        .collect()
}

#[test]
fn mention_key_boundaries() {
    let at = keys(&[("@alice", false)]);
    for text in [
        "@alice,",
        "(@alice)",
        "@alice_",
        "@ALICE",
        "hi @alice",
        "@alice__ x",
    ] {
        assert!(mentions_me(text, &at), "{text}");
    }
    for text in ["@alicex", "x@alice", "@alice_x", ""] {
        assert!(!mentions_me(text, &at), "{text}");
    }
    let first = keys(&[("Alice", true)]);
    assert!(mentions_me("hey Alice!", &first));
    assert!(!mentions_me("hey alice", &first));
}

#[test]
fn channel_wide_keys_respect_ignore() {
    let mut me = User {
        username: "alice".into(),
        ..Default::default()
    };
    me.notify_props.channel = "false".into();
    let mut member = ChannelMember::default();
    member.notify_props.ignore_channel_mentions = "default".into();
    assert!(!mentions_me("@here", &mention_keys(&me, Some(&member))));
    member.notify_props.ignore_channel_mentions = "off".into();
    assert!(mentions_me("@here", &mention_keys(&me, Some(&member))));
    me.notify_props.channel = "true".into();
    member.notify_props.ignore_channel_mentions = "on".into();
    assert!(!mentions_me("@channel", &mention_keys(&me, Some(&member))));
    me.notify_props.mention_keys = " deploy , ,Ops".into();
    let k = mention_keys(&me, Some(&member));
    assert!(mentions_me("ops please", &k) && mentions_me("DEPLOY now", &k));
}

#[test]
fn title_rules() {
    let s = store_with("all", "default");
    let mut p = post("x9", "bob", "hi");
    let mut m = PostedMeta {
        channel_display_name: "Elsewhere".into(),
        channel_type: "O".into(),
        ..Default::default()
    };
    let member = ChannelMember::default();
    let title = |p: &Post, m: &PostedMeta| decide(&s, p, &[], m, Some(&member), "t2").unwrap();
    assert_eq!(title(&p, &m).title, "Elsewhere");
    assert_eq!(title(&p, &m).team_id, "t2");
    m.channel_display_name.clear();
    assert_eq!(title(&p, &m).title, "Posted");
    m.channel_type = "D".into();
    m.channel_display_name = "@bob".into();
    p.channel_id = "x10".into();
    assert_eq!(title(&p, &m).title, "Direct Message");
}

#[test]
fn body_rules() {
    let mut s = store_with("all", "default");
    let body = |s: &Store, p: &Post, m: &PostedMeta| run(s, p, &[], m).unwrap().body;
    let rich = post("c1", "bob", "**hi** `x` [l](http://a)\n\n- one\n- two");
    assert_eq!(body(&s, &rich, &meta()), "@bob: hi x l one two");

    let mut image = post("c1", "bob", "");
    image.metadata.files = vec![FileInfo {
        mime_type: "image/png".into(),
        ..Default::default()
    }];
    assert_eq!(body(&s, &image, &meta()), "@bob uploaded an image");
    image.metadata.files[0].mime_type = "application/pdf".into();
    assert_eq!(body(&s, &image, &meta()), "@bob uploaded a file");

    let mut attached = post("c1", "bob", "");
    attached.props = json!({"attachments": [{"fallback": "alert", "image_url": "http://i"}]});
    assert_eq!(body(&s, &attached, &meta()), "@bob: alert");
    attached.props = json!({"attachments": [{"image_url": "http://i"}]});
    assert_eq!(body(&s, &attached, &meta()), "@bob posted an image");
    assert_eq!(
        body(&s, &post("c1", "bob", "  "), &meta()),
        "@bob posted a message"
    );

    let long = post("c1", "bob", &"a".repeat(400));
    let cut = body(&s, &long, &meta());
    assert_eq!(cut.chars().count(), MAX_BODY_CHARS);
    assert!(cut.ends_with('…'));

    let stranger = post("c1", "zed", "yo");
    let sender = PostedMeta {
        sender_name: "@zed".into(),
        ..Default::default()
    };
    assert_eq!(body(&s, &stranger, &sender), "@zed: yo");
    assert_eq!(body(&s, &stranger, &meta()), "@Someone: yo");

    let mut hook = post("c1", "bob", "deployed");
    hook.props = json!({"from_webhook": "true", "override_username": "ci"});
    assert_eq!(body(&s, &hook, &meta()), "@bob: deployed");
    s.username_override = true;
    assert_eq!(body(&s, &hook, &meta()), "@ci: deployed");
}

#[test]
fn sound_rules() {
    let mut s = store_with("all", "default");
    let p = post("c1", "bob", "hi");
    let mut case = |member: &str, user: &str| {
        s.members.get_mut("c1").unwrap().notify_props.desktop_sound = member.into();
        s.me.as_mut().unwrap().notify_props.desktop_sound = user.into();
        run(&s, &p, &[], &meta()).unwrap().silent
    };
    assert!(case("off", "true"));
    assert!(!case("on", "false"));
    assert!(case("default", "false"));
    assert!(!case("", ""));
}

#[test]
fn plain_text_collapses_whitespace() {
    assert_eq!(plain_text("a\n\n\n# b\n```\ncode\n```"), "a b code");
}
