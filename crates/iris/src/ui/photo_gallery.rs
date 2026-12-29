//! A local contact sheet. Only Enter or a double click changes the player.
//! GPUI retains the row offset across the trip to a full-size photo.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use super::plugin_runtime::annotations::{COLOR_LABELS, photo_button};
use gpui::{
    AnyElement, App, Bounds, Context, Entity, InteractiveElement, IntoElement, MouseButton,
    ObjectFit, ParentElement, Pixels, Point, ScrollStrategy, StatefulInteractiveElement, Styled,
    StyledImage, UniformListDecoration, UniformListScrollHandle, WeakEntity, Window, div, img,
    prelude::FluentBuilder, px, uniform_list,
};
use iris_app::{PhotoColorFilter as Color, PhotoFilter, PhotoRatingFilter as Rating, UiLocale};
use iris_core::library::{Kind, SortBy, SortOrder};
use iris_core::media_uri::MediaUri;
use iris_core::photo::FileVersion;

use super::kit::list_row::interactive_scrollbar;
use super::kit::{
    Button, bordered_button, ellipsis_text,
    form::{chip_button, toggle},
    hstack, stable_element_id, text_label, tip, vstack,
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

#[derive(Clone, Debug, PartialEq, Eq)]
enum GalleryAlbum {
    LocalFolder(PathBuf),
    Archive(PathBuf),
    Queue,
}

#[derive(Default, PartialEq)]
enum Mode {
    #[default]
    Closed,
    Grid,
    Viewing,
}

#[derive(Default, PartialEq, Eq, Clone, Copy)]
enum GalleryMenu {
    #[default]
    Closed,
    Filter,
    Sort,
}

/// Keep a menu bound to the exact card and the file its thumbnail represents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Selection {
    revision: u64,
    index: usize,
    pub(super) uri: MediaUri,
    version: Option<FileVersion>,
}

