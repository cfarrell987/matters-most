//! Thread events and replies.

use super::*;

fn thread_event(team_id: &str, id: &str) -> WsEvent {
    WsEvent::ThreadUpdated {
        team_id: team_id.into(),
        thread: mm_api::UserThread {
            id: id.into(),
            reply_count: 4,
            last_reply_at: 200,
            post: post(id, "c1", "bob"),
            ..Default::default()
        },
    }
}

#[test]
fn thread_event_for_other_team_is_ignored() {
    let mut s = store();
    assert!(apply_event(&mut s, thread_event("t2", "r1")).is_empty());
    assert!(!s.threads.contains_key("r1"));
    let follow = |team: &str| WsEvent::ThreadFollowChanged {
        team_id: team.into(),
        thread_id: "r2".into(),
        following: true,
        reply_count: 3,
    };
    assert!(apply_event(&mut s, follow("t2")).is_empty());
    assert!(!s.threads.contains_key("r2"));
    let read = |team: &str| WsEvent::ThreadReadChanged {
        team_id: team.into(),
        thread_id: None,
        timestamp: 900,
        unread_replies: 0,
        unread_mentions: 0,
    };
    apply_event(&mut s, thread_event("t1", "r1"));
    s.threads.get_mut("r1").unwrap().unread_replies = 2;
    apply_event(&mut s, read("t2"));
    assert_eq!(s.threads["r1"].unread_replies, 2);

    // The current team, or none, applies.
    apply_event(&mut s, read(""));
    assert_eq!(s.threads["r1"].unread_replies, 0);
    apply_event(&mut s, follow("t1"));
    assert_eq!(s.threads["r2"].following, Some(true));
    apply_event(&mut s, thread_event("", "r3"));
    assert_eq!(s.threads["r3"].reply_count, 4);
}

#[test]
fn reply_posted_updates_thread_summary() {
    let mut s = store();
    s.focused = false;
    s.apply_thread_fields(&Post {
        reply_count: 1,
        last_reply_at: 20,
        ..post("r1", "c2", "amy")
    });
    let reply = Post {
        root_id: "r1".into(),
        ..post("p1", "c2", "bob")
    };
    apply_event(&mut s, posted(reply.clone(), "t1"));
    let info = &s.threads["r1"];
    assert_eq!((info.reply_count, info.last_reply_at), (2, 100));
    assert_eq!(info.participants, ["bob"]);
    // The same event again is not counted twice.
    apply_event(&mut s, posted(reply.clone(), "t1"));
    assert_eq!(s.threads["r1"].reply_count, 2);

    // Deleting the reply takes it back off, once.
    let deleted = Post {
        update_at: 300,
        delete_at: 300,
        ..reply
    };
    apply_event(&mut s, WsEvent::PostDeleted(deleted.clone()));
    assert_eq!(s.threads["r1"].reply_count, 1);
    apply_event(&mut s, WsEvent::PostDeleted(deleted));
    assert_eq!(s.threads["r1"].reply_count, 1);
}

#[test]
fn reply_to_open_thread_while_focused_marks_it_read() {
    let mut s = store();
    s.open_thread = Some("r1".into());
    let reply = |id: &str, user: &str| Post {
        root_id: "r1".into(),
        ..post(id, "c2", user)
    };
    let fx = no_notify(apply_event(&mut s, posted(reply("p1", "bob"), "t1")));
    assert_eq!(
        fx,
        [
            Effect::FetchMissingUsers,
            Effect::MarkThreadRead("r1".into())
        ]
    );
    // My own reply, a reply elsewhere, or an unfocused window: no.
    let fx = no_notify(apply_event(&mut s, posted(reply("p2", "me"), "t1")));
    assert_eq!(fx, [Effect::FetchMissingUsers]);
    let other = Post {
        root_id: "r9".into(),
        ..post("p3", "c2", "bob")
    };
    assert_eq!(
        apply_event(&mut s, posted(other, "t1")),
        [Effect::FetchMissingUsers]
    );
    s.focused = false;
    let fx = no_notify(apply_event(&mut s, posted(reply("p4", "bob"), "t1")));
    assert_eq!(fx, [Effect::FetchMissingUsers]);
}

#[test]
fn thread_events_ask_for_unknown_roots_and_stale_totals() {
    let mut s = store();
    let follow = |id: &str| WsEvent::ThreadFollowChanged {
        team_id: "t1".into(),
        thread_id: id.into(),
        following: true,
        reply_count: 3,
    };
    // No inbox (Inline mode): nothing to show it in.
    assert!(apply_event(&mut s, follow("r1")).is_empty());
    s.apply_inbox_page("t1", mm_api::UserThreadList::default(), true);
    assert_eq!(
        apply_event(&mut s, follow("r2")),
        [Effect::FetchThread("r2".into())]
    );
    // A known root needs no fetch; an unfollow neither.
    s.upsert_post(post("r3", "c1", "bob"));
    assert!(apply_event(&mut s, follow("r3")).is_empty());
    let unfollow = WsEvent::ThreadFollowChanged {
        team_id: "t1".into(),
        thread_id: "r4".into(),
        following: false,
        reply_count: 1,
    };
    assert!(apply_event(&mut s, unfollow).is_empty());
    // A thread event without its root post.
    let bare = WsEvent::ThreadUpdated {
        team_id: "t1".into(),
        thread: mm_api::UserThread {
            id: "r5".into(),
            reply_count: 2,
            ..Default::default()
        },
    };
    assert_eq!(
        apply_event(&mut s, bare),
        [Effect::FetchThread("r5".into())]
    );

    // Read elsewhere: a listed thread adjusts the totals itself; one not
    // listed (on a later page) leaves them stale.
    let read = |id: &str| WsEvent::ThreadReadChanged {
        team_id: "t1".into(),
        thread_id: Some(id.into()),
        timestamp: 900,
        unread_replies: 0,
        unread_mentions: 0,
    };
    assert!(apply_event(&mut s, read("r3")).is_empty());
    assert_eq!(
        apply_event(&mut s, read("r_later")),
        [Effect::RefreshThreadTotals]
    );
}
