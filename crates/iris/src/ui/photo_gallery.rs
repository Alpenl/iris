//! A local contact sheet. Only Enter or a double click changes the player.
//! GPUI retains the row offset across the trip to a full-size photo.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Point, ScrollStrategy, StatefulInteractiveElement, Styled,
    StyledImage, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window, div, img,
    prelude::FluentBuilder, px, uniform_list,
};
use iris_app::catalog::GalleryAlbum;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;

use super::kit::list_row::interactive_scrollbar;
use super::kit::{
    IconSize, bordered_button, ellipsis_text, hstack, icon, stable_element_id, text_label, tip,
};
use super::state::ScrollbarTarget;
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

const CELL_WIDTH: f32 = 156.;
const ROW_HEIGHT: f32 = 144.;

// A card can move or share its URI with another row. A press belongs to both
// the displayed photo and the position where the user pressed it.
fn gallery_photo_id(uri: &MediaUri, index: usize) -> gpui::ElementId {
    stable_element_id("gallery-photo", (uri, index))
}

#[derive(Default, PartialEq)]
enum Mode {
    #[default]
    Closed,
    Grid,
    Viewing,
}

#[derive(Default)]
pub(super) struct Gallery {
    mode: Mode,
    uris: Arc<Vec<MediaUri>>,
    album: Option<GalleryAlbum>,
    empty_anchor: Option<MediaUri>,
    cursor: usize,
    columns: usize,
    visible: Range<usize>,
    loaded_at: Option<u64>,
    filters: bool,
    revision: u64,
    pub(super) scroll: UniformListScrollHandle,
}

fn moved(key: &str, cursor: usize, count: usize, columns: usize, page: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let columns = columns.max(1);
    let page = columns.saturating_mul(page.max(1));
    Some(match key {
        "left" => cursor.saturating_sub(1),
        "right" => (cursor + 1).min(last),
        "up" => cursor.checked_sub(columns).unwrap_or(cursor),
        "down" if cursor / columns == last / columns => cursor,
        "down" => (cursor + columns).min(last),
        "home" => 0,
        "end" => last,
        "pageup" => cursor.saturating_sub(page),
        "pagedown" => cursor.saturating_add(page).min(last),
        _ => return None,
    })
}

impl Gallery {
    pub(super) fn is_mounted_or_viewing(&self) -> bool {
        self.mode != Mode::Closed
    }

    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.visible = 0..0;
        self.loaded_at = None;
    }

    fn current(&self, revision: u64) -> bool {
        self.mode == Mode::Grid && self.revision == revision
    }

    fn visible_cells(&self) -> Range<usize> {
        let cell = |row: usize| row.saturating_mul(self.columns).min(self.uris.len());
        cell(self.visible.start)..cell(self.visible.end)
    }

    fn reuse_grid(&mut self, album: Option<&GalleryAlbum>, uris: &Arc<Vec<MediaUri>>) -> bool {
        if self.mode != Mode::Grid || self.album.as_ref() != album {
            return false;
        }
        if !Arc::ptr_eq(&self.uris, uris) {
            if self.uris.as_ref() != uris.as_ref() {
                return false;
            }
            // Adopt an equal rebuild so the next comparison can use pointer identity.
            self.uris = Arc::clone(uris);
        }
        true
    }

    fn replace(
        &mut self,
        uris: Arc<Vec<MediaUri>>,
        album: Option<GalleryAlbum>,
        playing: Option<MediaUri>,
    ) {
        let same_album = self.album == album;
        let selected = self.uris.get(self.cursor).or(self.empty_anchor.as_ref());
        let anchor = match (&self.mode, same_album) {
            (_, false) => playing.as_ref(),
            (Mode::Grid, true) => selected.or(playing.as_ref()),
            _ => playing.as_ref().or(selected),
        };
        let cursor = if same_album { self.cursor } else { 0 };
        self.cursor = match anchor {
            Some(a) if uris.get(cursor) != Some(a) => uris.iter().position(|uri| uri == a),
            _ => None,
        }
        .unwrap_or_else(|| cursor.min(uris.len().saturating_sub(1)));
        self.empty_anchor = if uris.is_empty() {
            anchor.cloned()
        } else {
            None
        };
        if !same_album || uris.is_empty() {
            self.scroll = UniformListScrollHandle::new();
        }
        self.mode = Mode::Grid;
        self.album = album;
        self.uris = uris;
        self.invalidate();
        self.reveal(ScrollStrategy::Center);
    }

    fn reveal(&self, strategy: ScrollStrategy) {
        if !self.uris.is_empty() && self.columns > 0 {
            self.scroll
                .scroll_to_item(self.cursor / self.columns, strategy);
        }
    }

    pub(super) fn enter_viewing(&mut self) {
        if self.mode == Mode::Grid {
            self.mode = Mode::Viewing;
            self.invalidate();
        }
    }

    /// Reconciles gallery mode when new media commits. Resets `Mode::Viewing`
    /// whenever the user opens a different folder/archive, toggles queue mode, opens a
    /// non-local/non-photo item, or opens media while the grid was open.
    pub(super) fn sync_for_media_open(
        &mut self,
        current: Option<&MediaUri>,
        album: Option<&GalleryAlbum>,
    ) {
        if self.mode == Mode::Closed {
            return;
        }
        let stays = self.mode == Mode::Viewing
            && self.album.as_ref() == album
            && current.is_some_and(|uri| match album {
                Some(GalleryAlbum::Queue | GalleryAlbum::Favorites) => self.uris.contains(uri),
                Some(_) => self
                    .uris
                    .get(self.cursor)
                    .is_some_and(|a| a.same_photo_album(uri)),
                None => false,
            });
        if !stays {
            self.reset();
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            revision: self.revision.wrapping_add(1),
            ..Self::default()
        };
    }
}

