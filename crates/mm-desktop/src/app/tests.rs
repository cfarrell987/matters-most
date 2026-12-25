use super::*;
use tokio::sync::mpsc::{self, UnboundedReceiver};

fn logged_in_view() -> ViewModel {
    ViewModel {
        session: SessionState::LoggedIn {
            username: "alice".into(),
        },
        connection: ConnState::Connected,
        open_channel: Some("c1".into()),
        ..starting_view()
    }
}

/// Delivers a view that differs from the current one only in `session`.
fn set_session(app: &mut App, session: SessionState) {
    let view = ViewModel {
        session,
        ..(*app.view).clone()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
}

fn app_with(view: ViewModel) -> (App, UnboundedReceiver<Intent>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new();
    let _ = app.update(Message::EngineReady(tx));
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    // Drop the focus state a signed-in view resends.
    while rx.try_recv().is_ok() {}
    (app, rx)
}

#[test]
fn draft_kept_until_send_ok() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("hello".into()));
    while rx.try_recv().is_ok() {}
    let _ = app.update(Message::DraftSubmit);

    match rx.try_recv() {
        Ok(Intent::Send {
            channel_id, text, ..
        }) => {
            assert_eq!(channel_id, "c1");
            assert_eq!(text, "hello");
        }
        other => panic!("expected Send, got {other:?}"),
    }
    assert_eq!(app.in_flight.as_deref(), Some("hello"));
    assert_eq!(app.draft, "hello");

    let _ = app.update(Message::Engine(Output::SendOk { root_id: None }));
    assert_eq!(app.in_flight, None);
    assert_eq!(app.draft, "");
}

#[test]
fn send_failed_restores_text_into_empty_draft() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("hello".into()));
    let _ = app.update(Message::DraftSubmit);
    let _ = app.update(Message::DraftChanged(String::new()));

    let _ = app.update(Message::Engine(Output::SendFailed {
        text: "hello".into(),
        error: "boom".into(),
        root_id: None,
    }));
    assert_eq!(app.in_flight, None);
    assert_eq!(app.draft, "hello");
    assert_eq!(app.send_error.as_deref(), Some("boom"));

    // A non-empty draft is left alone.
    let _ = app.update(Message::DraftChanged("newer".into()));
    let _ = app.update(Message::Engine(Output::SendFailed {
        text: "hello".into(),
        error: "boom".into(),
        root_id: None,
    }));
    assert_eq!(app.draft, "newer");
}

#[test]
fn blank_draft_does_not_send() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("   \n ".into()));
    while rx.try_recv().is_ok() {}
    let _ = app.update(Message::DraftSubmit);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.in_flight, None);
}

#[test]
fn login_submit_sends_intent_and_clears_password() {
    let view = ViewModel {
        session: SessionState::LoggedOut { notice: None },
        ..starting_view()
    };
    let (mut app, mut rx) = app_with(view);
    let _ = app.update(Message::LoginServer("https://mm.example.com".into()));
    let _ = app.update(Message::LoginUser("alice".into()));
    let _ = app.update(Message::LoginPassword("hunter2".into()));
    let _ = app.update(Message::LoginSubmit);

    match rx.try_recv() {
        Ok(Intent::Login {
            server,
            login_id,
            password,
            mfa,
        }) => {
            assert_eq!(server, "https://mm.example.com");
            assert_eq!(login_id, "alice");
            assert_eq!(password, "hunter2");
            assert_eq!(mfa, None);
        }
        other => panic!("expected Login, got {:?}", other.map(|_| "other intent")),
    }
    assert_eq!(app.login.server, "https://mm.example.com");
    assert_eq!(app.login.login_id, "alice");

    // Kept while the attempt runs (an MFA prompt may need it again).
    set_session(&mut app, SessionState::LoggingIn);
    assert_eq!(app.login.password, "hunter2");
    // Cleared once the session leaves LoggingIn / MfaNeeded.
    set_session(
        &mut app,
        SessionState::LoggedOut {
            notice: Some("Wrong username or password".into()),
        },
    );
    assert_eq!(app.login.password, "");
}

#[test]
fn mfa_submit_reuses_password() {
    let view = ViewModel {
        session: SessionState::LoggedOut { notice: None },
        ..starting_view()
    };
    let (mut app, mut rx) = app_with(view);
    let _ = app.update(Message::LoginServer("https://mm.example.com".into()));
    let _ = app.update(Message::LoginUser("alice".into()));
    let _ = app.update(Message::LoginPassword("hunter2".into()));
    let _ = app.update(Message::LoginSubmit);
    assert!(matches!(rx.try_recv(), Ok(Intent::Login { mfa: None, .. })));

    set_session(&mut app, SessionState::LoggingIn);
    set_session(&mut app, SessionState::MfaNeeded);
    let _ = app.update(Message::LoginMfa("123456".into()));
    let _ = app.update(Message::LoginSubmit);
    match rx.try_recv() {
        Ok(Intent::Login { password, mfa, .. }) => {
            assert_eq!(password, "hunter2");
            assert_eq!(mfa.as_deref(), Some("123456"));
        }
        _ => panic!("expected Login"),
    }
    assert_eq!(app.login.mfa, "");

    set_session(&mut app, SessionState::LoggingIn);
    assert_eq!(app.login.password, "hunter2");
    set_session(
        &mut app,
        SessionState::LoggedIn {
            username: "alice".into(),
        },
    );
    assert_eq!(app.login.password, "");
}

#[test]
fn category_click_sends_toggle_intent() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::CategoryClicked("cat1".into()));
    assert!(matches!(rx.try_recv(), Ok(Intent::ToggleCategory(c)) if c == "cat1"));
}

#[test]
fn focus_change_sends_intent_once() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::WindowFocus(true));
    assert!(rx.try_recv().is_err());
    let _ = app.update(Message::WindowFocus(false));
    let _ = app.update(Message::WindowFocus(false));
    assert!(matches!(rx.try_recv(), Ok(Intent::WindowFocused(false))));
    assert!(rx.try_recv().is_err());
    let _ = app.update(Message::WindowFocus(true));
    assert!(matches!(rx.try_recv(), Ok(Intent::WindowFocused(true))));
}

#[test]
fn failed_focus_send_does_not_update_focus_state() {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new();
    let _ = app.update(Message::EngineReady(tx));
    drop(rx);
    let _ = app.update(Message::WindowFocus(false));
    assert!(app.focused, "the engine never heard about the change");
}

#[test]
fn focus_resent_when_session_becomes_logged_in() {
    let view = ViewModel {
        session: SessionState::LoggedOut { notice: None },
        ..starting_view()
    };
    let (mut app, mut rx) = app_with(view);
    let _ = app.update(Message::WindowFocus(false));
    assert!(matches!(rx.try_recv(), Ok(Intent::WindowFocused(false))));
    // Signing in resets the engine's focus to true: tell it again.
    set_session(
        &mut app,
        SessionState::LoggedIn {
            username: "alice".into(),
        },
    );
    assert!(matches!(rx.try_recv(), Ok(Intent::WindowFocused(false))));
    assert!(rx.try_recv().is_err());
    // Further views while signed in don't resend it.
    let _ = app.update(Message::Engine(Output::View(Arc::new(logged_in_view()))));
    assert!(rx.try_recv().is_err());
}

