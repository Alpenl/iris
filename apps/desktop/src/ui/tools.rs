//! The column of content beside the picture. Files, notes and plugin panels
//! share it as tabs, and each but the files can leave for a window of its own.
use super::{
    Desktop, kit,
    side::{Form, Seat, Width},
};
use gpui::{Bounds, Context, FocusHandle, Pixels, SharedString, Window, WindowHandle};
use std::{cell::Cell, collections::HashMap, rc::Rc};

mod area;
pub(super) use area::COLUMN_PAD;
mod layout;
mod menu;
mod window;
use layout::Layout;
pub(super) use layout::Tab;
pub(super) use window::{DOCK_GLYPH, DOCK_WORDS, PanelWindow, follows};

/// A panel in its own window. The window opens a moment after the panel left.
struct Apart {
    // One detached lifetime. A plugin may close and reopen a panel under
    // the same public key before GPUI finishes opening its original window.
    tab: Rc<Tab>,
    window: Option<WindowHandle<PanelWindow>>,
    /// Put away together with the minimized player.
    tucked: bool,
}

fn apart_at(panels: &[Apart], tab: &Rc<Tab>) -> Option<usize> {
    panels.iter().position(|panel| Rc::ptr_eq(&panel.tab, tab))
}

pub(super) struct Tools {
    open: bool,
    /// Nothing is played. The column then always offers something to play.
    home: bool,
    /// Drawn until the window has the width that goes with the column.
    held: Option<(Option<Seat>, Pixels)>,
    /// The notes were in view when the column was closed, and return with it.
    notes_return: bool,
    layout: Layout,
    width: Width,
    apart: Vec<Apart>,
    menu: Option<Rc<menu::Menu>>,
    anchor: Rc<Cell<Bounds<Pixels>>>,
    pub(super) trigger: FocusHandle,
    focus: FocusHandle,
    grip: FocusHandle,
    away: FocusHandle,
    more: FocusHandle,
    handles: HashMap<Tab, FocusHandle>,
}

impl Tools {
    pub(super) fn new(trigger: isize, cx: &Context<Desktop>) -> Self {
        let stop = || cx.focus_handle().tab_index(0).tab_stop(true);
        Self {
            open: false,
            home: false,
            held: None,
            notes_return: false,
            layout: Layout::default(),
            width: Width::new(),
            apart: Vec::new(),
            menu: None,
            anchor: Rc::default(),
            trigger: cx.focus_handle().tab_index(trigger).tab_stop(true),
            focus: cx.focus_handle(),
            grip: stop(),
            away: stop(),
            more: stop(),
            handles: HashMap::new(),
        }
    }

    /// The content in view, unless the column is closed.
    fn front(&self) -> Option<&Tab> {
        if self.open {
            self.layout.shown()
        } else {
            self.home.then_some(&Tab::Files)
        }
    }

    pub(super) fn open(&self) -> bool {
        self.open
    }

    /// The panel is open here and not behind another tab.
    pub(super) fn shows(&self, tab: &Tab) -> bool {
        self.front() == Some(tab)
    }

    pub(super) fn selection(&self) -> std::rc::Weak<Tab> {
        self.layout.selection()
    }

    /// Where the column stands, or `None` while it is closed.
    pub(super) fn seat(&self, window: &Window) -> Option<Seat> {
        let view = window.viewport_size();
        match self.held {
            Some((seat, width)) if width == view.width => seat,
            _ => {
                let size = [view.width.into(), view.height.into()];
                self.front().map(|_| self.width.seat(size))
            }
        }
    }

    /// Width the column takes at the right of the picture.
    /// Shared by rendering and the photo viewport's pointer conversion.
    pub(super) fn beside(&self, window: &Window) -> f32 {
        let seat = self.seat(window);
        seat.filter(|seat| seat.form == Form::Beside)
            .map_or(0., |seat| seat.size)
    }

    /// Width and height left to the picture with its controls.
    pub(super) fn room(&self, window: &Window) -> [f32; 2] {
        let view = window.viewport_size();
        let size = [view.width.into(), view.height.into()];
        self.seat(window).map_or(size, |seat| seat.remaining(size))
    }

    /// A resize must plan for the destination, not the temporary seat on
    /// screen while the window manager processes a previous request.
    pub(super) fn column(&self) -> Option<&Width> {
        self.front().map(|_| &self.width)
    }

