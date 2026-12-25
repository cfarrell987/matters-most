//! The signed-in screen: teams, channel sidebar, message list, compose and
//! status line. Also the "Connecting…" placeholder. The thread pane and the
//! Threads view have their own modules.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use chrono::{DateTime, Local, TimeZone};
use iced::font::{Style as FontStyle, Weight};
use iced::widget::text::Wrapping;
use iced::widget::{
    Space, button, column, container, hover, row, rule, scrollable, sensor, stack, text, text_input,
};
use iced::{Center, Color, Element, Fill, Font, Length, Right, Size, Theme, Top};
use mm_api::ChannelType;
use mm_core::markdown::Block;
use mm_core::{
    ChannelItem, ConnState, PostItem, Presence, ReplyContext, ReplyMode, SidebarSection, TeamItem,
    ThreadSummary, ViewModel,
};

use crate::app::Message;
use crate::emoji_picker::{self, Picker};
use crate::post_edit::{self, RowState};
use crate::reactions_view::{action_bar, chips, edited_marker};
use crate::rich_view::{ImageHandles, post_body};
use crate::thread_view::{self, mode_caption, reply_label, summary_text};
use crate::threads_list;
use crate::virtual_list::{MEASURE_ANTICIPATE, Measured, Slot, anticipate_for, plan_ranges};

const TEAM_COLUMN_WIDTH: f32 = 64.0;
const SIDEBAR_WIDTH: f32 = 240.0;
/// Width of the columns left of the channel list, with their dividers.
pub const FIXED_COLUMNS: f32 = TEAM_COLUMN_WIDTH + 1.0 + SIDEBAR_WIDTH + 1.0;
/// Within this relative distance of the top, scrolling asks for older posts.
const TOP_THRESHOLD: f32 = 0.02;
/// Gap between message rows; a spacer for several posts adds back the gaps
/// it swallowed.
pub const ROW_SPACING: f32 = 8.0;
/// A post counts as visible this far outside the viewport, so media loads
/// and rows expand before they scroll into sight.
const ANTICIPATE: f32 = 600.0;
/// Collapsed spacers re-expand only when nearly on screen, so every post
/// they stand for lies inside [`ANTICIPATE`] and reports itself.
const SPACER_ANTICIPATE: f32 = 100.0;

/// Formats epoch milliseconds as `HH:MM` in the given time zone.
pub fn format_time<Tz: TimeZone>(millis: i64, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match DateTime::from_timestamp_millis(millis) {
        Some(utc) => utc.with_timezone(tz).format("%H:%M").to_string(),
        None => String::new(),
    }
}

/// Up to two uppercase initials of a team's display name.
pub fn initials(name: &str) -> String {
    let mut words = name.split_whitespace();
    let first = words.next().and_then(|w| w.chars().next());
    let second = match words.next() {
        Some(w) => w.chars().next(),
        None => name.trim().chars().nth(1),
    };
    first
        .into_iter()
        .chain(second)
        .flat_map(char::to_uppercase)
        .collect()
}

/// `relative_y` is the offset measured from the bottom anchor: 0 at the
/// bottom, 1 at the top. NaN (content shorter than the viewport) is not
/// near the top.
pub fn near_top(relative_y: f32) -> bool {
    relative_y >= 1.0 - TOP_THRESHOLD
}

/// Longest sidebar label, in characters.
const LABEL_MAX_CHARS: usize = 28;

/// Cuts `label` to `max_chars` characters (never inside one) and appends
/// `…` when something was cut.
pub fn truncate_label(label: &str, max_chars: usize) -> String {
    match label.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", &label[..end]),
        None => label.to_string(),
    }
}

/// Text of a mention pill; `None` when there is nothing to show.
pub fn mention_pill_text(mentions: i64) -> Option<String> {
    match mentions {
        n if n <= 0 => None,
        1..=99 => Some(mentions.to_string()),
        _ => Some("99+".to_string()),
    }
}

/// A channel label is bold only when it has unread posts and is not muted.
pub fn row_bold(unread: bool, muted: bool) -> bool {
    unread && !muted
}

/// Section header text: uppercase title with a chevron for its state.
pub fn section_header_text(section: &SidebarSection) -> String {
    let chevron = if section.collapsed { '▸' } else { '▾' };
    format!("{chevron} {}", section.title.to_uppercase())
}