#[test]
fn login_prefills_server_from_last_server() {
    let view = ViewModel {
        session: SessionState::LoggedOut { notice: None },
        last_server: Some("https://mm.example.com".into()),
        ..starting_view()
    };
    let (mut app, _rx) = app_with(view);
    assert_eq!(app.login.server, "https://mm.example.com");

    // A server the user typed is not overwritten.
    let _ = app.update(Message::LoginServer("https://other".into()));
    let view = ViewModel {
        last_server: Some("https://mm.example.com".into()),
        ..(*app.view).clone()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert_eq!(app.login.server, "https://other");
}

#[test]
fn sign_out_from_connecting_screen_sends_logout() {
    let (mut app, mut rx) = app_with(starting_view());
    let _ = app.update(Message::LogoutClicked);
    assert!(matches!(rx.try_recv(), Ok(Intent::Logout)));
}

#[test]
fn leaving_logged_in_resets_compose_state() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("hello".into()));
    let _ = app.update(Message::DraftSubmit);
    let _ = app.update(Message::ScrolledToTop);
    app.send_error = Some("boom".into());

    set_session(&mut app, SessionState::LoggedOut { notice: None });
    assert_eq!(app.draft, "");
    assert_eq!(app.in_flight, None);
    assert_eq!(app.send_error, None);
    assert!(!app.load_older_pending);
}

#[test]
fn channel_switch_clears_send_error() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("hello".into()));
    let _ = app.update(Message::DraftSubmit);
    let _ = app.update(Message::Engine(Output::SendFailed {
        text: "hello".into(),
        error: "boom".into(),
        root_id: None,
    }));
    // A view for the same channel keeps it.
    let _ = app.update(Message::Engine(Output::View(Arc::new(logged_in_view()))));
    assert_eq!(app.send_error.as_deref(), Some("boom"));

    let other = ViewModel {
        open_channel: Some("c2".into()),
        ..logged_in_view()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(other))));
    assert_eq!(app.send_error, None);
}

#[test]
fn send_ok_keeps_draft_edited_while_sending() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("hello".into()));
    let _ = app.update(Message::DraftSubmit);
    let _ = app.update(Message::DraftChanged("hello again".into()));
    let _ = app.update(Message::Engine(Output::SendOk { root_id: None }));
    assert_eq!(app.draft, "hello again");
    assert_eq!(app.in_flight, None);
}

#[test]
fn login_submit_includes_mfa_when_needed() {
    let view = ViewModel {
        session: SessionState::MfaNeeded,
        ..starting_view()
    };
    let (mut app, mut rx) = app_with(view);
    let _ = app.update(Message::LoginServer("https://mm.example.com".into()));
    let _ = app.update(Message::LoginUser("alice".into()));
    let _ = app.update(Message::LoginPassword("hunter2".into()));
    let _ = app.update(Message::LoginMfa("123456".into()));
    let _ = app.update(Message::LoginSubmit);

    match rx.try_recv() {
        Ok(Intent::Login { mfa, .. }) => assert_eq!(mfa.as_deref(), Some("123456")),
        _ => panic!("expected Login"),
    }
}

#[test]
fn login_submit_ignored_while_logging_in() {
    let view = ViewModel {
        session: SessionState::LoggingIn,
        ..starting_view()
    };
    let (mut app, mut rx) = app_with(view);
    let _ = app.update(Message::LoginPassword("hunter2".into()));
    let _ = app.update(Message::LoginSubmit);
    assert!(rx.try_recv().is_err());
}

#[test]
fn scrolled_to_top_sends_load_older_once() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::ScrolledToTop);
    let _ = app.update(Message::ScrolledToTop);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadOlder)));
    assert!(rx.try_recv().is_err());

    let _ = app.update(Message::Engine(Output::View(Arc::new(logged_in_view()))));
    let _ = app.update(Message::ScrolledToTop);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadOlder)));
}

#[test]
fn clicks_and_logout_send_intents() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::TeamClicked("t1".into()));
    let _ = app.update(Message::ChannelClicked("c2".into()));
    let _ = app.update(Message::LogoutClicked);
    assert!(matches!(rx.try_recv(), Ok(Intent::SelectTeam(t)) if t == "t1"));
    assert!(matches!(rx.try_recv(), Ok(Intent::OpenChannel(c)) if c == "c2"));
    assert!(matches!(rx.try_recv(), Ok(Intent::Logout)));
}

#[test]
fn channel_link_opens_channel_by_name() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::ChannelLinkClicked("town-square".into()));
    assert!(matches!(rx.try_recv(), Ok(Intent::OpenChannelByName(n)) if n == "town-square"));
}

thread_local! {
    /// URLs the recorder was asked to open (each test runs on its own thread).
    static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn record_open(url: &str) -> std::io::Result<()> {
    OPENED.with(|o| o.borrow_mut().push(url.to_string()));
    Ok(())
}

fn opened() -> Vec<String> {
    OPENED.with(|o| o.borrow().clone())
}

#[test]
fn unsafe_link_click_is_ignored() {
    let (mut app, mut rx) = app_with(logged_in_view());
    app.open_url = record_open;
    let _ = app.update(Message::LinkClicked("javascript:alert(1)".into()));
    assert!(opened().is_empty(), "a disallowed scheme is never opened");
    assert!(rx.try_recv().is_err());
}

#[test]
fn safe_link_click_opens() {
    let (mut app, _rx) = app_with(logged_in_view());
    app.open_url = record_open;
    let _ = app.update(Message::LinkClicked("https://example.com/a".into()));
    assert_eq!(opened(), ["https://example.com/a"]);
}

#[test]
fn failed_link_open_does_not_panic() {
    let (mut app, _rx) = app_with(logged_in_view());
    app.open_url = |_| Err(std::io::Error::other("no browser"));
    let _ = app.update(Message::LinkClicked("https://example.com".into()));
}

#[test]
fn theme_follows_system_until_reported() {
    let mut app = App::new();
    // None: iced paints the first frame in the OS scheme it read itself.
    assert!(app.theme().is_none());
    let _ = app.update(Message::SystemTheme(Mode::Dark));
    assert_eq!(app.theme(), Some(Theme::Dark));
    let _ = app.update(Message::SystemTheme(Mode::Light));
    assert_eq!(app.theme(), Some(Theme::Light));
}

fn shown(id: &str, h: f32) -> Message {
    Message::PostShown(id.into(), Size::new(300.0, h))
}

fn height(app: &App, id: &str) -> Option<f32> {
    app.list.heights.get(id).map(|h| h.px)
}

fn deliver_view(app: &mut App, view: ViewModel) {
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
}

#[test]
fn channel_switch_clears_visibility() {
    let (mut app, _rx) = app_with(view_with_media(&[], vec![]));
    let _ = app.update(shown("p1", 40.0));
    assert!(app.list.visible.contains("p1"));
    assert_eq!(height(&app, "p1"), Some(40.0));

    // The same channel keeps what was measured.
    let same = (*app.view).clone();
    deliver_view(&mut app, same);
    assert!(app.list.visible.contains("p1"));
    assert_eq!(height(&app, "p1"), Some(40.0));

    let other = ViewModel {
        open_channel: Some("c2".into()),
        ..logged_in_view()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(other))));
    assert!(app.list.visible.is_empty());
    assert!(app.list.heights.is_empty());
}

/// A view whose post `p1` shows `keys`, with the cache holding `media`.
fn view_with_media(keys: &[MediaKey], media: Vec<(MediaKey, MediaState)>) -> ViewModel {
    let mut body = mm_core::rich_post(&Default::default());
    body.media = keys.to_vec();
    ViewModel {
        posts: vec![PostItem {
            id: "p1".into(),
            author: "a".into(),
            create_at: 0,
            body: Arc::new(body),
            continuation: false,
            is_system: false,
            root_id: String::new(),
            thread: None,
            reply_to: None,
            reactions: Vec::new(),
            edited: false,
            can_edit: false,
            can_delete: false,
            reply_count: 0,
            reaction_media: Vec::new(),
        }],
        media: Arc::new(media.into_iter().collect()),
        ..logged_in_view()
    }
}

