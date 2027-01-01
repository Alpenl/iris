//! The area across from the files. Notes and plugin panels share it as tabs,
//! in one half or two, and each can leave for a window of its own.
use super::{
    Desktop, kit,
    sides::{FILES, Side, TOOLS, Width},
};
use gpui::{Bounds, Context, FocusHandle, Pixels, SharedString, Window, WindowHandle};
use std::{cell::Cell, collections::HashMap, rc::Rc};

mod area;
mod layout;
mod menu;
mod window;
use layout::Layout;
pub(super) use layout::Tab;
pub(super) use window::{PanelWindow, dock_words, follows};

/// A panel in its own window. The window opens a moment after the panel left.
struct Apart {
    tab: Tab,
    window: Option<WindowHandle<PanelWindow>>,
    /// Put away together with the minimized player.
    tucked: bool,
}

pub(super) struct Tools {
    /// Never set without a mounted panel, see `sync_tools`.
    open: bool,
    /// The notes were in view when the area was closed, and return with it.
    notes_return: bool,
    layout: Layout,
    width: Width,
    /// Height of the upper half, as a part of the area.
    share: f32,
    sharing: bool,
    /// The half under the tab that is being dragged.
    drop: Option<usize>,
    apart: Vec<Apart>,
    menu: Option<Rc<menu::Menu>>,
    anchors: [Rc<Cell<Bounds<Pixels>>>; 2],
    frame: Rc<Cell<Bounds<Pixels>>>,
    pub(super) trigger: FocusHandle,
    focus: FocusHandle,
    grip: FocusHandle,
    divider: FocusHandle,
    away: [FocusHandle; 2],
    more: [FocusHandle; 2],
    handles: HashMap<Tab, FocusHandle>,
}

impl Tools {
    pub(super) fn new(trigger: isize, cx: &Context<Desktop>) -> Self {
        let stop = || cx.focus_handle().tab_index(0).tab_stop(true);
        Self {
            open: false,
            notes_return: false,
            layout: Layout::default(),
            width: Width::tools(),
            share: 0.5,
            sharing: false,
            drop: None,
            apart: Vec::new(),
            menu: None,
            anchors: Default::default(),
            frame: Default::default(),
            trigger: cx.focus_handle().tab_index(trigger).tab_stop(true),
            focus: cx.focus_handle(),
            grip: stop(),
            divider: stop(),
            away: [stop(), stop()],
            more: [stop(), stop()],
            handles: HashMap::new(),
        }
    }

    pub(super) fn side(&self) -> Option<Side> {
        self.open.then(|| self.width.side(false))
    }

    /// The panel is open here and not behind another tab.
    pub(super) fn shows(&self, tab: &Tab) -> bool {
        self.open && self.layout.shows(tab)
    }

    pub(super) fn is_apart(&self, tab: &Tab) -> bool {
        self.apart.iter().any(|apart| apart.tab == *tab)
    }

    /// Something came up in a panel that is not in view.
    pub(super) fn tell(&mut self, tab: &Tab) {
        if !self.shows(tab) {
            self.layout.tell(tab);
        }
    }

    /// The area goes as soon as the notes in it have left.
    pub(super) fn fold(&mut self) {
        self.notes_return = self.shows(&Tab::Notes);
        self.open = false;
    }

    pub(super) fn apart_windows(&self) -> Vec<(Tab, WindowHandle<PanelWindow>, bool)> {
        let windows = self.apart.iter();
        windows
            .filter_map(|apart| Some((apart.tab.clone(), apart.window?, apart.tucked)))
            .collect()
    }

    pub(super) fn tuck(&mut self, tab: &Tab, tucked: bool) {
        if let Some(apart) = self.apart.iter_mut().find(|apart| apart.tab == *tab) {
            apart.tucked = tucked;
        }
    }
}

impl Desktop {
    /// The tabs that this window has something for.
    pub(super) fn sync_tools(&mut self, cx: &mut Context<Self>) {
        let order = self.gallery.switch_order(FILES);
        self.gallery.trigger = self.gallery.trigger.clone().tab_index(order);
        let order = self.gallery.switch_order(TOOLS);
        self.tools.trigger = self.tools.trigger.clone().tab_index(order);
        let docked = self.notes.docked();
        let notes = docked || (self.notes_eligible() && !Self::notes_apart(cx));
        let scripts = self.script_tabs();
        let tools = &mut self.tools;
        tools.apart.retain(|apart| scripts.contains(&apart.tab));
        let mut tabs: Vec<_> = notes.then_some((Tab::Notes, docked)).into_iter().collect();
        tabs.extend(
            scripts
                .into_iter()
                .filter(|tab| !tools.is_apart(tab))
                .map(|tab| (tab, true)),
        );
        tools
            .handles
            .retain(|tab, _| tabs.iter().any(|(t, _)| t == tab));
        for (tab, _) in &tabs {
            if !tools.handles.contains_key(tab) {
                let focus = cx.focus_handle().tab_index(0).tab_stop(true);
                tools.handles.insert(tab.clone(), focus);
            }
        }
        tools.layout.sync(tabs);
        tools.open &= tools.layout.any_mounted();
        if tools.open {
            tools.layout.read();
        } else {
            tools.width.cancel();
            tools.sharing = false;
            tools.menu = None;
        }
    }

