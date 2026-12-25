//! A post's row: author line, body or inline editor, reactions, thread
//! summary, and the hover bar or delete confirmation.

use chrono::Local;
use iced::font::Style as FontStyle;
use iced::widget::{button, column, container, hover, row, text};
use iced::{Center, Element, Fill, Font, Right, Theme};
use mm_core::markdown::Block;
use mm_core::{PostItem, ReplyContext, ThreadSummary, ViewModel};

use crate::app::Message;
use crate::main_view::{bold, format_time, mention_pill_text, pill};
use crate::post_edit::{self, RowState};
use crate::reactions_view::{action_bar, chips, edited_marker};
use crate::rich_view::{ImageHandles, post_body};
use crate::thread_view::{reply_label, summary_text};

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
    } else if let Some(e) = edit.editor_for(&post.id, !in_channel) {
        post_edit::editor(e)
    } else {
        post_body(post, vm, images, theme)
    };
    let editing = edit.editor_for(&post.id, !in_channel).is_some();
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
    if edit.confirming(&post.id, !in_channel) {
        return col.push(post_edit::delete_confirm(post.reply_count)).into();
    }
    let bar = action_bar(post, vm, images, in_channel);
    hover(col, container(bar).width(Fill).align_x(Right))
}
