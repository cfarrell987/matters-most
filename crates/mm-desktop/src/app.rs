//! Application state and the `update` / `view` entry points iced calls.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::{fmt, io};

use iced::theme::{Base, Mode};
use iced::{Element, Size, Task, Theme};
use mm_core::{
    ConnState, Intent, MediaKey, MediaState, Output, PostItem, RichPost, SessionState, ViewModel,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::login::{self, LoginForm};
use crate::main_view;
use crate::rich_view::{ImageHandles, safe_link};
use crate::virtual_list::Measured;

pub struct App {
    intents: Option<UnboundedSender<Intent>>,
    view: Arc<ViewModel>,
    login: LoginForm,
    draft: String,
    /// Text of the send the engine is working on.
    in_flight: Option<String>,
    /// Set after `LoadOlder` is sent; cleared by the next `View`.
    load_older_pending: bool,
    /// Error from the last failed send, shown in the footer.
    send_error: Option<String>,
    /// Last window focus state the engine received.
    focused: bool,
    /// Decoded images as iced handles, kept in step with the view.
    images: ImageHandles,
    /// Rich text needs concrete colours, so the app owns the theme. `None`
    /// until the OS scheme is reported: iced then paints in the scheme it
    /// read itself at start-up.
    theme: Option<Theme>,
    /// Posts of the open channel near the viewport (reported by sensors).
    visible: HashSet<String>,
    /// Last measured height of each post that has been on screen, with
    /// what it was measured against.
    heights: HashMap<String, Height>,
    /// Window width the heights were measured at: posts re-wrap when it
    /// changes. The list's width is the window's less fixed columns.
    window_width: Option<f32>,
    /// Opens a URL in the system browser (a recorder in tests).
    open_url: fn(&str) -> io::Result<()>,
}

/// A post's measured height and what it was measured against. A new body
/// (an edit) or a change in its media's states makes it stale.
pub struct Height {
    pub px: f32,
    body: Arc<RichPost>,
    media: u64,
}

impl Height {
    fn new(px: f32, post: &PostItem, media: &HashMap<MediaKey, MediaState>) -> Height {
        Height {
            px,
            body: post.body.clone(),
            media: media_stamp(&post.body.media, media),
        }
    }
}

/// A fingerprint of the states of `keys`: it changes when any of them is
/// fetched, loads (with its size), fails or is evicted.
fn media_stamp(keys: &[MediaKey], media: &HashMap<MediaKey, MediaState>) -> u64 {
    if keys.is_empty() {
        return 0;
    }
    let mut h = DefaultHasher::new();
    for key in keys {
        match media.get(key) {
            None => 0u8.hash(&mut h),
            Some(MediaState::Loading) => 1u8.hash(&mut h),
            Some(MediaState::Ready(img)) => (2u8, img.width, img.height).hash(&mut h),
            Some(MediaState::Failed) => 3u8.hash(&mut h),
        }
    }
    h.finish()
}

fn open_in_browser(url: &str) -> io::Result<()> {
    opener::open_browser(url).map_err(io::Error::other)
}

#[derive(Clone)]
pub enum Message {
    EngineReady(UnboundedSender<Intent>),
    Engine(Output),
    LoginServer(String),
    LoginUser(String),
    LoginPassword(String),
    LoginMfa(String),
    LoginSubmit,
    TeamClicked(String),
    ChannelClicked(String),
    CategoryClicked(String),
    WindowFocus(bool),
    DraftChanged(String),
    DraftSubmit,
    ScrolledToTop,
    LogoutClicked,
    /// A link in a message; opened in the system browser if its scheme is allowed.
    LinkClicked(String),
    /// A `~channel` link in a message.
    ChannelLinkClicked(String),
    /// The OS light/dark preference, at start-up and when it changes.
    SystemTheme(Mode),
    /// A post's sensor saw it come near the viewport, with its size.
    PostShown(String, Size),
    /// A visible post changed size.
    PostResized(String, Size),
    PostHidden(String),
    /// Collapsed posts came back near the viewport: render them in full
    /// again. `range` indexes the posts as planned; `first` is the id at
    /// its start, in case posts were added in front since.
    SpacerShown {
        first: String,
        range: Range<usize>,
    },
    /// The window's new size (the list width follows its width).
    WindowResized(Size),
    /// Every 30 s while signed in: mark what is on screen as used, so the
    /// engine's stale-media sweep never takes a visible image.
    MediaTick,
    /// A scroll that needs no action (`on_scroll` must always yield a message).
    Noop,
}

/// Hand-written so the password never shows up in `Debug` output.
impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Message::EngineReady(_) => f.write_str("EngineReady"),
            Message::Engine(o) => f.debug_tuple("Engine").field(o).finish(),
            Message::LoginServer(s) => f.debug_tuple("LoginServer").field(s).finish(),
            Message::LoginUser(s) => f.debug_tuple("LoginUser").field(s).finish(),
            Message::LoginPassword(_) => f.write_str("LoginPassword(<redacted>)"),
            Message::LoginMfa(_) => f.write_str("LoginMfa(<redacted>)"),
            Message::LoginSubmit => f.write_str("LoginSubmit"),
            Message::TeamClicked(s) => f.debug_tuple("TeamClicked").field(s).finish(),
            Message::ChannelClicked(s) => f.debug_tuple("ChannelClicked").field(s).finish(),
            Message::CategoryClicked(s) => f.debug_tuple("CategoryClicked").field(s).finish(),
            Message::WindowFocus(b) => f.debug_tuple("WindowFocus").field(b).finish(),
            Message::DraftChanged(s) => f.debug_tuple("DraftChanged").field(s).finish(),
            Message::DraftSubmit => f.write_str("DraftSubmit"),
            Message::ScrolledToTop => f.write_str("ScrolledToTop"),
            Message::LogoutClicked => f.write_str("LogoutClicked"),
            Message::LinkClicked(s) => f.debug_tuple("LinkClicked").field(s).finish(),
            Message::ChannelLinkClicked(s) => f.debug_tuple("ChannelLinkClicked").field(s).finish(),
            Message::SystemTheme(m) => f.debug_tuple("SystemTheme").field(m).finish(),
            Message::PostShown(id, size) => {
                f.debug_tuple("PostShown").field(id).field(size).finish()
            }
            Message::PostResized(id, size) => {
                f.debug_tuple("PostResized").field(id).field(size).finish()
            }
            Message::PostHidden(id) => f.debug_tuple("PostHidden").field(id).finish(),
            Message::SpacerShown { first, range } => f
                .debug_struct("SpacerShown")
                .field("first", first)
                .field("range", range)
                .finish(),
            Message::WindowResized(size) => f.debug_tuple("WindowResized").field(size).finish(),
            Message::MediaTick => f.write_str("MediaTick"),
            Message::Noop => f.write_str("Noop"),
        }
    }
}

