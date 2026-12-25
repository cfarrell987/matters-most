//! Which posts of a list render in full and which collapse into spacers. A
//! post renders in full when it is visible or has never been shown;
//! consecutive posts that are neither collapse into spacers of their summed
//! height. The channel list and the thread pane each keep a [`ListState`].

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use mm_core::{MediaKey, MediaState, PostItem, RichPost};

/// A post's last measured height and the body it was measured with.
///
/// A hidden post whose size may have changed since (an edit, an image that
/// loaded, a new list width) is marked `stale` but keeps its height: the
/// list goes on using it for spacers, so far-away posts stay collapsed and
/// nothing below the viewport jumps. A spacer coming near drops the heights
/// it stands for, and the posts are measured afresh.
pub struct Height {
    pub px: f32,
    pub stale: bool,
    body: Arc<RichPost>,
}

impl Height {
    fn new(px: f32, post: &PostItem) -> Height {
        Height {
            px,
            stale: false,
            body: post.body.clone(),
        }
    }
}

/// Whether any of `keys` became `Ready` (or `Ready` at another size)
/// between `old` and `new`: the post's images then take their real size.
/// A key going from `Ready` to absent (evicted) does not count: a post is
/// only shown again after re-fetching it, at the same size.
fn became_ready<'a>(
    mut keys: impl Iterator<Item = &'a MediaKey>,
    old: &HashMap<MediaKey, MediaState>,
    new: &HashMap<MediaKey, MediaState>,
) -> bool {
    keys.any(|key| match (old.get(key), new.get(key)) {
        (Some(MediaState::Ready(a)), Some(MediaState::Ready(b))) => {
            (a.width, a.height) != (b.width, b.height)
        }
        (_, Some(MediaState::Ready(_))) => true,
        _ => false,
    })
}

/// What the sensors of one list reported.
#[derive(Default)]
pub struct ListState {
    /// Posts near the viewport.
    pub visible: HashSet<String>,
    /// Last measured height of each post that has been on screen.
    pub heights: HashMap<String, Height>,
    /// Sizes of posts reported by their measuring sensors, not shown yet:
    /// their showing sensors anticipate that far.
    pub pending: HashMap<String, f32>,
}

impl ListState {
    pub fn measured(&self) -> Measured<'_> {
        Measured {
            visible: &self.visible,
            heights: &self.heights,
            pending: &self.pending,
        }
    }

    pub fn clear(&mut self) {
        self.visible.clear();
        self.heights.clear();
        self.pending.clear();
    }

    /// Stores a post's measured height against its current body. A report
    /// for a post not in `posts` is stale and dropped.
    pub fn record<'p>(&mut self, posts: impl IntoIterator<Item = &'p PostItem>, id: &str, px: f32) {
        if let Some(post) = posts.into_iter().find(|p| p.id == id) {
            self.pending.remove(id);
            self.heights.insert(post.id.clone(), Height::new(px, post));
        }
    }

    /// An unmeasured post's size, for its showing sensor's anticipation.
    pub fn measure<'p>(
        &mut self,
        mut posts: impl Iterator<Item = &'p PostItem>,
        id: String,
        px: f32,
    ) {
        if !self.heights.contains_key(&id) && posts.any(|p| p.id == id) {
            self.pending.insert(id, px);
        }
    }

    /// A spacer standing for `range` of `posts` came near: its posts render
    /// in full again. `first` is the id at its start, in case posts were
    /// added in front since it was planned.
    pub fn spacer_shown<'p>(
        &mut self,
        posts: impl Iterator<Item = &'p PostItem> + Clone,
        first: &str,
        range: Range<usize>,
    ) {
        let start = if posts
            .clone()
            .nth(range.start)
            .is_some_and(|p| p.id == first)
        {
            Some(range.start)
        } else {
            posts.clone().position(|p| p.id == first)
        };
        if let Some(start) = start {
            for post in posts.skip(start).take(range.len()) {
                self.heights.remove(&post.id);
            }
        }
    }

    /// The list's width changed: every post re-wraps. Visible ones report
    /// their new size themselves (`on_resize`); hidden ones keep the old
    /// height, marked stale, until measured again.
    pub fn width_changed(&mut self) {
        for (id, height) in &mut self.heights {
            if !self.visible.contains(id) {
                height.stale = true;
            }
        }
    }

    /// After a view of the same list: marks the heights of hidden posts that
    /// were edited, or whose images became ready, as stale (see [`Height`]).
    /// Visible posts need nothing: their sensors report any new size.
    /// Returns the absent media of visible posts that were edited, to be
    /// asked for at once, so an image edited in loads while on screen.
    pub fn invalidate<'p>(
        &mut self,
        posts: impl IntoIterator<Item = &'p PostItem>,
        old_media: &Arc<HashMap<MediaKey, MediaState>>,
        media: &Arc<HashMap<MediaKey, MediaState>>,
    ) -> Vec<MediaKey> {
        let mut wanted = Vec::new();
        if self.heights.is_empty() {
            return wanted;
        }
        let media_changed = !Arc::ptr_eq(old_media, media);
        for post in posts {
            let Some(height) = self.heights.get_mut(&post.id) else {
                continue;
            };
            let body_changed = !Arc::ptr_eq(&height.body, &post.body);
            let visible = self.visible.contains(&post.id);
            if body_changed {
                height.body = post.body.clone();
                if visible {
                    wanted.extend(post.media().filter(|k| !media.contains_key(*k)).cloned());
                } else {
                    height.stale = true;
                }
            } else if visible {
                // A reaction changes the chips, not the body: a new custom
                // emoji on a visible post is asked for now.
                wanted.extend(
                    post.reaction_media
                        .iter()
                        .filter(|k| !media.contains_key(*k))
                        .cloned(),
                );
            } else if !visible && media_changed && became_ready(post.media(), old_media, media) {
                height.stale = true;
            }
        }
        wanted
    }
}