impl Selection {
    pub(super) fn local_file(&self) -> Option<(PathBuf, FileVersion)> {
        let MediaUri::Local(path) = &self.uri else {
            return None;
        };
        self.uri.may_share_identity().then_some(())?;
        Some((path.clone(), self.version.clone()?))
    }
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
    menu: GalleryMenu,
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
        can_open_gallery: bool,
        queue_active: bool,
    ) {
        let stays = match (&self.mode, current) {
            (Mode::Closed, _) => true,
            (Mode::Viewing, Some(uri)) if queue_active => {
                self.album == Some(GalleryAlbum::Queue) && self.uris.contains(uri)
            }
            (Mode::Viewing, Some(uri)) => {
                self.album != Some(GalleryAlbum::Queue)
                    && self
                        .uris
                        .get(self.cursor)
                        .is_some_and(|a| a.same_photo_album(uri))
            }
            _ => false,
        };
        if !can_open_gallery || !stays {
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
    pub(super) fn gallery_selection(&self) -> Option<Selection> {
        if !self.gallery_open() {
            return None;
        }
        let grid = &self.catalog_ui.gallery;
        let uri = grid.uris.get(grid.cursor)?;
        Some(Selection {
            revision: grid.revision,
            index: grid.cursor,
            uri: uri.clone(),
            version: self.catalog_ui.thumbs.version(uri).cloned(),
        })
    }

    pub(super) fn gallery_open(&self) -> bool {
        self.catalog_ui.gallery.mode == Mode::Grid && self.can_open_gallery()
    }

    pub(super) fn can_open_gallery(&self) -> bool {
        (self.playback_view().kind() == Some(Kind::Photo) || self.photo_open_failed())
            && (self.catalog().active_source().is_local()
                || self.catalog().active_source().is_archive()
                || self.app.photo_queue_active())
    }

    fn cancel_gallery_drag(&mut self) {
        let drag = &mut self.chrome.scrub.scrollbar_drag;
        if drag.is_some_and(|d| d.target == ScrollbarTarget::Gallery) {
            *drag = None;
        }
    }

    fn show_gallery(&mut self) -> bool {
        let grid = &self.catalog_ui.gallery;
        let queue = (grid.album == Some(GalleryAlbum::Queue)).then_some(&grid.uris);
        let uris = self.app.filtered_photos(queue);
        if grid.mode == Mode::Grid && Arc::ptr_eq(&grid.uris, &uris) {
            return false;
        }
        let catalog = self.catalog();
        let album = match catalog.visible_source() {
            _ if self.app.photo_queue_active() => Some(GalleryAlbum::Queue),
            Some(src) if src.is_archive() => catalog
                .archive_dir()
                .map(|d| GalleryAlbum::Archive(d.archive_path().to_owned())),
            Some(_) => catalog
                .local_dir()
                .folder()
                .map(|p| GalleryAlbum::LocalFolder(p.to_owned())),
            None => None, // Favorites can span multiple folders.
        };
        // The queue already checked its contents. An equal directory rebuild
        // needs to replace the old snapshot to keep the next comparison O(1).
        if grid.mode == Mode::Grid && queue.is_none() && grid.album == album && grid.uris == uris {
            self.catalog_ui.gallery.uris = uris;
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
            && self.catalog_ui.gallery.menu != GalleryMenu::Closed
        {
            self.catalog_ui.gallery.menu = GalleryMenu::Closed;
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

    pub(super) fn view_gallery_photo(&mut self, cx: &mut Context<Self>) {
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
                    .on_mouse_down(
                        MouseButton::Right,
                        model_listener(
                            model,
                            move |this, ev: &gpui::MouseDownEvent, window, cx| {
                                let gallery = &mut this.catalog_ui.gallery;
                                if !gallery.current(revision) || index >= gallery.uris.len() {
                                    return;
                                }
                                gallery.menu = GalleryMenu::Closed;
                                gallery.cursor = index;
                                this.catalog_ui.sidebar_kb_active = false;
                                if let Some(selection) = this.gallery_selection() {
                                    this.open_context_menu_at(
                                        ev.position,
                                        super::state::ContextTarget::Gallery(selection),
                                        window,
                                        cx,
                                    );
                                }
                            },
                        ),
                    )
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
                            .bg(t.panel)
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
                            .text_color(if selected { t.text } else { t.text_dim })
                            .child(ellipsis_text(name)),
                    ),
            )
        }))
}

fn filter_stars(rating: Rating) -> u8 {
    match rating {
        Rating::Exact(n) | Rating::AtLeast(n) => n,
        _ => 0,
    }
}

fn select_stars(rating: Rating, stars: u8) -> Rating {
    if filter_stars(rating) == stars {
        Rating::Any
    } else if matches!(rating, Rating::Exact(_)) {
        Rating::Exact(stars)
    } else {
        Rating::AtLeast(stars)
    }
}

fn clear_filter(model: &Entity<WindowShell>, m: &WindowShell, t: ThemeTokens) -> AnyElement {
    let label = m.ui_locale().pick("清除筛选", "Clear filters");
    photo_button(
        m,
        "clear-filter",
        0,
        chip_button("gallery-clear", label, false, t),
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        if this.gallery_open() {
            this.change_photo_filter(PhotoFilter::default(), cx);
        }
    }))
}

