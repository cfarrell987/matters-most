//! The thread pane: a fixed right-hand column with the thread's root, its
//! replies and a reply box. Also the text of thread summaries and reply
//! labels the other views show.

use iced::widget::{Space, button, column, container, row, rule, scrollable, text, text_input};
use iced::{Center, Element, Fill, Length};
use mm_core::{ModeScope, PostItem, ReplyContext, ThreadPane, ThreadSummary};

use crate::app::Message;
use crate::emoji_picker;
use crate::main_view::{ListMessages, ROW_SPACING, Screen, bold, virtual_rows};
use crate::post_edit;
use crate::post_row::post_row;

pub const PANE_WIDTH: f32 = 400.0;
/// The pane with its divider: what it takes from the channel list.
pub const PANE_COLUMN: f32 = PANE_WIDTH + 1.0;

const THREAD_LIST: ListMessages = ListMessages {
    shown: Message::ThreadPostShown,
    measured: Message::ThreadPostMeasured,
    resized: Message::ThreadPostResized,
    hidden: Message::ThreadPostHidden,
    spacer: thread_spacer,
};

fn thread_spacer(first: String, range: std::ops::Range<usize>) -> Message {
    Message::ThreadSpacerShown { first, range }
}

/// "1 reply" or "N replies".
pub fn reply_count_text(count: i64) -> String {
    if count == 1 {
        "1 reply".to_string()
    } else {
        format!("{count} replies")
    }
}

/// The reply count, then the participants if any: "3 replies · bob, carol".
pub fn thread_meta(count: i64, participants: &[String]) -> String {
    let count = reply_count_text(count);
    if participants.is_empty() {
        count
    } else {
        format!("{count} · {}", participants.join(", "))
    }
}

/// The line under a root in Collapsed mode.
pub fn summary_text(summary: &ThreadSummary) -> String {
    thread_meta(summary.reply_count, &summary.participants)
}

/// The line above a reply in Inline mode.
pub fn reply_label(context: &ReplyContext) -> String {
    match (&context.root_author, &context.snippet) {
        (Some(author), Some(snippet)) if !snippet.is_empty() => {
            format!("Replying to @{author}: {snippet}")
        }
        (Some(author), _) => format!("Replying to @{author}"),
        (None, _) => "Replying to a thread".to_string(),
    }
}

/// The thread a post's Reply button opens: its root's, or its own.
pub fn thread_target(post: &PostItem) -> &str {
    if post.root_id.is_empty() {
        &post.id
    } else {
        &post.root_id
    }
}

/// The header button's label and the follow state a click asks for. An
/// unknown state (not fetched yet, or refused) offers a neutral Follow.
pub fn follow_button(following: Option<bool>) -> (&'static str, bool) {
    match following {
        Some(true) => ("Unfollow", false),
        Some(false) | None => ("Follow", true),
    }
}

/// The caption under the reply-mode toggle.
pub fn mode_caption(scope: ModeScope) -> &'static str {
    match scope {
        ModeScope::Account => "Saved to your account",
        ModeScope::ThisApp => "This app only",
    }
}

fn divider<'a>(label: String) -> Element<'a, Message> {
    row![
        rule::horizontal(1),
        text(label).size(12).style(text::secondary),
        rule::horizontal(1)
    ]
    .spacing(8)
    .align_y(Center)
    .into()
}

pub fn view<'a>(pane: &'a ThreadPane, screen: &Screen<'a>) -> Element<'a, Message> {
    let Screen {
        vm,
        images,
        theme,
        edit,
        ..
    } = *screen;
    let (label, follow) = follow_button(pane.following);
    let follow = button(text(label).size(13))
        .padding([2, 8])
        .style(button::secondary)
        .on_press(Message::ToggleFollow(pane.root_id.clone(), follow));
    let close = button(text("×").size(18))
        .padding([0, 8])
        .style(button::text)
        .on_press(Message::CloseThread);
    let title = column![
        text("Thread").size(16).font(bold()),
        text(&pane.channel_label).size(12).style(text::secondary)
    ];
    let header = container(
        row![title, Space::new().width(Fill)]
            .push(follow)
            .push(close)
            .spacing(8)
            .align_y(Center),
    )
    .padding(10);

    let row = |post| post_row(post, vm, images, theme, edit, false);
    let root = pane.root.as_slice();
    let mut items = virtual_rows(root, 0, screen.thread_list, &THREAD_LIST, row);
    items.push(divider(if pane.loading {
        "Loading…".to_string()
    } else {
        reply_count_text(pane.replies.len() as i64)
    }));
    items.extend(virtual_rows(
        &pane.replies,
        root.len(),
        screen.thread_list,
        &THREAD_LIST,
        row,
    ));
    let list = scrollable(column(items).spacing(ROW_SPACING).padding(10).width(Fill))
        .anchor_bottom()
        .height(Fill)
        .width(Fill);

    let mut compose = text_input("Reply…", screen.thread_draft);
    if pane.channel_id.is_some() {
        compose = compose
            .on_input(Message::ThreadDraftChanged)
            .on_submit_maybe((!screen.replying).then_some(Message::SubmitReply));
    }

    let pane = column![
        header,
        rule::horizontal(1),
        list,
        container(compose).padding(10),
        post_edit::typing_slot(pane.typing.as_deref())
    ]
    .width(Length::Fixed(PANE_WIDTH))
    .height(Fill);
    // Always a stack, so the list keeps its scroll offset when the picker
    // opens or closes.
    let card = screen
        .picker
        .filter(|p| p.in_pane)
        .map(|p| emoji_picker::overlay(p, vm, images));
    emoji_picker::layered(pane.into(), card)
        .width(Length::Fixed(PANE_WIDTH))
        .height(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_counts_replies_and_names_participants() {
        let mut summary = ThreadSummary {
            reply_count: 3,
            participants: vec!["bob".into(), "carol".into()],
            last_reply_at: 0,
            unread: false,
            mentions: 0,
        };
        assert_eq!(summary_text(&summary), "3 replies · bob, carol");
        summary.reply_count = 1;
        summary.participants.clear();
        assert_eq!(summary_text(&summary), "1 reply");
    }

    #[test]
    fn reply_label_falls_back_when_root_unknown() {
        let mut context = ReplyContext {
            root_id: "r".into(),
            root_author: Some("bob".into()),
            snippet: Some("hello there".into()),
        };
        assert_eq!(reply_label(&context), "Replying to @bob: hello there");
        context.snippet = Some(String::new());
        assert_eq!(reply_label(&context), "Replying to @bob");
        context.root_author = None;
        context.snippet = None;
        assert_eq!(reply_label(&context), "Replying to a thread");
    }

    #[test]
    fn reply_button_targets_the_root() {
        let root = PostItem {
            id: "r".into(),
            author: String::new(),
            create_at: 0,
            body: std::sync::Arc::new(mm_core::rich_post(&Default::default())),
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
        };
        assert_eq!(thread_target(&root), "r");
        let reply = PostItem {
            id: "a".into(),
            root_id: "r".into(),
            ..root.clone()
        };
        assert_eq!(thread_target(&reply), "r");
    }

    #[test]
    fn follow_button_offers_follow_when_state_unknown() {
        assert_eq!(follow_button(Some(true)), ("Unfollow", false));
        assert_eq!(follow_button(Some(false)), ("Follow", true));
        assert_eq!(follow_button(None), ("Follow", true));
    }

    #[test]
    fn mode_caption_names_where_the_choice_lives() {
        assert_eq!(mode_caption(ModeScope::Account), "Saved to your account");
        assert_eq!(mode_caption(ModeScope::ThisApp), "This app only");
    }
}