fn ext(name: &str) -> MediaKey {
    MediaKey::External(format!("https://e.com/{name}.png"))
}

fn ready() -> MediaState {
    MediaState::Ready(mm_core::Image {
        width: 1,
        height: 1,
        rgba: vec![0u8; 4].into(),
    })
}

#[test]
fn post_shown_rerequests_evicted_media() {
    let key = ext("i");
    let (mut app, mut rx) = app_with(view_with_media(std::slice::from_ref(&key), vec![]));
    let _ = app.update(shown("p1", 40.0));
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [key.clone()]));
    // It loaded, then the cache evicted it: the key is absent again.
    // (The same body throughout: a new one would be an edit.)
    for media in [vec![(key.clone(), ready())], vec![]] {
        let view = ViewModel {
            media: Arc::new(media.into_iter().collect()),
            ..(*app.view).clone()
        };
        deliver_view(&mut app, view);
    }
    let _ = app.update(Message::PostHidden("p1".into()));
    let _ = app.update(shown("p1", 40.0));
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [key.clone()]));
    assert!(rx.try_recv().is_err());
}

#[test]
fn post_shown_touches_ready_and_skips_loading_and_failed() {
    let (a, b, c) = (ext("a"), ext("b"), ext("c"));
    let keys = [a.clone(), b.clone(), c.clone()];
    let media = vec![
        (a.clone(), MediaState::Loading),
        (b.clone(), MediaState::Failed),
        (c.clone(), ready()),
    ];
    let (mut app, mut rx) = app_with(view_with_media(&keys, media));
    // Ready keys are re-sent so the engine marks them as used.
    let _ = app.update(shown("p1", 40.0));
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [c.clone()]));
    assert!(rx.try_recv().is_err());
    // Only Loading and Failed keys: nothing is sent.
    let media = vec![
        (a.clone(), MediaState::Loading),
        (b.clone(), MediaState::Failed),
    ];
    let (mut app, mut rx) = app_with(view_with_media(&[a, b], media));
    let _ = app.update(shown("p1", 40.0));
    assert!(rx.try_recv().is_err());
}

#[test]
fn visible_media_requested_on_tick() {
    let (a, b, c, d, e) = (ext("a"), ext("b"), ext("c"), ext("d"), ext("e"));
    let mut view = view_with_media(
        std::slice::from_ref(&a),
        vec![
            (a.clone(), ready()),
            (b.clone(), MediaState::Loading),
            (c.clone(), ready()),
            (e.clone(), MediaState::Failed),
        ],
    );
    // p2 is still loading; p3 is ready but off screen; p4's image is
    // absent (evicted while on screen); p5's failed.
    for (id, key) in [("p2", &b), ("p3", &c), ("p4", &d), ("p5", &e)] {
        let mut post = view.posts[0].clone();
        let mut body = (*post.body).clone();
        body.media = vec![key.clone()];
        post.id = id.into();
        post.body = Arc::new(body);
        view.posts.push(post);
    }
    let (mut app, mut rx) = app_with(view);
    // Nothing on screen: the tick sends nothing.
    let _ = app.update(Message::MediaTick);
    assert!(rx.try_recv().is_err());
    for id in ["p1", "p2", "p4", "p5"] {
        let _ = app.update(shown(id, 40.0));
    }
    while rx.try_recv().is_ok() {}
    // The visible posts' `Ready` key is marked as used again and the
    // absent one fetched; Loading and Failed ones are left alone.
    let _ = app.update(Message::MediaTick);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [a.clone(), d.clone()]));
    assert!(rx.try_recv().is_err());
    // Scrolled away: nothing is sent.
    for id in ["p1", "p2", "p4", "p5"] {
        let _ = app.update(Message::PostHidden(id.into()));
    }
    let _ = app.update(Message::MediaTick);
    assert!(rx.try_recv().is_err());
}

#[test]
fn media_tick_only_while_logged_in() {
    let (app, _rx) = app_with(logged_in_view());
    assert!(app.logged_in());
    assert!(!App::new().logged_in());
}

#[test]
fn post_without_media_sends_nothing_and_resize_hide_track_state() {
    let (mut app, mut rx) = app_with(view_with_media(&[], vec![]));
    let _ = app.update(shown("p1", 40.0));
    let _ = app.update(Message::PostResized("p1".into(), Size::new(300.0, 90.0)));
    assert_eq!(height(&app, "p1"), Some(90.0));
    let _ = app.update(Message::PostHidden("p1".into()));
    assert!(!app.list.visible.contains("p1"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn sizes_of_posts_not_in_the_view_are_not_kept() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(shown("gone", 40.0));
    let _ = app.update(Message::PostResized("gone".into(), Size::new(300.0, 90.0)));
    assert_eq!(height(&app, "gone"), None);
}

/// A view of posts `p0..pn`, none with media.
fn view_with_posts(n: usize) -> ViewModel {
    let mut view = view_with_media(&[], vec![]);
    let post = view.posts.pop().unwrap();
    view.posts = (0..n)
        .map(|i| PostItem {
            id: format!("p{i}"),
            body: Arc::new((*post.body).clone()),
            ..post.clone()
        })
        .collect();
    view
}

#[test]
fn spacer_shown_drops_the_heights_of_its_range() {
    let (mut app, _rx) = app_with(view_with_posts(4));
    for i in 0..4 {
        let id = format!("p{i}");
        let _ = app.update(shown(&id, 40.0));
        let _ = app.update(Message::PostHidden(id));
    }
    let _ = app.update(Message::SpacerShown {
        first: "p1".into(),
        range: 1..3,
    });
    assert_eq!(height(&app, "p0"), Some(40.0));
    assert_eq!(height(&app, "p1"), None);
    assert_eq!(height(&app, "p2"), None);
    assert_eq!(height(&app, "p3"), Some(40.0));
}

#[test]
fn spacer_range_follows_its_first_post_after_older_posts_load() {
    let (mut app, _rx) = app_with(view_with_posts(3));
    for i in 0..3 {
        let id = format!("p{i}");
        let _ = app.update(shown(&id, 40.0));
        let _ = app.update(Message::PostHidden(id));
    }
    // Planned when p1 was at index 1; an older post was prepended since.
    let mut view = (*app.view).clone();
    let mut older = view.posts[0].clone();
    older.id = "older".into();
    view.posts.insert(0, older);
    deliver_view(&mut app, view);
    let _ = app.update(Message::SpacerShown {
        first: "p1".into(),
        range: 1..3,
    });
    assert_eq!(height(&app, "p0"), Some(40.0));
    assert_eq!(height(&app, "p1"), None);
    assert_eq!(height(&app, "p2"), None);
}

fn stale(app: &App, id: &str) -> bool {
    app.list.heights[id].stale
}

/// Whether `id` is collapsed into a spacer in the list as planned.
fn collapsed(app: &App, id: &str) -> bool {
    let ids = app.view.posts.iter().map(|p| p.id.as_str());
    let i = app.view.posts.iter().position(|p| p.id == id).unwrap();
    let measured = app.list.measured();
    crate::virtual_list::plan_ranges(ids, &app.list.visible, |id| measured.height(id))
        .into_iter()
        .any(|(slot, range)| {
            matches!(slot, crate::virtual_list::Slot::Spacer(_)) && range.contains(&i)
        })
}

#[test]
fn height_marked_stale_on_edit() {
    let (mut app, _rx) = app_with(view_with_posts(2));
    for id in ["p0", "p1"] {
        let _ = app.update(shown(id, 40.0));
        let _ = app.update(Message::PostHidden(id.into()));
    }
    // An unchanged view (same body `Arc`s) keeps both heights.
    let same = (*app.view).clone();
    deliver_view(&mut app, same);
    assert_eq!(height(&app, "p0"), Some(40.0));
    assert!(!stale(&app, "p0"));
    // p1 is edited: its body is a new `Arc`. It stays collapsed at the
    // old height, marked stale, until shown again.
    let mut view = (*app.view).clone();
    view.posts[1].body = Arc::new((*view.posts[1].body).clone());
    deliver_view(&mut app, view);
    assert!(!stale(&app, "p0"));
    assert_eq!(height(&app, "p1"), Some(40.0));
    assert!(stale(&app, "p1"));
    assert!(collapsed(&app, "p1"));
    // Shown again: measured afresh.
    let _ = app.update(shown("p1", 70.0));
    assert_eq!(height(&app, "p1"), Some(70.0));
    assert!(!stale(&app, "p1"));
}

#[test]
fn edit_adding_an_image_to_a_visible_post_loads_it_at_once() {
    let (a, b) = (ext("a"), ext("b"));
    let (mut app, mut rx) = app_with(view_with_media(
        std::slice::from_ref(&a),
        vec![(a.clone(), ready())],
    ));
    let _ = app.update(shown("p1", 40.0));
    while rx.try_recv().is_ok() {}
    // Edited to add `b`: only the absent key is asked for, right away.
    let mut view = (*app.view).clone();
    let mut body = (*view.posts[0].body).clone();
    body.media = vec![a.clone(), b.clone()];
    view.posts[0].body = Arc::new(body);
    deliver_view(&mut app, view);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [b.clone()]));
    assert!(rx.try_recv().is_err());
    // Further views of the same body send nothing more.
    let same = (*app.view).clone();
    deliver_view(&mut app, same);
    assert!(rx.try_recv().is_err());
    // An edit of a hidden post sends nothing (it loads when shown).
    let _ = app.update(Message::PostHidden("p1".into()));
    let mut view = (*app.view).clone();
    let mut body = (*view.posts[0].body).clone();
    body.media = vec![ext("c")];
    view.posts[0].body = Arc::new(body);
    deliver_view(&mut app, view);
    assert!(rx.try_recv().is_err());
}

