//! Window-local view of the input batch. Browsing never alters playback.
//! Only an explicit activation goes through the existing input opener.
use super::{
    Desktop,
    controls::command_button,
    input::{InlineField, SingleLine},
    kit,
    tools::Tab,
};
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, FocusHandle, KeyDownEvent, MouseButton,
    MouseMoveEvent, MouseUpEvent, Orientation, Role, ScrollStrategy, Stateful,
    UniformListScrollHandle, WeakFocusHandle, Window, div, point, prelude::*, px, rgba,
    uniform_list,
};
use iris_app::{LocalBatch, Phase, playlist::SourceBrowser};
use state::{Filter, Mount, Pick, Row, Rows};

mod collection;
mod filmstrip;
pub(in crate::ui) use filmstrip::PhotoGridEntry;
mod lists;
pub(in crate::ui) use lists::PlaylistMenuTarget;
mod local;
mod marks;
mod menu;
mod panel;
mod previews;
mod scrollbar;
mod slideshow;
mod state;

enum Hide {
    Close,
    Switch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchNavigation {
    Next,
    Previous,
    Clear,
    List,
    Leave,
}

fn search_navigation(
    event: &KeyDownEvent,
    composing: bool,
    has_text: bool,
) -> Option<SearchNavigation> {
    let m = event.keystroke.modifiers;
    if composing || event.prefer_character_input || m.alt || m.control || m.platform {
        return None;
    }
    match event.keystroke.key.as_str() {
        "tab" => Some(if m.shift {
            SearchNavigation::Previous
        } else {
            SearchNavigation::Next
        }),
        "f6" if !event.is_held => Some(SearchNavigation::Leave),
        "enter" | "down" if !event.is_held && !m.shift => Some(SearchNavigation::List),
        "escape" if !event.is_held && !m.shift => Some(if has_text {
            SearchNavigation::Clear
        } else {
            SearchNavigation::List
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Lists,
    Files,
    Cancel,
    Add,
    Collection,
    Filmstrip,
    Filter(Filter),
    Compact(bool),
}

/// Buttons of the column. The first four index [`CONTROLS`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Lists,
    Files,
    Cancel,
    Library,
    Mode,
    More,
}

// The titlebar ends at 13, lyrics use 14–15 and settings and the pin use 24–25.
// GPUI traverses equal tab indices in paint order. Group each toolbar row
// and keep the selected item's retry immediately after either list.
const HEAD_TAB: isize = 16;
const SEARCH_TAB: isize = HEAD_TAB + 1;
const LIST_TAB: isize = 18;
const LIBRARY_TAB: isize = LIST_TAB + 2;

/// Zero-allocation title match for clean UTF-8 filenames, falling back to
/// `startup::file_title` only when lossy decoding or bidi replacement is needed.
fn slot_matches_query(
    album: Option<&super::sources::Album>,
    batch: &LocalBatch,
    slot: usize,
    query_lower: &str,
    lower_buf: &mut String,
) -> bool {
    if let Some(album) = album {
        return album
            .title(slot)
            .is_some_and(|t| state::contains_case_insensitive(t, query_lower, lower_buf));
    }
    let Some(path) = batch.items().get(slot).and_then(|item| item.path()) else {
        return false;
    };
    if let Some(clean) = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !iris_base::text::has_control_or_bidi(s))
    {
        state::contains_case_insensitive(clean, query_lower, lower_buf)
    } else {
        let title = crate::startup::file_title(path);
        state::contains_case_insensitive(&title, query_lower, lower_buf)
    }
}

/// The buttons that run a command. Mode and More open a menu.
const CONTROLS: [Command; 4] = [
    Command::Lists,
    Command::Files,
    Command::Cancel,
    Command::Collection,
];

struct Panel {
    head: [FocusHandle; 6],
    mark_buttons: [FocusHandle; 3],
    slide_buttons: [FocusHandle; 4],
    list: FocusHandle,
    previous: Option<WeakFocusHandle>,
}

impl Panel {
    fn focused(&self, window: &Window) -> bool {
        self.list.is_focused(window)
            || self.head.iter().any(|h| h.is_focused(window))
            || self.mark_buttons.iter().any(|h| h.is_focused(window))
            || self.slide_buttons.iter().any(|h| h.is_focused(window))
    }
}

pub(super) struct Gallery {
    panel: Option<Panel>,
    strip: Option<filmstrip::Strip>,
    strip_wanted: bool,
    lists: lists::Lists,
    collection: Option<collection::Collection>,
    previews: previews::Previews,
    menus: menu::Menus,
    mount: Mount,
    rows: Rows,
    marks: marks::State,
    slides: slideshow::Slideshow,
    pub(in crate::ui) album: Option<super::sources::Album>,
    source: Option<local::Source>,
    source_stamps: crate::library::PreviewStamps,
    next_id: u64,
    partial: bool,
    invalid: bool,
    scroll: UniformListScrollHandle,
    scroll_drag: Option<state::ScrollDrag>,
    search: Option<gpui::Entity<SingleLine>>,
    search_watch: Option<gpui::Subscription>,
    search_query: String,
    search_clear: FocusHandle,
}

impl Gallery {
    /// Keeps the keyboard of a list that is not drawn in this frame.
    pub(super) fn rest(&self) -> Option<Div> {
        let panel = self.panel.as_ref()?;
        Some(div().track_focus(&panel.list))
    }

    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            panel: None,
            strip: None,
            strip_wanted: true,
            lists: lists::Lists::default(),
            collection: None,
            previews: previews::Previews::default(),
            menus: menu::Menus::default(),
            mount: Mount::default(),
            rows: Rows::default(),
            marks: marks::State::default(),
            slides: slideshow::Slideshow::default(),
            album: None,
            source: None,
            source_stamps: Default::default(),
            next_id: 0,
            partial: false,
            invalid: false,
            scroll: UniformListScrollHandle::new(),
            scroll_drag: None,
            search: None,
            search_watch: None,
            search_query: String::new(),
            search_clear: cx.focus_handle().tab_index(SEARCH_TAB).tab_stop(true),
        }
    }

