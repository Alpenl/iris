//! Contact-sheet thumbnail grid reusing the window's gallery rows, previews,
//! and open/grant checks. Keyboard arrows navigate across columns; Enter opens
//! the selected photo; Esc returns cleanly to the active image.
use super::Desktop;
use crate::ui::gallery::PhotoGridEntry;
use crate::ui::kit::{self, Glyph, IconSize, command_button, icons};
use gpui::{
    Context, Div, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Role, ScrollStrategy,
    Stateful, UniformListScrollHandle, Window, canvas, div, prelude::*, px, uniform_list,
};
use std::{cell::Cell, ops::Range, rc::Rc};

const CELL_W: f32 = 156.;
const CELL_GAP: f32 = 10.;
const GRID_PAD: f32 = 16.;
const THUMB_H: f32 = 100.;
const ROW_H: f32 = 150.;

pub(super) struct Grid {
    pub focus: FocusHandle,
    close: FocusHandle,
    cursor: usize,
    columns: usize,
    scroll: UniformListScrollHandle,
    /// Gallery index range `[start, end)` for the rows last rendered by `uniform_list`.
    visible: Rc<Cell<(usize, usize)>>,
}

impl Grid {
    pub fn new(cursor: usize, cx: &Context<Desktop>) -> Self {
        Self {
            focus: cx.focus_handle(),
            close: cx.focus_handle(),
            cursor,
            columns: 0,
            scroll: UniformListScrollHandle::new(),
            visible: Rc::new(Cell::new((0, 0))),
        }
    }

    pub fn focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window) || self.close.is_focused(window)
    }
}

pub(super) fn grid_columns(width: f32) -> usize {
    let usable = (width - GRID_PAD * 2.).max(CELL_W);
    ((usable + CELL_GAP) / (CELL_W + CELL_GAP))
        .floor()
        .clamp(1., 12.) as usize
}

fn visible_gallery_span(
    entries: &[PhotoGridEntry],
    rows: Range<usize>,
    cols: usize,
) -> Range<usize> {
    if entries.is_empty() || rows.is_empty() || cols == 0 {
        return 0..0;
    }
    let start = rows.start.saturating_mul(cols);
    if start >= entries.len() {
        return 0..0;
    }
    let end = rows.end.saturating_mul(cols).min(entries.len());
    entries[start].index..entries[end - 1].index + 1
}

pub(super) fn moved(
    key: &str,
    cursor: usize,
    count: usize,
    columns: usize,
    page_rows: usize,
) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let cursor = cursor.min(last);
    let cols = columns.max(1);
    let page = cols.saturating_mul(page_rows.max(1));
    Some(match key {
        "left" => cursor.saturating_sub(1),
        "right" => (cursor + 1).min(last),
        "up" => cursor.checked_sub(cols).unwrap_or(cursor),
        "down" if cursor / cols == last / cols => cursor,
        "down" => (cursor + cols).min(last),
        "home" => 0,
        "end" => last,
        "pageup" => cursor.saturating_sub(page),
        "pagedown" => cursor.saturating_add(page).min(last),
        _ => return None,
    })
}

impl Desktop {
    pub(in crate::ui) fn photo_grid_open(&self) -> bool {
        self.photo.grid.is_some()
    }