/// Glyph in front of a channel label; Direct channels get a presence dot instead.
fn kind_glyph(kind: &ChannelType) -> &'static str {
    match kind {
        ChannelType::Private => "◈",
        ChannelType::Group => "◎",
        _ => "#",
    }
}

pub fn bold() -> Font {
    Font {
        weight: Weight::Bold,
        ..Font::DEFAULT
    }
}

pub fn pill<'a>(label: String) -> Element<'a, Message> {
    container(
        text(label)
            .size(12)
            .wrapping(Wrapping::None)
            .style(|theme: &Theme| text::Style {
                color: Some(theme.extended_palette().danger.base.text),
            }),
    )
    .padding([0, 6])
    .style(|theme: &Theme| {
        container::Style::default()
            .background(theme.extended_palette().danger.base.color)
            .border(iced::border::rounded(8))
    })
    .into()
}

fn presence_dot<'a>(presence: Option<Presence>) -> Element<'a, Message> {
    let (glyph, pick): (&str, fn(&Theme) -> Color) = match presence {
        Some(Presence::Online) => ("●", |t| t.extended_palette().success.base.color),
        Some(Presence::Away) => ("●", |t| t.extended_palette().warning.base.color),
        Some(Presence::Dnd) => ("●", |t| t.extended_palette().danger.base.color),
        _ => ("○", |t| t.extended_palette().background.strong.color),
    };
    text(glyph)
        .size(12)
        .width(Length::Fixed(14.0))
        .style(move |theme: &Theme| text::Style {
            color: Some(pick(theme)),
        })
        .into()
}

pub fn connection_label(conn: &ConnState) -> String {
    match conn {
        ConnState::Connected => "Connected".to_string(),
        ConnState::Connecting => "Connecting…".to_string(),
        ConnState::Reconnecting { attempt } => format!("Reconnecting (attempt {attempt})…"),
        ConnState::Offline => "Offline".to_string(),
    }
}

/// Shown while a saved session is being restored. "Sign out" is the way out
/// when the server stays unreachable.
pub fn connecting<'a>(error: Option<&'a str>) -> Element<'a, Message> {
    let mut col = column![text("Connecting…").size(20)]
        .spacing(8)
        .align_x(Center);
    if let Some(error) = error {
        col = col.push(text(error).style(text::danger));
    }
    col = col.push(
        button(text("Sign out"))
            .style(button::secondary)
            .on_press(Message::LogoutClicked),
    );
    container(col).center(Fill).into()
}

/// What the signed-in screen is drawn from.
pub struct Screen<'a> {
    pub vm: &'a ViewModel,
    pub draft: &'a str,
    pub sending: bool,
    pub send_error: Option<&'a str>,
    pub thread_draft: &'a str,
    /// A reply is being sent.
    pub replying: bool,
    pub images: &'a ImageHandles,
    pub theme: &'a Theme,
    /// The channel list's sensor state.
    pub list: Measured<'a>,
    /// The thread pane's sensor state.
    pub thread_list: Measured<'a>,
    /// The open emoji picker, drawn over the list it came from.
    pub picker: Option<&'a Picker>,
    /// The open editor and delete confirmation.
    pub edit: RowState<'a>,
}

pub fn view(screen: Screen<'_>) -> Element<'_, Message> {
    let vm = screen.vm;
    let main = match &vm.threads_view {
        Some(threads) => threads_list::view(threads, vm),
        None => centre(&screen),
    };
    let mut body = row![
        teams(vm),
        rule::vertical(1),
        sidebar(vm),
        rule::vertical(1),
        main
    ]
    .height(Fill);
    if let Some(pane) = &vm.thread_pane {
        body = body
            .push(rule::vertical(1))
            .push(thread_view::view(pane, &screen));
    }

    column![body, rule::horizontal(1), footer(vm, screen.send_error)].into()
}

fn team_button<'a>(vm: &'a ViewModel, team: &'a TeamItem) -> Element<'a, Message> {
    let current = vm.current_team.as_deref() == Some(team.id.as_str());
    let initials = text(initials(&team.display_name))
        .align_x(Center)
        .width(Fill);
    let team_id = team.id.clone();
    let main = button(initials)
        .width(Fill)
        .style(if current {
            button::primary
        } else {
            button::secondary
        })
        .on_press(Message::TeamClicked(team_id));
    // The button is inset so its outer corner is free for the badge, which
    // overlaps the corner and edge only, never the initials.
    let base = container(main).padding(iced::Padding {
        top: 8.0,
        right: 6.0,
        bottom: 0.0,
        left: 0.0,
    });
    let badge: Option<Element<'a, Message>> = match mention_pill_text(team.mentions) {
        Some(label) => Some(pill(label)),
        None => team.unread.then(|| text("●").size(8).into()),
    };
    match badge {
        Some(badge) => stack![
            base,
            container(badge).width(Fill).align_x(Right).align_y(Top)
        ]
        .into(),
        None => base.into(),
    }
}

