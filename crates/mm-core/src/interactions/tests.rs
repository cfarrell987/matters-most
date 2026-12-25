use std::time::{Duration, Instant};

use mm_api::{ClientConfig, FileInfo, Post, Preference, Reaction, User, WsEvent};

use super::*;
use crate::events::apply_event;

fn store() -> Store {
    Store {
        me: Some(User {
            id: "me".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn post(id: &str, user: &str) -> Post {
    Post {
        id: id.into(),
        channel_id: "c1".into(),
        user_id: user.into(),
        create_at: 1_000_000,
        update_at: 1_000_000,
        ..Default::default()
    }
}

fn loaded(s: &mut Store, p: Post) {
    s.upsert_post(p);
}

fn reaction(user: &str, post: &str, name: &str) -> Reaction {
    Reaction {
        user_id: user.into(),
        post_id: post.into(),
        emoji_name: name.into(),
        ..Default::default()
    }
}

#[test]
fn reaction_add_is_idempotent() {
    let mut s = store();
    loaded(&mut s, post("p1", "bob"));
    assert!(s.apply_reaction(&reaction("me", "p1", "smile"), true));
    assert!(!s.apply_reaction(&reaction("me", "p1", "smile"), true));
    assert_eq!(s.posts["p1"].metadata.reactions.len(), 1);
}

#[test]
fn reaction_remove_missing_is_noop() {
    let mut s = store();
    loaded(&mut s, post("p1", "bob"));
    let before = s.posts["p1"].clone();
    assert!(!s.apply_reaction(&reaction("me", "p1", "smile"), false));
    assert_eq!(s.posts["p1"], before);
    s.apply_reaction(&reaction("me", "p1", "smile"), true);
    assert!(s.apply_reaction(&reaction("me", "p1", "smile"), false));
    assert!(!s.apply_reaction(&reaction("me", "p1", "smile"), false));
    assert!(s.posts["p1"].metadata.reactions.is_empty());
}

#[test]
fn reaction_for_unloaded_post_is_ignored() {
    let mut s = store();
    assert!(!s.apply_reaction(&reaction("me", "nope", "smile"), true));
    assert!(!s.apply_reaction(&reaction("me", "nope", "smile"), false));
    assert!(s.posts.is_empty());
}

#[test]
fn reaction_names_are_distinct() {
    let mut s = store();
    loaded(&mut s, post("p1", "bob"));
    s.apply_reaction(&reaction("me", "p1", "+1"), true);
    s.apply_reaction(&reaction("me", "p1", "thumbsup"), true);
    assert_eq!(s.posts["p1"].metadata.reactions.len(), 2);
}

#[test]
fn reaction_events_apply() {
    let mut s = store();
    loaded(&mut s, post("p1", "bob"));
    apply_event(
        &mut s,
        WsEvent::ReactionAdded(reaction("bob", "p1", "smile")),
    );
    assert_eq!(s.posts["p1"].metadata.reactions.len(), 1);
    apply_event(
        &mut s,
        WsEvent::ReactionRemoved(reaction("bob", "p1", "smile")),
    );
    assert!(s.posts["p1"].metadata.reactions.is_empty());
}

#[test]
fn post_deleted_with_zero_delete_at_removes_post() {
    let mut s = store();
    s.channels.insert("c1".into(), Default::default());
    loaded(&mut s, post("p1", "bob"));
    assert!(s.rich.contains_key("p1"));
    let mut gone = post("p1", "bob");
    gone.update_at = 2_000_000;
    gone.delete_at = 0;
    apply_event(&mut s, WsEvent::PostDeleted(gone));
    assert!(s.channel_posts["c1"].is_empty());
    assert!(!s.rich.contains_key("p1"));
}

#[test]
fn post_deleted_reply_unloaded_decrements_root_once() {
    let mut s = store();
    s.threads.insert(
        "r1".into(),
        crate::threads::ThreadInfo {
            reply_count: 3,
            ..Default::default()
        },
    );
    let mut reply = post("x1", "bob");
    reply.root_id = "r1".into();
    reply.delete_at = 0;
    apply_event(&mut s, WsEvent::PostDeleted(reply.clone()));
    apply_event(&mut s, WsEvent::PostDeleted(reply));
    assert_eq!(s.threads["r1"].reply_count, 2);
}

#[test]
fn edit_event_replaces_metadata_and_marks_edited() {
    let mut s = store();
    let file = FileInfo {
        id: "f1".into(),
        name: "a.png".into(),
        ..Default::default()
    };
    let mut p = post("p1", "bob");
    p.message = "old".into();
    p.metadata.files = vec![file.clone()];
    loaded(&mut s, p.clone());
    let mut edited = p;
    edited.message = "brand new text".into();
    edited.edit_at = 7;
    edited.update_at = 2_000_000;
    apply_event(&mut s, WsEvent::PostEdited(edited));
    let stored = &s.posts["p1"];
    assert_eq!(stored.edit_at, 7);
    assert_eq!(stored.metadata.files, [file]);
    assert!(format!("{:?}", s.rich["p1"]).contains("brand new text"));
}

#[test]
fn can_edit_rules() {
    let mut s = store();
    s.edit_limit_secs = -1;
    let now = 1_000_000 + 61_000;
    assert!(s.can_edit(&post("p", "me"), now));
    assert!(!s.can_edit(&post("p", "bob"), now));
    let mut sys = post("p", "me");
    sys.kind = "system_join_channel".into();
    assert!(!s.can_edit(&sys, now));
    let mut del = post("p", "me");
    del.delete_at = 5;
    assert!(!s.can_edit(&del, now));
    s.edit_limit_secs = 60;
    assert!(!s.can_edit(&post("p", "me"), 1_000_000 + 61_000));
    assert!(s.can_edit(&post("p", "me"), 1_000_000 + 59_000));
}

#[test]
fn can_delete_own_only() {
    let s = store();
    assert!(s.can_delete(&post("p", "me")));
    assert!(!s.can_delete(&post("p", "bob")));
    let mut sys = post("p", "me");
    sys.kind = "system_add_to_channel".into();
    assert!(!s.can_delete(&sys));
    let mut del = post("p", "me");
    del.delete_at = 3;
    assert!(!s.can_delete(&del));
}

#[test]
fn recent_emoji_note_moves_to_front_and_caps_20() {
    let mut s = store();
    s.note_recent_emoji("smile");
    s.note_recent_emoji("tada");
    let pref = s.note_recent_emoji("smile");
    assert_eq!(pref.category, "recent_emojis");
    assert_eq!(pref.name, "me");
    assert_eq!(pref.user_id, "me");
    assert_eq!(s.recent_emoji[0].name, "smile");
    assert_eq!(s.recent_emoji[0].usage_count, 2);
    assert_eq!(s.recent_emoji[1].name, "tada");
    let parsed: Vec<RecentEmoji> = serde_json::from_str(&pref.value).unwrap();
    assert_eq!(parsed, s.recent_emoji);
    for i in 0..25 {
        s.note_recent_emoji(&format!("e{i}"));
    }
    assert_eq!(s.recent_emoji.len(), 20);
    assert_eq!(s.recent_emoji[0].name, "e24");
}

#[test]
fn recent_emoji_pref_round_trips_and_feeds_quick_reactions() {
    let mut s = store();
    assert_eq!(s.quick_reactions(), ["+1", "smile", "white_check_mark"]);
    let pref = Preference {
        user_id: "me".into(),
        category: "recent_emojis".into(),
        name: "me".into(),
        value: r#"[{"name":"tada","usageCount":3},{"name":"eyes","usageCount":1},{"name":"x","usageCount":1},{"name":"y","usageCount":1}]"#.into(),
    };
    apply_event(&mut s, WsEvent::PreferencesChanged(vec![pref]));
    assert_eq!(s.quick_reactions(), ["tada", "eyes", "x"]);
}

#[test]
fn recent_emoji_bad_pref_is_absent() {
    let mut s = store();
    s.apply_recent_emoji_pref(&[Preference {
        user_id: "me".into(),
        category: "recent_emojis".into(),
        name: "me".into(),
        value: "not json".into(),
    }]);
    assert_eq!(s.quick_reactions(), ["+1", "smile", "white_check_mark"]);
    assert!(s.recent_emoji.is_empty());
}

#[test]
fn typing_expires_on_prune() {
    let mut t = TypingState::default();
    let t0 = Instant::now();
    let ttl = Duration::from_secs(5);
    t.apply("c1", "", "bob", t0, ttl);
    assert_eq!(t.next_expiry(), Some(t0 + ttl));
    assert!(!t.prune(t0 + Duration::from_secs(4)));
    assert_eq!(t.users("c1", Some("")), ["bob"]);
    assert!(t.prune(t0 + ttl));
    assert!(t.users("c1", Some("")).is_empty());
    assert_eq!(t.next_expiry(), None);
}

#[test]
fn typing_reapply_extends_and_keeps_order() {
    let mut t = TypingState::default();
    let t0 = Instant::now();
    let ttl = Duration::from_secs(5);
    t.apply("c1", "", "bob", t0, ttl);
    t.apply("c1", "", "amy", t0, ttl);
    t.apply("c1", "", "bob", t0 + Duration::from_secs(3), ttl);
    assert_eq!(t.users("c1", Some("")), ["bob", "amy"]);
    assert_eq!(t.next_expiry(), Some(t0 + ttl));
}

#[test]
fn typing_cleared_by_posted() {
    let mut s = store();
    s.channels.insert("c1".into(), Default::default());
    let now = Instant::now();
    let ttl = Duration::from_secs(5);
    s.typing.apply("c1", "", "bob", now, ttl);
    s.typing.apply("c1", "r1", "bob", now, ttl);
    let posted = |p: Post| WsEvent::Posted {
        post: p,
        mentions: vec![],
        team_id: String::new(),
        meta: Default::default(),
    };
    let mut reply = post("p2", "bob");
    reply.root_id = "r1".into();
    apply_event(&mut s, posted(reply));
    assert_eq!(s.typing.users("c1", Some("")), ["bob"]);
    assert!(s.typing.users("c1", Some("r1")).is_empty());
    apply_event(&mut s, posted(post("p1", "bob")));
    assert!(s.typing.users("c1", None).is_empty());
}

#[test]
fn typing_event_ignores_me_and_applies_others() {
    let mut s = store();
    let ev = |user: &str| WsEvent::Typing {
        channel_id: "c1".into(),
        parent_id: String::new(),
        user_id: user.into(),
    };
    apply_event(&mut s, ev("me"));
    assert!(s.typing.users("c1", None).is_empty());
    apply_event(&mut s, ev("bob"));
    assert_eq!(s.typing.users("c1", None), ["bob"]);
}

#[test]
fn typing_users_inline_includes_threads() {
    let mut t = TypingState::default();
    let now = Instant::now();
    let ttl = Duration::from_secs(5);
    t.apply("c1", "r1", "amy", now, ttl);
    t.apply("c1", "", "bob", now, ttl);
    t.apply("c2", "", "cat", now, ttl);
    assert_eq!(t.users("c1", None), ["amy", "bob"]);
    assert_eq!(t.users("c1", Some("")), ["bob"]);
    assert_eq!(t.users("c1", Some("r1")), ["amy"]);
}

#[test]
fn config_parsing_defaults() {
    let mut s = store();
    s.apply_client_config(&ClientConfig::default());
    assert_eq!(s.edit_limit_secs, -1);
    assert!(s.typing_enabled);
    assert_eq!(s.typing_interval, Duration::from_secs(5));
    assert_eq!(Store::default().typing_interval, Duration::from_secs(5));
    s.apply_client_config(&ClientConfig {
        post_edit_time_limit: "300".into(),
        enable_user_typing_messages: "false".into(),
        typing_interval_ms: "2000".into(),
        ..Default::default()
    });
    assert_eq!(s.edit_limit_secs, 300);
    assert!(!s.typing_enabled);
    assert_eq!(s.typing_interval, Duration::from_secs(2));
    s.apply_client_config(&ClientConfig {
        post_edit_time_limit: "x".into(),
        typing_interval_ms: "0".into(),
        ..Default::default()
    });
    assert_eq!(s.edit_limit_secs, -1);
    assert_eq!(s.typing_interval, Duration::from_secs(5));
}
