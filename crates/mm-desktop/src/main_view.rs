//! The signed-in screen: teams, channel sidebar, message list, compose and
//! status line. Also the "Connecting…" placeholder.

use chrono::{DateTime, Local, TimeZone};
use iced::font::{Style as FontStyle, Weight};
use iced::widget::{button, column, container, row, rule, scrollable, text, text_input};
use iced::{Center, Element, Fill, Font, Length};
use mm_core::{ConnState, PostItem, ViewModel};

use crate::app::Message;

const TEAM_COLUMN_WIDTH: f32 = 56.0;
const SIDEBAR_WIDTH: f32 = 240.0;
/// Within this relative distance of the top, scrolling asks for older posts.
const TOP_THRESHOLD: f32 = 0.02;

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

pub fn view<'a>(
    vm: &'a ViewModel,
    draft: &'a str,
    sending: bool,
    send_error: Option<&'a str>,
) -> Element<'a, Message> {
    let body = row![
        teams(vm),
        rule::vertical(1),
        sidebar(vm),
        rule::vertical(1),
        centre(vm, draft, sending)
    ]
    .height(Fill);

    column![body, rule::horizontal(1), footer(vm, send_error)].into()
}

fn teams(vm: &ViewModel) -> Element<'_, Message> {
    let buttons = vm.teams.iter().map(|team| {
        let current = vm.current_team.as_deref() == Some(team.id.as_str());
        button(
            text(initials(&team.display_name))
                .align_x(Center)
                .width(Fill),
        )
        .width(Fill)
        .style(if current {
            button::primary
        } else {
            button::secondary
        })
        .on_press(Message::TeamClicked(team.id.clone()))
        .into()
    });
    container(scrollable(column(buttons).spacing(6).padding(6)).height(Fill))
        .width(Length::Fixed(TEAM_COLUMN_WIDTH))
        .height(Fill)
        .into()
}

fn sidebar(vm: &ViewModel) -> Element<'_, Message> {
    let channels = vm.sections.iter().flat_map(|s| &s.channels).map(|channel| {
        let open = vm.open_channel.as_deref() == Some(channel.id.as_str());
        button(text(&channel.label))
            .width(Fill)
            .style(if open { button::primary } else { button::text })
            .on_press(Message::ChannelClicked(channel.id.clone()))
            .into()
    });
    let list = scrollable(column(channels).spacing(2).padding(6)).height(Fill);
    let sign_out = button(text("Sign out"))
        .style(button::secondary)
        .on_press(Message::LogoutClicked);

    container(column![list, container(sign_out).padding(8)])
        .width(Length::Fixed(SIDEBAR_WIDTH))
        .height(Fill)
        .into()
}

fn centre<'a>(vm: &'a ViewModel, draft: &'a str, sending: bool) -> Element<'a, Message> {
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
    let header = container(text(label).size(18).font(Font {
        weight: Weight::Bold,
        ..Font::DEFAULT
    }))
    .padding(10);

    let posts = column(vm.posts.iter().map(post_row))
        .spacing(8)
        .padding(10)
        .width(Fill);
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

    let mut compose = text_input("Write a message…", draft);
    if vm.open_channel.is_some() {
        compose = compose
            .on_input(Message::DraftChanged)
            .on_submit_maybe((!sending).then_some(Message::DraftSubmit));
    }

    column![
        header,
        rule::horizontal(1),
        list,
        container(compose).padding(10)
    ]
    .width(Fill)
    .height(Fill)
    .into()
}

fn post_row(post: &PostItem) -> Element<'_, Message> {
    let author = text(&post.author).font(Font {
        weight: Weight::Bold,
        ..Font::DEFAULT
    });
    let time = text(format_time(post.create_at, &Local)).style(text::secondary);
    let message = if post.is_system {
        text(&post.message).style(text::secondary).font(Font {
            style: FontStyle::Italic,
            ..Font::DEFAULT
        })
    } else {
        text(&post.message)
    };
    column![row![author, time].spacing(8).align_y(Center), message]
        .spacing(2)
        .into()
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
    fn initials_of_team_names() {
        assert_eq!(initials("Engineering Team"), "ET");
        assert_eq!(initials("ops"), "OP");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials(""), "");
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