    /// Keep drawing this seat until the window has another width.
    pub(super) fn hold(&mut self, seat: Option<Seat>, window: &Window) {
        self.held = Some((seat, window.viewport_size().width));
    }

    pub(super) fn release(&mut self) -> bool {
        self.held.take().is_some()
    }

    pub(super) fn cancel_resize(&mut self) -> bool {
        self.width.cancel()
    }

    pub(super) fn is_apart(&self, tab: &Tab) -> bool {
        self.apart.iter().any(|apart| *apart.tab == *tab)
    }

    /// Something came up in a panel that is not in view.
    pub(super) fn tell(&mut self, tab: &Tab) {
        if !self.shows(tab) {
            self.layout.tell(tab);
        }
    }

    /// Remember the tab before unmounting the notes changes the selection.
    fn fold(&mut self, window: &Window) -> Option<Seat> {
        let seat = self.seat(window);
        self.notes_return = self.shows(&Tab::Notes);
        self.open = false;
        seat
    }

    pub(super) fn apart_windows(&self) -> Vec<(Tab, WindowHandle<PanelWindow>, bool)> {
        let windows = self.apart.iter();
        windows
            .filter_map(|apart| Some(((*apart.tab).clone(), apart.window?, apart.tucked)))
            .collect()
    }

    pub(super) fn tuck(&mut self, window: WindowHandle<PanelWindow>, tucked: bool) {
        if let Some(apart) = self
            .apart
            .iter_mut()
            .find(|apart| apart.window == Some(window))
        {
            apart.tucked = tucked;
        }
    }
}

impl Desktop {
    pub(super) fn observe_column(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.on_focus_in(&self.tools.focus, window, |_, _, cx| cx.notify())
            .detach();
        cx.on_focus_out(&self.tools.focus, window, |_, _, _, cx| cx.notify())
            .detach();
    }