impl WindowShell {
    pub(super) fn gallery_open(&self) -> bool {
        self.catalog_ui.gallery.mode == Mode::Grid && self.can_open_gallery()
    }

    pub(super) fn can_open_gallery(&self) -> bool {
        (self.playback_view().kind() == Some(Kind::Photo) || self.photo_open_failed())
            && (self.catalog().visible_plugin_source().is_none() || self.app.photo_queue_active())
    }

    fn cancel_gallery_drag(&mut self) {
        let drag = &mut self.chrome.scrub.scrollbar_drag;
        if drag.is_some_and(|d| d.target == ScrollbarTarget::Gallery) {
            *drag = None;
        }
    }

    fn show_gallery(&mut self) -> bool {
        let album = GalleryAlbum::current(self.catalog(), self.app.photo_queue_active());
        let uris = self.app.filtered_photos();
        if self.catalog_ui.gallery.reuse_grid(album.as_ref(), &uris) {
            return false;
        }
        let playing = self.playback().photo_selection_uri();
        self.cancel_gallery_drag();
        self.catalog_ui.gallery.replace(uris, album, playing);
        self.catalog_ui.thumbs.enqueue_window(Vec::new());
        true
    }

    pub(super) fn toggle_gallery(&mut self, cx: &mut Context<Self>) {
        let available = self.can_open_gallery();
        if self.catalog_ui.gallery.mode == Mode::Grid || !available {
            self.cancel_gallery_drag();
            self.catalog_ui.gallery.reset();
            if !available {
                return;
            }
            self.ensure_filmstrip_thumbnails(cx);
            self.sync_native_photo(cx);
        } else {
            self.end_photo_peek(None, cx);
            if self.photos.comparing_or_pending() {
                self.toggle_photo_compare(cx);
            }
            self.stop_slideshow();
            self.photos.pause_animation_timer();
            self.overlays.close_stats_overlays();
            self.overlays.close_menus();
            self.show_gallery();
        }
        self.catalog_ui.sidebar_kb_active = false;
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn dismiss_gallery_layer(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.catalog_ui.gallery.is_mounted_or_viewing() {
            return false;
        }
        let available = self.can_open_gallery();
        if available
            && self.catalog_ui.gallery.mode == Mode::Grid
            && self.catalog_ui.gallery.filters
        {
            self.catalog_ui.gallery.filters = false;
            self.notify_ui(cx);
        } else {
            self.toggle_gallery(cx);
        }
        available
    }

    /// Called on catalog or selection changes, never from a row renderer.
    pub(super) fn refresh_gallery(&mut self, cx: &mut Context<Self>) {
        if !self.can_open_gallery() {
            let was_active = self.catalog_ui.gallery.is_mounted_or_viewing();
            self.cancel_gallery_drag();
            self.catalog_ui.gallery.reset();
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
            if was_active {
                self.sync_native_photo(cx);
            }
        } else if self.catalog_ui.gallery.mode != Mode::Grid {
            return;
        } else if !self.show_gallery() {
            let grid = &mut self.catalog_ui.gallery;
            let thumbs = &self.catalog_ui.thumbs;
            let revision = thumbs.image_revision();
            if grid.loaded_at == Some(revision) {
                return;
            }
            if !grid.visible.is_empty()
                && grid.uris[grid.visible_cells()]
                    .iter()
                    .all(|u| thumbs.get(u).is_some())
            {
                grid.loaded_at = Some(revision);
                return;
            }
            // A cache clear leaves card identities and pending clicks intact.
            grid.visible = 0..0;
        }
        self.notify_ui(cx);
    }

    fn view_gallery_photo(&mut self, cx: &mut Context<Self>) {
        let grid = &mut self.catalog_ui.gallery;
        let Some(uri) = grid.uris.get(grid.cursor).cloned() else {
            return;
        };
        grid.enter_viewing();
        self.cancel_gallery_drag();
        self.catalog_ui.thumbs.enqueue_window(Vec::new());
        if self.photo_open_failed() || self.playback().photo_selection_uri().as_ref() != Some(&uri)
        {
            self.open_media_uri(&uri, None, cx);
        } else {
            self.ensure_filmstrip_thumbnails(cx);
            self.sync_native_photo(cx);
        }
        self.notify_ui(cx);
    }

    pub(super) fn gallery_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.gallery_open() {
            return false;
        }
        if key == "enter" {
            self.view_gallery_photo(cx);
            return true;
        }
        let grid = &mut self.catalog_ui.gallery;
        let page = grid.visible.len().saturating_sub(1);
        if let Some(next) = moved(key, grid.cursor, grid.uris.len(), grid.columns, page) {
            grid.cursor = next;
            grid.reveal(ScrollStrategy::Nearest);
            self.notify_ui(cx);
            return true;
        }
        false
    }
}

