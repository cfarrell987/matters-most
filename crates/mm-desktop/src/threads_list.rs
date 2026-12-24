//! The Threads view: the followed threads of the current team, newest reply
//! first, in place of the channel. Scrolling near the bottom loads more.

use iced::widget::text::Wrapping;
use iced::widget::{Space, button, column, container, row, rule, scrollable, text};
use iced::{Center, Element, Fill};
use mm_core::{ThreadListItem, ThreadsView, ViewModel};

use crate::app::Message;
use crate::main_view::{bold, mention_pill_text, pill};
use crate::thread_view::thread_meta;

/// Within this relative distance of the bottom, scrolling loads more.
const BOTTOM_THRESHOLD: f32 = 0.98;

/// `relative_y` is 0 at the top and 1 at the bottom. NaN (content shorter
/// than the viewport) is not near the bottom.
pub fn near_bottom(relative_y: f32) -> bool {
    relative_y >= BOTTOM_THRESHOLD
}

fn item<'a>(item: &'a ThreadListItem, open: bool) -> Element<'a, Message> {
    let mut snippet = text(&item.snippet).wrapping(Wrapping::WordOrGlyph);
    if item.unread {
        snippet = snippet.font(bold());
    }
    let mut meta = row![
        text(thread_meta(item.reply_count, &item.participants))
            .size(12)
            .style(text::secondary),
        Space::new().width(Fill)
    ]
    .spacing(6)
    .align_y(Center);
    match mention_pill_text(item.mentions) {
        Some(p) => meta = meta.push(pill(p)),
        None if item.unread => meta = meta.push(text("●").size(8)),
        None => {}
    }
    let content = column![
        text(&item.channel_label).size(12).style(text::secondary),
        text(&item.author).font(bold()),
        snippet,
        meta
    ]
    .spacing(2);
    button(content)
        .width(Fill)
        .padding(8)
        .style(if open {
            button::secondary
        } else {
            button::text
        })
        .on_press(Message::OpenThread(item.root_id.clone()))
        .into()
}

pub fn view<'a>(threads: &'a ThreadsView, vm: &'a ViewModel) -> Element<'a, Message> {
    let header = container(text("Threads").size(18).font(bold())).padding(10);
    let open = vm.thread_pane.as_ref().map(|p| p.root_id.as_str());
    let mut list = column![].spacing(4).padding(10).width(Fill);
    if threads.items.is_empty() && !threads.has_more {
        list = list.push(text("No followed threads").style(text::secondary));
    }
    for entry in &threads.items {
        list = list.push(item(entry, open == Some(entry.root_id.as_str())));
    }
    if threads.has_more {
        list = list.push(text("Loading more…").size(12).style(text::secondary));
    }
    let list = scrollable(list)
        .height(Fill)
        .width(Fill)
        .on_scroll(|viewport| {
            if near_bottom(viewport.relative_offset().y) {
                Message::LoadMoreThreads
            } else {
                Message::Noop
            }
        });
    column![header, rule::horizontal(1), list]
        .width(Fill)
        .height(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_bottom_threshold() {
        assert!(near_bottom(1.0));
        assert!(near_bottom(0.99));
        assert!(!near_bottom(0.5));
        assert!(!near_bottom(0.0));
        assert!(!near_bottom(f32::NAN));
    }
}
