//! A local contact sheet. Only Enter or a double click changes the player.
//! GPUI retains the row offset across the trip to a full-size photo.

use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui::{
    AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Point, ScrollStrategy, StatefulInteractiveElement, Styled,
    StyledImage, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window, div, img,
    prelude::FluentBuilder, px, uniform_list,
};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;

use super::kit::list_row::interactive_scrollbar;
use super::kit::{IconSize, bordered_button, ellipsis_text, hstack, icon, tip};
use super::state::ScrollbarTarget;
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

const CELL_WIDTH: f32 = 156.;
const ROW_HEIGHT: f32 = 144.;

// The filtered photo list can be rebuilt while the gallery remains mounted.
// An index-only ElementId would let GPUI carry pointer state onto another path
// after that rebuild. Keep identity tied to the displayed file.
static GALLERY_HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);

fn gallery_photo_id(path: &Path) -> gpui::ElementId {
    gpui::ElementId::named_usize("gallery-photo", GALLERY_HASHER.hash_one(path) as usize)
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
    paths: Vec<PathBuf>,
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
    fn invalidate(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.visible = 0..0;
    }

    fn replace(&mut self, paths: Vec<PathBuf>, anchor: Option<&Path>) {
        let anchor = anchor.or_else(|| self.paths.get(self.cursor).map(PathBuf::as_path));
        self.cursor = anchor
            .and_then(|a| paths.iter().position(|path| path == a))
            .unwrap_or_else(|| self.cursor.min(paths.len().saturating_sub(1)));
        self.paths = paths;
        self.invalidate();
        self.reveal(ScrollStrategy::Center);
    }

    fn reveal(&self, strategy: ScrollStrategy) {
        if !self.paths.is_empty() && self.columns > 0 {
            self.scroll
                .scroll_to_item(self.cursor / self.columns, strategy);
        }
    }

    pub(super) fn hide_on_failed_open(&mut self) {
        if self.mode == Mode::Grid {
            self.mode = Mode::Viewing;
            self.invalidate();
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
        self.catalog_ui.gallery.mode == Mode::Grid
    }

    pub(super) fn can_open_gallery(&self) -> bool {
        (self.playback_view().kind() == Some(Kind::Photo) || self.photo_open_failed())
            && (self.catalog().active_source().is_local() || self.app.is_queue_active_for_current())
    }

    pub(super) fn toggle_gallery(&mut self, cx: &mut Context<Self>) {
        if self.gallery_open() {
            self.catalog_ui.gallery.reset();
        } else if self.can_open_gallery() {
            self.end_photo_peek(None, cx);
            if self.photos.comparing() {
                self.toggle_photo_compare(cx);
            }
            self.stop_slideshow();
            self.overlays.info_open = false;
            self.overlays.close_menus();
            let paths = self.app.filtered_local_photos();
            let anchor = self.app.photo_selection_path().map(Path::to_owned);
            let grid = &mut self.catalog_ui.gallery;
            grid.mode = Mode::Grid;
            grid.replace(paths, anchor.as_deref());
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
        } else {
            self.catalog_ui.gallery.reset();
            return;
        }
        self.catalog_ui.sidebar_kb_active = false;
        if !self.gallery_open() {
            self.ensure_filmstrip_thumbnails(cx);
        }
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn dismiss_gallery_layer(&mut self, cx: &mut Context<Self>) -> bool {
        if self.catalog_ui.gallery.mode == Mode::Closed {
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
            self.catalog_ui.gallery.reset();
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
            self.notify_ui(cx);
            return;
        }
        let paths = self.app.filtered_local_photos();
        let grid = &mut self.catalog_ui.gallery;
        if grid.paths != paths {
            grid.replace(paths, None);
            self.catalog_ui.thumbs.enqueue_window(Vec::new());
            self.notify_ui(cx);
        }
    }

    fn view_gallery_photo(&mut self, cx: &mut Context<Self>) {
        let grid = &mut self.catalog_ui.gallery;
        let Some(path) = grid.paths.get(grid.cursor).cloned() else {
            return;
        };
        grid.mode = Mode::Viewing;
        grid.invalidate();
        self.catalog_ui.thumbs.enqueue_window(Vec::new());
        let current = self
            .playback()
            .pending_path()
            .or_else(|| self.playback_view().current());
        if current != Some(path.as_path()) || self.photo_open_failed() {
            self.open_path(&path, cx);
        } else {
            self.ensure_filmstrip_thumbnails(cx);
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
        if let Some(next) = moved(key, grid.cursor, grid.paths.len(), grid.columns, page) {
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
            let start = (rows.start * self.columns).min(grid.paths.len());
            let end = (rows.end * self.columns).min(grid.paths.len());
            grid.visible = rows;
            grid.columns = self.columns;
            this.catalog_ui
                .thumbs
                .enqueue_window(grid.paths[start..end].to_vec());
            this.pump_thumbnail_queue(cx);
            this.notify_ui(cx);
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
            let Some(path) = grid.paths.get(index) else {
                return slot;
            };
            let selected = grid.cursor == index;
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let thumb = m.catalog_ui.thumbs.get(path);
            let mark = marks
                .and_then(|store| store.annotations(&MediaUri::from(path.as_path())))
                .filter(|a| a.rejected || a.rating != 0 || a.color.is_some());
            let revision = grid.revision;
            slot.child(
                div()
                    .id(gallery_photo_id(path))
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
    let sidebar = if m.docked_sidebar_open() {
        m.effective_sidebar_width_for(width, false)
    } else {
        0.
    };
    let columns = (((width - sidebar - 16.) / CELL_WIDTH).floor() as usize).max(1);
    let count = grid.paths.len();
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
                let label = if exporting {
                    loc.pick("取消复制", "Cancel Copy")
                } else {
                    loc.pick("复制到…", "Copy to…")
                };
                d.child(bordered_button("gallery-export", label, false, t).on_click(
                    model_listener(model, move |this, _, _, cx| {
                        if exporting {
                            this.photo_transfer.cancel_export();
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
        let start = (grid.visible.start * grid.columns).min(grid.paths.len());
        let end = (grid.visible.end * grid.columns).min(grid.paths.len());
        let loaded = grid.paths[start..end]
            .iter()
            .filter(|p| cache.get(p).is_some())
            .count();
        format!(
            concat!(
                "{{\"open\":{},\"count\":{},\"cursor\":{},\"columns\":{},",
                "\"first\":{},\"end\":{},\"loaded\":{},\"inflight\":{},\"needed\":{},",
                "\"jobs\":{},\"offset\":{},\"row_height\":{},\"bounds\":[{},{},{},{}],",
                "\"filters\":{},\"filmstrip\":{}}}"
            ),
            self.gallery_open(),
            grid.paths.len(),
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
    use std::path::PathBuf;

    #[test]
    fn gallery_photo_identity_follows_path_across_filter_rebuilds() {
        let a = PathBuf::from("/photos/a.jpg");
        let b = PathBuf::from("/photos/b.jpg");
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
        let paths = |names: &[&str]| names.iter().map(Into::into).collect();
        grid.replace(
            paths(&["one/A", "two/A", "B"]),
            Some(std::path::Path::new("two/A")),
        );
        assert_eq!(grid.cursor, 1);
        grid.replace(paths(&["B", "one/A", "two/A"]), None);
        assert_eq!(grid.cursor, 2);
        grid.replace(paths(&["one/A", "B"]), None);
        assert_eq!(grid.cursor, 1);
        grid.replace(vec![], None);
        assert_eq!(grid.cursor, 0);
        let before = grid.revision;
        grid.reset();
        assert_ne!(grid.revision, before);
        assert!(grid.paths.is_empty());
    }
}
