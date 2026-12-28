//! The visual rows used for painting are also the authority for hit-testing,
//! vertical movement and the native input method's candidate-window geometry.
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, ContentMask, Element, ElementId, ElementInputHandler, Entity,
    GlobalElementId, InspectorElementId, LayoutId, Pixels, Point, Rgba, ShapedLine, SharedString,
    Style, TextAlign, TextRun, Window, WrappedLine, fill, point, px, size,
};
use unicode_segmentation::UnicodeSegmentation;

use super::{
    ActiveTextLayout, PaintedTextLayout, TextFieldSnapshot, TextInputState, ThemeTokens,
    WindowShell, build_text_runs, document,
};

pub(in crate::ui) struct AreaOptions {
    pub owner: Option<(String, String)>,
    pub min_rows: u8,
    pub max_rows: u8,
    pub submit_keys: iris_api::content::SubmitKeys,
}

#[derive(Clone)]
pub(super) enum FieldLines {
    Single(Rc<ShapedLine>),
    Wrapped(Rc<Rows>),
    Document(Rc<document::Paragraphs>),
}

struct Row {
    paragraph: usize,
    start: usize,
    end: usize,
    offset: usize,
    left: Pixels,
}

pub(super) struct Rows {
    lines: Vec<WrappedLine>,
    rows: Vec<Row>,
    // Source byte indices. A soft wrap adds a row but never inserts a byte.
    graphemes: Vec<usize>,
}

fn row_index(rows: &[Row], byte: usize, upstream: bool) -> usize {
    let index = rows
        .partition_point(|row| row.start <= byte)
        .saturating_sub(1);
    if upstream && index != 0 && rows[index - 1].end == byte {
        index - 1
    } else {
        index
    }
}

impl Rows {
    fn new(lines: Vec<WrappedLine>, text: &str) -> Self {
        let mut rows = Vec::new();
        let mut offset = 0;
        for (paragraph, line) in lines.iter().enumerate() {
            let mut start = 0;
            let ends = line
                .wrap_boundaries()
                .iter()
                .map(|boundary| line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index)
                .chain([line.len()]);
            for end in ends {
                rows.push(Row {
                    paragraph,
                    offset,
                    start: offset + start,
                    end: offset + end,
                    left: line.unwrapped_layout.x_for_index(start),
                });
                start = end;
            }
            offset += line.len() + 1;
        }
        let graphemes = text
            .grapheme_indices(true)
            .map(|(idx, _)| idx)
            .chain([text.len()])
            .collect();
        Self {
            lines,
            rows,
            graphemes,
        }
    }

    fn x(&self, row: &Row, byte: usize) -> Pixels {
        self.lines[row.paragraph]
            .unwrapped_layout
            .x_for_index(byte.clamp(row.start, row.end) - row.offset)
            - row.left
    }

    fn hit(&self, row: &Row, x: Pixels) -> (usize, bool) {
        let raw = (self.lines[row.paragraph]
            .unwrapped_layout
            .closest_index_for_x(x.max(px(0.)) + row.left)
            + row.offset)
            .clamp(row.start, row.end);
        let next = self.graphemes.partition_point(|&index| index < raw);
        let right = self.graphemes.get(next).copied().unwrap_or(row.end);
        let left = self.graphemes[next.saturating_sub(1)];
        let index = if raw == right
            || left < row.start
            || (self.x(row, right) - x).abs() < (self.x(row, left) - x).abs()
        {
            right
        } else {
            left
        };
        (index, index == row.end)
    }

    fn caret(&self, index: usize, upstream: bool, height: Pixels) -> Point<Pixels> {
        let row = row_index(&self.rows, index, upstream);
        point(self.x(&self.rows[row], index), height * row)
    }
}

impl PaintedTextLayout {
    pub(in crate::ui) fn hit(&self, position: Point<Pixels>) -> (usize, bool) {
        let local = position - self.origin;
        match &self.lines {
            FieldLines::Single(line) => (line.closest_index_for_x(local.x.max(px(0.))), false),
            FieldLines::Wrapped(lines) => {
                let index = ((local.y / self.line_height) as usize).min(lines.rows.len() - 1);
                lines.hit(&lines.rows[index], local.x)
            }
            FieldLines::Document(paragraphs) => (paragraphs.index_at(self, position), false),
        }
    }

    pub(in crate::ui) fn range_bounds(
        &self,
        range: Range<usize>,
        upstream: bool,
    ) -> Bounds<Pixels> {
        let (start, end) = match &self.lines {
            FieldLines::Single(line) => (
                point(line.x_for_index(range.start), px(0.)),
                line.x_for_index(range.end),
            ),
            FieldLines::Wrapped(lines) => {
                let index = row_index(&lines.rows, range.start, range.is_empty() && upstream);
                let row = &lines.rows[index];
                (
                    point(lines.x(row, range.start), self.line_height * index),
                    lines.x(row, range.end),
                )
            }
            FieldLines::Document(paragraphs) => {
                let start = paragraphs.position(self, range.start) - self.origin;
                let end = paragraphs.position(self, range.end) - self.origin;
                // The candidate window follows the first row of a range that wraps.
                (start, if end.y == start.y { end.x } else { start.x })
            }
        };
        let x = (self.origin.x + start.x).clamp(
            self.bounds.left(),
            self.bounds.right().max(self.bounds.left()),
        );
        let y = (self.origin.y + start.y).clamp(
            self.bounds.top(),
            (self.bounds.bottom() - self.line_height).max(self.bounds.top()),
        );
        let end = (self.origin.x + end).min(self.bounds.right());
        Bounds::new(point(x, y), size((end - x).max(px(1.5)), self.line_height))
    }

