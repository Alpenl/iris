//! Window-local view of the input batch. Browsing never alters playback.
//! Only an explicit activation goes through the existing input opener.
use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT, controls::command_button};
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Orientation, Role, ScrollStrategy, Stateful,
    UniformListScrollHandle, WeakFocusHandle, Window, div, point, prelude::*, px, rgb, rgba,
    uniform_list,
};
use iris_app::{LocalBatch, Phase, playlist::SourceBrowser};
use state::{Dock, Filter, Layout, Mode, Mount, Row, Rows};

mod local;
mod panel;
mod resize;
mod scrollbar;
mod state;

#[derive(Clone, Copy)]
enum Command {
    Density,
    Side,
    Close,
    Filter(Filter),
    Hover,
    Add,
    Cancel,
}

const CONTROLS: [Command; 9] = [
    Command::Density,
    Command::Side,
    Command::Close,
    Command::Filter(Filter::All),
    Command::Filter(Filter::Photos),
    Command::Filter(Filter::Media),
    Command::Hover,
    Command::Add,
    Command::Cancel,
];

struct Panel {
    controls: [FocusHandle; CONTROLS.len()],
    list: FocusHandle,
    grip: FocusHandle,
    previous: Option<WeakFocusHandle>,
    preview: bool,
}

impl Panel {
    fn focused(&self, window: &Window) -> bool {
        self.list.is_focused(window)
            || self.grip.is_focused(window)
            || self.controls.iter().any(|h| h.is_focused(window))
    }
}

pub(super) struct Gallery {
    pub(super) trigger: FocusHandle,
    panel: Option<Panel>,
    resume_button: Option<usize>,
    mount: Mount,
    rows: Rows,
    source: Option<local::Source>,
    next_id: u64,
    partial: bool,
    invalid: bool,
    scroll: UniformListScrollHandle,
    scroll_drag: Option<state::ScrollDrag>,
    dock: Dock,
    hover: bool,
}

impl Gallery {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            trigger: cx.focus_handle().tab_index(13).tab_stop(true),
            panel: None,
            resume_button: None,
            mount: Mount::default(),
            rows: Rows::default(),
            source: None,
            next_id: 0,
            partial: false,
            invalid: false,
            scroll: UniformListScrollHandle::new(),
            scroll_drag: None,
            dock: Dock::default(),
            hover: false,
        }
    }

    fn top(&self) -> f32 {
        -f32::from(self.scroll.0.borrow().base_handle.offset().y)
    }

    fn restore(&mut self, top: f32) {
        self.mount = Mount::default();
        self.seek(top);
    }

    fn seek(&self, top: f32) {
        let mut state = self.scroll.0.borrow_mut();
        state.deferred_scroll_to_item = None;
        state.base_handle.set_offset(point(px(0.), px(-top)));
    }

    /// Bind once when accepting a new gesture, including browsing-only drops.
    /// Slots in LocalBatch cannot reorder. Allocate a separate identity for
    /// every occurrence, including repeated paths and re-drops of the same file.
    pub(super) fn replace_local(&mut self, batch: &LocalBatch) {
        let snapshot = local::index(batch, &mut self.next_id);
        self.bind(Some(snapshot), None, batch.start_row());
    }

    pub(super) fn replace_source(&mut self, batch: &LocalBatch, browser: &SourceBrowser) {
        let visible = local::Source::new(browser);
        if self
            .source
            .is_some_and(|s| s.scope == visible.scope && s.revision > visible.revision)
        {
            return;
        }
        self.bind(
            local::source(batch, browser),
            Some(visible),
            batch.start_row(),
        );
    }

    fn bind(
        &mut self,
        snapshot: Option<local::Snapshot>,
        source: Option<local::Source>,
        target: Option<usize>,
    ) {
        self.dock.cancel();
        let old = self
            .scroll_drag
            .take()
            .map_or_else(|| self.top(), |drag| drag.original);
        let same = self
            .source
            .zip(source)
            .is_some_and(|(a, b)| a.scope == b.scope);
        self.source = source;
        self.partial = snapshot.as_ref().is_some_and(|s| s.partial);
        self.scroll = UniformListScrollHandle::new();
        if let Some(top) = snapshot.and_then(|s| self.rows.replace(s.rows, target, same, old)) {
            self.invalid = false;
            self.restore(top);
        } else {
            self.invalid = true;
            self.rows = Rows::default();
            self.restore(0.);
        }
    }

    /// The accepted batch may be unrelated to the still-playing queue.
    /// Pass the batch's own start_row after Navigation::follow.
    pub(super) fn follow(&mut self, target: Option<usize>) {
        if self.rows.target() != target
            && self.rows.follow(target)
            && let Some(index) = self.rows.cursor
        {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        self.panel.as_ref().is_some_and(|p| p.focused(window))
    }

    fn dragging(&self) -> bool {
        self.dock.resizing() || self.scroll_drag.is_some()
    }

    pub(super) fn cancel_drag(&mut self, cx: &mut Context<Desktop>) {
        if let Some(drag) = self.scroll_drag.take() {
            self.seek(drag.original);
            cx.notify();
        } else if self.dock.cancel() {
            cx.notify();
        }
    }

    fn layout(&self, window: &Window) -> Layout {
        let size = window.viewport_size();
        let floating = window.is_fullscreen() || self.panel.as_ref().is_some_and(|p| p.preview);
        self.dock.layout(
            [size.width.into(), size.height.into()],
            floating,
            self.rows.compact,
        )
    }

    /// Shared by rendering and the photo viewport's pointer conversion.
    pub(super) fn insets(&self, window: &Window) -> [f32; 2] {
        if self.panel.is_none() {
            return [0.; 2];
        }
        self.layout(window).insets(self.dock.right)
    }
}