    pub(super) fn update_search_language(&self, english: bool, cx: &mut Context<Desktop>) {
        if let Some(field) = &self.search {
            field.update(cx, |input, cx| {
                input.draft.set_inline_english(english);
                cx.notify();
            });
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
    pub(super) fn replace_local(
        &mut self,
        batch: &LocalBatch,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let snapshot = local::index(batch, &mut self.next_id);
        self.source_stamps = Default::default();
        self.bind(Some(snapshot), None, batch.start_row(), window, cx);
    }

    pub(super) fn replace_source(
        &mut self,
        batch: &LocalBatch,
        browser: &SourceBrowser,
        session: u64,
        stamps: crate::library::PreviewStamps,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let visible = local::Source::new(browser, session);
        if self
            .source
            .is_some_and(|s| s.same_source(visible) && s.revision > visible.revision)
        {
            return;
        }
        self.source_stamps = stamps;
        self.bind(
            local::source(batch, browser),
            Some(visible),
            batch.start_row(),
            window,
            cx,
        );
        if !self.invalid && !self.search_query.is_empty() {
            let query = self.search_query.clone();
            let top = self.top();
            let mut lower_buf = String::new();
            let y = self.rows.filter_query_by(top, |row| {
                slot_matches_query(None, batch, row.slot, &query, &mut lower_buf)
            });
            self.restore(y);
        }
    }

    fn bind(
        &mut self,
        snapshot: Option<local::Snapshot>,
        source: Option<local::Source>,
        target: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let same = self
            .source
            .zip(source)
            .is_some_and(|(a, b)| a.same_source(b));
        self.album = None;
        self.lists.view = None;
        self.collection = None;
        self.marks = marks::State::default();
        if !same {
            self.search_query.clear();
            self.reset_search_input(window, cx);
        }
        self.slides.reset_span();
        self.previews.clear(window);
        if let Some(strip) = self.strip.as_mut() {
            strip.wheel = state::Wheel::default();
        }
        let old = self
            .scroll_drag
            .take()
            .map_or_else(|| self.top(), |drag| drag.original);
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
    /// A named or unrelated queue has no visible directory target.
    pub(super) fn follow(&mut self, target: Option<usize>) {
        // A retry or a return to the same visible card must check the file
        // again, even when the earlier thumbnail was an error.
        if let Some(slot) = target {
            self.previews.recheck(slot);
        }
        if self.rows.target() != target
            && self.rows.follow(target)
            && self.strip.is_none()
            && let Some(index) = self.rows.cursor
        {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    fn unmount(&mut self, reason: Hide, window: &mut Window) -> bool {
        self.lists.view = None;
        self.collection = None;
        self.mount = Mount::default();
        match reason {
            Hide::Switch => {
                self.previews.suspend(window);
                false
            }
            Hide::Close => {
                self.previews.clear(window);
                if self.album.take().is_some() {
                    self.rows = Rows::default();
                    self.invalid = false;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// The opened files are showing, not a saved playlist or the library.
    fn files(&self) -> bool {
        self.lists.view.is_none() && self.collection.is_none()
    }

    /// A review of a change to stored data owns the whole column.
    fn confirming(&self) -> bool {
        self.collection
            .as_ref()
            .is_some_and(collection::Collection::confirming)
            || self
                .lists
                .view
                .as_ref()
                .is_some_and(lists::View::confirming)
    }

    fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        if let Some(panel) = &self.panel {
            window.focus(&panel.list, cx);
        } else if let Some(strip) = &self.strip {
            window.focus(&strip.focus, cx);
        }
    }

    fn browsed(&mut self, previous: Option<Row>, window: &mut Window, cx: &mut Context<Desktop>) {
        // A different card can still be inside the same viewport. Retire
        // its old result before it is announced as the new selection.
        if let Some(row) = self.rows.selected()
            && row.photo
            && previous != Some(row)
        {
            self.previews.recheck(row.slot);
        }
        self.focus_list(window, cx);
        if previous != self.rows.selected() {
            self.refresh_slideshow_buttons(window, cx);
        }
        if self.panel.is_some()
            && let Some(index) = self.rows.cursor
        {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub(super) fn focused(&self, window: &Window) -> bool {
        self.collection.as_ref().is_some_and(|v| v.focused(window))
            || self.lists.view.as_ref().is_some_and(|v| v.focused(window))
            || self.panel.as_ref().is_some_and(|p| p.focused(window))
            || self.strip.as_ref().is_some_and(|s| s.focused(window))
            || self.retry_focused(window)
            || self.search_clear.is_focused(window)
    }

    pub(super) fn search_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.search
            .as_ref()
            .is_some_and(|s| s.read(cx).focus.is_focused(window))
    }

    fn reset_search_input(&self, window: &mut Window, cx: &mut Context<Desktop>) {
        if let Some(field) = self.search.clone() {
            field.update(cx, |input, cx| {
                if !input.draft.text.is_empty()
                    || input.draft.mark.is_some()
                    || input.draft.error.is_some()
                {
                    input.draft.text.clear();
                    input.draft.mark = None;
                    input.draft.error = None;
                    input.draft.set_selection(0..0);
                    window.notify_text_input_changed(&input.focus);
                    cx.notify();
                }
            });
        }
    }

    pub(super) fn any_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.focused(window) || self.search_focused(window, cx)
    }

    pub(super) fn dragging(&self) -> bool {
        self.scroll_drag.is_some()
    }

    pub(super) fn cancel_drag(&mut self, cx: &mut Context<Desktop>) {
        if let Some(drag) = self.scroll_drag.take() {
            self.seek(drag.original);
            cx.notify();
        }
    }
}

impl Desktop {
    /// The list of files is there exactly while the column shows it.
    pub(super) fn sync_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.tools.shows(&Tab::Files);
        if shown && self.gallery.panel.is_none() {
            self.mount_gallery(window, cx);
        } else if !shown {
            let reason = if self.tools.open() || self.gallery.strip.is_some() {
                Hide::Switch
            } else {
                Hide::Close
            };
            self.unmount_gallery(reason, window, cx);
        }
        self.sync_filmstrip(window, cx);
    }

    pub(in crate::ui) fn disconnect_album(
        &mut self,
        source: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .gallery
            .album
            .as_ref()
            .is_some_and(|a| a.id() == source)
        {
            self.inputs.stop();
            self.gallery.bind(None, None, None, window, cx);
        }
    }

    pub(in crate::ui) fn present_album(
        &mut self,
        mut album: super::sources::Album,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode != crate::startup::Mode::Normal
            || !album.current(self.source_profile())
            || !self.gallery_enabled()
        {
            return;
        }
        self.hide_filmstrip(window, cx);
        self.inputs.stop();
        // Discard the previous browsing grant only. In particular, no
        // remote slot is a path, a local row or an automatic playback queue.
        self.accept_inputs(LocalBatch::default(), window, cx);
        let id = album.id();
        let timer = cx.background_executor().timer(
            album
                .expires()
                .saturating_duration_since(std::time::Instant::now()),
        );
        album.deadline = Some(cx.spawn_in(window, async move |weak, cx| {
            timer.await;
            let _ = weak.update_in(cx, |view, window, cx| {
                if view.gallery.album.as_ref().is_some_and(|a| a.id() == id) {
                    view.disconnect_album(id, window, cx);
                    view.message = Some(view.appearance.label(
                        "图库访问已到期，请重新选择来源。",
                        "Gallery access expired. Select the source again.",
                    ));
                    cx.notify();
                }
            });
        }));
        let gallery = &mut self.gallery;
        gallery.rows = Rows::default();
        let rows = (0..album.len())
            .map(|slot| {
                gallery.next_id += 1;
                Row {
                    id: gallery.next_id,
                    slot,
                    photo: true,
                    video: false,
                }
            })
            .collect();
        gallery.bind(
            Some(local::Snapshot {
                rows,
                partial: false,
            }),
            None,
            None,
            window,
            cx,
        );
        gallery.album = Some(album);
        self.choose_tab(&Tab::Files, window, cx);
    }

    pub(super) fn directory_available(&self) -> bool {
        !self.choosing && self.player.phase() != Phase::Closed
    }

    fn gallery_enabled(&self) -> bool {
        self.directory_available() && !self.modal_open()
    }

    fn gallery_stale(&self) -> bool {
        self.gallery.invalid
            || self
                .gallery
                .album
                .as_ref()
                .is_some_and(|a| !a.current(self.source_profile()))
            || match (self.gallery.source, self.inputs.gallery_source()) {
                (None, None) => false,
                (Some(grant), Some(browser)) => {
                    !self.library_available()
                        || !self
                            .profile
                            .as_ref()
                            .is_some_and(|p| grant.current(browser, p.profile_id(), p.session_id()))
                }
                _ => true,
            }
    }

    fn gallery_live(&self, mount: &Mount) -> bool {
        self.gallery_enabled()
            && self.gallery.panel.is_some()
            && self.gallery.files()
            && self.gallery.mount.same(mount)
    }

    fn mount_gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        let panel = Panel {
            mark_buttons: std::array::from_fn(|_| tab(17)),
            head: std::array::from_fn(|_| tab(HEAD_TAB)),
            slide_buttons: slideshow::setup_buttons(cx),
            list: tab(LIST_TAB),
            previous: window.focused(cx).map(|handle| handle.downgrade()),
        };
        if self.gallery.search.is_none() {
            let english = self.appearance.english();
            let field =
                cx.new(|cx| SingleLine::inline(InlineField::Files, english, SEARCH_TAB, cx));
            let watch = cx.observe_in(&field, window, Self::apply_gallery_search);
            self.gallery.search = Some(field);
            self.gallery.search_watch = Some(watch);
        }
        self.gallery.mount = Mount::default();
        self.gallery.panel = Some(panel);
        cx.notify();
    }

    fn apply_gallery_search(
        &mut self,
        field: gpui::Entity<SingleLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_gallery_by_text(&field, window, cx);
    }

    fn filter_gallery_by_text(
        &mut self,
        field: &gpui::Entity<SingleLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let draft = &field.read(cx).draft;
        if draft.mark.is_some() || draft.error.is_some() {
            return;
        }
        let query = state::lowercase_query(&draft.text);
        if query == self.gallery.search_query {
            return;
        }
        self.stop_slideshow(window, cx);
        self.gallery.search_query = query.clone();
        self.gallery.slides.reset_span();
        self.gallery.refresh_slideshow_buttons(window, cx);
        self.gallery.previews.suspend(window);
        let top = self.gallery.top();
        let y = if query.is_empty() {
            self.gallery.rows.clear_query(top)
        } else {
            let batch = self.inputs.gallery_batch();
            let album = self.gallery.album.as_ref();
            let mut lower_buf = String::new();
            self.gallery.rows.filter_query_by(top, |row| {
                slot_matches_query(album, batch, row.slot, &query, &mut lower_buf)
            })
        };
        self.gallery.restore(y);
        cx.notify();
    }

    pub(super) fn clear_gallery_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() || self.gallery.panel.is_none() || !self.gallery.files() {
            return;
        }
        if self
            .gallery
            .search
            .as_ref()
            .is_some_and(|e| e.read(cx).draft.mark.is_some())
        {
            return;
        }
        self.gallery.reset_search_input(window, cx);
        if let Some(field) = self.gallery.search.clone() {
            self.filter_gallery_by_text(&field, window, cx);
            if self.gallery.rows.source_rows().len() >= panel::SEARCHED {
                window.focus(&field.read(cx).focus.clone(), cx);
            } else {
                self.focus_gallery_list(window, cx);
            }
        }
    }

    /// While editing, only navigation can leave the field. In particular
    /// a space or a remapped playback binding is ordinary input here.
    pub(super) fn gallery_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(field) = self
            .gallery
            .search
            .as_ref()
            .map(|e| e.read(cx))
            .filter(|f| f.focus.is_focused(window))
        else {
            return false;
        };
        let draft = &field.draft;
        let has_text = !draft.text.is_empty() || draft.error.is_some();
        match search_navigation(event, draft.mark.is_some(), has_text) {
            None => return true,
            Some(SearchNavigation::Next) => window.focus_next(cx),
            Some(SearchNavigation::Previous) => window.focus_prev(cx),
            Some(SearchNavigation::Clear) => self.clear_gallery_search(window, cx),
            Some(SearchNavigation::List) => self.focus_gallery_list(window, cx),
            Some(SearchNavigation::Leave) => self.restore_gallery_focus(
                self.gallery
                    .panel
                    .as_ref()
                    .and_then(|p| p.previous.as_ref()),
                window,
                cx,
            ),
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    pub(super) fn focus_gallery_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gallery.focus_list(window, cx);
        cx.notify();
    }

    fn restore_gallery_focus(
        &self,
        previous: Option<&WeakFocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = previous
            .and_then(WeakFocusHandle::upgrade)
            .filter(|handle| handle.is_rendered(window));
        window.focus(previous.as_ref().unwrap_or(&self.focus), cx);
    }

    fn unmount_gallery(&mut self, reason: Hide, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.gallery.any_focused(window, cx);
        let Some(panel) = self.gallery.panel.take() else {
            return;
        };
        if self.gallery.unmount(reason, window) {
            self.inputs.stop();
        }
        self.gallery.menus.clear();
        self.gallery.cancel_drag(cx);
        if focused {
            self.restore_gallery_focus(panel.previous.as_ref(), window, cx);
        }
        // Keep the bound scroll handle. No seek on reopen: a wheel gesture
        // may have moved the viewport away from the selected row.
        cx.notify();
    }

    pub(super) fn toggle_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() {
            return;
        }
        if self.directory_open() {
            self.close_tools(window, cx);
        } else {
            self.choose_tab(&Tab::Files, window, cx);
        }
    }

    pub(super) fn directory_open(&self) -> bool {
        self.tools.open() && self.tools.shows(&Tab::Files)
    }

    pub(super) fn directory_can_set(&self) -> bool {
        self.gallery_enabled() && self.gallery.strip.is_none() && !self.gallery.dragging()
    }

    /// Workspace presets leave the keyboard focus in place.
    pub(super) fn set_directory_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.directory_can_set() {
            return false;
        }
        if self.directory_open() != open {
            if open {
                self.open_tab(&Tab::Files, window, cx);
            } else {
                self.close_tools(window, cx);
            }
        }
        self.directory_open() == open
    }

    fn gallery_command(
        &mut self,
        mount: &Mount,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_enabled()
            || self.gallery.panel.is_none()
            || self.gallery.confirming()
            || !self.gallery.mount.same(mount)
        {
            return;
        }
        match command {
            Command::Add if self.library_scanning() || !self.library_available() => return,
            Command::Cancel if !self.library_scanning() => return,
            Command::Lists if self.gallery.lists.view.is_some() => return,
            Command::Collection if self.gallery.collection.is_some() => return,
            Command::Files if self.gallery.files() => return,
            Command::Filmstrip | Command::Filter(_) | Command::Compact(_)
                if !self.gallery.files() =>
            {
                return;
            }
            _ => {}
        }
        if matches!(command, Command::Lists | Command::Collection | Command::Add)
            || matches!(command, Command::Filter(next) if next != self.gallery.rows.filter || self.gallery.marks.active())
        {
            self.stop_slideshow(window, cx);
        }
        let gallery = &mut self.gallery;
        gallery.cancel_drag(cx);
        if matches!(
            command,
            Command::Lists | Command::Files | Command::Collection | Command::Add | Command::Cancel
        ) {
            // A retained row or button must not act on the view it left.
            gallery.lists.view = None;
            gallery.collection = None;
            gallery.mount = Mount::default();
            gallery.focus_list(window, cx);
        }
        let top = gallery.top();
        match command {
            Command::Files => {}
            Command::Lists => return self.open_playlists(window, cx),
            Command::Collection => return self.open_collection(window, cx),
            Command::Filmstrip => return self.toggle_filmstrip(window, cx),
            Command::Add | Command::Cancel => {
                // A retained Cancel action must never start a new scan or
                // cancel a later scan which happens to have the same caption.
                if let Some(panel) = &mut gallery.panel {
                    panel.head[Head::Cancel as usize] =
                        cx.focus_handle().tab_index(HEAD_TAB).tab_stop(true);
                }
                self.choose_library_directory(window, cx);
            }
            Command::Compact(compact) => {
                if compact != gallery.rows.compact {
                    gallery.previews.suspend(window);
                    let y = gallery.rows.toggle_density(top);
                    gallery.restore(y);
                }
            }
            Command::Filter(filter) => {
                if filter != gallery.rows.filter || gallery.marks.active() {
                    gallery.marks = marks::State::default();
                    gallery.slides.reset_span();
                    gallery.refresh_slideshow_buttons(window, cx);
                }
                gallery.previews.suspend(window);
                let y = gallery.rows.filter_to(filter, top);
                gallery.restore(y);
            }
        }
        cx.notify();
    }

    pub(super) fn gallery_slot_title(&self, slot: usize) -> Option<String> {
        if let Some(album) = &self.gallery.album {
            album.title(slot).map(str::to_owned)
        } else {
            let path = self.inputs.gallery_batch().items().get(slot)?.path()?;
            Some(crate::startup::file_title(path))
        }
    }

    pub(super) fn resolve_gallery_selection(
        &self,
        row: Row,
    ) -> Option<Option<iris_app::playlist::SourceRow>> {
        match (self.gallery.source, self.inputs.gallery_source()) {
            (None, None) => Some(None),
            (Some(stamp), Some(browser)) => stamp.selected(browser, row).map(Some),
            _ => None,
        }
    }

    pub(super) fn open_resolved_gallery_slot(
        &mut self,
        slot: usize,
        selection: Option<iris_app::playlist::SourceRow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.gallery.album.is_some() {
            self.open_album_photo(slot, window, cx);
        } else if let Some(selected) = selection {
            self.open_source_row(slot, selected, window, cx);
        } else {
            self.open_gallery_row(slot, window, cx);
        }
    }

    pub(in crate::ui) fn gallery_row_info(&self, index: usize) -> Option<(usize, bool)> {
        let row = self.gallery.rows.at(index)?;
        Some((row.slot, row.photo))
    }

    pub(in crate::ui) fn activate_gallery_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.gallery.rows.at(index) else {
            return;
        };
        let mount = self.gallery.mount.clone();
        self.gallery.rows.cursor = Some(index);
        self.gallery_pick(&mount, index, row, Pick::Enter, window, cx);
    }

    fn gallery_pick(
        &mut self,
        mount: &Mount,
        index: usize,
        row: Row,
        pick: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_enabled()
            || self.gallery_stale()
            || !self.gallery.mount.same(mount)
            || !self.gallery.files()
            || !pick.accepts(mount, &self.gallery.rows, index, row)
        {
            return;
        }
        let Some(selection) = self.resolve_gallery_selection(row) else {
            return;
        };
        if self.gallery.panel.is_none()
            && (self.gallery.strip.is_none() || !self.strip_shown(window).contains(&index))
        {
            return;
        }
        let previous = self.gallery.rows.selected();
        self.gallery.rows.select(index);
        self.gallery.browsed(previous, window, cx);
        // AccessKit maps SelectionItem.Select to Click. It selects the row
        // and focuses its list. Only pointer activation or Enter opens it.
        if !pick.opens() || self.pick_slide(row, window, cx) {
            return;
        }
        self.open_resolved_gallery_slot(row.slot, selection, window, cx);
    }

    fn gallery_move(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.gallery_stale() {
            return;
        }
        let page = self.strip_shown(window).len();
        let gallery = &mut self.gallery;
        let viewport = if gallery.strip.is_some() {
            page as f32 * gallery.rows.height()
        } else if gallery.panel.is_some() {
            gallery
                .scroll
                .0
                .borrow()
                .base_handle
                .bounds()
                .size
                .height
                .into()
        } else {
            return;
        };
        let previous = gallery.rows.selected();
        if gallery.rows.navigate(key, viewport).is_some() {
            gallery.browsed(previous, window, cx);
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
        if self.gallery_enabled()
            && !self.gallery.files()
            && self
                .gallery
                .panel
                .as_ref()
                .is_some_and(|panel| panel.head.iter().any(|head| head.is_focused(window)))
        {
            // The header stays above a playlist and the library. Its buttons
            // own their activation, and Escape closes the whole column.
            match event.keystroke.key.as_str() {
                "enter" | "space" | "left" | "right" | "up" | "down" => return true,
                "escape" => {
                    if !event.is_held {
                        self.close_tools(window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                    return true;
                }
                _ => {}
            }
        }
        if self.gallery_enabled() && self.gallery.collection.is_some() {
            return self.collection_key(event, window, cx);
        }
        if self.gallery_enabled() && self.gallery.lists.view.is_some() {
            return self.playlist_key(event, window, cx);
        }
        let mods = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        if !self.gallery_enabled() || mods.control || mods.platform || mods.alt || key == "tab" {
            return false;
        }
        let strip = self.gallery.strip.as_ref();
        if key == "escape" && self.gallery.dragging() {
            self.gallery.cancel_drag(cx);
        } else if key == "f6" && (strip.is_some() || self.gallery.panel.is_some()) {
            if !event.is_held {
                if self.gallery.focused(window) {
                    let prev = strip.and_then(|s| s.previous.as_ref()).or_else(|| {
                        self.gallery
                            .panel
                            .as_ref()
                            .and_then(|p| p.previous.as_ref())
                    });
                    self.restore_gallery_focus(prev, window, cx);
                } else if let Some(strip) = strip {
                    window.focus(&strip.focus, cx);
                    cx.notify();
                } else if let Some(panel) = &self.gallery.panel {
                    window.focus(&panel.list, cx);
                    cx.notify();
                }
            }
        } else if !self.gallery.focused(window) {
            return false;
        } else if key == "escape" {
            if !event.is_held {
                if strip.is_some() {
                    self.set_filmstrip(false, window, cx);
                } else {
                    self.close_tools(window, cx);
                }
            }
        } else if self
            .gallery
            .panel
            .as_ref()
            .is_some_and(|panel| panel.list.is_focused(window))
            || strip.is_some_and(|strip| strip.focus.is_focused(window))
            || (key == "r" && self.gallery.retry_focused(window))
        {
            match key {
                "enter" => {
                    if !event.is_held
                        && let Some(index) = self.gallery.rows.cursor
                        && let Some(row) = self.gallery.rows.selected()
                    {
                        self.gallery_pick(
                            &self.gallery.mount.clone(),
                            index,
                            row,
                            Pick::Enter,
                            window,
                            cx,
                        );
                    }
                }
                "r" => {
                    if !self.gallery_retry_key(event, window, cx) {
                        return false;
                    }
                }
                "up" | "down" | "home" | "end" | "pageup" | "pagedown" => {
                    self.gallery_move(key, window, cx);
                }
                "left" if strip.is_some() => self.gallery_move("up", window, cx),
                "right" if strip.is_some() => self.gallery_move("down", window, cx),
                // A list has no transport shortcuts.
                "space" | "left" | "right" => {}
                _ => return false,
            }
        } else {
            return matches!(key, "enter" | "space" | "left" | "right" | "up" | "down");
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn search_navigation_leaves_composition_and_text_keys_to_the_editor() {
        for (key, next) in [
            ("tab", Some(SearchNavigation::Next)),
            ("shift-tab", Some(SearchNavigation::Previous)),
            ("f6", Some(SearchNavigation::Leave)),
            ("shift-f6", Some(SearchNavigation::Leave)),
            ("down", Some(SearchNavigation::List)),
            ("enter", Some(SearchNavigation::List)),
            ("escape", Some(SearchNavigation::Clear)),
            ("shift-down", None),
            ("ctrl-enter", None),
            ("space", None),
            ("a", None),
        ] {
            let mut event = KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert_eq!(search_navigation(&event, false, true), next, "{key}");
            assert_eq!(search_navigation(&event, true, true), None, "{key}");
            if key == "escape" {
                assert_eq!(
                    search_navigation(&event, false, false),
                    Some(SearchNavigation::List)
                );
                event.is_held = true;
                assert_eq!(search_navigation(&event, false, false), None);
            }
            event.prefer_character_input = true;
            assert_eq!(search_navigation(&event, false, true), None, "{key}");
        }
    }
}