    pub(in crate::ui) fn set_photo_grid_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if open == self.photo.grid.is_some() {
            return;
        }
        if open {
            if !self.filmstrip_available() {
                return;
            }
            let entries = self.gallery_photo_entries();
            if entries.is_empty() {
                return;
            }
            let cursor = entries.iter().position(|e| e.current).unwrap_or(0);
            self.photo.grid = Some(Grid::new(cursor, cx));
        } else {
            self.photo.grid = None;
        }
        cx.notify();
    }

    pub(super) fn toggle_photo_grid(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.photo_grid_open();
        self.set_photo_grid_open(open, cx);
        if let Some(grid) = &self.photo.grid {
            window.focus(&grid.focus, cx);
        } else {
            window.focus(&self.focus, cx);
        }
    }

    pub(super) fn photo_grid_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.photo.grid.is_none() {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.platform || event.keystroke.modifiers.control {
            return false;
        }
        if key == "escape" {
            self.photo.grid = None;
            window.focus(&self.focus, cx);
            cx.notify();
            return true;
        }
        let entries = self.gallery_photo_entries();
        if entries.is_empty() {
            return false;
        }
        if matches!(key, "enter" | "space") {
            let Some(cursor) = self.photo.grid.as_ref().map(|g| g.cursor) else {
                return true;
            };
            if let Some(entry) = entries.get(cursor.min(entries.len() - 1)) {
                let opened = self.open_gallery_photo(entry.index, window, cx);
                if opened {
                    self.photo.grid = None;
                    window.focus(&self.focus, cx);
                }
                cx.notify();
            }
            return true;
        }
        let cols = self.photo_grid_columns(window);
        let Some(grid) = self.photo.grid.as_mut() else {
            return false;
        };
        let Some(next) = moved(key, grid.cursor, entries.len(), cols, 3) else {
            return false;
        };
        if next != grid.cursor {
            grid.cursor = next;
            grid.scroll
                .scroll_to_item(next / cols.max(1), ScrollStrategy::Nearest);
            cx.notify();
        }
        true
    }

    fn photo_grid_columns(&self, window: &Window) -> usize {
        if let Some(cols) = self
            .photo
            .grid
            .as_ref()
            .map(|g| g.columns)
            .filter(|&c| c > 0)
        {
            return cols;
        }
        let [left, right] = self.gallery.insets(window);
        let stage_w = (f32::from(self.gallery.stage(window).width) - left - right).max(CELL_W);
        grid_columns(stage_w)
    }

    pub(super) fn photo_grid_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let grid = self.photo.grid.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let entries = Rc::new(self.gallery_photo_entries());
        let cols = self.photo_grid_columns(window);
        let row_count = entries.len().div_ceil(cols);
        // Reset before layout so an empty grid (where `uniform_list` skips its
        // render callback) never re-requests the previous non-empty span.
        grid.visible.set((0, 0));
        let count_label = if a.english() {
            format!("{} photos", entries.len())
        } else {
            format!("{} 张照片", entries.len())
        };
        let close = kit::style_icon_button(
            command_button(
                "photo-grid-close",
                a.label("关闭网格", "Close grid"),
                &grid.close,
                cx,
                |view, window, cx| {
                    view.photo.grid = None;
                    window.focus(&view.focus, cx);
                    cx.notify();
                },
            ),
            Glyph::Close,
            true,
            false,
            false,
            t,
        );
        let weak = cx.weak_entity();
        let list_entries = Rc::clone(&entries);
        let list_visible = Rc::clone(&grid.visible);
        let demand_visible = Rc::clone(&grid.visible);
        let header = kit::hbetween(8.)
            .flex_none()
            .h(px(36.))
            .px(px(GRID_PAD))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(
                kit::hstack(8.)
                    .child(icons::render(Glyph::Photo, IconSize::Sm, t.accent, t))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .child(a.label("照片网格", "Photo Grid")),
                    )
                    .child(
                        div()
                            .font_family(a.mono())
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(count_label),
                    ),
            )
            .child(close);
        let list = uniform_list(
            "photo-grid-rows",
            row_count,
            cx.processor(move |view, range: Range<usize>, _, cx| {
                let a = view.workspace_appearance(cx);
                let t = a.tokens();
                let entries = &list_entries;
                let current_cursor = view
                    .photo
                    .grid
                    .as_ref()
                    .map_or(0, |g| g.cursor.min(entries.len().saturating_sub(1)));
                let span = visible_gallery_span(entries, range.clone(), cols);
                list_visible.set((span.start, span.end));
                range
                    .map(|row_idx| {
                        let start = row_idx * cols;
                        let end = (start + cols).min(entries.len());
                        div()
                            .w_full()
                            .h(px(ROW_H))
                            .px(px(GRID_PAD))
                            .flex()
                            .items_start()
                            .gap(px(CELL_GAP))
                            .children((start..end).map(|pos| {
                                let entry = entries[pos];
                                let title =
                                    view.gallery_photo_title(entry.index).unwrap_or_default();
                                let selected = pos == current_cursor;
                                let art = view
                                    .gallery_photo_art(
                                        entry.index,
                                        CELL_W - 8.,
                                        THUMB_H,
                                        entry.current,
                                        selected,
                                        t,
                                    )
                                    .unwrap_or_else(|| {
                                        div()
                                            .w(px(CELL_W - 8.))
                                            .h(px(THUMB_H))
                                            .bg(t.bg)
                                            .border_1()
                                            .border_color(t.line)
                                    });
                                let border = if entry.current || selected {
                                    t.accent
                                } else {
                                    t.line
                                };
                                let bg = if selected {
                                    t.selected
                                } else if entry.current {
                                    t.hover
                                } else {
                                    t.surface
                                };
                                let index = entry.index;
                                div()
                                    .id(("photo-grid-cell", entry.id))
                                    .accessibility_id(format!("photo-grid-cell-{}", entry.id))
                                    .role(Role::Button)
                                    .aria_label(title.clone())
                                    .flex_none()
                                    .w(px(CELL_W))
                                    .h(px(ROW_H - 8.))
                                    .p(px(4.))
                                    .rounded(t.r_sm)
                                    .bg(bg)
                                    .border_1()
                                    .border_color(border)
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(t.hover).border_color(t.accent))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        if view.open_gallery_photo(index, window, cx) {
                                            view.photo.grid = None;
                                            window.focus(&view.focus, cx);
                                            cx.notify();
                                        }
                                    }))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(art.flex_none())
                                    .child(
                                        kit::ellipsis_text(title)
                                            .flex_none()
                                            .w_full()
                                            .h(px(20.))
                                            .line_height(px(20.))
                                            .text_size(t.text_xs)
                                            .text_color(if entry.current || selected {
                                                t.text
                                            } else {
                                                t.text_muted
                                            }),
                                    )
                            }))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&grid.scroll)
        .size_full();
        Some(
            div()
                .id(&grid.focus)
                .track_focus(&grid.focus)
                .accessibility_id("photo-grid")
                .role(Role::Group)
                .aria_label(a.label("照片网格", "Photo Grid"))
                .absolute()
                .inset_0()
                .occlude()
                .bg(t.bg)
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(header)
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .pt(px(12.))
                        .child(list)
                        .child(
                            canvas(
                                move |bounds, window, cx| {
                                    if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                                        let _ = weak.update(cx, |view, cx| {
                                            let measured =
                                                grid_columns(f32::from(bounds.size.width));
                                            if let Some(grid) = view.photo.grid.as_mut()
                                                && grid.columns != measured
                                            {
                                                grid.columns = measured;
                                                if cols != measured {
                                                    cx.notify();
                                                }
                                            }
                                            let (start, end) = demand_visible.get();
                                            let demand =
                                                if end > start { start..end } else { 0..0 };
                                            view.request_gallery_previews(demand, window, cx);
                                        });
                                    }
                                },
                                |_, (), _, _| {},
                            )
                            .absolute()
                            .inset_0()
                            .size_full(),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_gallery_span_tracks_scrolled_rows_past_256_entries() {
        let entries: Vec<_> = (0..600)
            .map(|i| PhotoGridEntry {
                index: i * 2 + 1,
                id: i as u64 + 1,
                current: false,
            })
            .collect();
        assert_eq!(visible_gallery_span(&entries, 0..3, 4), 1..24);
        assert_eq!(visible_gallery_span(&entries, 100..104, 4), 801..832);
        assert_eq!(visible_gallery_span(&entries, 149..155, 4), 1193..1200);
        assert_eq!(visible_gallery_span(&entries, 200..205, 4), 0..0);
        assert_eq!(visible_gallery_span(&[], 0..3, 4), 0..0);
    }

    #[test]
    fn grid_navigation_clamps_to_bounds_and_row_ends() {
        assert_eq!(grid_columns(180.), 1);
        assert_eq!(grid_columns(700.), 4);
        assert_eq!(moved("left", 0, 10, 4, 3), Some(0));
        assert_eq!(moved("right", 9, 10, 4, 3), Some(9));
        assert_eq!(moved("up", 2, 10, 4, 3), Some(2));
        assert_eq!(moved("up", 6, 10, 4, 3), Some(2));
        assert_eq!(moved("down", 2, 10, 4, 3), Some(6));
        assert_eq!(moved("down", 9, 10, 4, 3), Some(9));
        assert_eq!(moved("home", 7, 10, 4, 3), Some(0));
        assert_eq!(moved("end", 2, 10, 4, 3), Some(9));
        assert_eq!(moved("pagedown", 0, 10, 4, 2), Some(8));
        assert_eq!(moved("pageup", 9, 10, 4, 2), Some(1));
        assert_eq!(moved("enter", 0, 10, 4, 2), None);
        assert_eq!(moved("right", 0, 0, 4, 2), None);
    }
}