fn teams(vm: &ViewModel) -> Element<'_, Message> {
    let buttons = vm.teams.iter().map(|team| team_button(vm, team));
    container(scrollable(column(buttons).spacing(6).padding(6)).height(Fill))
        .width(Length::Fixed(TEAM_COLUMN_WIDTH))
        .height(Fill)
        .into()
}

fn channel_row<'a>(vm: &'a ViewModel, channel: &'a ChannelItem) -> Element<'a, Message> {
    let open = vm.threads_view.is_none() && vm.open_channel.as_deref() == Some(channel.id.as_str());
    let prefix: Element<'a, Message> = if channel.kind == ChannelType::Direct {
        presence_dot(channel.presence)
    } else {
        text(kind_glyph(&channel.kind))
            .width(Length::Fixed(14.0))
            .into()
    };
    let mut label = text(truncate_label(&channel.label, LABEL_MAX_CHARS))
        .wrapping(Wrapping::None)
        .width(Fill);
    if row_bold(channel.unread, channel.muted) {
        label = label.font(bold());
    }
    if channel.muted && !open {
        label = label.style(text::secondary);
    }
    // The label takes the remaining width and is clipped; the pill keeps its
    // full size.
    let mut content = row![prefix, container(label).width(Fill).clip(true)]
        .spacing(6)
        .align_y(Center);
    if let Some(p) = mention_pill_text(channel.mentions) {
        content = content.push(pill(p));
    }
    button(content)
        .width(Fill)
        .style(if open { button::primary } else { button::text })
        .on_press(Message::ChannelClicked(channel.id.clone()))
        .into()
}

/// A section's channel rows. Collapsed or not, every channel the core kept
/// is shown: it already trimmed a collapsed section to unread, mentioned and
/// open channels.
fn rows<'a>(vm: &'a ViewModel, section: &'a SidebarSection) -> Vec<Element<'a, Message>> {
    section
        .channels
        .iter()
        .map(|c| channel_row(vm, c))
        .collect()
}

/// The Threads entry above the first section: Collapsed mode with an inbox.
fn threads_entry(vm: &ViewModel) -> Option<Element<'_, Message>> {
    let entry = vm.threads_entry.as_ref()?;
    let mut label = text("Threads").wrapping(Wrapping::None).width(Fill);
    if entry.unread {
        label = label.font(bold());
    }
    let mut content = row![text("≡").width(Length::Fixed(14.0)), label]
        .spacing(6)
        .align_y(Center);
    if let Some(p) = mention_pill_text(entry.mentions) {
        content = content.push(pill(p));
    }
    Some(
        button(content)
            .width(Fill)
            .style(if entry.selected {
                button::primary
            } else {
                button::text
            })
            .on_press(Message::ShowThreads)
            .into(),
    )
}

/// The footer's "Threads: Collapsed | Inline" toggle and where the choice
/// is saved.
fn mode_toggle(vm: &ViewModel) -> Element<'_, Message> {
    let option = |label: &'static str, mode: ReplyMode| {
        button(text(label).size(13))
            .padding([2, 8])
            .style(if vm.reply_mode == mode {
                button::primary
            } else {
                button::secondary
            })
            .on_press(Message::SetReplyMode(mode))
    };
    column![
        row![
            text("Threads:").size(13),
            option("Collapsed", ReplyMode::Collapsed),
            option("Inline", ReplyMode::Inline)
        ]
        .spacing(4)
        .align_y(Center),
        text(mode_caption(vm.reply_mode_scope))
            .size(11)
            .style(text::secondary)
    ]
    .spacing(4)
    .into()
}

fn sidebar(vm: &ViewModel) -> Element<'_, Message> {
    let mut list = column![].spacing(2).padding(6);
    list = list.extend(threads_entry(vm));
    for section in &vm.sections {
        list = list.push(
            button(text(section_header_text(section)).size(12).font(bold()))
                .width(Fill)
                .style(button::text)
                .on_press(Message::CategoryClicked(section.id.clone())),
        );
        for row in rows(vm, section) {
            list = list.push(row);
        }
    }
    let list = scrollable(list).height(Fill);
    let sign_out = button(text("Sign out"))
        .style(button::secondary)
        .on_press(Message::LogoutClicked);

    let footer = column![mode_toggle(vm), sign_out].spacing(8);
    container(column![list, container(footer).padding(8)])
        .width(Length::Fixed(SIDEBAR_WIDTH))
        .height(Fill)
        .into()
}

