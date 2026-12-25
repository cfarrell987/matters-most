//! Application state and the `update` / `view` entry points iced calls.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{fmt, io};

use iced::theme::{Base, Mode};
use iced::{Element, Size, Task, Theme};
use mm_core::{
    ConnState, Intent, MediaKey, MediaState, Output, PostItem, ReplyMode, SessionState, ViewModel,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::emoji_picker::{self, Picker, PickerTab};
use crate::login::{self, LoginForm};
use crate::main_view::{self, Screen};
use crate::notifier::Notifier;
use crate::post_edit::{self, Deleting, Editing, SaveOutcome};
use crate::reactions_view::quick_media;
use crate::rich_view::{ImageHandles, safe_link};
use crate::thread_view;
use crate::virtual_list::ListState;

pub struct App {
    intents: Option<UnboundedSender<Intent>>,
    view: Arc<ViewModel>,
    login: LoginForm,
    draft: String,
    /// Text of the send the engine is working on.
    in_flight: Option<String>,
    /// Set after `LoadOlder` is sent; cleared by the next `View`.
    load_older_pending: bool,
    /// Inbox length when `LoadMoreThreads` was last sent, and when: one
    /// request per page. A failed one brings no page, so scrolling asks
    /// again after [`THREADS_RETRY`].
    threads_requested_at: Option<(usize, Instant)>,
    /// Replies being written in the thread pane, by root (never empty).
    thread_drafts: HashMap<String, String>,
    /// The clock (replaced in tests).
    now: fn() -> Instant,
    /// Root and text of the reply the engine is sending.
    thread_in_flight: Option<(String, String)>,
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
    /// What the open channel's post sensors reported.
    list: ListState,
    /// What the thread pane's post sensors reported (the pane's own heights).
    thread_list: ListState,
    window_width: Option<f32>,
    /// Channel list width the heights were measured at: posts re-wrap when
    /// it changes (see [`App::list_width`]).
    measured_width: Option<f32>,
    /// Opens a URL in the system browser (a recorder in tests).
    open_url: fn(&str) -> io::Result<()>,
    /// The window's display scale factor, once known; sent to the engine.
    scale: Option<f32>,
    /// The open emoji picker.
    picker: Option<Picker>,
    /// `LoadCustomEmoji` was sent for a recent emoji that needs it.
    custom_emoji_asked: bool,
    /// The open inline editor (at most one).
    editing: Option<Editing>,
    /// The post whose delete confirmation is open.
    deleting: Option<Deleting>,
    /// Shows desktop notifications.
    notifier: Notifier,
}

/// The keys of `post` a showing asks the engine for: absent ones (never
/// loaded, or evicted) to fetch, `Ready` ones to mark as used. Loading and
/// Failed keys need nothing.
fn wanted_media<'a>(
    post: &'a PostItem,
    media: &'a HashMap<MediaKey, MediaState>,
) -> impl Iterator<Item = &'a MediaKey> {
    post.media()
        .filter(|k| matches!(media.get(*k), None | Some(MediaState::Ready(_))))
}

/// Whether a media key needs asking for: absent, or ready (to mark as used).
fn missing_or_ready(media: &HashMap<MediaKey, MediaState>, key: &MediaKey) -> bool {
    matches!(media.get(key), None | Some(MediaState::Ready(_)))
}

/// The thread pane's posts: its root, then the replies.
fn pane_posts(vm: &ViewModel) -> impl Iterator<Item = &PostItem> + Clone {
    vm.thread_pane
        .iter()
        .flat_map(|p| p.root.iter().chain(&p.replies))
}

/// The posts of the channel list, or of the thread pane's list.
fn list_posts(vm: &ViewModel, pane: bool) -> impl Iterator<Item = &PostItem> + Clone {
    let channel = (!pane).then_some(vm.posts.iter()).into_iter().flatten();
    channel.chain(pane.then(|| pane_posts(vm)).into_iter().flatten())
}

fn open_in_browser(url: &str) -> io::Result<()> {
    opener::open_browser(url).map_err(io::Error::other)
}