/// Colours for rich text before the OS scheme is reported (iced's own
/// default for "no preference"). Only the signed-in view uses them, and the
/// report arrives long before a session is up.
const FALLBACK_THEME: Theme = Theme::Light;

fn starting_view() -> ViewModel {
    ViewModel {
        session: SessionState::Starting,
        connection: ConnState::Offline,
        teams: Vec::new(),
        current_team: None,
        sections: Vec::new(),
        last_server: None,
        open_channel: None,
        posts: Vec::new(),
        error: None,
        media: Default::default(),
        me_username: String::new(),
    }
}

impl App {
    pub fn new() -> App {
        App {
            intents: None,
            view: Arc::new(starting_view()),
            login: LoginForm::default(),
            draft: String::new(),
            in_flight: None,
            load_older_pending: false,
            send_error: None,
            focused: true,
            images: ImageHandles::default(),
            theme: None,
            visible: HashSet::new(),
            heights: HashMap::new(),
            window_width: None,
            open_url: open_in_browser,
        }
    }

    /// Start-up: the app plus a query for the OS colour scheme.
    pub fn boot() -> (App, Task<Message>) {
        (App::new(), iced::system::theme().map(Message::SystemTheme))
    }

    /// The theme for iced: `None` (follow the OS) until the scheme is reported.
    pub fn theme(&self) -> Option<Theme> {
        self.theme.clone()
    }