#[test]
fn visible_post_keeps_its_height_on_edit() {
    // Its sensor reports any change of size itself (`on_resize`).
    let (mut app, _rx) = app_with(view_with_posts(1));
    let _ = app.update(shown("p0", 40.0));
    let mut view = (*app.view).clone();
    view.posts[0].body = Arc::new((*view.posts[0].body).clone());
    deliver_view(&mut app, view);
    assert_eq!(height(&app, "p0"), Some(40.0));
    // Measured against the new body: hiding it and an unrelated view keep it.
    let _ = app.update(Message::PostHidden("p0".into()));
    let same = (*app.view).clone();
    deliver_view(&mut app, same);
    assert_eq!(height(&app, "p0"), Some(40.0));
}

#[test]
fn height_dropped_when_media_changes() {
    let key = ext("i");
    let keys = std::slice::from_ref(&key);
    let (mut app, _rx) = app_with(view_with_media(
        keys,
        vec![(key.clone(), MediaState::Loading)],
    ));
    let _ = app.update(shown("p1", 40.0));
    let _ = app.update(Message::PostHidden("p1".into()));
    let body = app.view.posts[0].body.clone();
    let with = |media: Vec<(MediaKey, MediaState)>| {
        let mut view = view_with_media(keys, media);
        view.posts[0].body = body.clone();
        view
    };
    // A new media map in which this post's keys did not change.
    deliver_view(
        &mut app,
        with(vec![
            (key.clone(), MediaState::Loading),
            (ext("other"), ready()),
        ]),
    );
    assert_eq!(height(&app, "p1"), Some(40.0));
    assert!(!stale(&app, "p1"));
    // Its image loaded: the post's height is stale, but still used.
    deliver_view(&mut app, with(vec![(key.clone(), ready())]));
    assert_eq!(height(&app, "p1"), Some(40.0));
    assert!(stale(&app, "p1"));
    assert!(collapsed(&app, "p1"));
    // Measured again (a resize report clears it too).
    let _ = app.update(shown("p1", 100.0));
    let _ = app.update(Message::PostResized("p1".into(), Size::new(300.0, 120.0)));
    assert!(!stale(&app, "p1"));
    let _ = app.update(Message::PostHidden("p1".into()));
    // Evicted: a re-show fetches it at the same size, so the height
    // holds and the post stays collapsed.
    deliver_view(&mut app, with(vec![]));
    assert_eq!(height(&app, "p1"), Some(120.0));
    assert!(!stale(&app, "p1"));
    assert!(collapsed(&app, "p1"));
    // Fetched again (for another post showing it) while this one is
    // hidden: the size is not known to match, so it is marked stale,
    // but it keeps its height and stays collapsed.
    deliver_view(&mut app, with(vec![(key.clone(), MediaState::Loading)]));
    assert!(!stale(&app, "p1"));
    deliver_view(&mut app, with(vec![(key.clone(), ready())]));
    assert!(stale(&app, "p1"));
    assert_eq!(height(&app, "p1"), Some(120.0));
    assert!(collapsed(&app, "p1"));
}

#[test]
fn stale_sweeps_never_uncollapse_hidden_posts() {
    // Many hidden posts whose images are all evicted: every one stays
    // collapsed into spacers, so the list stays virtualised.
    let mut view = view_with_posts(30);
    let keys: Vec<MediaKey> = (0..30).map(|i| ext(&format!("i{i}"))).collect();
    for (post, key) in view.posts.iter_mut().zip(&keys) {
        let mut body = (*post.body).clone();
        body.media = vec![key.clone()];
        post.body = Arc::new(body);
    }
    view.media = Arc::new(keys.iter().map(|k| (k.clone(), ready())).collect());
    let (mut app, _rx) = app_with(view);
    for i in 0..30 {
        let id = format!("p{i}");
        let _ = app.update(shown(&id, 40.0));
        if i < 28 {
            let _ = app.update(Message::PostHidden(id));
        }
    }
    let mut swept = (*app.view).clone();
    swept.media = Arc::new(HashMap::new());
    deliver_view(&mut app, swept);
    for i in 0..28 {
        assert!(collapsed(&app, &format!("p{i}")), "p{i} expanded");
    }
    assert!(!collapsed(&app, "p29"));
}

#[test]
fn heights_marked_stale_on_width_change() {
    let (mut app, _rx) = app_with(view_with_posts(2));
    let _ = app.update(Message::WindowResized(Size::new(1000.0, 700.0)));
    let _ = app.update(shown("p0", 40.0));
    let _ = app.update(shown("p1", 40.0));
    let _ = app.update(Message::PostHidden("p0".into()));
    // A height-only resize leaves wrapping, and so heights, unchanged.
    let _ = app.update(Message::WindowResized(Size::new(1000.0, 500.0)));
    assert_eq!(height(&app, "p0"), Some(40.0));
    assert!(!stale(&app, "p0"));
    // A new width re-wraps every post. The hidden p0 keeps its old
    // height, marked stale, and stays collapsed; the visible p1's
    // sensor reports its new size itself.
    let _ = app.update(Message::WindowResized(Size::new(800.0, 500.0)));
    assert_eq!(height(&app, "p0"), Some(40.0));
    assert!(stale(&app, "p0"));
    assert!(collapsed(&app, "p0"));
    assert_eq!(height(&app, "p1"), Some(40.0));
    assert!(!stale(&app, "p1"));
    // Shown again: re-measured, no longer stale.
    let _ = app.update(shown("p0", 55.0));
    assert_eq!(height(&app, "p0"), Some(55.0));
    assert!(!stale(&app, "p0"));
}

