//! Mattermost's system emoji: the names the server accepts for reactions and
//! `:name:`, their glyphs, and the picker's emoji by category. The table is
//! generated from the Mattermost source (`scripts/gen-system-emoji.py`), so
//! every name here is one the server knows, aliases (`+1`/`thumbsup`) and
//! skin-tone names included.

#[rustfmt::skip]
mod data;

/// A picker category, in tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    SmileysEmotion,
    PeopleBody,
    AnimalsNature,
    FoodDrink,
    TravelPlaces,
    Activities,
    Objects,
    Symbols,
    Flags,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::SmileysEmotion,
        Category::PeopleBody,
        Category::AnimalsNature,
        Category::FoodDrink,
        Category::TravelPlaces,
        Category::Activities,
        Category::Objects,
        Category::Symbols,
        Category::Flags,
    ];

    /// The picker's emoji in this category, in the webapp's order.
    pub fn emoji(self) -> impl Iterator<Item = &'static SystemEmoji> {
        data::PICKER.iter().filter(move |e| e.category == self)
    }
}

/// One emoji as the picker offers it.
#[derive(Debug, PartialEq, Eq)]
pub struct SystemEmoji {
    pub glyph: &'static str,
    /// Every name of the emoji; the first is the one the webapp sends.
    pub names: &'static [&'static str],
    pub category: Category,
}

impl SystemEmoji {
    /// The name to send for this emoji.
    pub fn name(&self) -> &'static str {
        self.names[0]
    }
}

/// The glyph of a system emoji name, e.g. `thumbsup` → 👍. `None` for names
/// the server does not know as system emoji (custom emoji, typos, and
/// `mattermost`, which is an image).
pub fn glyph(name: &str) -> Option<&'static str> {
    data::BY_NAME
        .binary_search_by(|(n, _)| n.cmp(&name))
        .ok()
        .map(|i| data::BY_NAME[i].1)
}

/// Whether the server knows `name` as a system emoji.
pub fn is_system(name: &str) -> bool {
    glyph(name).is_some()
}

/// The longest emoji name the server accepts in a reaction.
pub const MAX_REACTION_NAME: usize = 64;

/// The picker's emoji, in category then webapp order.
pub fn picker() -> &'static [SystemEmoji] {
    &data::PICKER
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_unique_so_lookup_finds_every_name() {
        assert!(data::BY_NAME.windows(2).all(|w| w[0].0 < w[1].0));
        for (name, g) in data::BY_NAME.iter() {
            assert_eq!(glyph(name), Some(*g), "{name}");
        }
    }

    #[test]
    fn aliases_share_a_glyph() {
        assert_eq!(glyph("+1"), Some("👍"));
        assert_eq!(glyph("thumbsup"), Some("👍"));
        assert_eq!(glyph("-1"), glyph("thumbsdown"));
        assert_eq!(glyph("satisfied"), glyph("laughing"));
        assert_eq!(glyph("us"), Some("🇺🇸"));
        assert_eq!(glyph("flag-us"), Some("🇺🇸"));
        assert_eq!(glyph("+1_light_skin_tone"), Some("👍🏻"));
    }

    #[test]
    fn mattermost_names_differ_from_cldr_names() {
        // Mattermost's name, not the `emojis` crate's.
        assert_eq!(glyph("smiling_face_with_3_hearts"), Some("🥰"));
        assert_eq!(glyph("smiling_face_with_three_hearts"), None);
        // Unicode 14 emoji the 11.4 server does not know.
        assert_eq!(glyph("melting_face"), None);
        assert_eq!(glyph("face_with_spiral_eyes"), None);
        assert_eq!(glyph("mattermost"), None);
        assert_eq!(glyph(""), None);
    }

    #[test]
    fn every_picker_name_is_a_known_name_with_the_same_glyph() {
        assert!(picker().len() > 1700);
        for e in picker() {
            assert!(!e.names.is_empty());
            for name in e.names {
                assert_eq!(glyph(name), Some(e.glyph), "{name}");
            }
            assert!(!e.name().contains("skin_tone"), "{}", e.name());
            assert!(e.names.iter().all(|n| n.len() <= MAX_REACTION_NAME));
        }
    }

    #[test]
    fn every_category_has_emoji_and_covers_the_picker() {
        let mut total = 0;
        for c in Category::ALL {
            let n = c.emoji().count();
            assert!(n > 0, "{c:?}");
            total += n;
        }
        assert_eq!(total, picker().len());
        assert_eq!(
            Category::SmileysEmotion.emoji().next().unwrap().name(),
            "grinning"
        );
    }
}