/// The sensor-reported state the list is planned from.
#[derive(Clone, Copy)]
pub struct Measured<'a> {
    pub visible: &'a HashSet<String>,
    /// Heights of posts that have been shown (possibly stale).
    pub heights: &'a HashMap<String, Height>,
    /// Sizes of posts measured where they are but not shown yet.
    pub pending: &'a HashMap<String, f32>,
}

impl Measured<'_> {
    /// The last height a post was shown at: hidden, it collapses to it.
    pub fn height(&self, id: &str) -> Option<f32> {
        self.heights.get(id).map(|h| h.px)
    }

    /// The best known height of a post, for its sensor's anticipation.
    pub fn reach(&self, id: &str) -> Option<f32> {
        self.height(id).or_else(|| self.pending.get(id).copied())
    }

    /// Whether a post's size is unknown. It then needs a sensor that
    /// reports its size wherever it is ([`MEASURE_ANTICIPATE`]): without a
    /// height, its showing sensor would miss it if it were taller than the
    /// viewport plus twice the anticipation distance.
    pub fn needs_measure(&self, id: &str) -> bool {
        self.reach(id).is_none()
    }
}

/// Anticipation of a measuring sensor: it reports wherever the post is.
pub const MEASURE_ANTICIPATE: f32 = f32::INFINITY;

/// How close (px) a sensor's widget must be to the viewport to count as shown.
///
/// The sensor only measures the distance of the widget's two corners to the
/// viewport. A widget spanning the viewport has its nearer corner within its
/// own height of it, so an anticipate distance of at least the height means
/// such a widget is never reported hidden or missed. `height` is the last
/// measured height, if any.
pub fn anticipate_for(base: f32, height: Option<f32>) -> f32 {
    base.max(height.unwrap_or(0.0))
}

/// A collapsed run is cut once it would exceed this height, so a spacer that
/// comes back into view re-expands only a screenful of posts.
pub const MAX_SPACER_HEIGHT: f32 = 500.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Slot {
    /// The post at this index renders in full.
    Post(usize),
    /// One or more measured, hidden posts: a blank block of this height.
    Spacer(f32),
}