#[test]
fn measured_post_is_not_shown_until_its_showing_sensor_fires() {
    let key = ext("i");
    let (mut app, mut rx) = app_with(view_with_media(std::slice::from_ref(&key), vec![]));
    let _ = app.update(Message::PostMeasured("p1".into(), Size::new(300.0, 9000.0)));
    // A size for anticipation only: not visible, no media, no
    // collapsing height.
    assert_eq!(app.list.pending.get("p1"), Some(&9000.0));
    assert_eq!(height(&app, "p1"), None);
    assert!(!app.list.visible.contains("p1"));
    assert!(rx.try_recv().is_err());
    // Shown: measured for real.
    let _ = app.update(shown("p1", 9000.0));
    assert!(app.list.pending.is_empty());
    assert_eq!(height(&app, "p1"), Some(9000.0));
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [key.clone()]));
    // A late measure report for a shown post, or one for a post not in
    // the view, is ignored.
    let _ = app.update(Message::PostMeasured("p1".into(), Size::new(300.0, 1.0)));
    let _ = app.update(Message::PostMeasured("gone".into(), Size::new(300.0, 1.0)));
    assert!(app.list.pending.is_empty());
    // A channel switch forgets pending sizes.
    let _ = app.update(Message::PostHidden("p1".into()));
    app.list.pending.insert("p1".into(), 5.0);
    let other = ViewModel {
        open_channel: Some("c2".into()),
        ..logged_in_view()
    };
    deliver_view(&mut app, other);
    assert!(app.list.pending.is_empty());
}

#[test]
fn scale_factor_sent_to_engine_once_known() {
    // Reported before the engine is up: sent once it is.
    let mut app = App::new();
    let _ = app.update(Message::ScaleFactor(1.0));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let _ = app.update(Message::EngineReady(tx));
    assert!(matches!(rx.try_recv(), Ok(Intent::SetScale(s)) if s == 1.0));
    // The same scale again sends nothing; a new one is sent.
    let _ = app.update(Message::ScaleFactor(1.0));
    assert!(rx.try_recv().is_err());
    let _ = app.update(Message::ScaleFactor(1.5));
    assert!(matches!(rx.try_recv(), Ok(Intent::SetScale(s)) if s == 1.5));
    assert!(rx.try_recv().is_err());
    // Before any report, the engine is not told anything.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let _ = App::new().update(Message::EngineReady(tx));
    assert!(rx.try_recv().is_err());
}

#[test]
fn message_debug_redacts_password() {
    let s = format!("{:?}", Message::LoginPassword("hunter2".into()));
    assert!(!s.contains("hunter2"));
}

fn pane(root: &str) -> mm_core::ThreadPane {
    mm_core::ThreadPane {
        root_id: root.into(),
        channel_id: Some("c1".into()),
        channel_label: "Town Square".into(),
        root: None,
        replies: vec![],
        following: Some(false),
        loading: false,
        typing: None,
    }
}

fn with_pane(view: ViewModel, root: &str) -> ViewModel {
    ViewModel {
        thread_pane: Some(pane(root)),
        ..view
    }
}

#[test]
fn summary_click_sends_open_thread() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::OpenThread("r1".into()));
    assert!(matches!(rx.try_recv(), Ok(Intent::OpenThread(id)) if id == "r1"));
    let _ = app.update(Message::CloseThread);
    assert!(matches!(rx.try_recv(), Ok(Intent::CloseThread)));
    assert!(rx.try_recv().is_err());
}

#[test]
fn threads_entry_click_sends_show_threads() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::ShowThreads);
    assert!(matches!(rx.try_recv(), Ok(Intent::ShowThreads)));
    assert!(rx.try_recv().is_err());
}

#[test]
fn reply_submit_sends_send_with_root() {
    let (mut app, mut rx) = app_with(with_pane(logged_in_view(), "r1"));
    let _ = app.update(Message::DraftChanged("channel text".into()));
    let _ = app.update(Message::ThreadDraftChanged("hi".into()));
    while rx.try_recv().is_ok() {}
    let _ = app.update(Message::SubmitReply);
    match rx.try_recv() {
        Ok(Intent::Send {
            channel_id,
            text,
            root_id,
        }) => {
            assert_eq!(channel_id, "c1");
            assert_eq!(text, "hi");
            assert_eq!(root_id.as_deref(), Some("r1"));
        }
        other => panic!("expected Send, got {other:?}"),
    }
    // In flight: a second submit sends nothing, and the text stays.
    let _ = app.update(Message::SubmitReply);
    assert!(rx.try_recv().is_err());
    assert_eq!(app.thread_draft(), "hi");
    // A channel send finishing leaves the reply alone.
    let _ = app.update(Message::Engine(Output::SendOk { root_id: None }));
    assert_eq!(app.thread_draft(), "hi");
    assert_eq!(app.draft, "channel text");
    // This root's send finishing clears it.
    let _ = app.update(Message::Engine(Output::SendOk {
        root_id: Some("r1".into()),
    }));
    assert_eq!(app.thread_draft(), "");
    assert_eq!(app.draft, "channel text");
    assert!(app.thread_in_flight.is_none());
}

#[test]
fn blank_reply_does_not_send() {
    let (mut app, mut rx) = app_with(with_pane(logged_in_view(), "r1"));
    let _ = app.update(Message::ThreadDraftChanged("  \n ".into()));
    while rx.try_recv().is_ok() {}
    let _ = app.update(Message::SubmitReply);
    assert!(rx.try_recv().is_err());
    assert!(app.thread_in_flight.is_none());
    // Without a pane nothing is sent either.
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::ThreadDraftChanged("hi".into()));
    let _ = app.update(Message::SubmitReply);
    assert!(rx.try_recv().is_err());
}

#[test]
fn reply_failed_restores_thread_draft_only() {
    let (mut app, _rx) = app_with(with_pane(logged_in_view(), "r1"));
    let _ = app.update(Message::ThreadDraftChanged("hi".into()));
    let _ = app.update(Message::SubmitReply);
    let _ = app.update(Message::ThreadDraftChanged(String::new()));
    let _ = app.update(Message::Engine(Output::SendFailed {
        root_id: Some("r1".into()),
        text: "hi".into(),
        error: "boom".into(),
    }));
    assert_eq!(app.thread_draft(), "hi");
    assert_eq!(app.draft, "");
    assert_eq!(app.send_error.as_deref(), Some("boom"));
    assert!(app.thread_in_flight.is_none());
    // A non-empty reply draft is left alone.
    let _ = app.update(Message::ThreadDraftChanged("newer".into()));
    let _ = app.update(Message::Engine(Output::SendFailed {
        root_id: Some("r1".into()),
        text: "hi".into(),
        error: "boom".into(),
    }));
    assert_eq!(app.thread_draft(), "newer");
    // A failed channel send never lands in the reply draft.
    let _ = app.update(Message::ThreadDraftChanged(String::new()));
    let _ = app.update(Message::Engine(Output::SendFailed {
        root_id: None,
        text: "channel".into(),
        error: "boom".into(),
    }));
    assert_eq!(app.thread_draft(), "");
    assert_eq!(app.draft, "channel");
}

