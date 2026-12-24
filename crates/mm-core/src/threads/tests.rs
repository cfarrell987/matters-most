use mm_api::{Post, PostList, User, UserThread, UserThreadList, WsEvent};

use super::*;
use crate::events::apply_event;
use crate::store::Store;

fn user(id: &str) -> User {
    User {
        id: id.into(),
        username: format!("{id}name"),
        ..Default::default()
    }
}

fn root(id: &str, at: i64) -> Post {
    Post {
        id: id.into(),
        channel_id: "c1".into(),
        user_id: "amy".into(),
        create_at: at,
        update_at: at,
        message: id.into(),
        ..Default::default()
    }
}

fn reply(id: &str, root_id: &str, user_id: &str, at: i64) -> Post {
    Post {
        id: id.into(),
        channel_id: "c1".into(),
        user_id: user_id.into(),
        root_id: root_id.into(),
        create_at: at,
        update_at: at,
        message: id.into(),
        ..Default::default()
    }
}

fn list(posts: Vec<Post>) -> PostList {
    let mut list = PostList::default();
    for p in posts {
        list.order.push(p.id.clone());
        list.posts.insert(p.id.clone(), p);
    }
    list
}

fn user_thread(id: &str, last_reply_at: i64) -> UserThread {
    UserThread {
        id: id.into(),
        reply_count: 2,
        last_reply_at,
        last_viewed_at: 5,
        unread_replies: 1,
        unread_mentions: 0,
        participants: vec![user("bob"), user("cat")],
        post: root(id, 1),
        ..Default::default()
    }
}