/// The messages one list's sensors send.
pub struct ListMessages {
    pub shown: fn(String, Size) -> Message,
    pub measured: fn(String, Size) -> Message,
    pub resized: fn(String, Size) -> Message,
    pub hidden: fn(String) -> Message,
    pub spacer: fn(String, Range<usize>) -> Message,
}

const CHANNEL_LIST: ListMessages = ListMessages {
    shown: Message::PostShown,
    measured: Message::PostMeasured,
    resized: Message::PostResized,
    hidden: Message::PostHidden,
    spacer: channel_spacer,
};

fn channel_spacer(first: String, range: Range<usize>) -> Message {
    Message::SpacerShown { first, range }
}

/// The rows of a virtual list over `posts`, which start at index `offset`
/// of the list's posts: posts in full or wrapped in sensors, measured
/// hidden runs as spacers (see [`plan_ranges`]).
pub fn virtual_rows<'a>(
    posts: &'a [PostItem],
    offset: usize,
    measured: Measured<'a>,
    messages: &'static ListMessages,
    row: impl Fn(&'a PostItem) -> Element<'a, Message>,
) -> Vec<Element<'a, Message>> {
    // Ids are borrowed from the view; a message clones one only when it
    // fires (`on_hide` takes its message up front).
    let ids = posts.iter().map(|p| p.id.as_str());
    plan_ranges(ids, measured.visible, |id| measured.height(id))
        .into_iter()
        .map(|(slot, range)| match slot {
            Slot::Post(i) => {
                let post = &posts[i];
                let id = post.id.as_str();
                let shown = sensor(row(post))
                    .key_ref(id)
                    .anticipate(anticipate_for(ANTICIPATE, measured.reach(id)))
                    .on_show(move |size| (messages.shown)(id.to_owned(), size))
                    .on_resize(move |size| (messages.resized)(id.to_owned(), size))
                    .on_hide((messages.hidden)(post.id.clone()));
                if measured.needs_measure(id) {
                    // Reports the size from anywhere, for the inner sensor's
                    // anticipation. Gone once measured: its own key type
                    // gives the inner sensor fresh state then, so it checks
                    // again with the full height.
                    sensor(shown)
                        .key(MeasureKey::of(id))
                        .anticipate(MEASURE_ANTICIPATE)
                        .on_show(move |size| (messages.measured)(id.to_owned(), size))
                        .into()
                } else {
                    shown.into()
                }
            }
            Slot::Spacer(height) => {
                let first = posts[range.start].id.as_str();
                let height = height + ROW_SPACING * (range.len().saturating_sub(1)) as f32;
                let range = range.start + offset..range.end + offset;
                // Keyed apart from post sensors (another key type) so no
                // state carries over.
                sensor(Space::new().width(Fill).height(Length::Fixed(height)))
                    .key(SpacerKey::of(first))
                    .anticipate(anticipate_for(SPACER_ANTICIPATE, Some(height)))
                    .on_show(move |_| (messages.spacer)(first.to_owned(), range.clone()))
                    .into()
            }
        })
        .collect()
}

fn centre<'a>(screen: &Screen<'a>) -> Element<'a, Message> {
    let Screen {
        vm, images, theme, ..
    } = *screen;
    let label = vm
        .open_channel
        .as_deref()
        .and_then(|id| {
            vm.sections
                .iter()
                .flat_map(|s| &s.channels)
                .find(|c| c.id == id)
        })
        .map(|c| c.label.as_str())
        .unwrap_or("");
    let header = container(text(label).size(18).font(bold())).padding(10);

    let rows = virtual_rows(&vm.posts, 0, screen.list, &CHANNEL_LIST, |post| {
        post_row(post, vm, images, theme, screen.edit, true)
    });
    let posts = column(rows).spacing(ROW_SPACING).padding(10).width(Fill);
    let list = scrollable(posts)
        .anchor_bottom()
        .height(Fill)
        .width(Fill)
        .on_scroll(|viewport| {
            if near_top(viewport.relative_offset().y) {
                Message::ScrolledToTop
            } else {
                Message::Noop
            }
        });

    let mut compose = text_input("Write a message…", screen.draft);
    if vm.open_channel.is_some() {
        compose = compose
            .on_input(Message::DraftChanged)
            .on_submit_maybe((!screen.sending).then_some(Message::DraftSubmit));
    }

    let centre = column![
        header,
        rule::horizontal(1),
        list,
        container(compose).padding(10),
        post_edit::typing_slot(vm.typing.as_deref())
    ]
    .width(Fill)
    .height(Fill);
    match screen.picker.filter(|p| !p.in_pane) {
        Some(p) => stack![centre, emoji_picker::overlay(p, vm, images)].into(),
        None => centre.into(),
    }
}