fn gallery_filters(model: &Entity<WindowShell>, m: &WindowShell, t: ThemeTokens) -> gpui::Div {
    let loc = m.ui_locale();
    let generation = m.playback().load_generation();
    let current = m.catalog().photo_filter();
    let stars = filter_stars(current.rating);
    let change = |next: PhotoFilter| {
        model_listener(model, move |this, _: &gpui::ClickEvent, _, cx| {
            if this.gallery_open()
                && this.playback().load_generation() == generation
                && this.catalog().photo_filter() == current
            {
                this.change_photo_filter(next, cx);
            }
        })
    };
    let row = || hstack(5.).w_full().flex_wrap().justify_between();
    let count = if m.can_export_photos() {
        m.app.iter_filtered_local_photos().count()
    } else {
        0
    };
    vstack(8.)
        .w_full()
        .p(px(10.))
        .when(m.app.can_cull_photos(), |panel| {
            panel
                .child(
                    row()
                        .child(text_label(loc.pick("评分", "Rating"), t.text_sm, t.text))
                        .child(hstack(2.).flex_wrap().children((1..=5u8).map(|n| {
                            let label = match loc {
                                UiLocale::ZhHans => format!("{n} 星"),
                                UiLocale::En => format!("{n} stars"),
                            };
                            let button = Button::icon(
                                ("filter-stars", usize::from(n)),
                                if n <= stars {
                                    Icon::StarFill
                                } else {
                                    Icon::Star
                                },
                                t,
                            )
                            .selected(n <= stars)
                            .accent_when_selected(true)
                            .aria_label(label.clone())
                            .tooltip(tip(label, None));
                            photo_button(m, "rating-filter", usize::from(n), button).on_click(
                                change(PhotoFilter {
                                    rating: select_stars(current.rating, n),
                                    ..current
                                }),
                            )
                        }))),
                )
                .child(
                    row()
                        .child(text_label(loc.pick("范围", "Match"), t.text_sm, t.text))
                        .child(
                            hstack(2.).flex_wrap().children(
                                [
                                    (loc.pick("以上", "At least"), Rating::AtLeast(stars.max(1))),
                                    (loc.pick("正好", "Exactly"), Rating::Exact(stars.max(1))),
                                    (loc.pick("未评分", "Unrated"), Rating::Unrated),
                                ]
                                .into_iter()
                                .enumerate()
                                .map(|(i, (label, rating))| {
                                    let selected = current.rating == rating;
                                    chip_button(("gallery-rating-range", i), label, selected, t)
                                        .on_click(change(PhotoFilter {
                                            rating: if selected { Rating::Any } else { rating },
                                            ..current
                                        }))
                                }),
                            ),
                        ),
                )
                .child(text_label(loc.pick("颜色", "Color"), t.text_sm, t.text))
                .child(hstack(3.).w_full().flex_wrap().children(
                    COLOR_LABELS.iter().copied().enumerate().map(|(i, label)| {
                        let color = label.map_or(Color::Unlabelled, Color::Label);
                        let selected = current.color == color;
                        photo_button(
                            m,
                            "color-filter",
                            i,
                            super::info::color_button(
                                ("gallery-color", i),
                                label,
                                selected,
                                loc,
                                t,
                            ),
                        )
                        .on_click(change(PhotoFilter {
                            color: if selected { Color::Any } else { color },
                            ..current
                        }))
                    }),
                ))
                .child(
                    row()
                        .child(text_label(
                            loc.pick("隐藏已淘汰", "Hide rejected"),
                            t.text_sm,
                            t.text,
                        ))
                        .child(photo_button(
                            m,
                            "hide-rejected",
                            0,
                            toggle(
                                "gallery-hide-rejected",
                                current.hide_rejected,
                                t,
                                None,
                                model_listener(model, move |this, &hide_rejected, _, cx| {
                                    if this.gallery_open()
                                        && this.playback().load_generation() == generation
                                    {
                                        this.change_photo_filter(
                                            PhotoFilter {
                                                hide_rejected,
                                                ..this.catalog().photo_filter()
                                            },
                                            cx,
                                        );
                                    }
                                }),
                            ),
                        )),
                )
        })
        .when(
            !m.photo_transfer.exporting() && m.can_export_photos(),
            |panel| {
                panel.child(
                    row()
                        .pt(px(8.))
                        .border_t_1()
                        .border_color(t.line)
                        .child(text_label(
                            match loc {
                                UiLocale::ZhHans => format!("复制这 {count} 张到文件夹"),
                                UiLocale::En => format!("Copy {count} to a folder"),
                            },
                            t.text_sm,
                            t.text,
                        ))
                        .child(
                            bordered_button(
                                "gallery-export",
                                loc.pick("选择文件夹", "Choose folder"),
                                false,
                                t,
                            )
                            .disabled(count == 0)
                            .on_click(model_listener(
                                model,
                                move |this, _, _, cx| {
                                    if this.gallery_open()
                                        && this.playback().load_generation() == generation
                                        && this.catalog().photo_filter() == current
                                        && !this.photo_transfer.exporting()
                                    {
                                        this.catalog_ui.gallery.menu = GalleryMenu::Closed;
                                        this.export_filtered_photos(cx);
                                    }
                                },
                            )),
                        ),
                )
            },
        )
        .when(current.active(), |panel| {
            panel.child(hstack(0.).justify_end().child(clear_filter(model, m, t)))
        })
}