// UniformList also measures row zero when it is far off screen. Its decoration
// receives only the final range, after wheel, scrollbar and keyboard scrolling.
struct ThumbnailWindow {
    model: WeakEntity<WindowShell>,
    revision: u64,
    columns: usize,
}

impl UniformListDecoration for ThumbnailWindow {
    fn compute(
        &self,
        rows: Range<usize>,
        _: Bounds<Pixels>,
        _: Point<Pixels>,
        _: Pixels,
        _: usize,
        _: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let _ = self.model.update(cx, |this, cx| {
            let grid = &mut this.catalog_ui.gallery;
            if !grid.current(self.revision)
                || (grid.visible == rows && grid.columns == self.columns)
            {
                return;
            }
            let columns_changed = grid.columns != self.columns;
            grid.visible = rows;
            grid.loaded_at = None;
            grid.columns = self.columns;
            this.catalog_ui
                .thumbs
                .enqueue_window(grid.uris[grid.visible_cells()].to_vec());
            this.pump_thumbnail_queue(cx);
            if columns_changed {
                this.notify_ui(cx);
            }
        });
        div().into_any_element()
    }
}

fn gallery_row(
    model: &Entity<WindowShell>,
    row: usize,
    columns: usize,
    t: ThemeTokens,
    cx: &App,
) -> gpui::Div {
    let m = model.read(cx);
    let grid = &m.catalog_ui.gallery;
    let marks = m
        .app
        .can_access_photo_annotations()
        .then(|| m.catalog().store());
    hstack(8.)
        .w_full()
        .h(px(ROW_HEIGHT))
        .pb(px(8.))
        .children((0..columns).map(|column| {
            let index = row * columns + column;
            let slot = div().flex_1().min_w_0().h_full();
            let Some(uri) = grid.uris.get(index) else {
                return slot;
            };
            let selected = grid.cursor == index;
            let name = uri.display_name();
            let thumb = m.catalog_ui.thumbs.get(uri);
            let mark = marks
                .and_then(|store| store.annotations(uri))
                .filter(|a| a.rejected || a.rating != 0 || a.color.is_some());
            let revision = grid.revision;
            slot.child(
                div()
                    .id(gallery_photo_id(uri, index))
                    .size_full()
                    .rounded(t.radius_md)
                    .bg(t.card_bg)
                    .overflow_hidden()
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .border(px(2.))
                    .border_color(if selected { t.accent } else { t.line })
                    .hover(|s| s.border_color(if selected { t.accent } else { t.text_dim }))
                    .tooltip(tip(name.clone(), None))
                    .on_click(model_listener(
                        model,
                        move |this, ev: &gpui::ClickEvent, window, cx| {
                            let gallery = &mut this.catalog_ui.gallery;
                            if !gallery.current(revision) {
                                return;
                            }
                            let same = gallery.cursor == index;
                            gallery.cursor = index;
                            this.catalog_ui.sidebar_kb_active = false;
                            this.focus.focus(window, cx);
                            if same && ev.click_count() >= 2 {
                                this.view_gallery_photo(cx);
                            } else {
                                this.notify_ui(cx);
                            }
                        },
                    ))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(thumb.is_none(), |d| {
                                d.child(icon(Icon::Photo, IconSize::Sm, t.text_faint, t))
                            })
                            .when_some(thumb, |d, image| {
                                d.child(img(image).size_full().object_fit(ObjectFit::Contain))
                            })
                            .children(mark.map(super::viewport_cards::filmstrip_mark)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .h(px(25.))
                            .px(px(6.))
                            .text_size(t.text_sm)
                            .text_color(if selected { t.accent } else { t.text })
                            .child(ellipsis_text(name)),
                    ),
            )
        }))
}