/// A spacer sensor's key: a hash of the first post it covers, so it needs
/// no allocation.
#[derive(Clone, PartialEq)]
struct SpacerKey(u64);

impl SpacerKey {
    fn of(first: &str) -> SpacerKey {
        SpacerKey(hash_id(first))
    }
}

/// A measuring sensor's key: a hash of its post's id.
#[derive(Clone, PartialEq)]
struct MeasureKey(u64);

impl MeasureKey {
    fn of(id: &str) -> MeasureKey {
        MeasureKey(hash_id(id))
    }
}

fn hash_id(id: &str) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

/// A system post's text: its paragraphs joined by spaces.
fn system_text(post: &PostItem) -> String {
    post.body
        .blocks
        .iter()
        .filter_map(|b| match b {
            Block::Paragraph(inlines) => {
                Some(inlines.iter().map(|i| i.text.as_str()).collect::<String>())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Collapsed mode: the reply count and participants under a root. Bold
/// with a mention pill when unread; a click opens the thread.
fn summary_line<'a>(post: &'a PostItem, summary: &ThreadSummary) -> Element<'a, Message> {
    let mut label = text(summary_text(summary))
        .size(13)
        .style(|theme: &Theme| text::Style {
            color: Some(theme.extended_palette().primary.base.color),
        });
    if summary.unread {
        label = label.font(bold());
    }
    let mut content = row![label].spacing(6).align_y(Center);
    if let Some(p) = mention_pill_text(summary.mentions) {
        content = content.push(pill(p));
    }
    button(content)
        .padding(0)
        .style(button::text)
        .on_press(Message::OpenThread(post.id.clone()))
        .into()
}

/// Inline mode: what a reply answers, above its body; a click opens the
/// thread.
fn reply_line(context: &ReplyContext) -> Element<'_, Message> {
    button(text(reply_label(context)).size(12).style(text::secondary))
        .padding(0)
        .style(button::text)
        .on_press(Message::OpenThread(context.root_id.clone()))
        .into()
}

/// A post's row, with its reactions and an action bar while hovered. In
/// the channel list (`in_channel`) it also shows its reply label or thread
/// summary and the bar has Reply.
pub fn post_row<'a>(
    post: &'a PostItem,
    vm: &'a ViewModel,
    images: &'a ImageHandles,
    theme: &'a Theme,
    edit: RowState<'a>,
    in_channel: bool,
) -> Element<'a, Message> {
    let body: Element<'a, Message> = if post.is_system {
        text(system_text(post))
            .style(text::secondary)
            .font(Font {
                style: FontStyle::Italic,
                ..Font::DEFAULT
            })
            .into()
    } else if let Some(e) = edit.editing.filter(|e| e.post_id == post.id) {
        post_edit::editor(e)
    } else {
        post_body(post, vm, images, theme)
    };
    let editing = edit.editing.is_some_and(|e| e.post_id == post.id);
    let mut col = column![].spacing(2).width(Fill);
    if !post.continuation {
        let author = text(&post.author).font(bold());
        let time = text(format_time(post.create_at, &Local)).style(text::secondary);
        col = col.push(row![author, time].spacing(8).align_y(Center));
    }
    if in_channel {
        col = col.extend(post.reply_to.as_ref().map(reply_line));
    }
    col = col
        .push(body)
        .extend((post.edited && !editing).then(edited_marker))
        .extend(chips(post, images));
    if in_channel {
        col = col.extend(post.thread.as_ref().map(|s| summary_line(post, s)));
    }
    if post.is_system || editing {
        return col.into();
    }
    if edit.deleting == Some(post.id.as_str()) {
        return col.push(post_edit::delete_confirm(post.reply_count)).into();
    }
    let bar = action_bar(post, vm, images, in_channel);
    hover(col, container(bar).width(Fill).align_x(Right))
}

