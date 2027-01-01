//! Which panels stand in the tool area, and in which half. Rules only.
use gpui::SharedString;
use std::collections::HashSet;

/// One panel, for as long as the window lives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Tab {
    Notes,
    /// A plugin's panel, named by the plugin and its own identifier.
    Script(SharedString),
}

pub(super) const UPPER: usize = 0;
pub(super) const LOWER: usize = 1;

/// A tab that is listed but not mounted has nothing to draw yet. Choosing it
/// mounts it first.
#[derive(Default)]
pub(super) struct Layout {
    tabs: Vec<(Tab, bool)>,
    /// Kept while a panel is away, so that it comes back to the same half.
    low: HashSet<Tab>,
    shown: [Option<Tab>; 2],
    news: HashSet<Tab>,
}

impl Layout {
    pub fn sync(&mut self, tabs: Vec<(Tab, bool)>) {
        self.tabs = tabs;
        self.news
            .retain(|tab| self.tabs.iter().any(|(t, _)| t == tab));
        for half in [UPPER, LOWER] {
            let kept = self.shown[half]
                .take()
                .filter(|tab| self.mounted(tab) && self.half(tab) == half);
            self.shown[half] = kept.or_else(|| {
                let mut live = self.tabs.iter().filter(|(_, mounted)| *mounted);
                live.find(|(tab, _)| self.half(tab) == half)
                    .map(|(tab, _)| tab.clone())
            });
        }
    }

    pub fn mounted(&self, tab: &Tab) -> bool {
        self.tabs.iter().any(|(t, mounted)| *mounted && t == tab)
    }

