//! The emoji picker: a card stacked over the list it was opened from. This
//! module holds its state, the pure lookups behind it and its view.

use iced::widget::{
    Space, button, column, container, image, mouse_area, row, scrollable, stack, text, text_input,
    tooltip,
};
use iced::{Bottom, ContentFit, Element, Fill, Length, Right, Theme};
use mm_api::CustomEmoji;
use mm_core::emoji::{self, Category, SystemEmoji};
use mm_core::{MediaKey, ViewModel};

use crate::app::Message;
use crate::rich_view::ImageHandles;

pub const CARD_WIDTH: f32 = 360.0;
pub const CARD_HEIGHT: f32 = 320.0;
const CELL: f32 = 32.0;
const PER_ROW: usize = 10;
/// A search shows this many matches at most.
pub const SEARCH_LIMIT: usize = 120;
/// The Custom tab shows (and fetches images for) this many emoji at most;
/// the rest are reached by search.
const TAB_LIMIT: usize = 240;
/// Id of the search input, so opening the picker can focus it.
pub const SEARCH_ID: &str = "emoji-picker-search";

/// `base` with the picker card (if open) stacked over it. The result is a
/// stack either way, so `base` keeps its widget state (a list's scroll
/// offset, the composer) when the picker opens or closes.
pub fn layered<'a>(
    base: Element<'a, Message>,
    overlay: Option<Element<'a, Message>>,
) -> iced::widget::Stack<'a, Message> {
    let layers = stack![base];
    match overlay {
        Some(card) => layers.push(card),
        None => layers,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTab {
    Recent,
    Group(Category),
    Custom,
}

/// An open picker: the post it reacts to and where it was opened from.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    pub post_id: String,
    pub in_pane: bool,
    pub query: String,
    pub tab: PickerTab,
}

impl Picker {
    pub fn new(post_id: String, in_pane: bool) -> Picker {
        Picker {
            post_id,
            in_pane,
            query: String::new(),
            tab: PickerTab::Recent,
        }
    }

    /// What the card shows now: matches while a query is typed, else the tab.
    pub fn items(&self, recent: &[String], custom: &[CustomEmoji]) -> Vec<PickItem> {
        let query = self.query.trim();
        if query.is_empty() {
            let mut items = tab_items(self.tab, recent, custom);
            if self.tab == PickerTab::Custom {
                items.truncate(TAB_LIMIT);
            }
            items
        } else {
            search(query, custom, SEARCH_LIMIT)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickItem {
    Unicode { name: String, glyph: &'static str },
    Custom { name: String, id: String },
}

impl PickItem {
    pub fn name(&self) -> &str {
        match self {
            PickItem::Unicode { name, .. } | PickItem::Custom { name, .. } => name,
        }
    }

    /// The image a custom emoji needs.
    pub fn media_key(&self) -> Option<MediaKey> {
        match self {
            PickItem::Custom { id, .. } => Some(MediaKey::Emoji(id.clone())),
            PickItem::Unicode { .. } => None,
        }
    }
}

fn unicode_item(e: &'static SystemEmoji) -> PickItem {
    PickItem::Unicode {
        name: e.name().to_string(),
        glyph: e.glyph,
    }
}

fn custom_item(c: &CustomEmoji) -> PickItem {
    PickItem::Custom {
        name: c.name.clone(),
        id: c.id.clone(),
    }
}

/// Up to `limit` emoji with a name containing `query` (any case):
/// unicode first, then custom.
pub fn search(query: &str, custom: &[CustomEmoji], limit: usize) -> Vec<PickItem> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return Vec::new();
    }
    let unicode = emoji::picker()
        .iter()
        .filter(|e| e.names.iter().any(|s| s.contains(&query)))
        .map(unicode_item);
    let customs = custom
        .iter()
        .filter(|c| c.name.to_lowercase().contains(&query))
        .map(custom_item);
    unicode.chain(customs).take(limit).collect()
}

/// The emoji of a tab. Recent names that match no unicode emoji or custom
/// emoji are left out.
pub fn tab_items(tab: PickerTab, recent: &[String], custom: &[CustomEmoji]) -> Vec<PickItem> {
    match tab {
        PickerTab::Recent => recent
            .iter()
            .filter_map(|name| {
                // Keep the name as stored, even if it is an alias.
                emoji::glyph(name)
                    .map(|glyph| PickItem::Unicode {
                        name: name.clone(),
                        glyph,
                    })
                    .or_else(|| custom.iter().find(|c| c.name == *name).map(custom_item))
            })
            .collect(),
        PickerTab::Group(category) => category.emoji().map(unicode_item).collect(),
        PickerTab::Custom => custom.iter().map(custom_item).collect(),
    }
}

fn tab_label(tab: PickerTab) -> &'static str {
    match tab {
        PickerTab::Recent => "🕘",
        PickerTab::Group(Category::SmileysEmotion) => "😀",
        PickerTab::Group(Category::PeopleBody) => "👋",
        PickerTab::Group(Category::AnimalsNature) => "🐻",
        PickerTab::Group(Category::FoodDrink) => "🍔",
        PickerTab::Group(Category::TravelPlaces) => "✈",
        PickerTab::Group(Category::Activities) => "⚽",
        PickerTab::Group(Category::Objects) => "💡",
        PickerTab::Group(Category::Symbols) => "❤",
        PickerTab::Group(Category::Flags) => "🏁",
        PickerTab::Custom => "Custom",
    }
}

/// The tabs, in order; Custom only when the server has custom emoji.
pub fn tabs(has_custom: bool) -> Vec<PickerTab> {
    std::iter::once(PickerTab::Recent)
        .chain(Category::ALL.map(PickerTab::Group))
        .chain(has_custom.then_some(PickerTab::Custom))
        .collect()
}

/// The image keys of the items the card shows now, for the media path.
pub fn shown_media(picker: &Picker, vm: &ViewModel) -> Vec<MediaKey> {
    picker
        .items(&vm.recent_emoji, &vm.custom_emoji)
        .iter()
        .filter_map(PickItem::media_key)
        .collect()
}

fn cell<'a>(item: &PickItem, images: &'a ImageHandles) -> Element<'a, Message> {
    let name = item.name();
    let face: Element<'a, Message> = match item {
        PickItem::Unicode { glyph, .. } => text(*glyph).size(20).into(),
        PickItem::Custom { id, .. } => match images.get(&MediaKey::Emoji(id.clone())) {
            Some(handle) => image(handle.clone())
                .width(24)
                .height(24)
                .content_fit(ContentFit::Contain)
                .into(),
            None => text("…").size(14).into(),
        },
    };
    let choose = button(container(face).center(Fill))
        .width(CELL)
        .height(CELL)
        .padding(0)
        .style(button::text)
        .on_press(Message::PickerChose(name.to_string()));
    tooltip(
        choose,
        container(text(format!(":{name}:")).size(12))
            .padding([2, 6])
            .style(container::rounded_box),
        tooltip::Position::Bottom,
    )
    .into()
}