#[test]
fn thread_draft_kept_per_root() {
    let (mut app, _rx) = app_with(with_pane(logged_in_view(), "r1"));
    let _ = app.update(Message::ThreadDraftChanged("draft".into()));
    // Closing and reopening the same thread keeps it.
    deliver_view(&mut app, logged_in_view());
    deliver_view(&mut app, with_pane(logged_in_view(), "r1"));
    assert_eq!(app.thread_draft(), "draft");
    // Another root has its own draft.
    deliver_view(&mut app, with_pane(logged_in_view(), "r2"));
    assert_eq!(app.thread_draft(), "");
    let _ = app.update(Message::ThreadDraftChanged("other".into()));
    deliver_view(&mut app, with_pane(logged_in_view(), "r1"));
    assert_eq!(app.thread_draft(), "draft");
    deliver_view(&mut app, with_pane(logged_in_view(), "r2"));
    assert_eq!(app.thread_draft(), "other");
    // An emptied draft is dropped.
    let _ = app.update(Message::ThreadDraftChanged(String::new()));
    assert!(!app.thread_drafts.contains_key("r2"));
}

#[test]
fn reply_outcome_lands_in_its_roots_draft_after_switching() {
    let (mut app, _rx) = app_with(with_pane(logged_in_view(), "r1"));
    let _ = app.update(Message::ThreadDraftChanged("hi".into()));
    let _ = app.update(Message::SubmitReply);
    let _ = app.update(Message::ThreadDraftChanged(String::new()));
    deliver_view(&mut app, with_pane(logged_in_view(), "r2"));
    let _ = app.update(Message::Engine(Output::SendFailed {
        root_id: Some("r1".into()),
        text: "hi".into(),
        error: "boom".into(),
    }));
    // Not in the open thread's draft, but kept for its own.
    assert_eq!(app.thread_draft(), "");
    deliver_view(&mut app, with_pane(logged_in_view(), "r1"));
    assert_eq!(app.thread_draft(), "hi");

    // A send finishing after a switch clears its own root's draft only.
    let _ = app.update(Message::SubmitReply);
    deliver_view(&mut app, with_pane(logged_in_view(), "r2"));
    let _ = app.update(Message::ThreadDraftChanged("other".into()));
    let _ = app.update(Message::Engine(Output::SendOk {
        root_id: Some("r1".into()),
    }));
    assert_eq!(app.thread_draft(), "other");
    assert!(!app.thread_drafts.contains_key("r1"));
}

#[test]
fn mode_toggle_sends_set_reply_mode() {
    let (mut app, mut rx) = app_with(logged_in_view());
    // The current mode sends nothing.
    let _ = app.update(Message::SetReplyMode(mm_core::ReplyMode::Inline));
    assert!(rx.try_recv().is_err());
    let _ = app.update(Message::SetReplyMode(mm_core::ReplyMode::Collapsed));
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::SetReplyMode(mm_core::ReplyMode::Collapsed))
    ));
}

#[test]
fn follow_toggle_sends_follow_intent() {
    let (mut app, mut rx) = app_with(with_pane(logged_in_view(), "r1"));
    let _ = app.update(Message::ToggleFollow("r1".into(), true));
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::FollowThread { root_id, follow: true }) if root_id == "r1"
    ));
    let _ = app.update(Message::ToggleFollow("r1".into(), false));
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::FollowThread { follow: false, .. })
    ));
}

fn inbox(n: usize, has_more: bool) -> ViewModel {
    let items = (0..n)
        .map(|i| mm_core::ThreadListItem {
            root_id: format!("r{i}"),
            channel_label: "Town Square".into(),
            author: "bob".into(),
            snippet: "hello".into(),
            reply_count: 1,
            participants: vec!["carol".into()],
            last_reply_at: 0,
            unread: false,
            mentions: 0,
        })
        .collect();
    ViewModel {
        threads_view: Some(mm_core::ThreadsView { items, has_more }),
        ..logged_in_view()
    }
}

#[test]
fn load_more_threads_sent_once_per_page() {
    let (mut app, mut rx) = app_with(inbox(2, true));
    let _ = app.update(Message::LoadMoreThreads);
    let _ = app.update(Message::LoadMoreThreads);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMoreThreads)));
    assert!(rx.try_recv().is_err());
    // An unrelated view (same page) does not allow another.
    deliver_view(&mut app, inbox(2, true));
    let _ = app.update(Message::LoadMoreThreads);
    assert!(rx.try_recv().is_err());
    // The next page arrived: one more.
    deliver_view(&mut app, inbox(4, true));
    let _ = app.update(Message::LoadMoreThreads);
    let _ = app.update(Message::LoadMoreThreads);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMoreThreads)));
    assert!(rx.try_recv().is_err());
    // Nothing more to load.
    deliver_view(&mut app, inbox(5, false));
    let _ = app.update(Message::LoadMoreThreads);
    assert!(rx.try_recv().is_err());
}

thread_local! {
    static CLOCK_BASE: std::time::Instant = std::time::Instant::now();
    static CLOCK_OFFSET: std::cell::Cell<std::time::Duration> = const {
        std::cell::Cell::new(std::time::Duration::ZERO)
    };
}

fn fake_now() -> std::time::Instant {
    CLOCK_BASE.with(|base| *base) + CLOCK_OFFSET.with(|o| o.get())
}

fn advance(ms: u64) {
    CLOCK_OFFSET.with(|o| o.set(o.get() + std::time::Duration::from_millis(ms)));
}

#[test]
fn load_more_threads_retried_after_a_failed_request() {
    let (mut app, mut rx) = app_with(inbox(2, true));
    app.now = fake_now;
    let _ = app.update(Message::LoadMoreThreads);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMoreThreads)));
    // The request failed: no page arrives. Soon after, nothing is resent.
    advance(1_000);
    let _ = app.update(Message::LoadMoreThreads);
    assert!(rx.try_recv().is_err());
    // A while later, scrolling asks again, once.
    advance(1_500);
    let _ = app.update(Message::LoadMoreThreads);
    let _ = app.update(Message::LoadMoreThreads);
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadMoreThreads)));
    assert!(rx.try_recv().is_err());
}

#[test]
fn pane_open_narrows_list_width_and_invalidates_heights() {
    let (mut app, _rx) = app_with(view_with_posts(2));
    let _ = app.update(Message::WindowResized(Size::new(1000.0, 700.0)));
    let _ = app.update(shown("p0", 40.0));
    let _ = app.update(shown("p1", 40.0));
    let _ = app.update(Message::PostHidden("p0".into()));
    let fixed = crate::main_view::FIXED_COLUMNS;
    assert_eq!(app.list_width(), Some(1000.0 - fixed));
    // The pane opens: the list narrows and every hidden post re-wraps.
    let view = with_pane((*app.view).clone(), "r1");
    deliver_view(&mut app, view);
    let pane = crate::thread_view::PANE_COLUMN;
    assert_eq!(app.list_width(), Some(1000.0 - fixed - pane));
    assert_eq!(height(&app, "p0"), Some(40.0));
    assert!(stale(&app, "p0"));
    assert!(collapsed(&app, "p0"));
    assert!(!stale(&app, "p1"));
    // Another thread in the pane keeps the width: nothing more goes stale.
    let _ = app.update(shown("p0", 50.0));
    let _ = app.update(Message::PostHidden("p0".into()));
    let view = with_pane((*app.view).clone(), "r2");
    deliver_view(&mut app, view);
    assert!(!stale(&app, "p0"));
    // Closing it widens the list again.
    let view = ViewModel {
        thread_pane: None,
        ..(*app.view).clone()
    };
    deliver_view(&mut app, view);
    assert_eq!(app.list_width(), Some(1000.0 - fixed));
    assert!(stale(&app, "p0"));
}

