//! Window-local view of the input batch. Browsing never alters playback.
//! Only an explicit activation goes through the existing input opener.
use super::{
    Desktop,
    controls::command_button,
    kit,
    sides::{self, FILES, Form, Seat, Seats, Side, TOOLS, Width},
};
use gpui::{
    AccessibleAction, Context, CursorStyle, Div, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Orientation, Role, ScrollStrategy, Stateful,
    UniformListScrollHandle, WeakFocusHandle, Window, div, point, prelude::*, px, rgba,
    uniform_list,
};
use iris_app::{LocalBatch, Phase, playlist::SourceBrowser};
use state::{Filter, Mount, Pick, Row, Rows};

mod collection;
mod filmstrip;
pub(in crate::ui) use filmstrip::PhotoGridEntry;
mod lists;
mod local;
mod marks;
mod menu;
mod panel;
mod previews;
mod resize;
mod scrollbar;
mod slideshow;
mod state;

enum Show {
    Preview,
    Command,
    Preset,
}

enum Hide {
    Close,
    Switch,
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
    Right(bool),
    Hover,
}

/// Header buttons. The first three index [`CONTROLS`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Lists,
    Files,
    Cancel,
    Mode,
    More,
}

// The titlebar ends at 13, lyrics use 14–15 and settings and the pin use 24–25.
// GPUI traverses equal tab indices in paint order. Group each toolbar row
// and keep the selected item's retry immediately after either list.
const HEAD_TAB: isize = 16;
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

/// The header buttons that run a command. Mode and More open a menu.
const CONTROLS: [Command; 3] = [Command::Lists, Command::Files, Command::Cancel];

struct Panel {
    head: [FocusHandle; 5],
    mark_buttons: [FocusHandle; 3],
    slide_buttons: [FocusHandle; 4],
    list: FocusHandle,
    grip: FocusHandle,
    previous: Option<WeakFocusHandle>,
    preview: bool,
}

impl Panel {
    fn focused(&self, window: &Window) -> bool {
        self.list.is_focused(window)
            || self.grip.is_focused(window)
            || self.head.iter().any(|h| h.is_focused(window))
            || self.mark_buttons.iter().any(|h| h.is_focused(window))
            || self.slide_buttons.iter().any(|h| h.is_focused(window))
    }
}

pub(super) struct Gallery {
    /// The bars lie on the picture, so this panel does as well.
    pub(super) over_picture: bool,
    /// The controls lie on the picture, alone or together with the title bar.
    floating_dock: bool,
    /// What the area for notes and plugin panels asks for.
    tools: Option<Side>,
    /// Drawn until the window has the size that goes with its panels.
    held: Option<(Seats, gpui::Pixels)>,
    /// The panel opened last.
    newest: usize,
    /// Files stand on the right, and the other panels on the left instead.
    pub(super) right: bool,
    pub(super) trigger: FocusHandle,
    panel: Option<Panel>,
    strip: Option<filmstrip::Strip>,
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
    width: Width,
    hover: bool,
    search: Option<gpui::Entity<crate::ui::input::SingleLine>>,
    search_watch: Option<gpui::Subscription>,
    search_query: String,
    search_clear: FocusHandle,
}