/// The slots for the posts `ids`, each with the range of post indices it
/// stands for. `height` gives a post's last measured height, if any.
pub fn plan_ranges<'s>(
    ids: impl IntoIterator<Item = &'s str>,
    visible: &HashSet<String>,
    height: impl Fn(&str) -> Option<f32>,
) -> Vec<(Slot, Range<usize>)> {
    let mut out = Vec::new();
    let mut len = 0;
    // The open run of collapsed posts: first index and summed height.
    let mut run: Option<(usize, f32)> = None;
    for (i, id) in ids.into_iter().enumerate() {
        len = i + 1;
        let collapsed = match height(id) {
            Some(h) if !visible.contains(id) => Some(h),
            _ => None,
        };
        match collapsed {
            Some(h) => {
                if let Some((start, sum)) = run
                    && sum + h > MAX_SPACER_HEIGHT
                {
                    out.push((Slot::Spacer(sum), start..i));
                    run = None;
                }
                run = Some(match run {
                    Some((start, sum)) => (start, sum + h),
                    None => (i, h),
                });
            }
            None => {
                if let Some((start, sum)) = run.take() {
                    out.push((Slot::Spacer(sum), start..i));
                }
                out.push((Slot::Post(i), i..i + 1));
            }
        }
    }
    if let Some((start, sum)) = run {
        out.push((Slot::Spacer(sum), start..len));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("p{i}")).collect()
    }

    fn plan_with_ranges(
        names: &[String],
        visible: &[usize],
        measured: &[usize],
        h: f32,
    ) -> Vec<(Slot, Range<usize>)> {
        let visible: HashSet<String> = visible.iter().map(|i| names[*i].clone()).collect();
        let heights: HashMap<String, f32> =
            measured.iter().map(|i| (names[*i].clone(), h)).collect();
        plan_ranges(names.iter().map(String::as_str), &visible, |id| {
            heights.get(id).copied()
        })
    }

    fn plan(names: &[String], visible: &[usize], measured: &[usize], h: f32) -> Vec<Slot> {
        plan_with_ranges(names, visible, measured, h)
            .into_iter()
            .map(|(slot, _)| slot)
            .collect()
    }

    #[test]
    fn spacer_runs_use_ranges() {
        let names = ids(6);
        // p2 visible, p4 unmeasured, the rest measured and hidden.
        let plan = plan_with_ranges(&names, &[2], &[0, 1, 2, 3, 5], 50.0);
        assert_eq!(
            plan,
            [
                (Slot::Spacer(100.0), 0..2),
                (Slot::Post(2), 2..3),
                (Slot::Spacer(50.0), 3..4),
                (Slot::Post(4), 4..5),
                (Slot::Spacer(50.0), 5..6),
            ]
        );
    }

    #[test]
    fn virtual_rows_all_full_when_nothing_measured() {
        let names = ids(4);
        let slots = plan(&names, &[], &[], 0.0);
        assert_eq!(
            slots,
            [Slot::Post(0), Slot::Post(1), Slot::Post(2), Slot::Post(3)]
        );
    }

    #[test]
    fn virtual_rows_collapse_measured_hidden_posts_into_one_spacer() {
        let names = ids(10);
        let all: Vec<usize> = (0..10).collect();
        let slots = plan(&names, &[4, 5], &all, 50.0);
        assert_eq!(
            slots,
            [
                Slot::Spacer(200.0),
                Slot::Post(4),
                Slot::Post(5),
                Slot::Spacer(200.0)
            ]
        );
    }

    #[test]
    fn visible_or_unmeasured_always_full() {
        let names = ids(5);
        // p1 visible, p3 unmeasured, the rest measured and hidden.
        let slots = plan(&names, &[1], &[0, 1, 2, 4], 50.0);
        assert_eq!(
            slots,
            [
                Slot::Spacer(50.0),
                Slot::Post(1),
                Slot::Spacer(50.0),
                Slot::Post(3),
                Slot::Spacer(50.0)
            ]
        );
    }

    #[test]
    fn long_runs_are_cut_and_cover_every_post() {
        let names = ids(30);
        let all: Vec<usize> = (0..30).collect();
        let ranges = plan_with_ranges(&names, &[], &all, 100.0);
        assert!(ranges.len() > 1);
        let mut next = 0;
        for (slot, range) in &ranges {
            assert_eq!(range.start, next);
            next = range.end;
            let Slot::Spacer(h) = slot else {
                panic!("expected spacers")
            };
            assert!(*h <= MAX_SPACER_HEIGHT);
        }
        assert_eq!(next, 30);
    }

    #[test]
    fn anticipate_is_at_least_the_widget_height() {
        assert_eq!(anticipate_for(600.0, None), 600.0);
        assert_eq!(anticipate_for(600.0, Some(50.0)), 600.0);
        assert_eq!(anticipate_for(100.0, Some(2399.0)), 2399.0);
        assert_eq!(anticipate_for(600.0, Some(5000.0)), 5000.0);
    }

    #[test]
    fn unmeasured_post_measures_then_anticipates_its_own_height() {
        let visible = HashSet::new();
        let heights = HashMap::new();
        let mut pending = HashMap::new();
        let measured = Measured {
            visible: &visible,
            heights: &heights,
            pending: &pending,
        };
        // Unknown size: a measuring sensor, which reports from any distance.
        assert!(measured.needs_measure("tall"));
        assert_eq!(measured.reach("tall"), None);
        assert_eq!(MEASURE_ANTICIPATE, f32::INFINITY);
        // Measured at 9000 px, taller than any viewport plus twice the
        // base distance: its showing sensor now anticipates that much, so
        // it is shown wherever it spans the viewport. Not collapsed: it
        // has not been shown.
        pending.insert("tall".to_string(), 9000.0);
        let measured = Measured {
            visible: &visible,
            heights: &heights,
            pending: &pending,
        };
        assert!(!measured.needs_measure("tall"));
        assert_eq!(measured.reach("tall"), Some(9000.0));
        assert_eq!(anticipate_for(600.0, measured.reach("tall")), 9000.0);
        assert_eq!(measured.height("tall"), None);
        let plan = plan_ranges(["tall"], &visible, |id| measured.height(id));
        assert_eq!(plan, [(Slot::Post(0), 0..1)]);
    }

    #[test]
    fn very_tall_posts_collapse_when_hidden() {
        let names = ids(1);
        let slots = plan(&names, &[], &[0], 5000.0);
        assert_eq!(slots, [Slot::Spacer(5000.0)]);
    }

    #[test]
    fn visible_post_with_unchanged_body_asks_for_a_new_reaction_emoji() {
        let post = PostItem {
            id: "p1".into(),
            author: String::new(),
            create_at: 0,
            body: Arc::new(mm_core::rich_post(&mm_api::Post::default())),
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
        let mut list = ListState::default();
        list.visible.insert("p1".into());
        list.heights.insert("p1".into(), Height::new(40.0, &post));
        let media = Arc::new(HashMap::new());
        let key = MediaKey::Emoji("e1".into());
        let mut reacted = post.clone();
        reacted.reaction_media = vec![key.clone()];
        let wanted = list.invalidate([&reacted], &media, &media);
        assert_eq!(wanted, [key]);
    }
}
