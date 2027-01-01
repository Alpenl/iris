//! Which contents the column has, and which one it shows. Rules only.
use gpui::SharedString;
use std::{
    collections::HashSet,
    rc::{Rc, Weak},
};

/// One content of the column, for as long as the window lives.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Tab {
    /// The opened files, or what was played before when none are open.
    Files,
    Notes,
    /// A plugin's panel, named by the plugin and its own identifier.
    Script(SharedString),
}

impl Tab {
    /// Each tab is rendered either in the column or in its overflow menu.
    pub(super) fn control_id(&self) -> String {
        match self {
            Self::Files => "tool-files".to_owned(),
            Self::Notes => "tool-notes".to_owned(),
            Self::Script(key) => format!("tool-{key}"),
        }
    }
}

/// A tab that is listed but not mounted has nothing to draw yet. Choosing it
/// mounts it first.
#[derive(Default)]
pub(super) struct Layout {
    tabs: Vec<(Tab, bool)>,
    // A close can wait for a note save. Returning to the same tab is a new
    // selection and must not inherit the earlier request to fold the column.
    shown: Option<Rc<Tab>>,
    news: HashSet<Tab>,
}

impl Layout {
    pub fn sync(&mut self, tabs: Vec<(Tab, bool)>) {
        self.tabs = tabs;
        self.news
            .retain(|tab| self.tabs.iter().any(|(t, _)| t == tab));
        let kept = self.shown.take().filter(|tab| self.mounted(tab));
        self.shown = kept.or_else(|| self.first().cloned().map(Rc::new));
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
        self.shown.as_deref()
    }

    pub fn selection(&self) -> Weak<Tab> {
        self.shown.as_ref().map(Rc::downgrade).unwrap_or_default()
    }

    pub fn select(&mut self, tab: &Tab) {
        if self.mounted(tab) {
            self.shown = Some(Rc::new(tab.clone()));
        }
    }

    pub fn tell(&mut self, tab: &Tab) {
        if self.tabs.iter().any(|(t, _)| t == tab) {
            self.news.insert(tab.clone());
        }
    }

    /// What is on screen is no longer new.
    pub fn read(&mut self, visible: &Tab) {
        self.news.remove(visible);
    }

    pub fn news(&self, tab: &Tab) -> bool {
        self.news.contains(tab)
    }

    pub fn any_news(&self) -> bool {
        !self.news.is_empty()
    }
}

/// The selected tab is always in the row, even if it would normally be in
/// the menu. Count its own width before choosing its neighbors.
pub(super) fn fitting(widths: &[f32], active: usize, gap: f32, room: f32, more: f32) -> usize {
    let all = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    if widths.is_empty() || all <= room {
        return widths.len();
    }
    let mut used = more + gap + widths[active];
    let mut count = 1;
    for (index, width) in widths.iter().enumerate() {
        if index == active {
            continue;
        }
        used += width + gap;
        if used > room {
            break;
        }
        count += 1;
    }
    count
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
        layout.read(&Tab::Files);
        assert!(layout.news(&a) && layout.any_news());
        layout.select(&a);
        // At home the Files tab stays visible even with the column folded.
        layout.read(&Tab::Files);
        assert!(layout.news(&a));
        layout.read(&a);
        assert!(!layout.any_news());
    }

    #[test]
    fn a_slow_note_save_cannot_fold_or_refocus_a_later_selection() {
        let tabs = vec![(Tab::Files, true), (Tab::Notes, true)];
        let mut layout = layout(&tabs);
        for first in [Tab::Notes, Tab::Files] {
            layout.select(&first);
            let closing = layout.selection();
            // An ordinary redraw or an unrelated panel change keeps the
            // request valid, including when a hidden note is being stored.
            layout.sync(tabs.clone());
            assert_eq!(closing.upgrade().as_deref(), Some(&first));
            let next = layout.other(&first).unwrap().clone();
            layout.select(&next);
            assert!(closing.upgrade().is_none());
            layout.select(&first);
            assert!(closing.upgrade().is_none());
        }
        layout.select(&Tab::Notes);
        let closing = layout.selection();
        layout.sync(vec![(Tab::Files, true), (Tab::Notes, false)]);
        assert!(closing.upgrade().is_none());
    }

    #[test]
    fn tabs_without_room_move_behind_one_button() {
        let widths = [40., 40., 60.];
        assert_eq!(fitting(&widths, 0, 10., 160., 30.), 3);
        assert_eq!(fitting(&widths, 0, 10., 159., 30.), 2);
        assert_eq!(fitting(&widths, 0, 10., 100., 30.), 1);
        assert_eq!(fitting(&widths, 0, 10., 20., 30.), 1);
        assert_eq!(fitting(&[], 0, 10., 20., 30.), 0);
    }

    #[test]
    fn a_late_wide_label_must_leave_room_for_the_more_button() {
        let widths = [40., 40., 240.];
        assert_eq!(fitting(&widths, 0, 22., 210., 28.), 2);
        assert_eq!(fitting(&widths, 2, 22., 210., 28.), 1);
        assert_eq!(fitting(&widths, 2, 22., 352., 28.), 2);
        assert_eq!(fitting(&widths, 2, 22., 364., 28.), 3);
    }
}