    pub(in crate::ui) fn navigate(&self, state: &mut TextInputState, key: &str, extend: bool) {
        let FieldLines::Wrapped(lines) = &self.lines else {
            return;
        };
        let Some(draft) = state.draft.as_ref() else {
            return;
        };
        let current = row_index(&lines.rows, state.caret(), draft.upstream);
        let row = &lines.rows[current];
        let (byte, upstream, goal) = match key {
            "home" => (row.start, false, None),
            "end" => (row.end, true, None),
            "up" | "down" => {
                let target = if key == "up" {
                    current.saturating_sub(1)
                } else {
                    (current + 1).min(lines.rows.len() - 1)
                };
                let x = draft.goal_x.map_or_else(|| lines.x(row, state.caret()), px);
                let (byte, upstream) = lines.hit(&lines.rows[target], x);
                (byte, upstream, Some(f32::from(x)))
            }
            _ => return,
        };
        state.set_cursor_from_display(byte, None, extend);
        if let Some(draft) = &mut state.draft {
            draft.upstream = upstream;
            draft.goal_x = goal;
        }
    }

    pub(super) fn scroll(&self, delta: Pixels) -> bool {
        let FieldLines::Wrapped(lines) = &self.lines else {
            return false;
        };
        let max = (self.line_height * lines.rows.len() - self.bounds.size.height).max(px(0.));
        let Some(scroll) = &self.scroll else {
            return false;
        };
        let before = px(scroll.get());
        let after = (before - delta).clamp(px(0.), max);
        if before == after {
            return false;
        }
        scroll.set(after.into());
        true
    }
}

type ShapedMultilineCache = Rc<std::cell::RefCell<Option<(Pixels, Vec<WrappedLine>)>>>;

#[derive(Clone)]
pub(super) struct Content {
    text: SharedString,
    runs: Vec<TextRun>,
    font_size: Pixels,
    shaped: ShapedMultilineCache,
}

impl Content {
    fn shape_raw(&self, window: &Window, width: Pixels) -> Vec<WrappedLine> {
        window
            .text_system()
            .shape_text(
                self.text.clone(),
                self.font_size,
                &self.runs,
                Some((width - px(2.)).max(px(1.))),
                None,
            )
            .map(|lines| lines.into_vec())
            .unwrap_or_default()
    }

    fn measure_rows(&self, window: &Window, width: Pixels) -> usize {
        let mut slot = self.shaped.borrow_mut();
        if let Some((cached_w, lines)) = slot.as_ref()
            && *cached_w == width
        {
            return lines
                .iter()
                .map(|line| line.wrap_boundaries().len() + 1)
                .sum();
        }
        let lines = self.shape_raw(window, width);
        let count = lines
            .iter()
            .map(|line| line.wrap_boundaries().len() + 1)
            .sum();
        *slot = Some((width, lines));
        count
    }

    fn take_or_shape(&self, window: &Window, width: Pixels) -> Vec<WrappedLine> {
        if let Some((cached_w, lines)) = self.shaped.borrow_mut().take()
            && cached_w == width
        {
            return lines;
        }
        self.shape_raw(window, width)
    }
}

fn scroll_for_caret(
    old: Pixels,
    caret: Pixels,
    height: Pixels,
    viewport: Pixels,
    total: Pixels,
    reveal: bool,
) -> Pixels {
    let mut scroll = old;
    if reveal {
        scroll = scroll.min(caret).max(caret + height - viewport);
    }
    scroll.clamp(px(0.), (total - viewport).max(px(0.)))
}

pub(super) struct Multiline {
    pub model: Entity<WindowShell>,
    pub snap: TextFieldSnapshot,
    pub placeholder: SharedString,
    pub min_rows: usize,
    pub max_rows: usize,
    pub theme: ThemeTokens,
    pub field_layout: Rc<std::cell::RefCell<Option<PaintedTextLayout>>>,
}

impl Multiline {
    fn line_height(&self) -> Pixels {
        px((f32::from(self.theme.text_md) * 1.45).ceil())
    }
}