    pub fn any_mounted(&self) -> bool {
        self.tabs.iter().any(|(_, mounted)| *mounted)
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// Both halves have something to draw. One of them alone takes it all.
    pub fn split(&self) -> bool {
        let live = |low: bool| {
            let mut tabs = self.tabs.iter().filter(|(_, mounted)| *mounted);
            tabs.any(|(tab, _)| self.low.contains(tab) == low)
        };
        live(false) && live(true)
    }

    pub fn half(&self, tab: &Tab) -> usize {
        usize::from(self.split() && self.low.contains(tab))
    }

    pub fn group(&self, half: usize) -> Vec<Tab> {
        let tabs = self.tabs.iter().map(|(tab, _)| tab);
        tabs.filter(|tab| self.half(tab) == half).cloned().collect()
    }

    pub fn shown(&self, half: usize) -> Option<&Tab> {
        self.shown[half].as_ref()
    }

    pub fn shows(&self, tab: &Tab) -> bool {
        self.shown.iter().flatten().any(|shown| shown == tab)
    }

    pub fn select(&mut self, tab: &Tab) {
        if self.mounted(tab) {
            self.shown[self.half(tab)] = Some(tab.clone());
        }
    }

    /// Whether a tab dropped on this half would change anything.
    pub fn takes(&self, tab: &Tab, half: usize) -> bool {
        if !self.mounted(tab) {
            false
        } else if self.split() {
            self.half(tab) != half
        } else {
            half == LOWER && self.tabs.iter().filter(|(_, mounted)| *mounted).count() > 1
        }
    }

    pub fn place(&mut self, tab: &Tab, half: usize) {
        if !self.takes(tab, half) {
            return;
        }
        if !self.split() {
            self.low.clear();
        }
        if half == LOWER {
            self.low.insert(tab.clone());
        } else {
            self.low.remove(tab);
        }
        let tabs = std::mem::take(&mut self.tabs);
        self.sync(tabs);
        self.select(tab);
    }

    pub fn tell(&mut self, tab: &Tab) {
        if self.tabs.iter().any(|(t, _)| t == tab) {
            self.news.insert(tab.clone());
        }
    }

    /// What is on screen is no longer new.
    pub fn read(&mut self) {
        for tab in self.shown.iter().flatten() {
            self.news.remove(tab);
        }
    }

    pub fn news(&self, tab: &Tab) -> bool {
        self.news.contains(tab)
    }

    pub fn any_news(&self) -> bool {
        !self.news.is_empty()
    }
}

/// How many tabs of these widths stand in `room`. When some have to go,
/// `more` is the width of the button that lists them.
pub(super) fn fitting(widths: &[f32], gap: f32, room: f32, more: f32) -> usize {
    let all = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    if all <= room {
        return widths.len();
    }
    let mut used = more;
    let fit = widths.iter().take_while(|width| {
        used += **width + gap;
        used <= room
    });
    fit.count().max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(name: &'static str) -> Tab {
        Tab::Script(name.into())
    }

    fn layout(tabs: &[(Tab, bool)]) -> Layout {
        let mut layout = Layout::default();
        layout.sync(tabs.to_vec());
        layout
    }

    #[test]
    fn a_tab_that_is_gone_gives_way_to_one_with_something_to_draw() {
        let (a, b) = (script("a"), script("b"));
        let mut layout = layout(&[(Tab::Notes, false), (a.clone(), true), (b.clone(), true)]);
        assert_eq!(layout.shown(UPPER), Some(&a));
        layout.select(&b);
        layout.select(&Tab::Notes);
        assert_eq!(layout.shown(UPPER), Some(&b));
        layout.sync(vec![(Tab::Notes, false), (a.clone(), true)]);
        assert_eq!(layout.shown(UPPER), Some(&a));
        layout.sync(vec![(Tab::Notes, false)]);
        assert!(layout.shown(UPPER).is_none() && !layout.any_mounted());
    }

    #[test]
    fn a_half_left_empty_gives_its_room_back() {
        let (a, b) = (script("a"), script("b"));
        let all = vec![(Tab::Notes, true), (a.clone(), true), (b.clone(), true)];
        let mut layout = layout(&all);
        assert!(layout.takes(&a, LOWER) && !layout.takes(&a, UPPER));
        layout.place(&a, LOWER);
        assert!(layout.split());
        assert_eq!(layout.group(LOWER), vec![a.clone()]);
        assert_eq!(layout.shown(UPPER), Some(&Tab::Notes));
        assert!(layout.shows(&a));
        // The upper half empties, so the lower one stands alone.
        layout.sync(vec![(a.clone(), true)]);
        assert!(!layout.split());
        assert_eq!(layout.shown(UPPER), Some(&a));
        assert!(layout.shown(LOWER).is_none());
        // Everything comes back to where it was.
        layout.sync(all);
        assert_eq!(layout.shown(LOWER), Some(&a));
        layout.place(&a, UPPER);
        assert!(!layout.split());
        assert_eq!(layout.shown(UPPER), Some(&a));
    }

    #[test]
    fn a_single_panel_has_nothing_to_share_the_area_with() {
        let mut layout = layout(&[(Tab::Notes, true), (script("a"), false)]);
        assert!(!layout.takes(&Tab::Notes, LOWER));
        layout.place(&Tab::Notes, LOWER);
        assert!(!layout.split());
    }

    #[test]
    fn news_lasts_until_the_panel_is_seen() {
        let a = script("a");
        let mut layout = layout(&[(Tab::Notes, true), (a.clone(), true)]);
        layout.tell(&a);
        layout.tell(&script("gone"));
        layout.read();
        assert!(layout.news(&a) && layout.any_news());
        layout.select(&a);
        layout.read();
        assert!(!layout.any_news());
    }

    #[test]
    fn tabs_without_room_move_behind_one_button() {
        let widths = [40., 40., 60.];
        assert_eq!(fitting(&widths, 10., 160., 30.), 3);
        assert_eq!(fitting(&widths, 10., 159., 30.), 2);
        assert_eq!(fitting(&widths, 10., 100., 30.), 1);
        assert_eq!(fitting(&widths, 10., 20., 30.), 1);
        assert_eq!(fitting(&[], 10., 20., 30.), 0);
    }
}