/// The picker layer: a click-away backdrop and the card at the bottom right.
pub fn overlay<'a>(
    picker: &'a Picker,
    vm: &'a ViewModel,
    images: &'a ImageHandles,
) -> Element<'a, Message> {
    let search = text_input("Search emoji", &picker.query)
        .id(SEARCH_ID)
        .on_input(Message::PickerQuery)
        .size(14);
    let mut tab_row = row![].spacing(2);
    for tab in tabs(!vm.custom_emoji.is_empty()) {
        let selected = picker.query.trim().is_empty() && picker.tab == tab;
        tab_row = tab_row.push(
            button(text(tab_label(tab)).size(14))
                .padding([2, 4])
                .style(if selected {
                    button::primary
                } else {
                    button::text
                })
                .on_press(Message::PickerTab(tab)),
        );
    }
    let items = picker.items(&vm.recent_emoji, &vm.custom_emoji);
    let mut grid = column![];
    for line in items.chunks(PER_ROW) {
        grid = grid.push(row(line.iter().map(|item| cell(item, images))));
    }
    if items.is_empty() {
        grid = grid.push(text("No emoji").size(13).style(text::secondary));
    }
    let card =
        container(column![search, tab_row, scrollable(grid).width(Fill).height(Fill)].spacing(6))
            .padding(8)
            .width(CARD_WIDTH)
            .height(CARD_HEIGHT)
            .style(|theme: &Theme| {
                let mut style = container::bordered_box(theme);
                style.background = Some(theme.extended_palette().background.base.color.into());
                style
            });
    // The card captures clicks so they never reach the backdrop.
    let card = mouse_area(card).on_press(Message::Noop);
    stack![
        mouse_area(Space::new().width(Fill).height(Fill)).on_press(Message::ClosePicker),
        container(card)
            .width(Fill)
            .height(Fill)
            .padding(12)
            .align_x(Right)
            .align_y(Bottom)
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

/// Escape closes the picker, whatever has focus.
pub fn escape_pressed(
    event: iced::Event,
    _status: iced::event::Status,
    _id: iced::window::Id,
) -> Option<Message> {
    use iced::keyboard::{Event::KeyPressed, Key, key::Named};
    match event {
        iced::Event::Keyboard(KeyPressed {
            key: Key::Named(Named::Escape),
            ..
        }) => Some(Message::ClosePicker),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use iced::keyboard::{Event::KeyPressed, Key, Location, Modifiers, key};

    fn press(named: key::Named) -> iced::Event {
        iced::Event::Keyboard(KeyPressed {
            key: Key::Named(named),
            modified_key: Key::Named(named),
            physical_key: key::Physical::Unidentified(key::NativeCode::Unidentified),
            location: Location::Standard,
            modifiers: Modifiers::empty(),
            text: None,
            repeat: false,
        })
    }

    #[test]
    fn escape_maps_to_close_picker_and_other_keys_to_nothing() {
        let status = iced::event::Status::Ignored;
        let id = iced::window::Id::unique();
        assert!(matches!(
            escape_pressed(press(key::Named::Escape), status, id),
            Some(Message::ClosePicker)
        ));
        assert!(escape_pressed(press(key::Named::Enter), status, id).is_none());
        let char_key =
            iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::empty()));
        assert!(escape_pressed(char_key, status, id).is_none());
    }

    fn custom(names: &[&str]) -> Vec<CustomEmoji> {
        names
            .iter()
            .map(|n| CustomEmoji {
                id: format!("id-{n}"),
                name: n.to_string(),
            })
            .collect()
    }

    #[test]
    fn search_matches_shortcode_substring() {
        let items = search("thumb", &[], 120);
        assert!(
            items
                .iter()
                .any(|i| matches!(i, PickItem::Unicode { glyph: "👍", .. }))
        );
    }

    #[test]
    fn search_caps_results() {
        let c = custom(&["alpha", "banana"]);
        let items = search("a", &c, 120);
        assert_eq!(items.len(), 120);
        assert!(items.iter().all(|i| matches!(i, PickItem::Unicode { .. })));
    }

    #[test]
    fn search_includes_custom_after_unicode() {
        let c = custom(&["partyparrot"]);
        let items = search("parrot", &c, 120);
        assert_eq!(
            items.last(),
            Some(&PickItem::Custom {
                name: "partyparrot".into(),
                id: "id-partyparrot".into()
            })
        );
        let first_custom = items
            .iter()
            .position(|i| matches!(i, PickItem::Custom { .. }))
            .unwrap();
        assert!(
            items[..first_custom]
                .iter()
                .all(|i| matches!(i, PickItem::Unicode { .. }))
        );
        // Case-insensitive, and an empty query matches nothing.
        assert!(!search("PARROT", &c, 120).is_empty());
        assert!(search("  ", &c, 120).is_empty());
    }

    #[test]
    fn recent_tab_uses_names_in_order() {
        let c = custom(&["blob"]);
        let recent = ["smile".to_string(), "blob".to_string(), "+1".to_string()];
        let items = tab_items(PickerTab::Recent, &recent, &c);
        let names: Vec<&str> = items.iter().map(PickItem::name).collect();
        assert_eq!(names, ["smile", "blob", "+1"]);
        // Unknown names are skipped.
        let items = tab_items(PickerTab::Recent, &["nope_nope".to_string()], &c);
        assert!(items.is_empty());
    }

    #[test]
    fn custom_tab_lists_all_custom() {
        let c = custom(&["a1", "b2", "c3"]);
        assert_eq!(tab_items(PickerTab::Custom, &[], &c).len(), 3);
        assert!(!tab_items(PickerTab::Group(Category::Flags), &[], &c).is_empty());
    }

    #[test]
    fn every_tab_entry_is_a_mattermost_name() {
        let mut seen = 0;
        for tab in tabs(false) {
            for item in tab_items(tab, &[], &[]) {
                let PickItem::Unicode { name, glyph } = &item else {
                    panic!("custom item in {tab:?}");
                };
                assert_eq!(mm_core::emoji::glyph(name), Some(*glyph), "{name}");
                seen += 1;
            }
        }
        assert_eq!(seen, mm_core::emoji::picker().len());
        // Mattermost's spelling, which the server accepts.
        let items = search("3_hearts", &[], 120);
        assert_eq!(items[0].name(), "smiling_face_with_3_hearts");
        // Searching an alias finds the emoji under its first name.
        let items = search("thumbsup", &[], 120);
        assert_eq!(items[0].name(), "+1");
    }

    #[test]
    fn recent_tab_keeps_an_alias_as_stored() {
        let items = tab_items(PickerTab::Recent, &["thumbsup".to_string()], &[]);
        assert_eq!(
            items,
            [PickItem::Unicode {
                name: "thumbsup".into(),
                glyph: "👍"
            }]
        );
    }

    #[test]
    fn tabs_hide_custom_without_any() {
        assert_eq!(tabs(false).last(), Some(&PickerTab::Group(Category::Flags)));
        assert_eq!(tabs(true).last(), Some(&PickerTab::Custom));
        assert_eq!(tabs(false).first(), Some(&PickerTab::Recent));
    }
}