fn footer<'a>(vm: &'a ViewModel, send_error: Option<&'a str>) -> Element<'a, Message> {
    let mut status = row![text(connection_label(&vm.connection)).size(13)].spacing(16);
    for error in vm.error.as_deref().into_iter().chain(send_error) {
        status = status.push(text(error).size(13).style(text::danger));
    }
    container(status).padding([4, 10]).width(Fill).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    #[test]
    fn format_time_uses_given_offset() {
        // 2026-12-24T13:05:00Z
        let millis = 1_798_117_500_000;
        let utc = FixedOffset::east_opt(0).unwrap();
        let plus_two = FixedOffset::east_opt(2 * 3600).unwrap();
        let minus_five_thirty = FixedOffset::west_opt(5 * 3600 + 1800).unwrap();
        assert_eq!(format_time(millis, &utc), "13:05");
        assert_eq!(format_time(millis, &plus_two), "15:05");
        assert_eq!(format_time(millis, &minus_five_thirty), "07:35");
    }

    #[test]
    fn truncate_label_rules() {
        assert_eq!(truncate_label("general", 28), "general");
        let exact = "a".repeat(28);
        assert_eq!(truncate_label(&exact, 28), exact);
        let long = "b".repeat(29);
        assert_eq!(truncate_label(&long, 28), format!("{}…", "b".repeat(28)));
        // Multibyte characters are cut on a char boundary.
        let wide = "日本語".repeat(10);
        let cut = truncate_label(&wide, 28);
        assert_eq!(cut.chars().count(), 29);
        assert!(cut.ends_with('…'));
        assert_eq!(truncate_label("日本語", 3), "日本語");
    }

    #[test]
    fn initials_of_team_names() {
        assert_eq!(initials("Engineering Team"), "ET");
        assert_eq!(initials("ops"), "OP");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials(""), "");
    }

    #[test]
    fn mention_pill_text_caps_at_99() {
        assert_eq!(mention_pill_text(0), None);
        assert_eq!(mention_pill_text(5), Some("5".into()));
        assert_eq!(mention_pill_text(99), Some("99".into()));
        assert_eq!(mention_pill_text(150), Some("99+".into()));
    }

    #[test]
    fn row_style_bold_only_when_unread_and_not_muted() {
        assert!(row_bold(true, false));
        assert!(!row_bold(true, true));
        assert!(!row_bold(false, false));
        assert!(!row_bold(false, true));
    }

    #[test]
    fn section_header_shows_chevron_and_uppercase() {
        let mut s = SidebarSection {
            id: "c".into(),
            title: "Channels".into(),
            collapsed: false,
            channels: vec![],
        };
        assert_eq!(section_header_text(&s), "▾ CHANNELS");
        s.collapsed = true;
        assert_eq!(section_header_text(&s), "▸ CHANNELS");
    }

    #[test]
    fn collapsed_section_still_renders_the_channels_core_kept() {
        // The core already trimmed a collapsed section to unread, mentioned
        // and open channels; the view shows all of them.
        let section = SidebarSection {
            id: "c".into(),
            title: "Channels".into(),
            collapsed: true,
            channels: vec![ChannelItem {
                id: "c1".into(),
                label: "Town Square".into(),
                kind: ChannelType::Open,
                unread: false,
                mentions: 0,
                muted: false,
                presence: None,
            }],
        };
        let vm = ViewModel {
            session: mm_core::SessionState::LoggedIn {
                username: "alice".into(),
            },
            connection: ConnState::Connected,
            teams: vec![],
            current_team: None,
            sections: vec![section.clone()],
            last_server: None,
            open_channel: Some("c1".into()),
            posts: vec![],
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
        };
        assert_eq!(rows(&vm, &section).len(), 1);
    }

    #[test]
    fn near_top_threshold() {
        assert!(near_top(1.0));
        assert!(near_top(0.985));
        assert!(!near_top(0.5));
        assert!(!near_top(0.0));
        assert!(!near_top(f32::NAN));
    }

    #[test]
    fn connection_labels() {
        assert_eq!(connection_label(&ConnState::Connected), "Connected");
        assert_eq!(
            connection_label(&ConnState::Reconnecting { attempt: 3 }),
            "Reconnecting (attempt 3)…"
        );
        assert_eq!(connection_label(&ConnState::Offline), "Offline");
    }
}