#[derive(Clone)]
pub enum Message {
    EngineReady(UnboundedSender<Intent>),
    Engine(Output),
    /// A desktop notification was clicked.
    NoticeClicked(mm_core::Notice),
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
    /// An unmeasured post reported its size, wherever it is in the list.
    PostMeasured(String, Size),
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
    /// engine's stale-media sweep never takes a visible image, and fetch
    /// any of its images that are absent.
    MediaTick,
    /// The main window opened: its scale factor is asked for.
    WindowOpened(iced::window::Id),
    /// The window's display scale factor, at start-up and when it changes.
    ScaleFactor(f32),
    /// A thread summary, reply label or Reply button: show it in the pane.
    OpenThread(String),
    CloseThread,
    /// The sidebar's Threads entry.
    ShowThreads,
    /// The Threads view scrolled near its bottom.
    LoadMoreThreads,
    /// The pane's Follow/Unfollow button: root id and the new state.
    ToggleFollow(String, bool),
    /// The sidebar footer's Collapsed | Inline toggle.
    SetReplyMode(ReplyMode),
    ThreadDraftChanged(String),
    SubmitReply,
    /// The thread pane's counterparts of the `Post…` and `SpacerShown`
    /// messages, for its own list.
    ThreadPostShown(String, Size),
    ThreadPostMeasured(String, Size),
    ThreadPostResized(String, Size),
    ThreadPostHidden(String),
    ThreadSpacerShown {
        first: String,
        range: Range<usize>,
    },
    /// A reaction chip: removes my reaction when `mine`, else adds one.
    ReactionClicked {
        post_id: String,
        emoji: String,
        mine: bool,
    },
    /// A quick-reaction button in the hover bar.
    QuickReact {
        post_id: String,
        emoji: String,
    },
    /// The hover bar's picker button; `in_pane` for the thread pane's list.
    OpenPicker {
        post_id: String,
        in_pane: bool,
    },
    PickerQuery(String),
    PickerTab(PickerTab),
    PickerChose(String),
    /// The picker's backdrop or Escape.
    ClosePicker,
    /// A row's Edit button.
    EditClicked {
        post_id: String,
        in_pane: bool,
    },
    EditAction(iced::widget::text_editor::Action),
    EditSave,
    EditCancel,
    /// A row's Delete button.
    DeleteClicked {
        post_id: String,
        in_pane: bool,
    },
    DeleteConfirm,
    DeleteCancel,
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
            // Only the id: notification text stays out of logs.
            Message::NoticeClicked(n) => f.debug_tuple("NoticeClicked").field(&n.post_id).finish(),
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
            Message::PostMeasured(id, size) => {
                f.debug_tuple("PostMeasured").field(id).field(size).finish()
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
            Message::WindowOpened(id) => f.debug_tuple("WindowOpened").field(id).finish(),
            Message::ScaleFactor(s) => f.debug_tuple("ScaleFactor").field(s).finish(),
            Message::OpenThread(s) => f.debug_tuple("OpenThread").field(s).finish(),
            Message::CloseThread => f.write_str("CloseThread"),
            Message::ShowThreads => f.write_str("ShowThreads"),
            Message::LoadMoreThreads => f.write_str("LoadMoreThreads"),
            Message::ToggleFollow(id, follow) => f
                .debug_tuple("ToggleFollow")
                .field(id)
                .field(follow)
                .finish(),
            Message::SetReplyMode(m) => f.debug_tuple("SetReplyMode").field(m).finish(),
            Message::ThreadDraftChanged(s) => f.debug_tuple("ThreadDraftChanged").field(s).finish(),
            Message::SubmitReply => f.write_str("SubmitReply"),
            Message::ThreadPostShown(id, size) => f
                .debug_tuple("ThreadPostShown")
                .field(id)
                .field(size)
                .finish(),
            Message::ThreadPostMeasured(id, size) => f
                .debug_tuple("ThreadPostMeasured")
                .field(id)
                .field(size)
                .finish(),
            Message::ThreadPostResized(id, size) => f
                .debug_tuple("ThreadPostResized")
                .field(id)
                .field(size)
                .finish(),
            Message::ThreadPostHidden(id) => f.debug_tuple("ThreadPostHidden").field(id).finish(),
            Message::ThreadSpacerShown { first, range } => f
                .debug_struct("ThreadSpacerShown")
                .field("first", first)
                .field("range", range)
                .finish(),
            Message::ReactionClicked {
                post_id,
                emoji,
                mine,
            } => f
                .debug_struct("ReactionClicked")
                .field("post_id", post_id)
                .field("emoji", emoji)
                .field("mine", mine)
                .finish(),
            Message::QuickReact { post_id, emoji } => f
                .debug_struct("QuickReact")
                .field("post_id", post_id)
                .field("emoji", emoji)
                .finish(),
            Message::OpenPicker { post_id, in_pane } => f
                .debug_struct("OpenPicker")
                .field("post_id", post_id)
                .field("in_pane", in_pane)
                .finish(),
            Message::PickerQuery(s) => f.debug_tuple("PickerQuery").field(s).finish(),
            Message::PickerTab(t) => f.debug_tuple("PickerTab").field(t).finish(),
            Message::PickerChose(s) => f.debug_tuple("PickerChose").field(s).finish(),
            Message::ClosePicker => f.write_str("ClosePicker"),
            Message::EditClicked { post_id, in_pane } => f
                .debug_struct("EditClicked")
                .field("post_id", post_id)
                .field("in_pane", in_pane)
                .finish(),
            Message::EditAction(a) => f.debug_tuple("EditAction").field(a).finish(),
            Message::EditSave => f.write_str("EditSave"),
            Message::EditCancel => f.write_str("EditCancel"),
            Message::DeleteClicked { post_id, in_pane } => f
                .debug_struct("DeleteClicked")
                .field("post_id", post_id)
                .field("in_pane", in_pane)
                .finish(),
            Message::DeleteConfirm => f.write_str("DeleteConfirm"),
            Message::DeleteCancel => f.write_str("DeleteCancel"),
            Message::Noop => f.write_str("Noop"),
        }
    }
}

