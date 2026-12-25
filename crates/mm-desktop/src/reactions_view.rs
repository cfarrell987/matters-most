//! What a post row adds around its body: the `(edited)` marker, reaction
//! chips, and the action bar shown while the row is hovered.

use iced::widget::{Row, button, container, image, row, text, tooltip};
use iced::{Center, ContentFit, Element, alignment};
use mm_core::{PostItem, ReactionChip, ViewModel};

use crate::app::Message;
use crate::rich_view::{EMOJI_SIZE, ImageHandles};
use crate::thread_view::thread_target;

/// "(edited)", right after the body.
pub fn edited_marker<'a>() -> Element<'a, Message> {
    text("(edited)").size(11).style(text::secondary).into()
}

/// A custom emoji's image, if its bytes have been decoded.
fn custom_image<'a>(
    key: &mm_core::MediaKey,
    images: &ImageHandles,
) -> Option<Element<'a, Message>> {
    images.get(key).map(|handle| {
        image(handle.clone())
            .width(EMOJI_SIZE)
            .height(EMOJI_SIZE)
            .content_fit(ContentFit::Contain)
            .into()
    })
}

/// An emoji by name: its glyph, else its custom image, else `:name:`.
fn emoji_by_name<'a>(name: &'a str, vm: &ViewModel, images: &ImageHandles) -> Element<'a, Message> {
    if let Some(e) = emojis::get_by_shortcode(name) {
        return text(e.as_str()).size(15).into();
    }
    let custom = vm.custom_emoji.iter().find(|c| c.name == name);
    custom
        .and_then(|c| custom_image(&mm_core::MediaKey::Emoji(c.id.clone()), images))
        .unwrap_or_else(|| text(format!(":{name}:")).size(12).into())
}

fn chip<'a>(
    post: &'a PostItem,
    chip: &'a ReactionChip,
    images: &ImageHandles,
) -> Element<'a, Message> {
    let face: Element<'a, Message> = match (&chip.glyph, &chip.custom) {
        (Some(glyph), _) => text(glyph.as_str()).size(15).into(),
        (None, Some(key)) => custom_image(key, images)
            .unwrap_or_else(|| text(format!(":{}:", chip.name)).size(12).into()),
        (None, None) => text(format!(":{}:", chip.name)).size(12).into(),
    };
    let body = row![face, text(chip.count).size(12)]
        .spacing(4)
        .align_y(Center);
    let button = button(body)
        .padding([1, 6])
        .style(if chip.mine {
            button::primary
        } else {
            button::secondary
        })
        .on_press(Message::ReactionClicked {
            post_id: post.id.clone(),
            emoji: chip.name.clone(),
            mine: chip.mine,
        });
    tooltip(
        button,
        container(text(chip.who.as_str()).size(12))
            .padding([2, 6])
            .style(container::rounded_box),
        tooltip::Position::Top,
    )
    .into()
}

/// The reaction chips under a post, if it has any.
pub fn chips<'a>(post: &'a PostItem, images: &ImageHandles) -> Option<Element<'a, Message>> {
    if post.reactions.is_empty() {
        return None;
    }
    let chips = post.reactions.iter().map(|c| chip(post, c, images));
    Some(
        Row::with_children(chips)
            .spacing(4)
            .align_y(alignment::Vertical::Center)
            .wrap()
            .into(),
    )
}

/// The buttons shown while a post is hovered: the quick reactions, the
/// picker, in the channel list (`in_channel`) Reply, and Edit and Delete
/// where allowed.
pub fn action_bar<'a>(
    post: &'a PostItem,
    vm: &'a ViewModel,
    images: &ImageHandles,
    in_channel: bool,
) -> Row<'a, Message> {
    let small = |content: Element<'a, Message>, message: Message| {
        button(content)
            .padding([2, 6])
            .style(button::secondary)
            .on_press(message)
    };
    let mut bar = row![].spacing(4).align_y(Center);
    for name in &vm.quick_reactions {
        bar = bar.push(small(
            emoji_by_name(name, vm, images),
            Message::QuickReact {
                post_id: post.id.clone(),
                emoji: name.clone(),
            },
        ));
    }
    bar = bar.push(small(
        text("+☺").size(13).into(),
        Message::OpenPicker {
            post_id: post.id.clone(),
            in_pane: !in_channel,
        },
    ));
    if in_channel {
        bar = bar.push(small(
            text("Reply").size(12).into(),
            Message::OpenThread(thread_target(post).to_string()),
        ));
    }
    if post.can_edit {
        bar = bar.push(small(
            text("Edit").size(12).into(),
            Message::EditClicked {
                post_id: post.id.clone(),
                in_pane: !in_channel,
            },
        ));
    }
    if post.can_delete {
        bar = bar.push(small(
            text("Delete").size(12).into(),
            Message::DeleteClicked {
                post_id: post.id.clone(),
                in_pane: !in_channel,
            },
        ));
    }
    bar
}

/// The images of custom emoji among the quick reactions.
pub fn quick_media(vm: &ViewModel) -> impl Iterator<Item = mm_core::MediaKey> + '_ {
    vm.quick_reactions
        .iter()
        .filter(|name| emojis::get_by_shortcode(name).is_none())
        .filter_map(|name| vm.custom_emoji.iter().find(|c| c.name == *name))
        .map(|c| mm_core::MediaKey::Emoji(c.id.clone()))
}
