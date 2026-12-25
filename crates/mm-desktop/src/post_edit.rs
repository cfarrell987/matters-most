//! Editing and deleting your own posts in place: the editor's state and
//! view, its key binding, the inline delete confirmation, and the typing
//! slot under a composer.

use iced::keyboard::{Key, key::Named};
use iced::widget::text_editor::{self, Binding, KeyPress};
use iced::widget::{Space, button, column, container, row, text, text_editor as editor_widget};
use iced::{Center, Element, Fill, Length};

use crate::app::Message;
use crate::thread_view::reply_count_text;

/// Id of a list's editor, so opening it can focus it. A post can be in both
/// lists; only the list it was opened from shows the editor.
pub fn editor_id(in_pane: bool) -> &'static str {
    if in_pane {
        "post-editor-pane"
    } else {
        "post-editor"
    }
}
/// Height of the typing line's slot, so it never shifts the layout.
const TYPING_SLOT: f32 = 16.0;

/// What a post row needs to know about the open editor and confirmation.
#[derive(Clone, Copy, Default)]
pub struct RowState<'a> {
    pub editing: Option<&'a Editing>,
    pub deleting: Option<&'a Deleting>,
}

impl<'a> RowState<'a> {
    /// The editor, if it is open on this post in this list.
    pub fn editor_for(&self, post_id: &str, in_pane: bool) -> Option<&'a Editing> {
        self.editing
            .filter(|e| e.post_id == post_id && e.in_pane == in_pane)
    }

    /// Whether the delete confirmation is open on this post in this list.
    pub fn confirming(&self, post_id: &str, in_pane: bool) -> bool {
        self.deleting
            .is_some_and(|d| d.post_id == post_id && d.in_pane == in_pane)
    }
}

/// The post whose delete confirmation is open, and the list it is in.
#[derive(Debug, Clone, PartialEq)]
pub struct Deleting {
    pub post_id: String,
    pub in_pane: bool,
}

/// The one open inline editor.
pub struct Editing {
    pub post_id: String,
    pub in_pane: bool,
    pub content: text_editor::Content,
    pub original: String,
    pub error: Option<String>,
    pub saving: bool,
}

impl Editing {
    pub fn new(post_id: String, in_pane: bool, message: &str) -> Editing {
        Editing {
            post_id,
            in_pane,
            content: text_editor::Content::with_text(message),
            original: message.to_string(),
            error: None,
            saving: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Unchanged,
    /// Nothing left: offer to delete the post instead.
    Empty,
    Send(String),
}

/// What saving `edited` over `original` should do; trailing space is
/// ignored.
pub fn save_outcome(original: &str, edited: &str) -> SaveOutcome {
    let edited = edited.trim_end();
    if edited.trim().is_empty() {
        SaveOutcome::Empty
    } else if edited == original.trim_end() {
        SaveOutcome::Unchanged
    } else {
        SaveOutcome::Send(edited.to_string())
    }
}

/// The delete confirmation's question.
pub fn delete_prompt(reply_count: i64) -> String {
    if reply_count > 0 {
        format!(
            "Delete this message and its {}?",
            reply_count_text(reply_count)
        )
    } else {
        "Delete this message?".to_string()
    }
}

/// Enter saves, Shift+Enter breaks the line, Esc cancels.
fn key_binding(press: KeyPress) -> Option<Binding<Message>> {
    match press.key.as_ref() {
        Key::Named(Named::Enter) if !press.modifiers.shift() => {
            Some(Binding::Custom(Message::EditSave))
        }
        Key::Named(Named::Escape) => Some(Binding::Custom(Message::EditCancel)),
        _ => Binding::from_key_press(press),
    }
}

/// The editor with its error line and Save and Cancel buttons.
pub fn editor(edit: &Editing) -> Element<'_, Message> {
    let mut input = editor_widget(&edit.content)
        .id(editor_id(edit.in_pane))
        .key_binding(key_binding)
        .height(Length::Shrink);
    if !edit.saving {
        input = input.on_action(Message::EditAction);
    }
    let mut buttons = row![].spacing(6).align_y(Center);
    buttons = buttons
        .push(
            button(text("Save").size(12))
                .padding([2, 8])
                .style(button::primary)
                .on_press_maybe((!edit.saving).then_some(Message::EditSave)),
        )
        .push(
            button(text("Cancel").size(12))
                .padding([2, 8])
                .style(button::secondary)
                .on_press(Message::EditCancel),
        )
        .push(
            text("Enter to save, Esc to cancel")
                .size(11)
                .style(text::secondary),
        );
    let mut col = column![input].spacing(4).width(Fill);
    if let Some(error) = &edit.error {
        col = col.push(text(error).size(12).style(text::danger));
    }
    col.push(buttons).into()
}

/// The confirmation shown in place of a row's hover bar.
pub fn delete_confirm<'a>(reply_count: i64) -> Element<'a, Message> {
    row![
        text(delete_prompt(reply_count)).size(13),
        Space::new().width(Fill),
        button(text("Delete").size(12))
            .padding([2, 8])
            .style(button::danger)
            .on_press(Message::DeleteConfirm),
        button(text("Cancel").size(12))
            .padding([2, 8])
            .style(button::secondary)
            .on_press(Message::DeleteCancel),
    ]
    .spacing(6)
    .align_y(Center)
    .into()
}

/// The fixed-height slot under a composer, holding who is typing.
pub fn typing_slot(line: Option<&str>) -> Element<'_, Message> {
    let line = line.map(|l| text(l).size(12).style(text::secondary));
    container(line)
        .height(TYPING_SLOT)
        .padding([0, 10])
        .width(Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: Key, shift: bool) -> KeyPress {
        use iced::keyboard::Modifiers;
        KeyPress {
            key: key.clone(),
            modified_key: key,
            physical_key: iced::keyboard::key::Physical::Unidentified(
                iced::keyboard::key::NativeCode::Unidentified,
            ),
            modifiers: if shift {
                Modifiers::SHIFT
            } else {
                Modifiers::empty()
            },
            text: None,
            status: text_editor::Status::Focused { is_hovered: false },
        }
    }

    #[test]
    fn enter_saves_shift_enter_breaks_line_escape_cancels() {
        let enter = Key::Named(Named::Enter);
        assert!(matches!(
            key_binding(press(enter.clone(), false)),
            Some(Binding::Custom(Message::EditSave))
        ));
        assert!(matches!(
            key_binding(press(enter, true)),
            Some(Binding::Enter)
        ));
        assert!(matches!(
            key_binding(press(Key::Named(Named::Escape), false)),
            Some(Binding::Custom(Message::EditCancel))
        ));
    }

    #[test]
    fn save_outcome_unchanged_empty_send() {
        assert_eq!(save_outcome("a", "a "), SaveOutcome::Unchanged);
        assert_eq!(save_outcome("a", "  "), SaveOutcome::Empty);
        assert_eq!(save_outcome("a", "b"), SaveOutcome::Send("b".into()));
    }
}