#[test]
fn pane_heights_are_kept_apart_and_reset_with_the_root() {
    let mut view = with_pane(view_with_posts(1), "r1");
    let reply = PostItem {
        id: "a".into(),
        root_id: "r1".into(),
        ..view.posts[0].clone()
    };
    view.thread_pane.as_mut().unwrap().replies = vec![reply];
    let (mut app, _rx) = app_with(view);
    let _ = app.update(Message::ThreadPostShown("a".into(), Size::new(300.0, 30.0)));
    assert_eq!(app.thread_list.heights.get("a").map(|h| h.px), Some(30.0));
    assert!(app.thread_list.visible.contains("a"));
    assert_eq!(height(&app, "a"), None);
    // A report for a post not in the pane is dropped.
    let _ = app.update(Message::ThreadPostShown(
        "p0".into(),
        Size::new(300.0, 30.0),
    ));
    assert!(!app.thread_list.heights.contains_key("p0"));
    // Another root: the pane's list starts afresh.
    let view = with_pane((*app.view).clone(), "r2");
    deliver_view(&mut app, view);
    assert!(app.thread_list.heights.is_empty());
    assert!(app.thread_list.visible.is_empty());
}

#[test]
fn reaction_chip_mine_sends_remove() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::ReactionClicked {
        post_id: "p1".into(),
        emoji: "smile".into(),
        mine: true,
    });
    match rx.try_recv() {
        Ok(Intent::RemoveReaction { post_id, emoji }) => {
            assert_eq!((post_id.as_str(), emoji.as_str()), ("p1", "smile"));
        }
        other => panic!("expected RemoveReaction, got {other:?}"),
    }
}

#[test]
fn reaction_chip_other_sends_add() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::ReactionClicked {
        post_id: "p1".into(),
        emoji: "smile".into(),
        mine: false,
    });
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::AddReaction { post_id, emoji }) if post_id == "p1" && emoji == "smile"
    ));
    let _ = app.update(Message::QuickReact {
        post_id: "p2".into(),
        emoji: "+1".into(),
    });
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::AddReaction { post_id, emoji }) if post_id == "p2" && emoji == "+1"
    ));
}

#[test]
fn open_picker_sends_load_custom_emoji_and_sets_state() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::OpenPicker {
        post_id: "p1".into(),
        in_pane: true,
    });
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadCustomEmoji)));
    let picker = app.picker.as_ref().expect("picker open");
    assert_eq!(picker.post_id, "p1");
    assert!(picker.in_pane);
    assert_eq!(picker.tab, PickerTab::Recent);

    let _ = app.update(Message::PickerQuery("smi".into()));
    let _ = app.update(Message::PickerTab(PickerTab::Custom));
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.tab, PickerTab::Custom);
    assert_eq!(picker.query, "");
}

#[test]
fn picker_choose_adds_and_closes() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::OpenPicker {
        post_id: "p1".into(),
        in_pane: false,
    });
    let _ = rx.try_recv();
    let _ = app.update(Message::PickerChose("tada".into()));
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::AddReaction { post_id, emoji }) if post_id == "p1" && emoji == "tada"
    ));
    assert!(app.picker.is_none());
}

#[test]
fn escape_closes_picker() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(Message::OpenPicker {
        post_id: "p1".into(),
        in_pane: false,
    });
    assert!(app.picker_open());
    let _ = app.update(Message::ClosePicker);
    assert!(!app.picker_open());
}

#[test]
fn custom_quick_reaction_requests_its_image() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let view = ViewModel {
        quick_reactions: vec!["smile".into(), "blobwave".into()],
        custom_emoji: Arc::new(vec![mm_api::CustomEmoji {
            id: "e1".into(),
            name: "blobwave".into(),
        }]),
        ..(*app.view).clone()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    match rx.try_recv() {
        Ok(Intent::LoadMedia(keys)) => assert_eq!(keys, [MediaKey::Emoji("e1".into())]),
        other => panic!("expected LoadMedia, got {other:?}"),
    }
}

#[test]
fn picker_closes_when_threads_view_opens() {
    let (mut app, _rx) = app_with(logged_in_view());
    let _ = app.update(Message::OpenPicker {
        post_id: "p1".into(),
        in_pane: false,
    });
    let threads = mm_core::ThreadsView {
        items: Vec::new(),
        has_more: false,
    };
    let view = ViewModel {
        threads_view: Some(threads),
        ..(*app.view).clone()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(!app.picker_open());
}

#[test]
fn unknown_quick_reaction_loads_custom_emoji_once() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let with = |names: &[&str], app: &App| ViewModel {
        quick_reactions: names.iter().map(|n| n.to_string()).collect(),
        ..(*app.view).clone()
    };
    let view = with(&["smile", "blobwave"], &app);
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(matches!(rx.try_recv(), Ok(Intent::LoadCustomEmoji)));
    let view = with(&["blobwave", "+1"], &app);
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(rx.try_recv().is_err());
}

fn post_item(id: &str, message: &str) -> PostItem {
    PostItem {
        id: id.into(),
        author: "me".into(),
        create_at: 0,
        body: Arc::new(mm_core::rich_post(&mm_api::Post {
            message: message.into(),
            ..Default::default()
        })),
        continuation: false,
        is_system: false,
        root_id: String::new(),
        thread: None,
        reply_to: None,
        reactions: Vec::new(),
        edited: false,
        can_edit: true,
        can_delete: true,
        reply_count: 0,
        reaction_media: Vec::new(),
    }
}

fn app_with_posts() -> (App, UnboundedReceiver<Intent>) {
    app_with(ViewModel {
        posts: vec![post_item("p1", "hello"), post_item("p2", "world")],
        ..logged_in_view()
    })
}

#[test]
fn edit_clicked_opens_editor_with_message() {
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let e = app.editing.as_ref().expect("editor open");
    assert_eq!(e.post_id, "p1");
    assert_eq!(e.original, "hello");
    assert_eq!(e.content.text().trim_end(), "hello");
}

#[test]
fn only_one_editor_open() {
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let _ = app.update(Message::EditClicked {
        post_id: "p2".into(),
        in_pane: false,
    });
    assert_eq!(app.editing.as_ref().unwrap().post_id, "p2");
    // Delete confirmation on another post closes the editor.
    let _ = app.update(Message::DeleteClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    assert!(app.editing.is_none());
    assert_eq!(app.deleting.as_ref().unwrap().post_id, "p1");
}

#[test]
fn edit_save_unchanged_closes_without_intent() {
    let (mut app, mut rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let _ = app.update(Message::EditSave);
    assert!(app.editing.is_none());
    assert!(rx.try_recv().is_err());
}

fn type_into_editor(app: &mut App, text: &str) {
    use iced::widget::text_editor::{Action, Edit};
    let _ = app.update(Message::EditAction(Action::SelectAll));
    let _ = app.update(Message::EditAction(Action::Edit(Edit::Delete)));
    for c in text.chars() {
        let _ = app.update(Message::EditAction(Action::Edit(Edit::Insert(c))));
    }
}

#[test]
fn edit_save_sends_edit_post() {
    let (mut app, mut rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    type_into_editor(&mut app, "bye");
    let _ = app.update(Message::EditSave);
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::EditPost { post_id, text }) if post_id == "p1" && text == "bye"
    ));
    assert!(app.editing.as_ref().unwrap().saving);
}