impl Gallery {
    pub(super) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            over_picture: false,
            floating_dock: false,
            tools: None,
            held: None,
            newest: FILES,
            right: false,
            trigger: cx.focus_handle().tab_index(13).tab_stop(true),
            panel: None,
            strip: None,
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
            width: Width::files(),
            hover: false,
            search: None,
            search_watch: None,
            search_query: String::new(),
            search_clear: cx.focus_handle(),
        }
    }

    pub(super) fn apply_preferences(&mut self, prefs: &iris_data::config::Preferences) {
        self.right = prefs.sidebar_side == "right";
        self.hover = prefs.sidebar_edge_reveal;
    }

    pub(super) fn update_search_language(&self, english: bool, cx: &mut Context<Desktop>) {
        if let Some(field) = &self.search {
            field.update(cx, |input, cx| {
                input.draft.set_search_english(english);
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
        self.width.cancel();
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

    /// A review of a change to stored data owns the whole sidebar.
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
        if let Some(panel) = &mut self.panel {
            panel.preview = false;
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
                if !input.draft.text.is_empty() || input.draft.mark.is_some() {
                    input.draft.text.clear();
                    input.draft.mark = None;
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

    /// Returns `None` while IME composition is active (so Escape lets IME cancel),
    /// `Some(true)` when the raw draft text is non-empty (including whitespace),
    /// or `Some(false)` when the search box is empty.
    pub(super) fn search_escape_has_draft(&self, cx: &gpui::App) -> Option<bool> {
        let draft = &self.search.as_ref()?.read(cx).draft;
        if draft.mark.is_some() {
            None
        } else {
            Some(!draft.text.is_empty())
        }
    }

    fn dragging(&self) -> bool {
        self.width.resizing() || self.scroll_drag.is_some()
    }

    pub(super) fn cancel_drag(&mut self, cx: &mut Context<Desktop>) {
        if let Some(drag) = self.scroll_drag.take() {
            self.seek(drag.original);
            cx.notify();
        } else if self.width.cancel() {
            cx.notify();
        }
    }

    pub(super) fn seats(&self, window: &Window) -> Seats {
        self.held(window).unwrap_or_else(|| {
            let width = window.viewport_size().width.into();
            self.seats_at(width, self.unframed(window))
        })
    }

    fn held(&self, window: &Window) -> Option<Seats> {
        self.held
            .filter(|(_, width)| *width == window.viewport_size().width)
            .map(|(seats, _)| seats)
    }

    fn seats_at(&self, width: f32, over: bool) -> Seats {
        let files = self
            .panel
            .as_ref()
            .map(|panel| self.width.side(over || panel.preview));
        let tools = self.tools.map(|side| Side { over, ..side });
        sides::seats(width, [files, tools], self.newest)
    }

    fn seat(&self, window: &Window) -> Option<Seat> {
        self.seats(window)[FILES]
    }

    /// The whole window is the picture, and panels only lie on it.
    pub(super) fn unframed(&self, window: &Window) -> bool {
        window.is_fullscreen() || self.over_picture
    }

    pub(super) fn on_right(&self, panel: usize) -> bool {
        (panel == TOOLS) != self.right
    }

    /// The name of a side, shared by its switch and its panel.
    pub(super) fn side_name(&self, panel: usize, a: kit::Appearance) -> &'static str {
        if self.on_right(panel) {
            a.label("右侧面板", "Right panel")
        } else {
            a.label("左侧面板", "Left panel")
        }
    }

    /// Tab passes the left switch before settings and the right one after them.
    pub(super) fn switch_order(&self, panel: usize) -> isize {
        if self.on_right(panel) { 24 } else { 13 }
    }

    /// Whether files are drawn at a side of the window, up to its top.
    pub(super) fn beside(&self, window: &Window) -> bool {
        self.seat(window).is_some()
    }

    fn reach(&self, panel: usize, seat: Seat, window: &Window) -> f32 {
        if panel == TOOLS && self.unframed(window) {
            seat.width + 2. * sides::CARD_EDGE
        } else {
            seat.width
        }
    }

    /// Width that panels on the picture take from floating controls, as long
    /// as enough is left for those.
    pub(super) fn dock_sides(&self, window: &Window) -> [f32; 2] {
        let mut sides = [0.; 2];
        if !self.floating_dock {
            return sides;
        }
        let mut free = self.room(window);
        for (panel, seat) in self.seats(window).into_iter().enumerate() {
            if let Some(seat) = seat.filter(|seat| seat.form == Form::Over) {
                let reach = self.reach(panel, seat, window);
                if free - reach >= sides::PICTURE_MIN {
                    free -= reach;
                    sides[usize::from(self.on_right(panel))] = reach;
                }
            }
        }
        sides
    }

    /// Room at the right that a title bar on the picture leaves to notes. On
    /// the left the bar lies above them, like the window lights it belongs to.
    pub(super) fn header_side(&self, window: &Window) -> f32 {
        if self.on_right(TOOLS) {
            self.dock_sides(window)[1]
        } else {
            0.
        }
    }

    /// A panel stands below the title bar, which must not come and go above it.
    pub(super) fn under_header(&self, window: &Window) -> bool {
        self.beside(window)
            || (self.seats(window)[TOOLS].is_some() && self.header_side(window) == 0.)
    }

    /// This panel lies on the picture where the controls float.
    pub(super) fn over_dock(&self, panel: usize, window: &Window) -> bool {
        self.seats(window)[panel].is_some_and(|seat| seat.form == Form::Over)
            && self.dock_sides(window)[usize::from(self.on_right(panel))] == 0.
    }

    /// A panel or the filmstrip reaches the lower edge where the controls float.
    pub(super) fn above_dock(&self, window: &Window) -> bool {
        self.strip.is_some() || self.over_dock(FILES, window) || self.over_dock(TOOLS, window)
    }

    /// Room beside the picture that panels have to themselves.
    /// Shared by rendering and the photo viewport's pointer conversion.
    pub(super) fn insets(&self, window: &Window) -> [f32; 2] {
        let mut sides = [0.; 2];
        for (panel, seat) in self.seats(window).into_iter().enumerate() {
            if let Some(seat) = seat.filter(|seat| seat.form == Form::Docked) {
                sides[usize::from(self.on_right(panel))] = seat.width;
            }
        }
        sides
    }

    /// Width of the picture between them.
    pub(super) fn room(&self, window: &Window) -> f32 {
        let [left, right] = self.insets(window);
        f32::from(window.viewport_size().width) - left - right
    }

    /// Room this panel takes beside the picture now.
    pub(super) fn docked(&self, panel: usize, window: &Window) -> f32 {
        self.seats(window)[panel]
            .filter(|seat| seat.form == Form::Docked)
            .map_or(0., |seat| seat.width)
    }

    /// Widths of the panels that stay open, whether or not they are drawn.
    pub(super) fn wanted(&self) -> [Option<f32>; 2] {
        let files = self.panel.as_ref().filter(|panel| !panel.preview);
        [
            files.map(|_| self.width.side(false).wanted),
            self.tools.map(|side| side.wanted),
        ]
    }

    /// Width of the window in which this panel stands beside the picture, and
    /// the picture is as wide as it was with those `seats`. The screen may have
    /// less than that, but the panel does stand beside the picture there.
    pub(super) fn window_for(
        &self,
        panel: usize,
        was: &Seats,
        width: f32,
        most: f32,
    ) -> Option<f32> {
        let docked: f32 = was
            .iter()
            .flatten()
            .filter(|seat| seat.form == Form::Docked)
            .map(|seat| seat.width)
            .sum();
        let wanted: f32 = self.wanted().into_iter().flatten().sum();
        let room = (width - docked).max(sides::PICTURE_MIN) + wanted;
        let docks = self.seats_at(room.min(most), false)[panel]
            .is_some_and(|seat| seat.form == Form::Docked);
        (docks && room > width + 1.).then_some(room)
    }

    /// Keep drawing these seats until the window has another width.
    pub(super) fn hold(&mut self, seats: Seats, window: &Window) {
        self.held = Some((seats, window.viewport_size().width));
    }

    pub(super) fn release(&mut self) -> bool {
        self.held.take().is_some()
    }

    /// This panel is open and only waits for a wider window.
    pub(super) fn waits(&self, panel: usize, window: &Window) -> bool {
        self.held(window).is_none()
            && self.wanted()[panel].is_some()
            && self.seats(window)[panel].is_none()
    }

    pub(super) fn bring_forward(&mut self, panel: usize) {
        self.newest = panel;
    }
}

impl Desktop {
    /// What the panels at both sides depend on, taken once for a frame.
    pub(super) fn sync_sides(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let over_picture = self.chrome_over_picture(window);
        self.gallery.over_picture = over_picture;
        self.gallery.floating_dock = self.dock_floats(window);
        self.sync_tools(cx);
        self.gallery.tools = self.tools.side();
        // A panel that waits for room cannot keep the keyboard.
        if (self.gallery.waits(FILES, window) && self.gallery.any_focused(window, cx))
            || (self.gallery.waits(TOOLS, window) && self.tools_focused(window, cx))
        {
            window.focus(&self.focus, cx);
        }
    }

    /// A press on the picture puts panels away that lie on it.
    fn leave_sides(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let seats = self.gallery.seats(window);
        let over = |panel: usize| seats[panel].is_some_and(|seat| seat.form == Form::Over);
        if over(FILES) {
            self.hide_gallery(Hide::Close, window, cx);
        }
        if over(TOOLS) {
            self.close_tools(window, cx);
        }
    }

    /// The notes could not be put away after all.
    pub(in crate::ui) fn show_kept_sides(&mut self, cx: &mut Context<Self>) {
        if self.gallery.release() {
            cx.notify();
        }
    }

    pub(in crate::ui) fn hide_waiting_gallery(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.gallery.waits(FILES, window) {
            self.hide_gallery(Hide::Close, window, cx);
        }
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
        self.hide_filmstrip(Hide::Switch, window, cx);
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
        if let Some(panel) = &mut gallery.panel {
            panel.preview = false;
            window.focus(&panel.list, cx);
        } else {
            self.show_gallery(Show::Command, window, cx);
        }
        cx.notify();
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

    fn show_gallery(&mut self, show: Show, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() || self.gallery.panel.is_some() || self.gallery.strip.is_some() {
            return;
        }
        let was = self.gallery.seats(window);
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        let panel = Panel {
            mark_buttons: std::array::from_fn(|_| tab(17)),
            head: std::array::from_fn(|_| tab(HEAD_TAB)),
            slide_buttons: slideshow::setup_buttons(cx),
            list: tab(LIST_TAB),
            grip: tab(LIBRARY_TAB + 2),
            previous: window.focused(cx).map(|handle| handle.downgrade()),
            preview: matches!(show, Show::Preview),
        };
        if matches!(show, Show::Command) {
            window.focus(&panel.list, cx);
        }
        if self.gallery.search.is_none() {
            let english = self.appearance.english();
            let field = cx.new(|cx| {
                crate::ui::input::SingleLine::new(crate::ui::input::Purpose::Search { english }, cx)
            });
            let watch = cx.observe_in(&field, window, Self::apply_gallery_search);
            self.gallery.search = Some(field);
            self.gallery.search_watch = Some(watch);
        }
        self.gallery.mount = Mount::default();
        self.gallery.panel = Some(panel);
        self.gallery.bring_forward(FILES);
        if matches!(show, Show::Command) {
            self.fit_sides(FILES, was, window, cx);
        }
        cx.notify();
    }

    fn apply_gallery_search(
        &mut self,
        field: gpui::Entity<crate::ui::input::SingleLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_gallery_by_text(&field, window, cx);
    }

    fn filter_gallery_by_text(
        &mut self,
        field: &gpui::Entity<crate::ui::input::SingleLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = state::lowercase_query(&field.read(cx).draft.text);
        if query == self.gallery.search_query {
            return;
        }
        self.stop_slideshow(window, cx);
        self.gallery.search_query = query.clone();
        if !query.is_empty()
            && let Some(panel) = &mut self.gallery.panel
        {
            panel.preview = false;
        }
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
        self.gallery.reset_search_input(window, cx);
        if let Some(field) = self.gallery.search.clone() {
            self.filter_gallery_by_text(&field, window, cx);
        }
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

    fn hide_gallery(&mut self, reason: Hide, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.gallery.any_focused(window, cx);
        let was = self.gallery.seats(window);
        // The other panel must not take the place of the one just closed.
        let alone = was[FILES].is_some() && self.gallery.waits(TOOLS, window);
        let Some(panel) = self.gallery.panel.take() else {
            return;
        };
        if alone && matches!(reason, Hide::Close) && !panel.preview {
            // Storing takes a moment. They must not show up in the meantime.
            self.gallery.hold(was, window);
            if !self.put_tools_away(cx) {
                self.settle_tools(window, cx);
            }
        }
        if self.gallery.unmount(reason, window) {
            self.inputs.stop();
        }
        self.gallery.menus.clear();
        self.gallery.cancel_drag(cx);
        if focused {
            self.restore_gallery_focus(panel.previous.as_ref(), window, cx);
        }
        self.fit_sides(FILES, was, window, cx);
        // Keep the bound scroll handle. No seek on reopen: a wheel gesture
        // may have moved the viewport away from the selected row.
        cx.notify();
    }

    pub(super) fn toggle_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.gallery_enabled() {
            return;
        }
        self.hide_filmstrip(Hide::Switch, window, cx);
        let was = self.gallery.seats(window);
        if self.gallery.waits(FILES, window) {
            self.gallery.bring_forward(FILES);
            self.gallery.focus_list(window, cx);
            cx.notify();
        } else if self.directory_open() {
            self.hide_gallery(Hide::Close, window, cx);
        } else if self.gallery.panel.is_some() {
            self.gallery.focus_list(window, cx);
            self.fit_sides(FILES, was, window, cx);
            cx.notify();
        } else {
            self.show_gallery(Show::Command, window, cx);
        }
    }

    pub(super) fn directory_open(&self) -> bool {
        self.gallery
            .panel
            .as_ref()
            .is_some_and(|panel| !panel.preview)
    }

    pub(super) fn directory_can_set(&self) -> bool {
        self.gallery_enabled()
            && self.gallery.strip.is_none()
            && !self.gallery.dragging()
            && (self.gallery.panel.is_none() || self.directory_open())
    }

    /// Workspace presets may change only a persistent dock. They should
    /// leave keyboard focus in place when opening a previously hidden panel.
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
                self.show_gallery(Show::Preset, window, cx);
            } else {
                self.hide_gallery(Hide::Close, window, cx);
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
        if let Some(panel) = &mut gallery.panel {
            panel.preview = false;
        }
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
            Command::Right(right) => {
                gallery.right = right;
                let value = if right { "right" } else { "left" };
                self.save_preference(iris_data::config::Change::SidebarSide(value.to_owned()), cx);
            }
            Command::Hover => {
                gallery.hover = !gallery.hover;
                let next = gallery.hover;
                self.save_preference(iris_data::config::Change::SidebarEdgeReveal(next), cx);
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
            && (self.gallery.strip.is_none()
                || !self
                    .gallery
                    .rows
                    .strip_range(self.gallery.room(window))
                    .contains(&index))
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
        let gallery = &mut self.gallery;
        let viewport = if gallery.strip.is_some() {
            let page = gallery.rows.strip_range(gallery.room(window)).len();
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
            // own their activation, and Escape closes the whole sidebar.
            match event.keystroke.key.as_str() {
                "enter" | "space" | "left" | "right" | "up" | "down" => return true,
                "escape" => {
                    if !event.is_held {
                        self.hide_gallery(Hide::Close, window, cx);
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
                if strip.is_some() {
                    self.hide_filmstrip(Hide::Close, window, cx);
                } else {
                    self.hide_gallery(Hide::Close, window, cx);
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
        } else if !self.gallery_resize_key(key, window, cx) {
            return matches!(key, "enter" | "space" | "left" | "right" | "up" | "down");
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }
}