    pub(super) fn sync_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let docked = self.notes.docked();
        let notes = docked || (self.notes_eligible() && !Self::notes_apart(cx));
        let scripts = self.script_tabs();
        let home = self.at_home();
        let tools = &mut self.tools;
        tools.home = home;
        tools.apart.retain(|apart| scripts.contains(&apart.tab));
        let mut tabs = vec![(Tab::Files, true)];
        tabs.extend(notes.then_some((Tab::Notes, docked)));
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
        if let Some(front) = tools.front().cloned() {
            tools.layout.read(&front);
        } else {
            tools.width.cancel();
            tools.menu = None;
        }
        self.sync_files(window, cx);
    }

    pub(super) fn tools_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.tools.focus.contains_focused(window, cx)
    }

    fn tab_name(&self, tab: &Tab, a: kit::Appearance) -> SharedString {
        match tab {
            Tab::Files if self.home_listed() => a.label("最近", "Recent").into(),
            Tab::Files if self.player.state().still_image => a.label("文件", "Files").into(),
            Tab::Files => a.label("播放列表", "Playlist").into(),
            Tab::Notes => a.label("笔记", "Notes").into(),
            Tab::Script(key) => self.script_title(key),
        }
    }

    pub(super) fn open_tab(&mut self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        let was = self.tools.seat(window);
        let opened = !self.tools.open;
        self.tools.open = true;
        if *tab == Tab::Files {
            self.hide_filmstrip(window, cx);
        }
        self.sync_tools(window, cx);
        self.tools.layout.select(tab);
        self.sync_tools(window, cx);
        if opened {
            self.fit_column(was, window, cx);
        }
        cx.notify();
    }

    /// Redraw the column after one of its panels has left.
    pub(super) fn settle_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.tools_focused(window, cx);
        let previous = self.tools.front().cloned();
        self.sync_tools(window, cx);
        // Unmounting a background panel must not interrupt the editor.
        let lost =
            focused && (self.tools.front().is_none() || self.tools.front() != previous.as_ref());
        if (lost || window.focused(cx).is_none()) && !self.modal_open() {
            self.focus_tools(window, cx);
        }
        cx.notify();
    }

    pub(super) fn toggle_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools.open {
            return self.close_tools(window, cx);
        }
        if self.tools.notes_return && !Self::notes_apart(cx) && !self.notes_covered() {
            return self.bring_notes(window, cx);
        }
        self.sync_tools(window, cx);
        if let Some(tab) = self.tools.layout.shown().cloned() {
            self.choose_tab(&tab, window, cx);
        }
    }

    /// The notes stay until their text is stored, and the column with them.
    pub(super) fn close_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.notes.docked() {
            return self.close_notes(cx);
        }
        let focused = self.tools_focused(window, cx);
        self.fold_tools(window, cx);
        self.sync_tools(window, cx);
        if focused && !self.at_home() && !self.modal_open() {
            window.focus(&self.tools.trigger, cx);
        }
        cx.notify();
    }

    /// Only closing the column gives its space back. A background panel
    /// leaving must not replace an unrelated window move or zoom.
    pub(super) fn fold_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let was = self.tools.fold(window);
        self.fit_column(was, window, cx);
    }

    pub(super) fn choose_tab(&mut self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tools.menu = None;
        if *tab == Tab::Notes {
            // Notes take the keyboard, wherever they have been until now.
            return self.bring_notes(window, cx);
        }
        self.open_tab(tab, window, cx);
        self.focus_tools(window, cx);
    }

    fn focus_tools(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.tools.front() {
            Some(Tab::Files) => self.focus_gallery_list(window, cx),
            Some(tab) => {
                if let Some(handle) = self.tools.handles.get(tab) {
                    window.focus(handle, cx);
                }
            }
            None => window.focus(&self.tools.trigger, cx),
        }
    }

    /// Another tab takes the place of the files, or the column closes.
    pub(super) fn leave_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tools.open || !self.tools.shows(&Tab::Files) {
            return;
        }
        match self.tools.layout.other(&Tab::Files).cloned() {
            Some(tab) => self.open_tab(&tab, window, cx),
            None => self.close_tools(window, cx),
        }
    }

    fn pop_out(&mut self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tools.shows(tab) || self.modal_open() || self.choosing {
            return;
        }
        if *tab == Tab::Notes {
            return Self::pop_out_notes(cx);
        }
        if self.tools.is_apart(tab) || !self.script_tabs().contains(tab) {
            return;
        }
        let Some(player) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let beside = self.beside_picture(window::SIZE.0, window, cx);
        let tab = Rc::new(tab.clone());
        self.tools.apart.push(Apart {
            tab: tab.clone(),
            window: None,
            tucked: false,
        });
        self.settle_tools(window, cx);
        PanelWindow::open(player, tab, beside, cx);
    }

    /// The window of a panel is up, or did not come up at all.
    fn panel_window_opened(
        &mut self,
        tab: &Rc<Tab>,
        opened: Option<WindowHandle<PanelWindow>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(at) = apart_at(&self.tools.apart, tab) else {
            return false;
        };
        if !self.script_tabs().contains(tab) {
            self.tools.apart.remove(at);
            return false;
        }
        if opened.is_some() {
            self.tools.apart[at].window = opened;
        } else {
            self.tools.apart.remove(at);
            self.message = Some(self.appearance.label(
                "无法单独打开，面板已放回右栏",
                "Could not open a separate window. The panel is back in the column.",
            ));
        }
        cx.notify();
        opened.is_some()
    }

    /// A panel leaves its own window. Its tab is back at once, and the column
    /// opens for it only when asked to.
    fn panel_back(
        &mut self,
        tab: &Rc<Tab>,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = apart_at(&self.tools.apart, tab) else {
            return;
        };
        self.tools.apart.remove(at);
        if open && self.script_tabs().contains(tab) && !self.modal_open() && !self.choosing {
            window.activate_window();
            self.choose_tab(tab, window, cx);
        } else {
            self.sync_tools(window, cx);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_earlier_panel_window_cannot_claim_or_dock_the_same_key_twice() {
        let key = Tab::Script("demo.panel/sidebar".into());
        let old = Rc::new(key.clone());
        let replacement = Rc::new(key);
        let mut panels = vec![Apart {
            tab: old.clone(),
            window: None,
            tucked: false,
        }];
        assert_eq!(apart_at(&panels, &old), Some(0));
        panels.clear();
        assert_eq!(apart_at(&panels, &old), None);
        panels.push(Apart {
            tab: replacement.clone(),
            window: None,
            tucked: false,
        });
        assert_eq!(apart_at(&panels, &old), None);
        assert_eq!(apart_at(&panels, &replacement), Some(0));
    }
}