/// Colours for rich text before the OS scheme is reported (iced's own
/// default for "no preference"). Only the signed-in view uses them, and the
/// report arrives long before a session is up.
const FALLBACK_THEME: Theme = Theme::Light;

/// How long a `LoadMoreThreads` that brought no page blocks asking again.
const THREADS_RETRY: Duration = Duration::from_secs(2);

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
        reply_mode: ReplyMode::Inline,
        reply_mode_scope: mm_core::ModeScope::ThisApp,
        thread_pane: None,
        threads_view: None,
        threads_entry: None,
        typing: None,
        quick_reactions: Vec::new(),
        recent_emoji: Vec::new(),
        custom_emoji: Default::default(),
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
            threads_requested_at: None,
            thread_drafts: HashMap::new(),
            now: Instant::now,
            thread_in_flight: None,
            send_error: None,
            focused: true,
            images: ImageHandles::default(),
            theme: None,
            list: ListState::default(),
            thread_list: ListState::default(),
            window_width: None,
            measured_width: None,
            open_url: open_in_browser,
            scale: None,
            picker: None,
            editing: None,
            deleting: None,
            custom_emoji_asked: false,
            notifier: Notifier::default(),
        }
    }

    /// Start-up: the app plus queries for the OS colour scheme and the
    /// window's scale factor (also asked for when the window opens, in case
    /// it is not open yet).
    pub fn boot() -> (App, Task<Message>) {
        let scale = iced::window::latest()
            .and_then(iced::window::scale_factor)
            .map(Message::ScaleFactor);
        let theme = iced::system::theme().map(Message::SystemTheme);
        (App::new(), Task::batch([theme, scale]))
    }

    /// The theme for iced: `None` (follow the OS) until the scheme is reported.
    pub fn theme(&self) -> Option<Theme> {
        self.theme.clone()
    }

    pub fn update(&mut self, m: Message) -> Task<Message> {
        match m {
            Message::EngineReady(intents) => {
                self.intents = Some(intents);
                if let Some(scale) = self.scale {
                    self.send(Intent::SetScale(scale));
                }
            }
            Message::Engine(Output::View(view)) => self.apply_view(view),
            Message::Engine(Output::SendOk {
                root_id: Some(root),
            }) => {
                self.send_error = None;
                // Keep anything typed while the send was in flight.
                if let Some((_, text)) = self.thread_in_flight.take_if(|(r, _)| *r == root)
                    && self.thread_drafts.get(&root) == Some(&text)
                {
                    self.thread_drafts.remove(&root);
                }
            }
            Message::Engine(Output::SendFailed {
                root_id: Some(root),
                text,
                error,
            }) => {
                self.thread_in_flight = None;
                self.send_error = Some(error);
                // Back into its own thread's draft, open or not, if empty.
                self.thread_drafts.entry(root).or_insert(text);
            }
            Message::Engine(Output::SendOk { root_id: None }) => {
                self.send_error = None;
                // Keep anything typed while the send was in flight.
                if self.in_flight.take().as_deref() == Some(self.draft.as_str()) {
                    self.draft.clear();
                }
            }
            Message::Engine(Output::SendFailed {
                root_id: None,
                text,
                error,
            }) => {
                self.in_flight = None;
                self.send_error = Some(error);
                if self.draft.is_empty() {
                    self.draft = text;
                }
            }
            Message::Engine(Output::EditOk { post_id }) => {
                if self.editing.as_ref().is_some_and(|e| e.post_id == post_id) {
                    self.editing = None;
                }
            }
            Message::Engine(Output::EditFailed {
                post_id,
                text,
                error,
            }) => {
                if let Some(e) = self.editing.as_mut().filter(|e| e.post_id == post_id) {
                    e.content = iced::widget::text_editor::Content::with_text(&text);
                    e.error = Some(error);
                    e.saving = false;
                }
            }
            // A notice that arrives as the session ends is dropped.
            Message::Engine(Output::Notify(notice)) if self.logged_in() => {
                return self.notifier.show(notice);
            }
            Message::Engine(Output::Notify(_)) => {}
            Message::NoticeClicked(notice) => {
                self.send(Intent::OpenNotice {
                    channel_id: notice.channel_id,
                    team_id: notice.team_id,
                    root_id: notice.root_id,
                });
                return iced::window::latest().and_then(iced::window::gain_focus);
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
            Message::DraftChanged(s) => {
                if !s.is_empty()
                    && let Some(channel_id) = self.view.open_channel.clone()
                {
                    self.send(Intent::Typing {
                        channel_id,
                        root_id: None,
                    });
                }
                self.draft = s;
            }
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
            Message::PostShown(id, size) => self.post_shown(false, id, size),
            Message::PostMeasured(id, size) => {
                let view = self.view.clone();
                self.list.measure(view.posts.iter(), id, size.height);
            }
            Message::PostResized(id, size) => {
                let view = self.view.clone();
                self.list.record(view.posts.iter(), &id, size.height);
            }
            Message::PostHidden(id) => {
                self.list.visible.remove(&id);
            }
            Message::SpacerShown { first, range } => {
                let view = self.view.clone();
                self.list.spacer_shown(view.posts.iter(), &first, range);
            }
            Message::ThreadPostShown(id, size) => self.post_shown(true, id, size),
            Message::ThreadPostMeasured(id, size) => {
                let view = self.view.clone();
                self.thread_list.measure(pane_posts(&view), id, size.height);
            }
            Message::ThreadPostResized(id, size) => {
                let view = self.view.clone();
                self.thread_list.record(pane_posts(&view), &id, size.height);
            }
            Message::ThreadPostHidden(id) => {
                self.thread_list.visible.remove(&id);
            }
            Message::ThreadSpacerShown { first, range } => {
                let view = self.view.clone();
                self.thread_list
                    .spacer_shown(pane_posts(&view), &first, range);
            }
            Message::WindowResized(size) => {
                self.window_width = Some(size.width);
                self.sync_list_width();
            }
            Message::MediaTick => self.request_visible_media(),
            Message::WindowOpened(id) => {
                return iced::window::scale_factor(id).map(Message::ScaleFactor);
            }
            Message::ScaleFactor(scale) => {
                if self.scale != Some(scale) {
                    self.scale = Some(scale);
                    self.send(Intent::SetScale(scale));
                }
            }
            Message::OpenThread(root_id) => self.send(Intent::OpenThread(root_id)),
            Message::CloseThread => self.send(Intent::CloseThread),
            Message::ShowThreads => self.send(Intent::ShowThreads),
            Message::LoadMoreThreads => {
                if let Some(threads) = &self.view.threads_view {
                    let (len, now) = (threads.items.len(), (self.now)());
                    let again = |&(asked, at): &(usize, Instant)| {
                        asked != len || now.duration_since(at) >= THREADS_RETRY
                    };
                    if threads.has_more && self.threads_requested_at.as_ref().is_none_or(again) {
                        self.threads_requested_at = Some((len, now));
                        self.send(Intent::LoadMoreThreads);
                    }
                }
            }
            Message::ToggleFollow(root_id, follow) => {
                self.send(Intent::FollowThread { root_id, follow });
            }
            Message::SetReplyMode(mode) => {
                if mode != self.view.reply_mode {
                    self.send(Intent::SetReplyMode(mode));
                }
            }
            Message::ThreadDraftChanged(s) => {
                if let Some(pane) = &self.view.thread_pane {
                    if let (false, Some(channel_id)) = (s.is_empty(), pane.channel_id.clone()) {
                        self.send(Intent::Typing {
                            channel_id,
                            root_id: Some(pane.root_id.clone()),
                        });
                    }
                    if s.is_empty() {
                        self.thread_drafts.remove(&pane.root_id);
                    } else {
                        self.thread_drafts.insert(pane.root_id.clone(), s);
                    }
                }
            }
            Message::SubmitReply => self.submit_reply(),
            Message::ReactionClicked {
                post_id,
                emoji,
                mine,
            } => self.send(if mine {
                Intent::RemoveReaction { post_id, emoji }
            } else {
                Intent::AddReaction { post_id, emoji }
            }),
            Message::QuickReact { post_id, emoji } => {
                self.send(Intent::AddReaction { post_id, emoji });
            }
            Message::OpenPicker { post_id, in_pane } => {
                self.send(Intent::LoadCustomEmoji);
                self.picker = Some(Picker::new(post_id, in_pane));
                return iced::widget::operation::focus(emoji_picker::SEARCH_ID);
            }
            Message::PickerQuery(query) => {
                if let Some(picker) = &mut self.picker {
                    picker.query = query;
                }
                self.request_picker_media();
            }
            Message::PickerTab(tab) => {
                if let Some(picker) = &mut self.picker {
                    picker.tab = tab;
                    picker.query.clear();
                }
                self.request_picker_media();
            }
            Message::PickerChose(emoji) => {
                if let Some(picker) = self.picker.take() {
                    self.send(Intent::AddReaction {
                        post_id: picker.post_id,
                        emoji,
                    });
                }
            }
            Message::ClosePicker => self.picker = None,
            Message::EditClicked { post_id, in_pane } => return self.open_editor(post_id, in_pane),
            Message::EditAction(action) => {
                if let Some(e) = self.editing.as_mut().filter(|e| !e.saving) {
                    e.content.perform(action);
                }
            }
            Message::EditSave => self.save_edit(),
            Message::EditCancel => self.editing = None,
            Message::DeleteClicked { post_id, in_pane } => {
                self.editing = None;
                self.deleting = Some(Deleting { post_id, in_pane });
            }
            Message::DeleteConfirm => {
                if let Some(d) = self.deleting.take() {
                    self.send(Intent::DeletePost(d.post_id));
                }
            }
            Message::DeleteCancel => self.deleting = None,
            Message::Noop => {}
        }
        Task::none()
    }

    /// Opens the editor on a loaded post, closing any other editor and
    /// delete confirmation.
    fn open_editor(&mut self, post_id: String, in_pane: bool) -> Task<Message> {
        let Some(post) = list_posts(&self.view, in_pane).find(|p| p.id == post_id) else {
            return Task::none();
        };
        self.editing = Some(Editing::new(post_id, in_pane, &post.body.source));
        self.deleting = None;
        iced::widget::operation::focus(post_edit::editor_id(in_pane))
    }

    /// Drops the editor and delete confirmation whose post is gone from
    /// its list, or no longer yours to change (a pane closed or moved to
    /// another root takes its posts with it). The editor outlives the edit
    /// window, so a refused save still finds it and keeps your text.
    fn prune_edit_state(&mut self) {
        let allowed = |vm: &ViewModel, id: &str, in_pane: bool| {
            list_posts(vm, in_pane)
                .find(|p| p.id == id)
                .is_some_and(|p| p.can_delete)
        };
        if let Some(e) = &self.editing
            && !allowed(&self.view, &e.post_id, e.in_pane)
        {
            self.editing = None;
        }
        if let Some(d) = &self.deleting
            && !allowed(&self.view, &d.post_id, d.in_pane)
        {
            self.deleting = None;
        }
    }

    fn save_edit(&mut self) {
        let Some(e) = self.editing.as_mut().filter(|e| !e.saving) else {
            return;
        };
        match post_edit::save_outcome(&e.original, &e.content.text()) {
            SaveOutcome::Unchanged => self.editing = None,
            SaveOutcome::Empty => {
                self.deleting = self.editing.take().map(|e| Deleting {
                    post_id: e.post_id,
                    in_pane: e.in_pane,
                });
            }
            SaveOutcome::Send(text) => {
                e.saving = true;
                e.error = None;
                let post_id = e.post_id.clone();
                self.send(Intent::EditPost { post_id, text });
            }
        }
    }

    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// Asks for the images of the custom emoji the picker shows now.
    fn request_picker_media(&self) {
        let Some(picker) = &self.picker else {
            return;
        };
        let keys: Vec<MediaKey> = emoji_picker::shown_media(picker, &self.view)
            .into_iter()
            .filter(|k| matches!(self.view.media.get(k), None | Some(MediaState::Ready(_))))
            .collect();
        if !keys.is_empty() {
            self.send(Intent::LoadMedia(keys));
        }
    }

    /// The open thread's reply draft.
    fn thread_draft(&self) -> &str {
        let pane = self.view.thread_pane.as_ref();
        pane.and_then(|p| self.thread_drafts.get(&p.root_id))
            .map_or("", String::as_str)
    }

    fn list_mut(&mut self, pane: bool) -> &mut ListState {
        if pane {
            &mut self.thread_list
        } else {
            &mut self.list
        }
    }

    /// A post's showing sensor saw it near the viewport. Every showing asks
    /// for the post's media, so evicted images come back and the cache
    /// evicts least-recently shown first.
    fn post_shown(&mut self, pane: bool, id: String, size: Size) {
        let view = self.view.clone();
        let posts = list_posts(&view, pane);
        let media: Vec<MediaKey> = posts
            .clone()
            .find(|p| p.id == id)
            .into_iter()
            .flat_map(|p| wanted_media(p, &view.media))
            .cloned()
            .chain(quick_media(&view).filter(|k| missing_or_ready(&view.media, k)))
            .collect();
        let list = self.list_mut(pane);
        list.record(posts, &id, size.height);
        list.visible.insert(id);
        if !media.is_empty() {
            self.send(Intent::LoadMedia(media));
        }
    }

    /// The channel list's width: the window's less the fixed columns and,
    /// when open, the thread pane. `None` until the window size is known.
    pub fn list_width(&self) -> Option<f32> {
        let pane = if self.view.thread_pane.is_some() {
            thread_view::PANE_COLUMN
        } else {
            0.0
        };
        self.window_width
            .map(|w| w - main_view::FIXED_COLUMNS - pane)
    }

    /// Marks the channel list's hidden heights stale when its width changed.
    fn sync_list_width(&mut self) {
        let width = self.list_width();
        if width != self.measured_width {
            self.measured_width = width;
            self.list.width_changed();
        }
    }

    /// Whether the main view is up (the media tick runs only then).
    pub fn logged_in(&self) -> bool {
        matches!(self.view.session, SessionState::LoggedIn { .. })
    }

    /// The media tick: asks for the visible posts' media as a showing does,
    /// so `Ready` images are marked as used (the stale sweep never takes
    /// one on screen) and absent ones (evicted while on screen) are fetched
    /// again. Nothing is sent if there are none.
    fn request_visible_media(&self) {
        let channel = self
            .view
            .posts
            .iter()
            .filter(|p| self.list.visible.contains(&p.id));
        let pane = pane_posts(&self.view).filter(|p| self.thread_list.visible.contains(&p.id));
        let keys: Vec<MediaKey> = channel
            .chain(pane)
            .flat_map(|p| wanted_media(p, &self.view.media))
            .cloned()
            .chain(quick_media(&self.view).filter(|k| missing_or_ready(&self.view.media, k)))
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
            self.picker = None;
            self.editing = None;
            self.deleting = None;
            self.custom_emoji_asked = false;
            self.draft.clear();
            self.in_flight = None;
            self.send_error = None;
            self.thread_drafts.clear();
            self.thread_in_flight = None;
        }
        if old.open_channel != new.open_channel {
            self.send_error = None;
            self.picker = None;
            self.editing = None;
            self.deleting = None;
        }
        let new = self.view.clone();
        let mut wanted = Vec::new();
        // The Threads view replaces the list: its sensors are gone, and
        // what they last reported no longer holds when it comes back.
        let list_left = old.threads_view.is_none() && new.threads_view.is_some();
        if old.open_channel != new.open_channel || list_left {
            self.list.clear();
        } else {
            wanted = self.list.invalidate(&new.posts, &old.media, &new.media);
        }
        if new.threads_view.is_none() {
            self.threads_requested_at = None;
        } else {
            self.picker = None;
        }
        let root = |vm: &ViewModel| vm.thread_pane.as_ref().map(|p| p.root_id.clone());
        let new_root = root(&new);
        if root(&old) != new_root {
            self.thread_list.clear();
        } else {
            wanted.extend(
                self.thread_list
                    .invalidate(pane_posts(&new), &old.media, &new.media),
            );
        }
        if self.picker.as_ref().is_some_and(|p| p.in_pane) && root(&old) != new_root {
            self.picker = None;
        }
        self.prune_edit_state();
        self.sync_list_width();
        if !wanted.is_empty() {
            self.send(Intent::LoadMedia(wanted));
        }
        // A recent emoji that is no unicode shortcode may be a custom one,
        // whose image needs the list: ask for it once.
        let unknown = |names: &[String]| names.iter().any(|n| !mm_core::emoji::is_system(n));
        if !self.custom_emoji_asked
            && new.custom_emoji.is_empty()
            && (old.quick_reactions != new.quick_reactions || old.recent_emoji != new.recent_emoji)
            && (unknown(&new.quick_reactions) || unknown(&new.recent_emoji))
        {
            self.custom_emoji_asked = true;
            self.send(Intent::LoadCustomEmoji);
        }
        // The custom emoji list arrives after the picker opens.
        if !Arc::ptr_eq(&old.custom_emoji, &new.custom_emoji) {
            self.request_picker_media();
            let keys: Vec<MediaKey> = quick_media(&new)
                .filter(|k| missing_or_ready(&new.media, k))
                .collect();
            if !keys.is_empty() {
                self.send(Intent::LoadMedia(keys));
            }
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

    /// Mirrors [`App::submit_draft`] for the thread pane's reply.
    fn submit_reply(&mut self) {
        if self.thread_in_flight.is_some()
            || self.intents.is_none()
            || self.thread_draft().trim().is_empty()
        {
            return;
        }
        let Some(pane) = &self.view.thread_pane else {
            return;
        };
        let Some(channel_id) = pane.channel_id.clone() else {
            return;
        };
        let root_id = pane.root_id.clone();
        let text = self.thread_draft().to_string();
        self.send_error = None;
        self.thread_in_flight = Some((root_id.clone(), text.clone()));
        self.send(Intent::Send {
            channel_id,
            text,
            root_id: Some(root_id),
        });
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
            root_id: None,
        });
    }

    pub fn view(&self) -> Element<'_, Message> {
        match &self.view.session {
            SessionState::Starting => main_view::connecting(self.view.error.as_deref()),
            SessionState::LoggedOut { .. } | SessionState::MfaNeeded | SessionState::LoggingIn => {
                login::view(&self.login, &self.view.session)
            }
            SessionState::LoggedIn { .. } => main_view::view(Screen {
                vm: &self.view,
                draft: &self.draft,
                sending: self.in_flight.is_some(),
                send_error: self.send_error.as_deref(),
                thread_draft: self.thread_draft(),
                replying: self.thread_in_flight.is_some(),
                images: &self.images,
                theme: self.theme.as_ref().unwrap_or(&FALLBACK_THEME),
                list: self.list.measured(),
                thread_list: self.thread_list.measured(),
                picker: self.picker.as_ref(),
                edit: post_edit::RowState {
                    editing: self.editing.as_ref(),
                    deleting: self.deleting.as_ref(),
                },
            }),
        }
    }
}

#[cfg(test)]
mod tests;