fn ids(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

#[test]
fn fetched_root_sets_summary_and_participants() {
    let mut s = Store::default();
    let mut r = root("r1", 10);
    r.reply_count = 2;
    r.last_reply_at = 30;
    r.is_following = Some(true);
    // The server lists participants oldest first.
    r.participants = vec![user("bob"), user("cat")];
    s.merge_post_list("c1", list(vec![r, root("plain", 11)]));
    let info = &s.threads["r1"];
    assert_eq!((info.reply_count, info.last_reply_at), (2, 30));
    assert_eq!(info.following, Some(true));
    assert_eq!(ids(&info.participants), ["cat", "bob"]);
    assert_eq!(s.users["bob"].username, "bobname");
    assert!(s.users.contains_key("cat"));
    // A root without replies gets no summary.
    assert!(!s.threads.contains_key("plain"));

    // A later fetch without participants or follow state keeps both.
    let mut again = root("r1", 10);
    again.reply_count = 3;
    again.last_reply_at = 40;
    s.merge_post_list("c1", list(vec![again]));
    let info = &s.threads["r1"];
    assert_eq!((info.reply_count, info.last_reply_at), (3, 40));
    assert_eq!(info.following, Some(true));
    assert_eq!(ids(&info.participants), ["cat", "bob"]);
}

#[test]
fn live_reply_increments_root_and_adds_participant_first() {
    let mut s = Store::default();
    let mut r = root("r1", 10);
    r.reply_count = 1;
    r.last_reply_at = 20;
    r.participants = vec![user("bob"), user("cat")];
    s.merge_thread("r1", list(vec![r, reply("a", "r1", "cat", 20)]));
    assert_eq!(ids(&s.thread_posts["r1"]), ["a"]);

    let p = reply("b", "r1", "bob", 50);
    s.upsert_post(p.clone());
    s.apply_reply(&p, 1);
    let info = &s.threads["r1"];
    assert_eq!((info.reply_count, info.last_reply_at), (2, 50));
    // bob moves to the front, without a duplicate.
    assert_eq!(ids(&info.participants), ["bob", "cat"]);
    assert_eq!(ids(&s.thread_posts["r1"]), ["a", "b"]);

    let p = reply("c", "r1", "dan", 40);
    s.apply_reply(&p, 1);
    assert_eq!(s.threads["r1"].last_reply_at, 50);
    assert_eq!(ids(&s.threads["r1"].participants), ["dan", "bob", "cat"]);
    // Kept in create_at order.
    assert_eq!(ids(&s.thread_posts["r1"]), ["a", "c", "b"]);
}

#[test]
fn deleted_reply_decrements_and_leaves_pane_list() {
    let mut s = Store::default();
    let mut r = root("r1", 10);
    r.reply_count = 2;
    r.last_reply_at = 30;
    s.merge_thread(
        "r1",
        list(vec![
            r,
            reply("a", "r1", "bob", 20),
            reply("b", "r1", "cat", 30),
        ]),
    );
    s.open_thread = Some("r1".into());
    assert_eq!(ids(&s.thread_posts["r1"]), ["a", "b"]);

    s.apply_reply(&reply("b", "r1", "cat", 30), -1);
    assert_eq!(s.threads["r1"].reply_count, 1);
    // The last reply is now the earlier one.
    assert_eq!(s.threads["r1"].last_reply_at, 20);
    assert_eq!(ids(&s.thread_posts["r1"]), ["a"]);
    assert_eq!(s.open_thread.as_deref(), Some("r1"));

    // Never below zero.
    s.apply_reply(&reply("a", "r1", "bob", 20), -1);
    s.apply_reply(&reply("a", "r1", "bob", 20), -1);
    assert_eq!(s.threads["r1"].reply_count, 0);
}

#[test]
fn deleted_root_closes_open_thread() {
    let mut s = Store::default();
    let mut r = root("r1", 10);
    r.reply_count = 1;
    s.merge_thread("r1", list(vec![r, reply("a", "r1", "bob", 20)]));
    s.inbox = Some(Inbox {
        team_id: "t1".into(),
        order: vec!["r1".into()],
        available: true,
        ..Default::default()
    });
    s.open_thread = Some("r1".into());
    s.remove_thread("r1");
    assert!(!s.threads.contains_key("r1"));
    assert!(!s.thread_posts.contains_key("r1"));
    assert_eq!(s.open_thread, None);
    assert!(s.inbox.as_ref().unwrap().order.is_empty());

    // Another thread being open is left alone.
    s.open_thread = Some("r2".into());
    s.remove_thread("r1");
    assert_eq!(s.open_thread.as_deref(), Some("r2"));
}

#[test]
fn reply_to_unknown_root_creates_summary_without_root_post() {
    let mut s = Store::default();
    let p = reply("a", "old", "bob", 70);
    s.upsert_post(p.clone());
    s.apply_reply(&p, 1);
    let info = &s.threads["old"];
    assert_eq!((info.reply_count, info.last_reply_at), (1, 70));
    assert_eq!(ids(&info.participants), ["bob"]);
    assert!(!s.posts.contains_key("old"));
    // The thread was never loaded, so there is no partial reply list.
    assert!(!s.thread_posts.contains_key("old"));
    // A root post is ignored.
    s.apply_reply(&root("r9", 1), 1);
    assert!(!s.threads.contains_key("r9"));
}

#[test]
fn user_thread_places_inbox_by_last_reply_desc() {
    let mut s = Store::default();
    s.apply_inbox_page("t1", UserThreadList::default(), true);
    s.apply_user_thread(&user_thread("a", 100));
    s.apply_user_thread(&user_thread("b", 300));
    s.apply_user_thread(&user_thread("c", 200));
    assert_eq!(ids(&s.inbox.as_ref().unwrap().order), ["b", "c", "a"]);
    // A new reply to "a" moves it to the top, once.
    s.apply_user_thread(&user_thread("a", 400));
    assert_eq!(ids(&s.inbox.as_ref().unwrap().order), ["a", "b", "c"]);

    let info = &s.threads["a"];
    assert_eq!(
        (
            info.reply_count,
            info.last_reply_at,
            info.last_viewed_at,
            info.unread_replies
        ),
        (2, 400, 5, 1)
    );
    assert_eq!(info.following, Some(true));
    assert_eq!(ids(&info.participants), ["cat", "bob"]);
    assert!(s.users.contains_key("cat"));
    // The root post is stored, but not added to the channel's rows.
    assert!(s.posts.contains_key("a") && s.rich.contains_key("a"));
    assert!(s.channel_posts.get("c1").is_none_or(Vec::is_empty));

    // A deleted thread leaves the inbox.
    let mut gone = user_thread("b", 300);
    gone.delete_at = 9;
    s.apply_user_thread(&gone);
    assert_eq!(ids(&s.inbox.as_ref().unwrap().order), ["a", "c"]);
    assert!(!s.threads.contains_key("b"));
}

#[test]
fn inbox_page_appends_and_marks_exhausted_on_short_page() {
    let mut s = Store::default();
    let page = |range: std::ops::Range<i64>| UserThreadList {
        total: 30,
        total_unread_threads: 4,
        total_unread_mentions: 2,
        threads: range
            .map(|i| user_thread(&format!("t{i:02}"), 1000 - i))
            .collect(),
    };
    s.apply_inbox_page("t1", page(0..INBOX_PAGE_SIZE as i64), true);
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(inbox.team_id, "t1");
    assert!(inbox.available);
    assert!(!inbox.exhausted);
    assert_eq!(inbox.order.len(), INBOX_PAGE_SIZE as usize);
    assert_eq!(
        (inbox.total_unread_threads, inbox.total_unread_mentions),
        (4, 2)
    );

    s.apply_inbox_page("t1", page(INBOX_PAGE_SIZE as i64..30), false);
    let inbox = s.inbox.as_ref().unwrap();
    assert!(inbox.exhausted);
    assert_eq!(inbox.order.len(), 30);
    assert_eq!(inbox.order[0], "t00");
    assert_eq!(inbox.order[29], "t29");

    // A first page starts over.
    s.apply_inbox_page("t1", page(0..2), true);
    assert_eq!(ids(&s.inbox.as_ref().unwrap().order), ["t00", "t01"]);
    // So does a page for another team.
    s.apply_inbox_page("t2", page(5..6), false);
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(
        (inbox.team_id.as_str(), ids(&inbox.order)),
        ("t2", vec!["t05"])
    );
}

#[test]
fn thread_read_zeroes_counts_and_all_variant_zeroes_every_thread() {
    let mut s = Store::default();
    let mut list = UserThreadList {
        total_unread_threads: 2,
        total_unread_mentions: 3,
        ..Default::default()
    };
    let mut a = user_thread("a", 100);
    a.unread_replies = 2;
    a.unread_mentions = 1;
    let mut b = user_thread("b", 200);
    b.unread_replies = 4;
    b.unread_mentions = 2;
    list.threads = vec![a, b];
    s.apply_inbox_page("t1", list, true);

    s.apply_thread_read(Some("a"), 0, 0, 500);
    let a = &s.threads["a"];
    assert_eq!(
        (a.unread_replies, a.unread_mentions, a.last_viewed_at),
        (0, 0, 500)
    );
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(
        (inbox.total_unread_threads, inbox.total_unread_mentions),
        (1, 2)
    );
    // Marked unread again (from another client).
    s.apply_thread_read(Some("a"), 1, 1, 400);
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(
        (inbox.total_unread_threads, inbox.total_unread_mentions),
        (2, 3)
    );
    // An unknown thread is ignored.
    s.apply_thread_read(Some("zzz"), 0, 0, 600);
    assert!(!s.threads.contains_key("zzz"));

    s.apply_thread_read(None, 0, 0, 900);
    for id in ["a", "b"] {
        let t = &s.threads[id];
        assert_eq!(
            (t.unread_replies, t.unread_mentions, t.last_viewed_at),
            (0, 0, 900),
            "{id}"
        );
    }
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(
        (inbox.total_unread_threads, inbox.total_unread_mentions),
        (0, 0)
    );
}

#[test]
fn follow_changed_updates_flag_and_count() {
    let mut s = Store::default();
    let mut list = UserThreadList {
        total_unread_threads: 1,
        total_unread_mentions: 1,
        ..Default::default()
    };
    let mut a = user_thread("a", 100);
    a.unread_mentions = 1;
    list.threads = vec![a, user_thread("b", 50)];
    s.apply_inbox_page("t1", list, true);

    s.apply_follow("a", false, 7);
    assert_eq!(s.threads["a"].following, Some(false));
    assert_eq!(s.threads["a"].reply_count, 7);
    // Unfollowed threads leave the inbox and its totals.
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(ids(&inbox.order), ["b"]);
    assert_eq!(
        (inbox.total_unread_threads, inbox.total_unread_mentions),
        (0, 0)
    );

    s.apply_follow("a", true, 8);
    assert_eq!(s.threads["a"].following, Some(true));
    assert_eq!(ids(&s.inbox.as_ref().unwrap().order), ["a", "b"]);

    // A thread this store has never seen gets a summary.
    s.apply_follow("new", true, 3);
    assert_eq!(s.threads["new"].reply_count, 3);
}

#[test]
fn clear_loaded_posts_empties_lists() {
    let mut s = Store::default();
    let mut r = root("r1", 10);
    r.reply_count = 1;
    s.merge_post_list("c1", list(vec![r.clone()]));
    s.merge_thread("r1", list(vec![r, reply("a", "r1", "bob", 20)]));
    s.counted_posts.insert("a".into());
    s.users.insert("bob".into(), user("bob"));
    s.apply_inbox_page("t1", UserThreadList::default(), true);
    s.clear_loaded_posts();
    assert!(s.channel_posts.is_empty());
    assert!(s.thread_posts.is_empty());
    assert!(s.posts.is_empty());
    assert!(s.rich.is_empty());
    assert!(s.counted_posts.contains("a"));
    assert!(s.threads.contains_key("r1"));
    assert!(s.users.contains_key("bob"));
    assert!(s.inbox.is_some());
}

#[test]
fn merge_thread_keeps_replies_out_of_channel_rows() {
    let mut s = Store::default();
    s.merge_post_list("c1", list(vec![root("x", 5)]));
    let mut r = root("r1", 10);
    r.reply_count = 2;
    s.merge_thread(
        "r1",
        list(vec![
            reply("b", "r1", "cat", 30),
            r,
            reply("a", "r1", "bob", 20),
        ]),
    );
    assert_eq!(ids(&s.thread_posts["r1"]), ["a", "b"]);
    assert_eq!(s.threads["r1"].reply_count, 2);
    assert!(s.posts.contains_key("a") && s.rich.contains_key("b"));
    assert_eq!(ids(&s.channel_posts["c1"]), ["x"]);
    // Deleted replies in a refetch leave the list.
    let mut gone = reply("a", "r1", "bob", 20);
    gone.update_at = 99;
    gone.delete_at = 99;
    s.merge_thread("r1", list(vec![gone]));
    assert_eq!(ids(&s.thread_posts["r1"]), ["b"]);
}

#[test]
fn thread_update_moves_inbox_totals() {
    let mut s = Store::default();
    let mut read = user_thread("a", 100);
    read.unread_replies = 0;
    s.apply_inbox_page(
        "t1",
        UserThreadList {
            threads: vec![read],
            ..Default::default()
        },
        true,
    );
    let totals = |s: &Store| {
        let i = s.inbox.as_ref().unwrap();
        (i.total_unread_threads, i.total_unread_mentions)
    };
    assert_eq!(totals(&s), (0, 0));
    // A new reply mentioning me, then another.
    let mut update = user_thread("a", 200);
    update.unread_replies = 1;
    update.unread_mentions = 1;
    s.apply_user_thread(&update);
    assert_eq!(totals(&s), (1, 1));
    update.unread_replies = 2;
    s.apply_user_thread(&update);
    assert_eq!(totals(&s), (1, 1));
    // A new thread in the inbox adds its counts.
    s.apply_user_thread(&user_thread("b", 300));
    assert_eq!(totals(&s), (2, 1));
}

fn updated(id: &str) -> WsEvent {
    WsEvent::ThreadUpdated {
        team_id: "t1".into(),
        thread: UserThread {
            reply_count: 4,
            ..user_thread(id, 200)
        },
    }
}

fn store_in_team() -> Store {
    Store {
        current_team: Some("t1".into()),
        ..Default::default()
    }
}

#[test]
fn deleted_root_event_drops_thread_and_closes_pane() {
    let mut s = store_in_team();
    apply_event(&mut s, updated("r1"));
    s.open_thread = Some("r1".into());
    let deleted = Post {
        update_at: 300,
        delete_at: 300,
        ..root("r1", 1)
    };
    apply_event(&mut s, WsEvent::PostDeleted(deleted));
    assert!(!s.threads.contains_key("r1"));
    assert_eq!(s.open_thread, None);
}

#[test]
fn edited_root_event_refreshes_thread_fields() {
    let mut s = store_in_team();
    apply_event(&mut s, updated("r1"));
    assert_eq!(s.threads["r1"].reply_count, 4);
    let edited = Post {
        update_at: 300,
        reply_count: 6,
        last_reply_at: 250,
        ..root("r1", 1)
    };
    apply_event(&mut s, WsEvent::PostEdited(edited));
    assert_eq!(s.threads["r1"].reply_count, 6);
    // An edit event without thread fields keeps the summary.
    let bare = Post {
        update_at: 400,
        ..root("r1", 1)
    };
    apply_event(&mut s, WsEvent::PostEdited(bare));
    assert_eq!(s.threads["r1"].reply_count, 6);
}

#[test]
fn deleted_reply_of_unknown_root_creates_no_summary() {
    let mut s = Store::default();
    s.apply_reply(&reply("a", "r_gone", "bob", 20), -1);
    assert!(!s.threads.contains_key("r_gone"));
}

#[test]
fn totals_only_response_sets_totals_of_the_same_team() {
    let mut s = Store::default();
    // No inbox: nothing to update.
    s.apply_inbox_totals("t1", 3, 1);
    assert!(s.inbox.is_none());
    s.apply_inbox_page("t1", UserThreadList::default(), true);
    s.apply_inbox_totals("t1", 3, 1);
    let inbox = s.inbox.as_ref().unwrap();
    assert_eq!(
        (inbox.total_unread_threads, inbox.total_unread_mentions),
        (3, 1)
    );
    assert!(inbox.order.is_empty() && inbox.available);
    // Another team's totals are ignored.
    s.apply_inbox_totals("t2", 9, 9);
    assert_eq!(s.inbox.as_ref().unwrap().total_unread_threads, 3);
}

#[test]
fn thread_membership_updates_info_without_joining_the_inbox() {
    let mut s = Store::default();
    s.apply_inbox_page("t1", UserThreadList::default(), true);
    s.apply_thread_membership(&user_thread("a", 100));
    let info = &s.threads["a"];
    assert_eq!(info.following, Some(true));
    assert_eq!((info.reply_count, info.unread_replies), (2, 1));
    assert_eq!(ids(&info.participants), ["cat", "bob"]);
    assert!(s.inbox.as_ref().unwrap().order.is_empty());
    assert_eq!(s.inbox.as_ref().unwrap().total_unread_threads, 0);
    // An explicit `is_following` wins.
    let mut unfollowed = user_thread("b", 100);
    unfollowed.post.is_following = Some(false);
    s.apply_thread_membership(&unfollowed);
    assert_eq!(s.threads["b"].following, Some(false));
    // A thread the inbox lists is updated as an inbox item.
    s.apply_user_thread(&user_thread("c", 100));
    s.apply_thread_membership(&user_thread("c", 300));
    assert_eq!(s.threads["c"].last_reply_at, 300);
    assert_eq!(ids(&s.inbox.as_ref().unwrap().order), ["c"]);
    // Without an inbox (Inline mode) nothing is created.
    let mut s = Store::default();
    s.apply_thread_membership(&user_thread("a", 100));
    assert!(s.inbox.is_none());
    assert_eq!(s.threads["a"].following, Some(true));
}

#[test]
fn no_membership_means_not_following() {
    let mut s = Store::default();
    s.mark_not_following("a");
    assert_eq!(s.threads["a"].following, Some(false));
}