pub(super) fn render(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let grid = &m.catalog_ui.gallery;
    let loc = m.ui_locale();
    let width = f32::from(window.viewport_size().width);
    let sidebar = m.docked_sidebar_width(width);
    let columns = (((width - sidebar - 16.) / CELL_WIDTH).floor() as usize).max(1);
    let count = grid.uris.len();
    if grid.columns != columns && count != 0 {
        grid.scroll
            .scroll_to_item(grid.cursor / columns, ScrollStrategy::Center);
    }
    let list = uniform_list(
        "photo-gallery-list",
        count.div_ceil(columns),
        cx.processor(move |win: &mut IrisWindow, rows: Range<usize>, _, cx| {
            rows.map(|row| gallery_row(&win.model, row, columns, t, cx))
                .collect()
        }),
    )
    .track_scroll(&grid.scroll)
    .with_decoration(ThumbnailWindow {
        model: model.downgrade(),
        revision: grid.revision,
        columns,
    })
    .size_full();

    let weak = model.downgrade();
    let revision = grid.revision;
    let scrollbar = interactive_scrollbar(
        &grid.scroll,
        m.chrome
            .scrub
            .scrollbar_drag
            .is_some_and(|drag| drag.target == ScrollbarTarget::Gallery),
        0.,
        t,
        move |offset, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.catalog_ui.gallery.current(revision) {
                    this.begin_scrollbar_drag(ScrollbarTarget::Gallery, offset, cx);
                }
            });
        },
    );
    let can_filter = m.app.can_cull_photos();
    let filter_active = m.catalog().photo_filter().active();
    let position = if count == 0 { 0 } else { grid.cursor + 1 };
    let heading = format!("{}  {position} / {count}", loc.pick("图库", "Gallery"));
    let bar = hstack(8.)
        .w_full()
        .flex_wrap()
        .py(px(8.))
        .child(text_label(heading, t.text_md, t.text))
        .child(div().flex_1())
        .when(can_filter, |d| {
            d.child(
                super::plugin_runtime::annotations::photo_button(
                    m,
                    "gallery-filter",
                    0,
                    bordered_button(
                        "gallery-filter",
                        loc.pick("筛选", "Filter"),
                        grid.filters || filter_active,
                        t,
                    ),
                )
                .on_click(model_listener(model, |this, _, _, cx| {
                    let filters = &mut this.catalog_ui.gallery.filters;
                    *filters = !*filters;
                    this.notify_ui(cx);
                })),
            )
        })
        .when(
            m.photo_transfer.exporting() || (count > 0 && m.can_export_photos()),
            |d| {
                let exporting = m.photo_transfer.exporting();
                let cancelling = m.photo_transfer.export_cancelling();
                let label = if cancelling {
                    loc.pick("正在取消…", "Cancelling…")
                } else if exporting {
                    loc.pick("取消复制", "Cancel Copy")
                } else {
                    loc.pick("复制到…", "Copy to…")
                };
                d.child(bordered_button("gallery-export", label, false, t).on_click(
                    model_listener(model, move |this, _, _, cx| {
                        if this.photo_transfer.exporting() {
                            if this.photo_transfer.cancel_export() {
                                this.notify_ui(cx);
                            }
                        } else {
                            this.export_filtered_photos(cx);
                        }
                    }),
                ))
            },
        )
        .child(
            bordered_button("gallery-close", loc.pick("返回", "Back"), false, t).on_click(
                model_listener(model, |this, _, _, cx| this.toggle_gallery(cx)),
            ),
        );
    let scroll = grid.scroll.clone();
    div()
        .id("photo-gallery")
        .absolute()
        .inset_0()
        .occlude()
        .bg(t.window_bg)
        .cursor_default()
        .overflow_hidden()
        .flex()
        .flex_col()
        .px(px(12.))
        .when(
            m.shell_presentation().titlebar == super::chrome::TitlebarState::OverlayHover,
            |d| d.pt(t.titlebar_h),
        )
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, window, cx| {
                this.catalog_ui.sidebar_kb_active = false;
                this.focus.focus(window, cx);
                cx.stop_propagation();
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(move |ev, _, cx| {
            // A key may have queued a reveal for the next layout. A later
            // wheel gesture must win even if both arrive in the same frame.
            let mut state = scroll.0.borrow_mut();
            if state.base_handle.bounds().contains(&ev.position) {
                state.deferred_scroll_to_item = None;
            }
            cx.stop_propagation();
        })
        .child(bar)
        .when(grid.filters && can_filter, |d| {
            d.child(
                div()
                    .pb(px(8.))
                    .max_h(gpui::relative(0.5))
                    .id("gallery-filters")
                    .overflow_y_scroll()
                    .child(super::plugin_runtime::annotations::photo_filters(
                        model, t, cx,
                    )),
            )
        })
        .child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .relative()
                .when(count == 0, |d| {
                    d.flex()
                        .items_center()
                        .justify_center()
                        .text_color(t.text_dim)
                        .child(loc.pick("没有匹配的本地照片", "No matching local photos"))
                })
                .when(count > 0, |d| d.child(list).child(scrollbar)),
        )
}