#[test]
fn edit_save_empty_opens_delete_confirm() {
    let (mut app, mut rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    type_into_editor(&mut app, "  ");
    let _ = app.update(Message::EditSave);
    assert!(app.editing.is_none());
    assert_eq!(app.deleting.as_ref().unwrap().post_id, "p1");
    assert!(rx.try_recv().is_err());
}

#[test]
fn edit_failed_keeps_text_and_shows_error() {
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    type_into_editor(&mut app, "bye");
    let _ = app.update(Message::EditSave);
    let _ = app.update(Message::Engine(Output::EditFailed {
        post_id: "p1".into(),
        text: "bye".into(),
        error: "too old".into(),
    }));
    let e = app.editing.as_ref().expect("still open");
    assert_eq!(e.error.as_deref(), Some("too old"));
    assert!(!e.saving);
    assert_eq!(e.content.text().trim_end(), "bye");
}

#[test]
fn edit_ok_closes_editor() {
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let _ = app.update(Message::Engine(Output::EditOk {
        post_id: "p2".into(),
    }));
    assert!(app.editing.is_some());
    let _ = app.update(Message::Engine(Output::EditOk {
        post_id: "p1".into(),
    }));
    assert!(app.editing.is_none());
}

#[test]
fn delete_confirm_sends_delete_post() {
    let (mut app, mut rx) = app_with_posts();
    let _ = app.update(Message::DeleteClicked {
        post_id: "p2".into(),
        in_pane: false,
    });
    let _ = app.update(Message::DeleteConfirm);
    assert!(matches!(rx.try_recv(), Ok(Intent::DeletePost(id)) if id == "p2"));
    assert!(app.deleting.is_none());
    let _ = app.update(Message::DeleteClicked {
        post_id: "p2".into(),
        in_pane: false,
    });
    let _ = app.update(Message::DeleteCancel);
    assert!(app.deleting.is_none());
    assert!(rx.try_recv().is_err());
}

#[test]
fn delete_prompt_counts_replies() {
    assert_eq!(
        post_edit::delete_prompt(3),
        "Delete this message and its 3 replies?"
    );
    assert_eq!(
        post_edit::delete_prompt(1),
        "Delete this message and its 1 reply?"
    );
    assert_eq!(post_edit::delete_prompt(0), "Delete this message?");
}

#[test]
fn draft_change_sends_typing_only_when_non_empty() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::DraftChanged("h".into()));
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::Typing { channel_id, root_id: None }) if channel_id == "c1"
    ));
    let _ = app.update(Message::DraftChanged(String::new()));
    assert!(rx.try_recv().is_err());
}

#[test]
fn thread_draft_change_sends_typing_with_root() {
    let pane = mm_core::ThreadPane {
        root_id: "r1".into(),
        channel_id: Some("c1".into()),
        channel_label: String::new(),
        root: None,
        replies: Vec::new(),
        loading: false,
        following: None,
        typing: None,
    };
    let (mut app, mut rx) = app_with(ViewModel {
        thread_pane: Some(pane),
        ..logged_in_view()
    });
    let _ = app.update(Message::ThreadDraftChanged("x".into()));
    assert!(matches!(
        rx.try_recv(),
        Ok(Intent::Typing { channel_id, root_id: Some(r) }) if channel_id == "c1" && r == "r1"
    ));
    let _ = app.update(Message::ThreadDraftChanged(String::new()));
    assert!(rx.try_recv().is_err());
}

fn pane_view(posts: Vec<PostItem>) -> ViewModel {
    let pane = mm_core::ThreadPane {
        root_id: "p1".into(),
        channel_id: Some("c1".into()),
        channel_label: String::new(),
        root: posts.first().cloned(),
        replies: Vec::new(),
        loading: false,
        following: None,
        typing: None,
    };
    ViewModel {
        posts,
        thread_pane: Some(pane),
        ..logged_in_view()
    }
}

#[test]
fn pane_editor_and_confirm_show_only_in_the_pane() {
    let (mut app, _rx) = app_with(pane_view(vec![post_item("p1", "hello")]));
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: true,
    });
    let state = post_edit::RowState {
        editing: app.editing.as_ref(),
        deleting: app.deleting.as_ref(),
    };
    assert!(state.editor_for("p1", true).is_some());
    assert!(state.editor_for("p1", false).is_none());
    let _ = app.update(Message::DeleteClicked {
        post_id: "p1".into(),
        in_pane: true,
    });
    let state = post_edit::RowState {
        editing: app.editing.as_ref(),
        deleting: app.deleting.as_ref(),
    };
    assert!(state.confirming("p1", true));
    assert!(!state.confirming("p1", false));
    assert!(!state.confirming("p2", true));
}

#[test]
fn view_without_the_post_clears_edit_state() {
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let _ = app.update(Message::DeleteClicked {
        post_id: "p2".into(),
        in_pane: false,
    });
    assert!(app.deleting.is_some());
    let view = ViewModel {
        posts: Vec::new(),
        ..(*app.view).clone()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(app.editing.is_none() && app.deleting.is_none());
    // Losing can_delete (no longer yours, or deleted) clears the editor too.
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let mut view = (*app.view).clone();
    view.posts[0].can_edit = false;
    view.posts[0].can_delete = false;
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(app.editing.is_none());
}

#[test]
fn editor_survives_the_edit_window_closing_and_keeps_the_403_text() {
    let (mut app, _rx) = app_with_posts();
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: false,
    });
    let mut view = (*app.view).clone();
    view.posts[0].can_edit = false;
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(app.editing.is_some());
    let _ = app.update(Message::Engine(Output::EditFailed {
        post_id: "p1".into(),
        text: "my words".into(),
        error: "too late".into(),
    }));
    let e = app.editing.as_ref().expect("editor stays open");
    assert_eq!(e.content.text().trim_end(), "my words");
    assert_eq!(e.error.as_deref(), Some("too late"));
}

#[test]
fn closing_the_pane_clears_a_pane_editor() {
    let (mut app, _rx) = app_with(pane_view(vec![post_item("p1", "hello")]));
    let _ = app.update(Message::EditClicked {
        post_id: "p1".into(),
        in_pane: true,
    });
    assert!(app.editing.is_some());
    let view = ViewModel {
        thread_pane: None,
        ..(*app.view).clone()
    };
    let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    assert!(app.editing.is_none());
}

fn notice() -> mm_core::Notice {
    mm_core::Notice {
        post_id: "p1".into(),
        channel_id: "c9".into(),
        team_id: "t2".into(),
        root_id: Some("r1".into()),
        title: "Reply in Town Square".into(),
        body: "@bob: hi".into(),
        silent: false,
    }
}

fn never_shown(_: mm_core::Notice) -> crate::notifier::ShowFuture {
    Box::pin(std::future::pending())
}

#[test]
fn engine_notify_starts_show_task() {
    let (mut app, _rx) = app_with(logged_in_view());
    app.notifier = Notifier::with_backend(never_shown);
    assert_eq!(app.notifier.waiting(), 0);
    let _ = app.update(Message::Engine(Output::Notify(notice())));
    assert_eq!(app.notifier.waiting(), 1);
}

#[test]
fn notice_clicked_sends_open_notice() {
    let (mut app, mut rx) = app_with(logged_in_view());
    let _ = app.update(Message::NoticeClicked(notice()));
    match rx.try_recv() {
        Ok(Intent::OpenNotice {
            channel_id,
            team_id,
            root_id,
        }) => {
            assert_eq!(
                (channel_id.as_str(), team_id.as_str(), root_id.as_deref()),
                ("c9", "t2", Some("r1"))
            );
        }
        other => panic!("expected OpenNotice, got {other:?}"),
    }
}

#[test]
fn notify_after_logout_is_dropped() {
    let (mut app, _rx) = app_with(logged_in_view());
    app.notifier = Notifier::with_backend(never_shown);
    set_session(&mut app, SessionState::LoggedOut { notice: None });
    let _ = app.update(Message::Engine(Output::Notify(notice())));
    assert_eq!(app.notifier.waiting(), 0);
}

#[test]
fn notice_clicked_debug_hides_text() {
    let s = format!("{:?}", Message::NoticeClicked(notice()));
    assert!(!s.contains("hi") && s.contains("p1"), "{s}");
}