    pub fn update(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::EngineReady(intents) => self.intents = Some(intents),
            Message::Engine(Output::View(view)) => self.apply_view(view),
            Message::Engine(Output::SendOk) => {
                self.send_error = None;
                // Keep anything typed while the send was in flight.
                if self.in_flight.take().as_deref() == Some(self.draft.as_str()) {
                    self.draft.clear();
                }
            }
            Message::Engine(Output::SendFailed { text, error }) => {
                self.in_flight = None;
                self.send_error = Some(error);
                if self.draft.is_empty() {
                    self.draft = text;
                }
            }
            Message::LoginServer(s) => self.login.server = s,
            Message::LoginUser(s) => self.login.login_id = s,
            Message::LoginPassword(s) => self.login.password = s,
            Message::LoginMfa(s) => self.login.mfa = s,
            Message::LoginSubmit => self.submit_login(),
            Message::TeamClicked(id) => self.send(Intent::SelectTeam(id)),
            Message::ChannelClicked(id) => self.send(Intent::OpenChannel(id)),
            Message::CategoryClicked(id) => self.send(Intent::ToggleCategory(id)),
            Message::WindowFocus(focused) => {
                // Only a delivered change counts, so the engine stays in sync.
                if self.focused != focused && self.deliver(Intent::WindowFocused(focused)) {
                    self.focused = focused;
                }
            }
            Message::DraftChanged(s) => self.draft = s,
            Message::DraftSubmit => self.submit_draft(),
            Message::ScrolledToTop => {
                if !self.load_older_pending {
                    self.load_older_pending = true;
                    self.send(Intent::LoadOlder);
                }
            }
            Message::LogoutClicked => self.send(Intent::Logout),
            Message::LinkClicked(url) => {
                // Re-checked here: the allow-list is the last line of defence.
                if safe_link(&url)
                    && let Err(e) = (self.open_url)(&url)
                {
                    // The URL is left out: links can carry secrets.
                    tracing::warn!("could not open a link in the browser: {e}");
                }
            }
            Message::ChannelLinkClicked(name) => self.send(Intent::OpenChannelByName(name)),
            Message::SystemTheme(mode) => self.theme = Some(Theme::default(mode)),
            Message::PostShown(id, size) => {
                self.record_height(&id, size.height);
                // Every showing: absent keys (never loaded, or evicted) are
                // fetched, `Ready` ones are marked as used so the cache
                // evicts least-recently shown first. Loading and Failed keys
                // need nothing.
                let media: Vec<MediaKey> = self
                    .view
                    .posts
                    .iter()
                    .find(|p| p.id == id)
                    .into_iter()
                    .flat_map(|p| &p.body.media)
                    .filter(|k| {
                        matches!(self.view.media.get(*k), None | Some(MediaState::Ready(_)))
                    })
                    .cloned()
                    .collect();
                if !media.is_empty() {
                    self.send(Intent::LoadMedia(media));
                }
                self.visible.insert(id);
            }
            Message::PostResized(id, size) => self.record_height(&id, size.height),
            Message::PostHidden(id) => {
                self.visible.remove(&id);
            }
            Message::SpacerShown { first, range } => {
                let posts = &self.view.posts;
                let start = if posts.get(range.start).is_some_and(|p| p.id == first) {
                    Some(range.start)
                } else {
                    posts.iter().position(|p| p.id == first)
                };
                if let Some(start) = start {
                    for post in posts.iter().skip(start).take(range.len()) {
                        self.heights.remove(&post.id);
                    }
                }
            }
            Message::WindowResized(size) => {
                if self.window_width != Some(size.width) {
                    self.window_width = Some(size.width);
                    // Every post re-wraps. Visible ones keep theirs: their
                    // sensors report any new size (`on_resize`).
                    let visible = &self.visible;
                    self.heights.retain(|id, _| visible.contains(id));
                }
            }
            Message::MediaTick => self.retouch_visible_media(),
            Message::Noop => {}
        }
        Task::none()
    }

    /// Stores a post's measured height against its current body and media.
    /// A report for a post no longer in the view is stale and dropped.
    fn record_height(&mut self, id: &str, px: f32) {
        if let Some(post) = self.view.posts.iter().find(|p| p.id == id) {
            let height = Height::new(px, post, &self.view.media);
            self.heights.insert(post.id.clone(), height);
        }
    }

    /// After a view for the same channel: drops the heights of posts whose
    /// body or media changed since they were measured, so they render in
    /// full and are measured again. Visible posts keep their height (their
    /// sensors report any new size) but are re-stamped.
    fn invalidate_heights(&mut self, old_media: &Arc<HashMap<MediaKey, MediaState>>) {
        if self.heights.is_empty() {
            return;
        }
        let media = &self.view.media;
        let media_changed = !Arc::ptr_eq(old_media, media);
        for post in &self.view.posts {
            let Some(height) = self.heights.get_mut(&post.id) else {
                continue;
            };
            let body_changed = !Arc::ptr_eq(&height.body, &post.body);
            let stamp = if media_changed || body_changed {
                media_stamp(&post.body.media, media)
            } else {
                height.media
            };
            if !body_changed && stamp == height.media {
                continue;
            }
            if self.visible.contains(&post.id) {
                height.body = post.body.clone();
                height.media = stamp;
            } else {
                self.heights.remove(&post.id);
            }
        }
    }

    /// Whether the main view is up (the media tick runs only then).
    pub fn logged_in(&self) -> bool {
        matches!(self.view.session, SessionState::LoggedIn { .. })
    }

    /// Sends the `Ready` media of the visible posts so the engine marks them
    /// as used; nothing if there are none.
    fn retouch_visible_media(&self) {
        let keys: Vec<MediaKey> = self
            .view
            .posts
            .iter()
            .filter(|p| self.visible.contains(&p.id))
            .flat_map(|p| &p.body.media)
            .filter(|k| matches!(self.view.media.get(*k), Some(MediaState::Ready(_))))
            .cloned()
            .collect();
        if !keys.is_empty() {
            self.send(Intent::LoadMedia(keys));
        }
    }

    fn apply_view(&mut self, view: Arc<ViewModel>) {
        let old = std::mem::replace(&mut self.view, view);
        self.load_older_pending = false;
        let new = &self.view;
        if !Arc::ptr_eq(&old.media, &new.media) {
            self.images.refresh(&new.media);
        }
        if self.login.server.is_empty()
            && let Some(server) = &new.last_server
        {
            self.login.server = server.clone();
        }
        if old.session != new.session
            && !matches!(
                new.session,
                SessionState::LoggingIn | SessionState::MfaNeeded
            )
        {
            // The sign-in attempt is over; an MFA retry no longer needs it.
            self.login.password.clear();
        }
        let was_in = matches!(old.session, SessionState::LoggedIn { .. });
        let is_in = matches!(new.session, SessionState::LoggedIn { .. });
        if is_in && !was_in {
            // A new session starts out focused in the engine.
            self.send(Intent::WindowFocused(self.focused));
        }
        if was_in && !is_in {
            self.draft.clear();
            self.in_flight = None;
            self.send_error = None;
        }
        if old.open_channel != new.open_channel {
            self.send_error = None;
            self.visible.clear();
            self.heights.clear();
        } else {
            self.invalidate_heights(&old.media);
        }
    }

    fn send(&self, intent: Intent) {
        // A failed send means the engine has stopped; nothing to do here.
        self.deliver(intent);
    }

    /// True if the engine received the intent (false once it has stopped).
    fn deliver(&self, intent: Intent) -> bool {
        self.intents
            .as_ref()
            .is_some_and(|intents| intents.send(intent).is_ok())
    }

    fn submit_login(&mut self) {
        let session = &self.view.session;
        let accepts = matches!(
            session,
            SessionState::LoggedOut { .. } | SessionState::MfaNeeded
        );
        if !accepts || self.intents.is_none() {
            return;
        }
        let mfa = match session {
            SessionState::MfaNeeded if !self.login.mfa.trim().is_empty() => {
                Some(self.login.mfa.trim().to_string())
            }
            _ => None,
        };
        let intent = Intent::Login {
            server: self.login.server.trim().to_string(),
            login_id: self.login.login_id.trim().to_string(),
            // Kept until the attempt ends: an MFA prompt resubmits it.
            password: self.login.password.clone(),
            mfa,
        };
        self.login.mfa.clear();
        self.send(intent);
    }

    fn submit_draft(&mut self) {
        if self.in_flight.is_some() || self.intents.is_none() || self.draft.trim().is_empty() {
            return;
        }
        let Some(channel_id) = self.view.open_channel.clone() else {
            return;
        };
        self.send_error = None;
        self.in_flight = Some(self.draft.clone());
        self.send(Intent::Send {
            channel_id,
            text: self.draft.clone(),
        });
    }

    pub fn view(&self) -> Element<'_, Message> {
        match &self.view.session {
            SessionState::Starting => main_view::connecting(self.view.error.as_deref()),
            SessionState::LoggedOut { .. } | SessionState::MfaNeeded | SessionState::LoggingIn => {
                login::view(&self.login, &self.view.session)
            }
            SessionState::LoggedIn { .. } => main_view::view(
                &self.view,
                &self.draft,
                self.in_flight.is_some(),
                self.send_error.as_deref(),
                &self.images,
                self.theme.as_ref().unwrap_or(&FALLBACK_THEME),
                Measured {
                    visible: &self.visible,
                    heights: &self.heights,
                },
            ),
        }
    }
}

