//! A local contact sheet. Only Enter or a double click changes the player.
//! GPUI retains the row offset across the trip to a full-size photo.

use std::ops::Range;
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Point, ScrollStrategy, StatefulInteractiveElement, Styled,
    StyledImage, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window, div, img,
    prelude::FluentBuilder, px, uniform_list,
};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;

use super::kit::list_row::interactive_scrollbar;
use super::kit::{IconSize, bordered_button, ellipsis_text, hstack, icon, stable_element_id, tip};
use super::state::ScrollbarTarget;
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

const CELL_WIDTH: f32 = 156.;
const ROW_HEIGHT: f32 = 144.;

// The filtered photo list can be rebuilt while the gallery remains mounted.
// An index-only ElementId would let GPUI carry pointer state onto another URI
// after that rebuild. Keep identity tied to the displayed media URI.
fn gallery_photo_id(uri: &MediaUri) -> gpui::ElementId {
    stable_element_id("gallery-photo", uri)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum GalleryAlbum {
    LocalFolder(PathBuf),
    Archive(PathBuf),
}

fn album_of_uri(uri: &MediaUri) -> Option<GalleryAlbum> {
    match uri {
        MediaUri::Local(path) => path
            .parent()
            .map(|p| GalleryAlbum::LocalFolder(p.to_path_buf())),
        MediaUri::Archive { archive, .. } => Some(GalleryAlbum::Archive(archive.clone())),
        MediaUri::HttpUrl(_) | MediaUri::Plugin { .. } => None,
    }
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
    uris: Vec<MediaUri>,
    viewing_album: Option<GalleryAlbum>,
    viewing_from_queue: bool,
    cursor: usize,
    columns: usize,
    visible: Range<usize>,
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
    }

    fn replace(&mut self, uris: Vec<MediaUri>, anchor: Option<&MediaUri>) {
        let anchor = anchor.or_else(|| self.uris.get(self.cursor));
        self.cursor = anchor
            .and_then(|a| uris.iter().position(|uri| uri == a))
            .unwrap_or_else(|| self.cursor.min(uris.len().saturating_sub(1)));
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

    fn enter_viewing(&mut self, uri: Option<&MediaUri>, queue_active: bool) {
        self.mode = Mode::Viewing;
        self.viewing_album = uri.and_then(album_of_uri);
        self.viewing_from_queue = queue_active;
        self.invalidate();
    }

    pub(super) fn hide_on_failed_open(&mut self, queue_active: bool) {
        if self.mode == Mode::Grid {
            let anchor = self.uris.get(self.cursor).cloned();
            self.enter_viewing(anchor.as_ref(), queue_active);
        }
    }

    /// Reconciles gallery mode when new media commits. Resets `Mode::Viewing`
    /// whenever the user opens a different folder/archive, toggles queue mode, opens a
    /// non-local/non-photo item, or opens media while the grid was open.
    pub(super) fn sync_for_media_open(
        &mut self,
        current: Option<&MediaUri>,
        can_open_gallery: bool,
        queue_active: bool,
    ) {
        if !can_open_gallery || self.mode == Mode::Grid {
            self.reset();
            return;
        }
        if self.mode == Mode::Viewing {
            let stays_in_album = current.is_some_and(|uri| {
                if queue_active != self.viewing_from_queue {
                    false
                } else if queue_active {
                    self.uris.iter().any(|entry| entry == uri)
                } else {
                    self.viewing_album.is_some() && self.viewing_album == album_of_uri(uri)
                }
            });
            if !stays_in_album {
                self.reset();
            }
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
            && (self.catalog().active_source().is_local()
                || self.catalog().active_source().is_archive()
                || self.app.photo_queue_active())
    }

    pub(super) fn toggle_gallery(&mut self, cx: &mut Context<Self>) {
        if self.gallery_open() {
            self.catalog_ui.gallery.reset();
        } else if self.can_open_gallery() {
            self.end_photo_peek(None, cx);
            if self.photos.comparing_or_pending() {
                self.toggle_photo_compare(cx);
            }
            self.stop_slideshow();
            self.photos.pause_animation_timer();
            self.overlays.close_stats_overlays();
            self.overlays.close_menus();
            let uris = self.app.filtered_photos();
            let anchor = self.playback().photo_selection_uri();
            let grid = &mut self.catalog_ui.gallery;
            grid.mode = Mode::Grid;
            grid.replace(uris, anchor.as_ref());
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
        } else {
            self.catalog_ui.gallery.reset();
            return;
        }
        self.catalog_ui.sidebar_kb_active = false;
        if !self.gallery_open() {
            self.ensure_filmstrip_thumbnails(cx);
            self.sync_native_photo(cx);
        }
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn dismiss_gallery_layer(&mut self, cx: &mut Context<Self>) -> bool {
        if self.catalog_ui.gallery.mode == Mode::Closed {
            return false;
        }
        if !self.can_open_gallery() {
            self.catalog_ui.gallery.reset();
            return false;
        }
        if self.gallery_open() && self.catalog_ui.gallery.filters {
            self.catalog_ui.gallery.filters = false;
            self.notify_ui(cx);
        } else {
            self.toggle_gallery(cx);
        }
        true
    }

    /// Called on catalog or selection changes, never from a row renderer.
    pub(super) fn refresh_gallery(&mut self, cx: &mut Context<Self>) {
        if !self.can_open_gallery() {
            let was_active = self.catalog_ui.gallery.is_mounted_or_viewing();
            self.catalog_ui.gallery.reset();
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
            if was_active {
                self.sync_native_photo(cx);
            }
            self.notify_ui(cx);
            return;
        }
        let uris = self.app.filtered_photos();
        let gallery_open = self.gallery_open();
        let grid = &mut self.catalog_ui.gallery;
        if grid.uris != uris {
            grid.replace(uris, None);
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
            self.notify_ui(cx);
        } else if gallery_open {
            // An in-place directory refresh (`thumbs.clear()`) can leave filenames
            // unchanged while discarding cached thumbnails. Invalidate the visible
            // window whenever any displayed cell is missing from the cache so the
            // next decoration pass re-enqueues and reloads them.
            let start = (grid.visible.start * grid.columns).min(grid.uris.len());
            let end = (grid.visible.end * grid.columns).min(grid.uris.len());
            let needs_reload = grid.visible.is_empty()
                || grid.uris[start..end]
                    .iter()
                    .any(|u| self.catalog_ui.thumbs.get(u).is_none());
            if needs_reload {
                grid.invalidate();
                self.notify_ui(cx);
            }
        }
    }

    fn view_gallery_photo(&mut self, cx: &mut Context<Self>) {
        let queue_active = self.app.photo_queue_active();
        let grid = &mut self.catalog_ui.gallery;
        let Some(uri) = grid.uris.get(grid.cursor).cloned() else {
            return;
        };
        grid.enter_viewing(Some(&uri), queue_active);
        self.catalog_ui.thumbs.enqueue_window(Vec::new());
        let current = self
            .playback()
            .pending_uri()
            .cloned()
            .or_else(|| self.playback_view().current_media_uri());
        if current.as_ref() != Some(&uri) || self.photo_open_failed() {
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
            if grid.mode != Mode::Grid
                || grid.revision != self.revision
                || (grid.visible == rows && grid.columns == self.columns)
            {
                return;
            }
            let start = (rows.start * self.columns).min(grid.uris.len());
            let end = (rows.end * self.columns).min(grid.uris.len());
            let columns_changed = grid.columns != self.columns;
            grid.visible = rows;
            grid.columns = self.columns;
            this.catalog_ui
                .thumbs
                .enqueue_window(grid.uris[start..end].to_vec());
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
                    .id(gallery_photo_id(uri))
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
                            if gallery.mode != Mode::Grid || gallery.revision != revision {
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
    let scrollbar = interactive_scrollbar(
        "gallery-scroll",
        &grid.scroll,
        m.chrome
            .scrub
            .scrollbar_drag
            .is_some_and(|drag| drag.target == ScrollbarTarget::Gallery),
        0.,
        t,
        move |offset, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.begin_scrollbar_drag(ScrollbarTarget::Gallery, offset, cx);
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
        .child(div().text_size(t.text_md).text_color(t.text).child(heading))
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
            m.photo_transfer.exporting() || (m.can_export_photos() && count > 0),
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
                .when(count > 0, |d| d.child(list).children(scrollbar)),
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
        let start = (grid.visible.start * grid.columns).min(grid.uris.len());
        let end = (grid.visible.end * grid.columns).min(grid.uris.len());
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
        assert_eq!(gallery_photo_id(&a), gallery_photo_id(&a));
        assert_ne!(gallery_photo_id(&a), gallery_photo_id(&b));
    }

    use super::{Gallery, moved};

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
                .collect()
        };
        grid.replace(
            uris(&["one/A", "two/A", "B"]),
            Some(&MediaUri::Local(PathBuf::from("two/A"))),
        );
        assert_eq!(grid.cursor, 1);
        grid.replace(uris(&["B", "one/A", "two/A"]), None);
        assert_eq!(grid.cursor, 2);
        grid.replace(uris(&["one/A", "B"]), None);
        assert_eq!(grid.cursor, 1);
        grid.replace(vec![], None);
        assert_eq!(grid.cursor, 0);
        let before = grid.revision;
        grid.reset();
        assert_ne!(grid.revision, before);
        assert!(grid.uris.is_empty());
    }

    #[test]
    fn viewing_mode_resets_across_folders_queue_switches_and_non_local_opens() {
        let u = |s: &str| MediaUri::Local(PathBuf::from(s));
        let mut grid = Gallery {
            mode: super::Mode::Grid,
            filters: true,
            ..Default::default()
        };
        grid.replace(vec![u("/album-a/1.jpg"), u("/album-a/2.jpg")], None);
        grid.enter_viewing(Some(&u("/album-a/1.jpg")), false);
        assert!(grid.mode == super::Mode::Viewing);
        assert!(grid.filters);

        // Navigating to another photo in the same folder preserves Viewing mode.
        grid.sync_for_media_open(Some(&u("/album-a/2.jpg")), true, false);
        assert!(grid.mode == super::Mode::Viewing);
        assert!(grid.filters);

        // Opening a photo in a different folder resets Viewing mode and stale filters.
        grid.sync_for_media_open(Some(&u("/album-b/1.jpg")), true, false);
        assert!(grid.mode == super::Mode::Closed);
        assert!(!grid.filters);

        // Switching to a non-local / remote photo or plugin source also resets Viewing mode.
        grid.mode = super::Mode::Grid;
        grid.replace(vec![u("/album-a/1.jpg")], None);
        grid.enter_viewing(Some(&u("/album-a/1.jpg")), false);
        grid.sync_for_media_open(None, true, false);
        assert!(grid.mode == super::Mode::Closed);

        // Queue viewing stays active only for URIs inside the queue snapshot.
        grid.mode = super::Mode::Grid;
        grid.replace(vec![u("/album-a/1.jpg"), u("/album-b/2.jpg")], None);
        grid.enter_viewing(Some(&u("/album-a/1.jpg")), true);
        grid.sync_for_media_open(Some(&u("/album-b/2.jpg")), true, true);
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&u("/album-c/3.jpg")), true, true);
        assert!(grid.mode == super::Mode::Closed);

        // Archive viewing stays active only within the same archive file.
        let arch_a1 = MediaUri::archive(PathBuf::from("/vol/book.cbz"), "01.jpg");
        let arch_a2 = MediaUri::archive(PathBuf::from("/vol/book.cbz"), "02.jpg");
        let arch_b1 = MediaUri::archive(PathBuf::from("/vol/other.cbz"), "01.jpg");
        grid.mode = super::Mode::Grid;
        grid.replace(vec![arch_a1.clone(), arch_a2.clone()], None);
        grid.enter_viewing(Some(&arch_a1), false);
        grid.sync_for_media_open(Some(&arch_a2), true, false);
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&arch_b1), true, false);
        assert!(grid.mode == super::Mode::Closed);
    }
}