    pub(super) fn tools_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.tools.focus.contains_focused(window, cx)
    }

    /// The title bar has a switch for the area while there is anything for it.
    pub(super) fn has_tools(&self) -> bool {
        self.notes_eligible() || !self.tools.layout.is_empty() || !self.tools.apart.is_empty()
    }

    fn tab_name(&self, tab: &Tab, a: kit::Appearance) -> SharedString {
        match tab {
            Tab::Notes => a.label("笔记", "Notes").into(),
            Tab::Script(key) => self.script_title(key),
        }
    }

    pub(super) fn open_tab(&mut self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        let was = self.gallery.seats(window);
        let opened = !self.tools.open;
        self.tools.open = true;
        self.sync_tools(cx);
        self.tools.layout.select(tab);
        self.gallery.bring_forward(TOOLS);
        self.sync_sides(window, cx);
        if opened {
            self.fit_sides(TOOLS, was, window, cx);
        }
        cx.notify();
    }

    /// Redraw the area after one of its panels has left.
    pub(super) fn settle_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gallery.release();
        let was = self.gallery.seats(window);
        let focused = self.tools_focused(window, cx);
        self.sync_sides(window, cx);
        if self.tools.side().is_none() {
            self.fit_sides(TOOLS, was, window, cx);
        }
        // A closed plugin panel takes its focused control along.
        if (focused || window.focused(cx).is_none()) && !self.modal_open() {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notes_covered() {
            // Nothing stands beside a document. The notes get their own window.
            return self.open_notes(window, cx);
        }
        if self.gallery.seats(window)[TOOLS].is_some() {
            return self.close_tools(window, cx);
        }
        if self.tools.open {
            self.gallery.bring_forward(TOOLS);
            cx.notify();
            return;
        }
        self.sync_tools(cx);
        let first = self.tools.layout.shown(layout::UPPER).cloned();
        let notes = self.tools.notes_return && !Self::notes_apart(cx);
        match first.filter(|_| !notes) {
            Some(tab) => self.open_tab(&tab, window, cx),
            None => self.bring_notes(window, cx),
        }
    }

    /// The notes stay until their text is stored, and the area with them.
    pub(super) fn close_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.put_tools_away(cx) {
            self.hide_waiting_gallery(window, cx);
            self.settle_tools(window, cx);
        }
    }

    /// `true` when the area is only gone once the notes in it are stored.
    pub(super) fn put_tools_away(&mut self, cx: &mut Context<Self>) -> bool {
        if self.notes.docked() {
            self.close_notes(cx);
            return true;
        }
        self.tools.fold();
        false
    }

    fn choose_tab(&mut self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tools.menu = None;
        if *tab == Tab::Notes {
            // Notes take the keyboard, wherever they have been until now.
            return self.bring_notes(window, cx);
        }
        self.open_tab(tab, window, cx);
    }

    fn pop_out(&mut self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        if *tab == Tab::Notes {
            return Self::pop_out_notes(cx);
        }
        let Some(player) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let beside = self.beside_picture(window::SIZE.0, window, cx);
        self.tools.apart.push(Apart {
            tab: tab.clone(),
            window: None,
            tucked: false,
        });
        self.settle_tools(window, cx);
        PanelWindow::open(player, tab.clone(), beside, cx);
    }

    /// The window of a panel is up, or did not come up at all.
    fn panel_window_opened(
        &mut self,
        tab: &Tab,
        opened: Option<WindowHandle<PanelWindow>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(at) = self.tools.apart.iter().position(|apart| apart.tab == *tab) else {
            return false;
        };
        if opened.is_some() {
            self.tools.apart[at].window = opened;
        } else {
            self.tools.apart.remove(at);
        }
        cx.notify();
        opened.is_some()
    }

    /// A panel leaves its own window. Its tab is back at once, and the area
    /// opens for it only when asked to.
    fn panel_back(&mut self, tab: &Tab, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.tools.apart.retain(|apart| apart.tab != *tab);
        if open {
            window.activate_window();
            self.open_tab(tab, window, cx);
        } else {
            self.sync_sides(window, cx);
            cx.notify();
        }
    }
}