impl Element for Multiline {
    type RequestLayoutState = Content;
    type PrepaintState = Vec<WrappedLine>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        _: &mut App,
    ) -> (LayoutId, Content) {
        let snap = &self.snap;
        let text = if snap.is_empty {
            self.placeholder.clone()
        } else {
            snap.shown.clone()
        };
        let content = Content {
            runs: build_text_runs(
                text.len(),
                snap.marked_display.clone(),
                window.text_style().font(),
                if snap.is_empty {
                    self.theme.text_dim
                } else {
                    self.theme.text
                },
                self.theme.accent,
            ),
            text,
            font_size: self.theme.text_md,
            shaped: Rc::new(std::cell::RefCell::new(None)),
        };
        let measure = content.clone();
        let (min, max) = (
            self.min_rows.max(1),
            self.max_rows.max(self.min_rows).max(1),
        );
        let line_height = self.line_height();
        let layout_id =
            window.request_measured_layout(Style::default(), move |known, available, window, _| {
                let width = known.width.unwrap_or(match available.width {
                    AvailableSpace::Definite(w) => w,
                    _ => px(240.),
                });
                let count = measure.measure_rows(window, width);
                size(width, line_height * count.clamp(min, max))
            });
        (layout_id, content)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        content: &mut Content,
        window: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
        content.take_or_shape(window, bounds.size.width)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        content: &mut Content,
        lines: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let snap = &self.snap;
        let height = self.line_height();
        let rows = Rc::new(Rows::new(std::mem::take(lines), &content.text));
        if rows.rows.is_empty() {
            return;
        }
        let caret = rows.caret(snap.caret_display, snap.upstream, height);
        let total = height * rows.rows.len();
        let scroll = scroll_for_caret(
            px(snap.scroll_offset_cell.get()),
            caret.y,
            height,
            bounds.size.height,
            total,
            snap.focused
                && !snap.all_selected
                && snap.reveal_caret.as_ref().is_some_and(|r| r.replace(false)),
        );
        snap.scroll_offset_cell.set(scroll.into());
        let origin = bounds.origin - point(px(0.), scroll);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if snap.focused && !snap.sel_display.is_empty() {
                let selection = &snap.sel_display;
                for (ix, row) in rows.rows.iter().enumerate() {
                    let y = origin.y + height * ix;
                    if y > bounds.bottom() {
                        break;
                    }
                    if y + height <= bounds.top()
                        || selection.end <= row.start
                        || selection.start > row.end
                    {
                        continue;
                    }
                    let x = rows.x(row, selection.start);
                    let end = rows.x(row, selection.end);
                    window.paint_quad(fill(
                        Bounds::new(point(origin.x + x, y), size((end - x).max(px(2.)), height)),
                        Rgba {
                            a: 0.30,
                            ..self.theme.accent
                        },
                    ));
                }
            }
            let mut y = origin.y;
            for line in &rows.lines {
                let next = y + line.size(height).height;
                if y > bounds.bottom() {
                    break;
                }
                if next > bounds.top() {
                    let _ = line.paint(
                        point(origin.x, y),
                        height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
                y = next;
            }
            if snap.focused && window.is_window_active() && snap.sel_display.is_empty() {
                window.paint_quad(fill(
                    Bounds::new(origin + caret, size(px(1.5), height)),
                    self.theme.accent,
                ));
            }
            if total > bounds.size.height {
                let track = bounds.size.height;
                let thumb = (track * (track / total)).max(px(4.)).min(track);
                let top = (track - thumb) * (scroll / (total - track));
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.right() - px(2.), bounds.top() + top),
                        size(px(2.), thumb),
                    ),
                    self.theme.text_faint,
                ));
            }
        });
        let painted = PaintedTextLayout {
            bounds,
            origin,
            line_height: height,
            lines: FieldLines::Wrapped(rows),
            scroll: Some(snap.scroll_offset_cell.clone()),
        };
        *self.field_layout.borrow_mut() = Some(painted.clone());
        if snap.focused {
            *snap.active_layout.borrow_mut() = Some(ActiveTextLayout {
                slot: snap.slot_id,
                form_key: snap.form_key_for_layout.clone(),
                painted,
            });
            window.handle_input(
                &snap.focus_handle,
                ElementInputHandler::new(bounds, self.model.clone()),
                cx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_wrap_affinity_preserves_both_caret_positions() {
        let row = |start, end| Row {
            paragraph: 0,
            start,
            end,
            offset: 0,
            left: px(0.),
        };
        let rows = [row(0, 6), row(6, 9), row(10, 10)];
        assert_eq!(row_index(&rows, 6, true), 0);
        assert_eq!(row_index(&rows, 6, false), 1);
        assert_eq!(row_index(&rows, 10, true), 2);
        assert_eq!(row_index(&rows, 10, false), 2);
    }

    #[test]
    fn multiline_vertical_scroll_follows_edits_but_allows_wheel_scrolling() {
        let offset = |old, y, total, reveal| {
            scroll_for_caret(px(old), px(y), px(20.), px(60.), px(total), reveal)
        };
        assert_eq!(offset(0., 80., 120., true), px(40.));
        assert_eq!(offset(0., 80., 120., false), px(0.));
        assert_eq!(offset(60., 20., 120., true), px(20.));
        assert_eq!(offset(60., 0., 20., false), px(0.));
    }
}
