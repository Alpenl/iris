//! Which contents the column has, and which one it shows. Rules only.
use gpui::SharedString;
use std::collections::HashSet;

/// One content of the column, for as long as the window lives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Tab {
    /// The opened files, or what was played before when none are open.
    Files,
    Notes,
    /// A plugin's panel, named by the plugin and its own identifier.
    Script(SharedString),
}

/// A tab that is listed but not mounted has nothing to draw yet. Choosing it
/// mounts it first.
#[derive(Default)]
pub(super) struct Layout {
    tabs: Vec<(Tab, bool)>,
    shown: Option<Tab>,
    news: HashSet<Tab>,
}

impl Layout {
    pub fn sync(&mut self, tabs: Vec<(Tab, bool)>) {
        self.tabs = tabs;
        self.news
            .retain(|tab| self.tabs.iter().any(|(t, _)| t == tab));
        let kept = self.shown.take().filter(|tab| self.mounted(tab));
        self.shown = kept.or_else(|| self.first().cloned());
    }

    fn first(&self) -> Option<&Tab> {
        let mut live = self.tabs.iter().filter(|(_, mounted)| *mounted);
        live.next().map(|(tab, _)| tab)
    }

    fn mounted(&self, tab: &Tab) -> bool {
        self.tabs.iter().any(|(t, mounted)| *mounted && t == tab)
    }

    pub fn tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().map(|(tab, _)| tab)
    }

    /// Something to draw other than this tab.
    pub fn other(&self, tab: &Tab) -> Option<&Tab> {
        let mut live = self.tabs.iter().filter(|(_, mounted)| *mounted);
        live.find(|(t, _)| t != tab).map(|(tab, _)| tab)
    }

    pub fn shown(&self) -> Option<&Tab> {
        self.shown.as_ref()
    }

    pub fn select(&mut self, tab: &Tab) {
        if self.mounted(tab) {
            self.shown = Some(tab.clone());
        }
    }

    pub fn tell(&mut self, tab: &Tab) {
        if self.tabs.iter().any(|(t, _)| t == tab) {
            self.news.insert(tab.clone());
        }
    }

    /// What is on screen is no longer new.
    pub fn read(&mut self) {
        if let Some(tab) = &self.shown {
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
        assert_eq!(layout.shown(), Some(&a));
        layout.select(&b);
        layout.select(&Tab::Notes);
        assert_eq!(layout.shown(), Some(&b));
        assert_eq!(layout.other(&b), Some(&a));
        layout.sync(vec![(Tab::Notes, false), (a.clone(), true)]);
        assert_eq!(layout.shown(), Some(&a));
        assert!(layout.other(&a).is_none());
        layout.sync(vec![(Tab::Notes, false)]);
        assert!(layout.shown().is_none());
    }

    #[test]
    fn news_lasts_until_the_panel_is_seen() {
        let a = script("a");
        let mut layout = layout(&[(Tab::Files, true), (a.clone(), true)]);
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