#[cfg(test)]
mod tests {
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
        let _ = app.update(Message::DraftSubmit);

        match rx.try_recv() {
            Ok(Intent::Send { channel_id, text }) => {
                assert_eq!(channel_id, "c1");
                assert_eq!(text, "hello");
            }
            other => panic!("expected Send, got {other:?}"),
        }
        assert_eq!(app.in_flight.as_deref(), Some("hello"));
        assert_eq!(app.draft, "hello");

        let _ = app.update(Message::Engine(Output::SendOk));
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
        }));
        assert_eq!(app.in_flight, None);
        assert_eq!(app.draft, "hello");
        assert_eq!(app.send_error.as_deref(), Some("boom"));

        // A non-empty draft is left alone.
        let _ = app.update(Message::DraftChanged("newer".into()));
        let _ = app.update(Message::Engine(Output::SendFailed {
            text: "hello".into(),
            error: "boom".into(),
        }));
        assert_eq!(app.draft, "newer");
    }

    #[test]
    fn blank_draft_does_not_send() {
        let (mut app, mut rx) = app_with(logged_in_view());
        let _ = app.update(Message::DraftChanged("   \n ".into()));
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
        let _ = app.update(Message::Engine(Output::SendOk));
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
        app.heights.get(id).map(|h| h.px)
    }

    fn deliver_view(app: &mut App, view: ViewModel) {
        let _ = app.update(Message::Engine(Output::View(Arc::new(view))));
    }

    #[test]
    fn channel_switch_clears_visibility() {
        let (mut app, _rx) = app_with(view_with_media(&[], vec![]));
        let _ = app.update(shown("p1", 40.0));
        assert!(app.visible.contains("p1"));
        assert_eq!(height(&app, "p1"), Some(40.0));

        // The same channel keeps what was measured.
        let same = (*app.view).clone();
        deliver_view(&mut app, same);
        assert!(app.visible.contains("p1"));
        assert_eq!(height(&app, "p1"), Some(40.0));

        let other = ViewModel {
            open_channel: Some("c2".into()),
            ..logged_in_view()
        };
        let _ = app.update(Message::Engine(Output::View(Arc::new(other))));
        assert!(app.visible.is_empty());
        assert!(app.heights.is_empty());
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
        let _ = app.update(Message::Engine(Output::View(Arc::new(view_with_media(
            std::slice::from_ref(&key),
            vec![(key.clone(), ready())],
        )))));
        let _ = app.update(Message::Engine(Output::View(Arc::new(view_with_media(
            std::slice::from_ref(&key),
            vec![],
        )))));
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
    fn visible_media_retouched_on_tick() {
        let (a, b, c) = (ext("a"), ext("b"), ext("c"));
        let mut view = view_with_media(
            std::slice::from_ref(&a),
            vec![
                (a.clone(), ready()),
                (b.clone(), MediaState::Loading),
                (c.clone(), ready()),
            ],
        );
        // p2 is still loading; p3 is ready but off screen.
        for (id, key) in [("p2", &b), ("p3", &c)] {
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
        let _ = app.update(shown("p1", 40.0));
        let _ = app.update(shown("p2", 40.0));
        while rx.try_recv().is_ok() {}
        // Only the visible post's `Ready` key is marked as used again.
        let _ = app.update(Message::MediaTick);
        assert!(matches!(rx.try_recv(), Ok(Intent::LoadMedia(k)) if k == [a.clone()]));
        assert!(rx.try_recv().is_err());
        // Scrolled away: nothing is sent.
        let _ = app.update(Message::PostHidden("p1".into()));
        let _ = app.update(Message::PostHidden("p2".into()));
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
        assert!(!app.visible.contains("p1"));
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

    #[test]
    fn height_dropped_on_edit() {
        let (mut app, _rx) = app_with(view_with_posts(2));
        for id in ["p0", "p1"] {
            let _ = app.update(shown(id, 40.0));
            let _ = app.update(Message::PostHidden(id.into()));
        }
        // An unchanged view (same body `Arc`s) keeps both heights.
        let same = (*app.view).clone();
        deliver_view(&mut app, same);
        assert_eq!(height(&app, "p0"), Some(40.0));
        // p1 is edited: its body is a new `Arc`.
        let mut view = (*app.view).clone();
        view.posts[1].body = Arc::new((*view.posts[1].body).clone());
        deliver_view(&mut app, view);
        assert_eq!(height(&app, "p0"), Some(40.0));
        assert_eq!(height(&app, "p1"), None);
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
        // Its image loaded: the post's height is stale.
        deliver_view(&mut app, with(vec![(key.clone(), ready())]));
        assert_eq!(height(&app, "p1"), None);
        // Measured again, then evicted: stale again.
        let _ = app.update(shown("p1", 120.0));
        let _ = app.update(Message::PostHidden("p1".into()));
        deliver_view(&mut app, with(vec![]));
        assert_eq!(height(&app, "p1"), None);
    }

    #[test]
    fn heights_cleared_on_width_change() {
        let (mut app, _rx) = app_with(view_with_posts(2));
        let _ = app.update(Message::WindowResized(Size::new(1000.0, 700.0)));
        let _ = app.update(shown("p0", 40.0));
        let _ = app.update(shown("p1", 40.0));
        let _ = app.update(Message::PostHidden("p0".into()));
        // A height-only resize leaves wrapping, and so heights, unchanged.
        let _ = app.update(Message::WindowResized(Size::new(1000.0, 500.0)));
        assert_eq!(height(&app, "p0"), Some(40.0));
        // A new width re-wraps every post. The visible p1 keeps its height:
        // its sensor reports the new size itself.
        let _ = app.update(Message::WindowResized(Size::new(800.0, 500.0)));
        assert_eq!(height(&app, "p0"), None);
        assert_eq!(height(&app, "p1"), Some(40.0));
    }

    #[test]
    fn message_debug_redacts_password() {
        let s = format!("{:?}", Message::LoginPassword("hunter2".into()));
        assert!(!s.contains("hunter2"));
    }
}