#[cfg(any(debug_assertions, feature = "devtools"))]
impl WindowShell {
    pub(super) fn gallery_debug(&self) -> String {
        let grid = &self.catalog_ui.gallery;
        let cache = &self.catalog_ui.thumbs;
        let (inflight, needed, jobs) = cache.workload();
        let state = grid.scroll.0.borrow();
        let bounds = state.base_handle.bounds();
        let offset = f32::from(state.base_handle.offset().y);
        let Range { start, end } = grid.visible_cells();
        let loaded = grid.uris[start..end]
            .iter()
            .filter(|u| cache.get(u).is_some())
            .count();
        format!(
            concat!(
                "{{\"open\":{},\"count\":{},\"cursor\":{},\"columns\":{},",
                "\"first\":{},\"end\":{},\"loaded\":{},\"inflight\":{},\"needed\":{},",
                "\"jobs\":{},\"offset\":{},\"row_height\":{},\"bounds\":[{},{},{},{}],",
                "\"filters\":{},\"filmstrip\":{}}}"
            ),
            self.gallery_open(),
            grid.uris.len(),
            grid.cursor,
            grid.columns,
            start,
            end,
            loaded,
            inflight,
            needed,
            jobs,
            offset,
            ROW_HEIGHT,
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            grid.filters,
            self.photo_filmstrip_visible()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::gallery_photo_id;
    use iris_core::media_uri::MediaUri;
    use std::path::PathBuf;

    #[test]
    fn gallery_photo_identity_follows_path_across_filter_rebuilds() {
        let a = MediaUri::Local(PathBuf::from("/photos/a.jpg"));
        let b = MediaUri::Local(PathBuf::from("/photos/b.jpg"));
        assert_eq!(gallery_photo_id(&a, 0), gallery_photo_id(&a, 0));
        assert_ne!(gallery_photo_id(&a, 0), gallery_photo_id(&b, 0));
        assert_ne!(gallery_photo_id(&a, 0), gallery_photo_id(&a, 1));
    }

    use super::{Gallery, GalleryAlbum, moved};

    #[test]
    fn gallery_reuses_equal_snapshots_only_for_the_same_source() {
        use std::sync::Arc;
        let mut grid = Gallery::default();
        let photos = Arc::new(vec![MediaUri::Local("a.jpg".into())]);
        let album = GalleryAlbum::Queue;
        grid.replace(Arc::clone(&photos), Some(album.clone()), None);
        assert!(grid.reuse_grid(Some(&album), &photos));
        assert!(!grid.reuse_grid(Some(&GalleryAlbum::Favorites), &photos));
        let rebuilt = Arc::new(photos.as_ref().clone());
        assert!(grid.reuse_grid(Some(&album), &rebuilt));
        assert!(Arc::ptr_eq(&grid.uris, &rebuilt));
        assert!(!grid.reuse_grid(Some(&album), &Arc::default()));
        grid.enter_viewing();
        assert!(!grid.reuse_grid(Some(&album), &rebuilt));
    }

    #[test]
    fn navigation_handles_partial_rows_pages_and_empty_results() {
        for (key, from, to) in [
            ("down", 4, 9),
            ("down", 9, 11),
            ("down", 10, 10),
            ("up", 10, 5),
            ("up", 2, 2),
            ("home", 9, 0),
            ("end", 0, 11),
            ("pageup", 11, 1),
            ("pagedown", 4, 11),
            ("left", 0, 0),
            ("right", 11, 11),
        ] {
            assert_eq!(moved(key, from, 12, 5, 2), Some(to));
            assert_eq!(moved(key, 0, 1, 0, 0), Some(0));
            assert_eq!(moved(key, 0, 0, 0, 0), None);
        }
        assert_eq!(moved("5", 1, 3, 1, 2), None);
    }

    #[test]
    fn filters_preserve_a_surviving_path_and_clamp_a_removed_one() {
        let mut grid = Gallery::default();
        let uris = |names: &[&str]| {
            names
                .iter()
                .map(|n| MediaUri::Local(PathBuf::from(n)))
                .collect::<Vec<_>>()
                .into()
        };
        grid.replace(
            uris(&["one/A", "two/A", "B"]),
            None,
            Some(MediaUri::Local(PathBuf::from("two/A"))),
        );
        assert_eq!(grid.cursor, 1);
        grid.replace(uris(&["B", "one/A", "two/A"]), None, None);
        assert_eq!(grid.cursor, 2);
        grid.replace(uris(&["one/A", "B"]), None, None);
        assert_eq!(grid.cursor, 1);
        grid.columns = 2;
        grid.reveal(gpui::ScrollStrategy::Center);
        grid.replace(Default::default(), None, None);
        assert_eq!(grid.cursor, 0);
        assert!(grid.scroll.0.borrow().deferred_scroll_to_item.is_none());
        grid.replace(uris(&["two/A", "one/A", "B"]), None, None);
        assert_eq!(grid.cursor, 2);
        grid.enter_viewing();
        grid.replace(uris(&["B", "two/A", "one/A"]), None, None);
        assert_eq!(grid.cursor, 0);
        let directory = Some(GalleryAlbum::LocalFolder("new".into()));
        let playing = MediaUri::Local("new/B".into());
        grid.replace(uris(&["new/A", "new/B", "new/C"]), directory, Some(playing));
        assert_eq!(grid.cursor, 1);
        let before = grid.revision;
        grid.reset();
        assert_ne!(grid.revision, before);
        assert!(grid.uris.is_empty());
    }

    #[test]
    fn viewing_mode_resets_across_folders_queue_switches_and_non_local_opens() {
        let u = |s: &str| MediaUri::Local(PathBuf::from(s));
        let mut grid = Gallery {
            filters: true,
            ..Default::default()
        };
        let first = vec![u("/album-a/1.jpg"), u("/album-a/2.jpg")];
        let folder = GalleryAlbum::LocalFolder("/album-a".into());
        grid.replace(first.into(), Some(folder.clone()), None);
        grid.enter_viewing();
        assert!(grid.mode == super::Mode::Viewing);
        assert!(grid.filters);

        // Navigating to another photo in the same folder preserves Viewing mode.
        grid.sync_for_media_open(Some(&u("/album-a/2.jpg")), Some(&folder));
        assert!(grid.mode == super::Mode::Viewing);
        assert!(grid.filters);

        // Opening a photo in a different folder resets Viewing mode and stale filters.
        grid.sync_for_media_open(Some(&u("/album-b/1.jpg")), Some(&folder));
        assert!(grid.mode == super::Mode::Closed);
        assert!(!grid.filters);

        // Switching to a non-local / remote photo or plugin source also resets Viewing mode.
        grid.replace(vec![u("/album-a/1.jpg")].into(), Some(folder.clone()), None);
        grid.enter_viewing();
        grid.sync_for_media_open(None, None);
        assert!(grid.mode == super::Mode::Closed);

        // Queue viewing stays active only for URIs inside the queue snapshot.
        let mixed = vec![u("/album-a/1.jpg"), u("/album-b/2.jpg")];
        grid.replace(mixed.into(), Some(GalleryAlbum::Queue), None);
        grid.enter_viewing();
        grid.sync_for_media_open(Some(&u("/album-b/2.jpg")), Some(&GalleryAlbum::Queue));
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&u("/album-c/3.jpg")), Some(&GalleryAlbum::Queue));
        assert!(grid.mode == super::Mode::Closed);

        // Moving between two different folders in Favorites stays in that list.
        let mixed = vec![u("/album-a/1.jpg"), u("/album-b/2.jpg")];
        grid.replace(mixed.into(), Some(GalleryAlbum::Favorites), None);
        grid.enter_viewing();
        grid.sync_for_media_open(Some(&u("/album-b/2.jpg")), Some(&GalleryAlbum::Favorites));
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&u("/album-a/1.jpg")), Some(&folder));
        assert!(grid.mode == super::Mode::Closed);

        // Archive viewing stays active only within the same archive file.
        let arch_a1 = MediaUri::archive(PathBuf::from("/vol/book.cbz"), "01.jpg");
        let arch_a2 = MediaUri::archive(PathBuf::from("/vol/book.cbz"), "02.jpg");
        let arch_b1 = MediaUri::archive(PathBuf::from("/vol/other.cbz"), "01.jpg");
        let archive = GalleryAlbum::Archive("/vol/book.cbz".into());
        grid.replace(
            vec![arch_a1.clone(), arch_a2.clone()].into(),
            Some(archive.clone()),
            None,
        );
        grid.enter_viewing();
        grid.sync_for_media_open(Some(&arch_a2), Some(&archive));
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&arch_b1), Some(&archive));
        assert!(grid.mode == super::Mode::Closed);
    }
}