fn gallery_sort(model: &Entity<WindowShell>, m: &WindowShell, t: ThemeTokens) -> gpui::Div {
    let loc = m.ui_locale();
    let (by, order) = m
        .catalog()
        .active_sort()
        .unwrap_or((SortBy::Name, SortOrder::Asc));
    let descending = order == SortOrder::Desc;
    let reverse = if descending {
        SortOrder::Asc
    } else {
        SortOrder::Desc
    };
    let revision = m.catalog_ui.gallery.revision;
    vstack(2.).w_full().p(px(6.)).children(
        [
            (loc.pick("名称", "Name"), SortBy::Name, order),
            (loc.pick("修改时间", "Modified"), SortBy::Modified, order),
            (loc.pick("文件大小", "File size"), SortBy::Size, order),
            (loc.pick("拍摄时间", "Date taken"), SortBy::DateTaken, order),
            (loc.pick("倒序", "Descending"), by, reverse),
        ]
        .into_iter()
        .enumerate()
        .filter(|(_, (_, field, _))| m.app.can_sort_gallery_by(*field))
        .map(|(i, (label, field, direction))| {
            let invert = direction != order;
            let selected = if invert { descending } else { field == by };
            Button::ghost(("gallery-sort-field", i), t)
                .when(invert, |b| b.border_t_1().border_color(t.line))
                .w_full()
                .px(px(8.))
                .justify_between()
                .selected(selected)
                .child(label)
                .when(selected, |b| b.child("✓"))
                .on_click(model_listener(model, move |this, _, _, cx| {
                    if !this.catalog_ui.gallery.current(revision)
                        || this.catalog_ui.gallery.menu != GalleryMenu::Sort
                        || this.catalog().active_sort() != Some((by, order))
                    {
                        return;
                    }
                    this.catalog_ui.gallery.menu = GalleryMenu::Closed;
                    if let Some(changes) = this.app.set_gallery_sort(field, direction) {
                        this.catalog_ui.dir_focus = None;
                        if !this.catalog().is_favorite_scan_in_flight() {
                            this.catalog_ui.favorite_scan = None;
                        }
                        this.ensure_filmstrip_thumbnails(cx);
                        this.apply_workbench_changes(changes, None, cx);
                    }
                    this.notify_ui(cx);
                }))
        }),
    )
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
    let can_filter =
        m.app.can_cull_photos() || m.can_export_photos() || m.catalog().photo_filter().active();
    let can_sort = m.app.can_sort_gallery_by(SortBy::Name);
    let filter_active = m.catalog().photo_filter().active();
    let total = if !filter_active {
        count
    } else if m.app.photo_queue_active() {
        m.catalog()
            .queue()
            .items()
            .iter()
            .filter(|item| {
                item.kind == Kind::Photo
                    && (item.uri.as_local_path().is_some() || item.uri.is_archive())
            })
            .count()
    } else if m.catalog().visible_source().is_none() {
        m.catalog()
            .favorite_items()
            .iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    iris_core::catalog::CatalogItemKind::Media(Kind::Photo)
                )
            })
            .count()
    } else {
        m.catalog().counts().photo
    };
    let heading = match (loc, filter_active) {
        (UiLocale::ZhHans, true) => format!("{count} 张，共 {total} 张"),
        (UiLocale::ZhHans, false) => format!("{count} 张"),
        (UiLocale::En, true) => format!("{count} of {total} photos"),
        (UiLocale::En, false) => format!("{count} photos"),
    };
    let menu_button = |id: &'static str, label: &'static str, menu: GalleryMenu| {
        let selected = grid.menu == menu || (menu == GalleryMenu::Filter && filter_active);
        photo_button(
            m,
            id,
            0,
            Button::ghost(id, t)
                .px(px(6.))
                .selected(selected)
                .aria_expanded(grid.menu == menu)
                .child(label),
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            if this.gallery_open() {
                let current = &mut this.catalog_ui.gallery.menu;
                *current = if *current == menu {
                    GalleryMenu::Closed
                } else {
                    menu
                };
                this.notify_ui(cx);
            }
        }))
    };
    let bar = hstack(8.)
        .flex_none()
        .w_full()
        .flex_wrap()
        .py(px(8.))
        .child(text_label(loc.pick("图库", "Gallery"), t.text_lg, t.text))
        .child(text_label(heading, t.text_sm, t.text_dim))
        .child(div().flex_1())
        .when(m.photo_transfer.exporting(), |d| {
            let cancelling = m.photo_transfer.export_cancelling();
            d.child(text_label(
                if cancelling {
                    super::strings::feedback::cancelling_copy(loc)
                } else {
                    super::strings::feedback::copying_photos(loc)
                },
                t.text_sm,
                t.text_dim,
            ))
            .when(!cancelling, |d| {
                d.child(
                    chip_button("gallery-cancel", loc.pick("取消", "Cancel"), false, t).on_click(
                        model_listener(model, |this, _, _, cx| {
                            if this.photo_transfer.cancel_export() {
                                this.notify_ui(cx);
                            }
                        }),
                    ),
                )
            })
        })
        .when(can_filter, |d| {
            d.child(menu_button(
                "gallery-filter",
                if filter_active {
                    loc.pick("筛选中", "Filtered")
                } else {
                    loc.pick("筛选", "Filter")
                },
                GalleryMenu::Filter,
            ))
        })
        .when(can_sort, |d| {
            d.child(menu_button(
                "gallery-sort",
                loc.pick("排序", "Sort"),
                GalleryMenu::Sort,
            ))
        })
        .child(
            Button::icon("gallery-close", Icon::Close, t)
                .tooltip(tip(
                    loc.pick("关闭图库", "Close gallery"),
                    Some("Esc".into()),
                ))
                .on_click(model_listener(model, |this, _, _, cx| {
                    if this.gallery_open() {
                        this.toggle_gallery(cx)
                    }
                })),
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
                        .flex_col()
                        .gap(px(8.))
                        .child(loc.pick("没有符合条件的照片", "No matching photos"))
                        .when(filter_active && grid.menu != GalleryMenu::Filter, |d| {
                            d.child(clear_filter(model, m, t))
                        })
                })
                .when(count > 0, |d| d.child(list).child(scrollbar))
                .when(
                    (grid.menu == GalleryMenu::Filter && can_filter)
                        || (grid.menu == GalleryMenu::Sort && can_sort),
                    |d| {
                        let filter = grid.menu == GalleryMenu::Filter;
                        d.child(
                            super::kit::modal::menu_backdrop(
                                "gallery-menu-scrim",
                                model,
                                |this, _, cx| {
                                    this.catalog_ui.gallery.menu = GalleryMenu::Closed;
                                    this.notify_ui(cx);
                                },
                            )
                            .occlude()
                            .child(
                                div()
                                    .id("gallery-menu")
                                    .absolute()
                                    .top_0()
                                    .right_0()
                                    .occlude()
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_mouse_down(MouseButton::Right, |_, _, cx| {
                                        cx.stop_propagation()
                                    })
                                    .on_scroll(|_, _, cx| cx.stop_propagation())
                                    .max_w_full()
                                    .w(px(if filter { 320. } else { 200. }))
                                    .max_h(gpui::relative(1.))
                                    .overflow_y_scroll()
                                    .bg(t.panel)
                                    .border_1()
                                    .border_color(t.line)
                                    .child(if filter {
                                        gallery_filters(model, m, t)
                                    } else {
                                        gallery_sort(model, m, t)
                                    }),
                            ),
                        )
                    },
                ),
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
            grid.menu == GalleryMenu::Filter,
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
    fn file_actions_require_the_same_thumbnail_file_version_and_card() {
        use super::Selection;
        use iris_core::photo::{FileVersion, transfer::LocalPhoto};

        let dir = std::env::temp_dir().join(format!("iris-grid-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.canonicalize().unwrap().join("selected.png");
        std::fs::write(&path, b"sample").unwrap();
        let mut selected = Selection {
            revision: 1,
            index: 2,
            uri: MediaUri::from(path.clone()),
            version: None,
        };
        assert!(selected.local_file().is_none());
        selected.version = FileVersion::read(&path);
        let (original, version) = selected.local_file().unwrap();
        assert_eq!(original, path);
        assert_ne!(
            selected,
            Selection {
                index: 3,
                ..selected.clone()
            }
        );
        assert_ne!(
            selected,
            Selection {
                revision: 2,
                ..selected.clone()
            }
        );
        std::fs::write(&path, b"changed file").unwrap();
        assert!(LocalPhoto::capture(original, Some(&version)).is_err());
        assert_ne!(
            selected,
            Selection {
                version: FileVersion::read(&path),
                ..selected.clone()
            }
        );
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn one_star_row_preserves_match_mode_and_allows_clearing() {
        use super::{Rating::*, select_stars};
        assert_eq!(select_stars(Any, 4), AtLeast(4));
        assert_eq!(select_stars(Exact(2), 4), Exact(4));
        assert_eq!(select_stars(Exact(4), 4), Any);
        assert_eq!(select_stars(AtLeast(4), 4), Any);
        assert_eq!(select_stars(Unrated, 1), AtLeast(1));
    }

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
            menu: super::GalleryMenu::Filter,
            ..Default::default()
        };
        let first = vec![u("/album-a/1.jpg"), u("/album-a/2.jpg")];
        grid.replace(first.into(), None, None);
        grid.enter_viewing();
        assert!(grid.mode == super::Mode::Viewing);
        assert!(grid.menu == super::GalleryMenu::Filter);

        // Navigating to another photo in the same folder preserves Viewing mode.
        grid.sync_for_media_open(Some(&u("/album-a/2.jpg")), true, false);
        assert!(grid.mode == super::Mode::Viewing);
        assert!(grid.menu == super::GalleryMenu::Filter);

        // Opening a photo in a different folder resets Viewing mode and stale filters.
        grid.sync_for_media_open(Some(&u("/album-b/1.jpg")), true, false);
        assert!(grid.mode == super::Mode::Closed);
        assert!(grid.menu == super::GalleryMenu::Closed);

        // Switching to a non-local / remote photo or plugin source also resets Viewing mode.
        grid.replace(vec![u("/album-a/1.jpg")].into(), None, None);
        grid.enter_viewing();
        grid.sync_for_media_open(None, true, false);
        assert!(grid.mode == super::Mode::Closed);

        // Queue viewing stays active only for URIs inside the queue snapshot.
        let mixed = vec![u("/album-a/1.jpg"), u("/album-b/2.jpg")];
        grid.replace(mixed.into(), Some(GalleryAlbum::Queue), None);
        grid.enter_viewing();
        grid.sync_for_media_open(Some(&u("/album-b/2.jpg")), true, true);
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&u("/album-c/3.jpg")), true, true);
        assert!(grid.mode == super::Mode::Closed);

        // Archive viewing stays active only within the same archive file.
        let arch_a1 = MediaUri::archive(PathBuf::from("/vol/book.cbz"), "01.jpg");
        let arch_a2 = MediaUri::archive(PathBuf::from("/vol/book.cbz"), "02.jpg");
        let arch_b1 = MediaUri::archive(PathBuf::from("/vol/other.cbz"), "01.jpg");
        grid.replace(vec![arch_a1.clone(), arch_a2.clone()].into(), None, None);
        grid.enter_viewing();
        grid.sync_for_media_open(Some(&arch_a2), true, false);
        assert!(grid.mode == super::Mode::Viewing);
        grid.sync_for_media_open(Some(&arch_b1), true, false);
        assert!(grid.mode == super::Mode::Closed);
    }
}