impl Desktop {
    pub(super) fn directory_available(&self) -> bool {
        !self.choosing && self.player.phase() != Phase::Closed
    }

    fn gallery_enabled(&self) -> bool {
        self.directory_available() && !self.modal_open()
    }

    fn gallery_live(&self, mount: &Mount) -> bool {
        self.gallery_enabled() && self.gallery.panel.is_some() && self.gallery.mount.same(mount)
    }

    fn show_gallery(&mut self, preview: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() || self.gallery.panel.is_some() {
            return;
        }
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        let panel = Panel {
            controls: std::array::from_fn(|n| tab(if n >= 7 { 22 } else { 14 + n as isize })),
            list: tab(21),
            grip: tab(23),
            previous: window.focused(cx).map(|handle| handle.downgrade()),
            preview,
        };
        if !preview {
            let resume = self
                .gallery
                .resume_button
                .map(|index| &panel.controls[index]);
            window.focus(resume.unwrap_or(&panel.list), cx);
        }
        self.gallery.mount = Mount::default();
        self.gallery.panel = Some(panel);
        cx.notify();
    }

    fn restore_gallery_focus(&self, panel: &Panel, window: &mut Window, cx: &mut Context<Self>) {
        let previous = panel
            .previous
            .as_ref()
            .and_then(WeakFocusHandle::upgrade)
            .filter(|handle| handle.is_rendered(window));
        window.focus(previous.as_ref().unwrap_or(&self.focus), cx);
    }

