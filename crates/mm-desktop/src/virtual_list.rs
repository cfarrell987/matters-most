//! Which posts of the open channel render in full and which collapse into
//! spacers. A post renders in full when it is visible or has never been
//! measured; consecutive posts that are neither collapse into spacers of
//! their summed height.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// The sensor-reported state the list is planned from.
#[derive(Clone, Copy)]
pub struct Measured<'a> {
    pub visible: &'a HashSet<String>,
    pub heights: &'a HashMap<String, f32>,
}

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

/// The slots alone; the view uses [`plan_ranges`], which also says which
/// posts a spacer covers.
#[cfg(test)]
pub fn plan_rows(
    ids: &[&str],
    visible: &HashSet<String>,
    heights: &HashMap<String, f32>,
) -> Vec<Slot> {
    plan_ranges(ids, visible, heights)
        .into_iter()
        .map(|(slot, _)| slot)
        .collect()
}

/// Like [`plan_rows`], with the range of post indices each slot stands for.
pub fn plan_ranges(
    ids: &[&str],
    visible: &HashSet<String>,
    heights: &HashMap<String, f32>,
) -> Vec<(Slot, Range<usize>)> {
    let mut out = Vec::new();
    // The open run of collapsed posts: first index and summed height.
    let mut run: Option<(usize, f32)> = None;
    for (i, id) in ids.iter().enumerate() {
        let collapsed = match heights.get(*id) {
            Some(h) if !visible.contains(*id) => Some(*h),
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
        out.push((Slot::Spacer(sum), start..ids.len()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("p{i}")).collect()
    }

    fn plan(names: &[String], visible: &[usize], measured: &[usize], h: f32) -> Vec<Slot> {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let visible = visible.iter().map(|i| names[*i].clone()).collect();
        let heights = measured.iter().map(|i| (names[*i].clone(), h)).collect();
        plan_rows(&refs, &visible, &heights)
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
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let heights = names.iter().map(|n| (n.clone(), 100.0)).collect();
        let ranges = plan_ranges(&refs, &HashSet::new(), &heights);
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
    fn very_tall_posts_collapse_when_hidden() {
        let names = ids(1);
        let slots = plan(&names, &[], &[0], 5000.0);
        assert_eq!(slots, [Slot::Spacer(5000.0)]);
    }
}