    fn hide_gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.gallery.panel.take() else {
            return;
        };
        self.gallery.mount = Mount::default();
        self.gallery.cancel_drag(cx);
        if panel.focused(window) {
            self.gallery.resume_button = panel
                .controls
                .iter()
                .position(|h| h.is_focused(window))
                .filter(|&i| {
                    !matches!(CONTROLS[i], Command::Close | Command::Add | Command::Cancel)
                });
            self.restore_gallery_focus(&panel, window, cx);
        }
        // Keep the bound scroll handle. No seek on reopen: a wheel gesture
        // may have moved the viewport away from the selected row.
        cx.notify();
    }

    pub(super) fn toggle_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() {
            return;
        }
        if let Some(panel) = &mut self.gallery.panel {
            if panel.preview {
                panel.preview = false;
                window.focus(&panel.list, cx);
                cx.notify();
            } else {
                self.hide_gallery(window, cx);
            }
        } else {
            self.show_gallery(false, window, cx);
        }
    }

    fn gallery_command(
        &mut self,
        mount: &Mount,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_live(mount) {
            return;
        }
        match command {
            Command::Add if self.library_scanning() || !self.library_available() => return,
            Command::Cancel if !self.library_scanning() => return,
            _ => {}
        }
        let gallery = &mut self.gallery;
        gallery.cancel_drag(cx);
        if let Some(panel) = &mut gallery.panel {
            panel.preview = false;
        }
        let top = gallery.top();
        match command {
            Command::Close => return self.hide_gallery(window, cx),
            Command::Add | Command::Cancel => {
                // A retained Cancel action must never start a new scan or
                // cancel a later scan which happens to have the same caption.
                gallery.mount = Mount::default();
                if let Some(panel) = &mut gallery.panel {
                    window.focus(&panel.list, cx);
                    for button in &mut panel.controls[7..] {
                        *button = cx.focus_handle().tab_index(22).tab_stop(true);
                    }
                }
                self.choose_library_directory(window, cx);
            }
            Command::Side => gallery.dock.right = !gallery.dock.right,
            Command::Hover => gallery.hover = !gallery.hover,
            Command::Density => {
                let y = gallery.rows.toggle_density(top);
                gallery.restore(y);
            }
            Command::Filter(filter) => {
                let y = gallery.rows.filter_to(filter, top);
                gallery.restore(y);
            }
        }
        cx.notify();
    }

    fn gallery_activate(
        &mut self,
        mount: &Mount,
        index: usize,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_live(mount) || self.gallery.rows.at(index) != Some(row) {
            return;
        }
        let selection = match (self.gallery.source, self.inputs.gallery_source()) {
            (None, None) => None,
            (Some(stamp), Some(browser)) => {
                let Some(selected) = stamp.selected(browser, row) else {
                    return;
                };
                Some(selected)
            }
            _ => return,
        };
        let Some(panel) = &mut self.gallery.panel else {
            return;
        };
        panel.preview = false;
        window.focus(&panel.list, cx);
        self.gallery.rows.select(index);
        self.gallery
            .scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        if let Some(selected) = selection {
            self.open_source_row(row.slot, selected, window, cx);
        } else {
            self.open_gallery_row(row.slot, window, cx);
        }
        cx.notify();
    }

    fn gallery_move(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.gallery.panel else {
            return;
        };
        let height = self
            .gallery
            .scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height;
        if let Some(index) = self.gallery.rows.navigate(key, height.into()) {
            panel.preview = false;
            window.focus(&panel.list, cx);
            self.gallery
                .scroll
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// Called after modal dispatch and before playback shortcuts. True means
    /// the caller should return. Focused command buttons own their key-up click.
    pub(super) fn gallery_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if !self.gallery_enabled() || mods.control || mods.platform || mods.alt || key == "tab" {
            return false;
        }
        if key == "escape" && self.gallery.dragging() {
            self.gallery.cancel_drag(cx);
        } else if key == "f6"
            && let Some(panel) = &self.gallery.panel
        {
            if !event.is_held {
                if panel.focused(window) {
                    self.restore_gallery_focus(panel, window, cx);
                } else if let Some(panel) = &mut self.gallery.panel {
                    panel.preview = false;
                    window.focus(&panel.list, cx);
                    cx.notify();
                }
            }
        } else if !self.gallery.focused(window) {
            return self.gallery.trigger.is_focused(window) && matches!(key, "enter" | "space");
        } else if key == "escape" {
            if !event.is_held {
                self.hide_gallery(window, cx);
            }
        } else if let Some(panel) = &self.gallery.panel
            && panel.list.is_focused(window)
        {
            match key {
                "enter" => {
                    if !event.is_held
                        && let Some(index) = self.gallery.rows.cursor
                        && let Some(row) = self.gallery.rows.selected()
                    {
                        self.gallery_activate(&self.gallery.mount.clone(), index, row, window, cx);
                    }
                }
                "up" | "down" | "home" | "end" | "pageup" | "pagedown" => {
                    self.gallery_move(key, window, cx);
                }
                // A list has no transport shortcuts.
                "space" | "left" | "right" => {}
                _ => return false,
            }
        } else if !self.gallery_resize_key(key, window, cx) {
            return matches!(key, "enter" | "space" | "left" | "right" | "up" | "down");
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }
}
