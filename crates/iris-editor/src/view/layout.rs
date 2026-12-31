//! Shaping, wrapping and scrolling. Only lines near the viewport are shaped.
use super::Editor;
use crate::{
    markdown::{self, Class, Link, Tone},
    model::Selection,
};
use gpui::{
    Bounds, Font, FontStyle, FontWeight, Pixels, Point, RenderImage, SharedString, Size,
    StrikethroughStyle, TextRun, UnderlineStyle, Window, WrappedLine, point, px, size,
};
use std::{ops::Range, rc::Rc, sync::Arc};

/// Pictures stay small enough to write around.
const PICTURE: Size<Pixels> = size(px(320.), px(240.));
/// Space above and below a picture.
const PICTURE_GAP: Pixels = px(4.);

/// First visible line and how much of it has scrolled past the top edge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Top {
    pub line: usize,
    pub offset: Pixels,
}

/// One text line, broken into the rows it wraps to. Every column counts the
/// source, including the parts that are not drawn.
pub(super) struct Line {
    pub index: usize,
    /// Offset of the line in the text.
    pub start: usize,
    pub len: usize,
    /// Column where each row starts.
    pub rows: Vec<usize>,
    pub links: Vec<Link>,
    /// Columns of the links drawn as small tags.
    pub tags: Vec<Range<usize>>,
    /// Columns that are not drawn, sorted.
    hidden: Vec<Range<usize>>,
    /// Drawn in place of a line that holds nothing else.
    pub picture: Option<(Arc<RenderImage>, Size<Pixels>)>,
    pub shaped: WrappedLine,
}

/// What the last frame showed, for the mouse and input methods.
pub(super) struct Frame {
    pub bounds: Bounds<Pixels>,
    pub text: Bounds<Pixels>,
    pub lines: Vec<(Rc<Line>, Pixels)>,
    pub thumb: Option<Bounds<Pixels>>,
}

impl Line {
    fn row_end(&self, row: usize) -> usize {
        self.rows.get(row + 1).copied().unwrap_or(self.len)
    }

    /// Index in the drawn text.
    fn shown(&self, column: usize) -> usize {
        let before = |range: &Range<usize>| range.end.min(column).saturating_sub(range.start);
        column - self.hidden.iter().map(before).sum::<usize>()
    }

    /// Column of an index in the drawn text, past anything hidden there.
    fn column(&self, shown: usize) -> usize {
        column(&self.hidden, shown)
    }

    pub fn row_of(&self, column: usize) -> usize {
        self.rows.partition_point(|start| *start <= column) - 1
    }

    pub fn x(&self, row: usize, column: usize) -> Pixels {
        if let Some((_, size)) = &self.picture {
            return if column > 0 { size.width } else { px(0.) };
        }
        let layout = &self.shaped.unwrapped_layout;
        layout.x_for_index(self.shown(column)) - layout.x_for_index(self.shown(self.rows[row]))
    }

    pub fn height(&self, line_height: Pixels) -> Pixels {
        self.row_height(line_height) * self.rows.len()
    }

    pub fn row_height(&self, line_height: Pixels) -> Pixels {
        self.picture.as_ref().map_or(line_height, |(_, size)| {
            line_height.max(size.height + PICTURE_GAP * 2.)
        })
    }

    pub fn picture_bounds(&self, origin: Point<Pixels>) -> Option<Bounds<Pixels>> {
        let (_, size) = self.picture.as_ref()?;
        Some(Bounds::new(point(origin.x, origin.y + PICTURE_GAP), *size))
    }

    /// Rectangles behind part of the line. `past_end` marks the line break.
    pub fn cover(
        &self,
        range: Range<usize>,
        past_end: bool,
        origin: Point<Pixels>,
        line_height: Pixels,
    ) -> Vec<Bounds<Pixels>> {
        let line_height = self.row_height(line_height);
        let mut found = Vec::new();
        for row in 0..self.rows.len() {
            let (start, end) = (self.rows[row], self.row_end(row));
            let (from, to) = (range.start.max(start), range.end.min(end));
            let last = row + 1 == self.rows.len();
            if from > to || (from == to && !(last && past_end)) {
                continue;
            }
            let x = self.x(row, from);
            let mut width = self.x(row, to) - x;
            if last && past_end {
                width += px(6.);
            }
            found.push(Bounds::new(
                point(origin.x + x, origin.y + line_height * row),
                size(width, line_height),
            ));
        }
        found
    }
}

fn column(hidden: &[Range<usize>], shown: usize) -> usize {
    let mut column = shown;
    for range in hidden {
        if range.start <= column {
            column += range.len();
        }
    }
    column
}

/// What is left of a range once the hidden parts are gone.
fn visible(range: Range<usize>, hidden: &[Range<usize>]) -> usize {
    let covered = |h: &Range<usize>| {
        h.end
            .min(range.end)
            .saturating_sub(h.start.max(range.start))
    };
    range.len() - hidden.iter().map(covered).sum::<usize>()
}

fn fit(image: &RenderImage, wrap: Pixels) -> Size<Pixels> {
    let whole = image.size(0);
    let (w, h) = (whole.width.0.max(1) as f32, whole.height.0.max(1) as f32);
    let scale = (PICTURE.width.min(wrap) / px(w))
        .min(PICTURE.height / px(h))
        .min(1.);
    size(px(w * scale).round(), px(h * scale).round())
}

impl Editor {
    pub(super) fn shape(&self, index: usize, window: &Window) -> Rc<Line> {
        let range = self.model.line_range(index);
        let text = &self.model.text()[range.clone()];
        let kind = self.model.kind(index);
        let mut links = Vec::new();
        if self.model.multiline && !kind.is_code() {
            links = markdown::links(text);
            if let Some(find) = &self.find_links {
                links.extend(find(text).into_iter().filter(|link| {
                    link.range.end <= text.len()
                        && text.is_char_boundary(link.range.start)
                        && text.is_char_boundary(link.range.end)
                }));
            }
        }
        let atoms = self.model.atoms(index);
        let mut hidden: Vec<Range<usize>> = atoms
            .iter()
            .map(|atom| atom.hidden.start - range.start..atom.hidden.end - range.start)
            .collect();
        let tags: Vec<Range<usize>> = atoms
            .iter()
            .filter(|atom| !atom.is_picture)
            .map(|atom| atom.tag().start - range.start..atom.tag().end - range.start)
            .collect();
        let mut picture = None;
        if let [atom] = &atoms[..]
            && atom.is_picture
            && atom.range == range
            && let Some(image) = self.pictures.get(&atom.target)
        {
            picture = Some((image.clone(), fit(image, self.wrap)));
            hidden.clear();
            hidden.push(0..text.len());
        }
        let classes = if self.model.multiline {
            markdown::runs(text, kind, &links, &tags)
        } else {
            vec![(text.len(), Class::default())]
        };
        let marks: Vec<Range<usize>> = self
            .model
            .marks()
            .iter()
            .filter(|mark| mark.start <= range.end && range.start <= mark.end)
            .map(|mark| {
                mark.start.saturating_sub(range.start)..mark.end.min(range.end) - range.start
            })
            .collect();
        let mut runs = Vec::new();
        let mut at = 0;
        for (len, class) in classes {
            let end = at + len;
            while at < end {
                let marked = marks.iter().any(|m| m.contains(&at));
                let next = marks
                    .iter()
                    .flat_map(|m| [m.start, m.end])
                    .filter(|edge| *edge > at)
                    .min()
                    .unwrap_or(end)
                    .min(end);
                let shown = visible(at..next, &hidden);
                if shown > 0 {
                    runs.push(self.run(shown, class, marked));
                }
                at = next;
            }
        }
        let mut drawn = String::with_capacity(text.len());
        let mut from = 0;
        for range in &hidden {
            drawn.push_str(&text[from..range.start]);
            from = range.end;
        }
        drawn.push_str(&text[from..]);
        let shaped = window
            .text_system()
            .shape_text(
                SharedString::from(drawn),
                self.style.size,
                &runs,
                self.model.multiline.then_some(self.wrap),
                None,
            )
            .ok()
            .and_then(|lines| lines.into_iter().next())
            .unwrap_or_default();
        let mut rows = vec![0];
        rows.extend(
            shaped
                .wrap_boundaries()
                .iter()
                .map(|edge| shaped.runs()[edge.run_ix].glyphs[edge.glyph_ix].index)
                .map(|shown| column(&hidden, shown)),
        );
        rows.dedup();
        Rc::new(Line {
            index,
            start: range.start,
            len: range.len(),
            rows,
            links,
            tags,
            hidden,
            picture,
            shaped,
        })
    }

    fn run(&self, len: usize, class: Class, marked: bool) -> TextRun {
        let style = &self.style;
        let color = match class.tone {
            Tone::Text => style.text,
            Tone::Dim => style.dim,
            Tone::Code => style.code,
            Tone::Link => style.link,
            Tone::Clear => gpui::transparent_black(),
        };
        TextRun {
            len,
            font: Font {
                weight: if class.bold {
                    FontWeight::SEMIBOLD
                } else {
                    style.font.weight
                },
                style: if class.italic {
                    FontStyle::Italic
                } else {
                    style.font.style
                },
                ..style.font.clone()
            },
            color,
            background_color: None,
            underline: marked.then_some(UnderlineStyle {
                thickness: px(1.),
                color: Some(style.caret),
                wavy: false,
            }),
            strikethrough: class.strike.then_some(StrikethroughStyle {
                thickness: px(1.),
                color: Some(color),
            }),
        }
    }

    /// Offset nearest to a horizontal position inside a row. The end of a
    /// wrapped row belongs to the next one, so stop one character short.
    /// `back` picks the start of a concealed link instead of its end.
    pub(super) fn hit(&self, line: &Line, row: usize, x: Pixels, back: bool) -> usize {
        if let Some((_, size)) = &line.picture {
            let past = x > size.width / 2.;
            return line.start + if past { line.len } else { 0 };
        }
        let layout = &line.shaped.unwrapped_layout;
        let start = line.rows[row];
        let end = self.row_last(line, row);
        let shown =
            layout.closest_index_for_x(layout.x_for_index(line.shown(start)) + x.max(px(0.)));
        let column = line.column(shown).clamp(start, end);
        self.model.clear(self.model.snap(line.start + column), back)
    }

    fn row_last(&self, line: &Line, row: usize) -> usize {
        let end = line.row_end(row);
        if row + 1 == line.rows.len() {
            end
        } else {
            let last = self.model.previous_grapheme(line.start + end);
            let last = self
                .model
                .clear(last, true)
                .max(line.start + line.rows[row]);
            last - line.start
        }
    }

    fn locate(&self, at: usize, window: &Window) -> (Rc<Line>, usize, usize) {
        let line = self.shape(self.model.line_of(at), window);
        let column = at - line.start;
        let row = line.row_of(column);
        (line, row, column)
    }

    /// Move by rows and remember the column across shorter rows.
    pub(super) fn vertical(&self, from: &Selection, rows: isize, window: &Window) -> Selection {
        let (mut line, mut row, column) = self.locate(from.head, window);
        let goal = from.goal.map_or_else(|| line.x(row, column), px);
        for _ in 0..rows.unsigned_abs() {
            if rows > 0 && row + 1 < line.rows.len() {
                row += 1;
            } else if rows < 0 && row > 0 {
                row -= 1;
            } else {
                let next = if rows > 0 {
                    self.model.next_line(line.index)
                } else {
                    self.model.previous_line(line.index)
                };
                let Some(next) = next else {
                    let edge = if rows > 0 { line.start + line.len } else { 0 };
                    return Selection::caret(edge);
                };
                line = self.shape(next, window);
                row = if rows > 0 { 0 } else { line.rows.len() - 1 };
            }
        }
        let mut to = Selection::caret(self.hit(&line, row, goal, rows < 0));
        to.goal = Some(goal.as_f32());
        to
    }

    /// First press stops at the row, or at the text after the indent. The
    /// second one goes all the way.
    pub(super) fn row_edge(&self, at: usize, end: bool, window: &Window) -> usize {
        let (line, row, column) = self.locate(at, window);
        if end {
            let last = self.row_last(&line, row);
            return line.start + if column == last { line.len } else { last };
        }
        if row > 0 && column != line.rows[row] {
            return line.start + line.rows[row];
        }
        let text = self.model.line(line.index);
        let indent = text.len() - text.trim_start().len();
        line.start + if column == indent { 0 } else { indent }
    }

    // Scrolling

    pub(super) fn scroll_by(&mut self, down: Pixels, height: Pixels, window: &Window) {
        self.top.offset += down;
        self.settle(height, window);
    }

    /// Keep the top inside the document and point it at a visible line.
    pub(super) fn settle(&mut self, height: Pixels, window: &Window) {
        let line_height = self.style.line_height;
        let mut top = self.top;
        top.line = top.line.min(self.model.last_line());
        while self.model.is_hidden(top.line) {
            top.line -= 1;
        }
        while top.offset < px(0.) {
            let Some(previous) = self.model.previous_line(top.line) else {
                top.offset = px(0.);
                break;
            };
            top.line = previous;
            top.offset += self.shape(previous, window).height(line_height);
        }
        loop {
            let tall = self.shape(top.line, window).height(line_height);
            if top.offset < tall {
                break;
            }
            let Some(next) = self.model.next_line(top.line) else {
                break;
            };
            top.line = next;
            top.offset -= tall;
        }
        let limit = self.lowest(height, window);
        if (top.line, top.offset) > (limit.line, limit.offset) {
            top = limit;
        }
        self.top = top;
    }

    /// The furthest the text scrolls: a few empty rows below the last line.
    fn lowest(&self, height: Pixels, window: &Window) -> Top {
        let line_height = self.style.line_height;
        let mut line = self.model.last_line();
        let mut filled = px(0.);
        let room = (height - line_height * 4.).max(line_height);
        loop {
            filled += self.shape(line, window).height(line_height);
            if filled > height {
                return Top {
                    line,
                    offset: (filled - room).max(px(0.)),
                }
                .walk(self, window);
            }
            match self.model.previous_line(line) {
                Some(previous) => line = previous,
                None => return Top::default(),
            }
        }
    }

    pub(super) fn reveal_caret(&mut self, height: Pixels, window: &Window) {
        let line_height = self.style.line_height;
        let (line, row, _) = self.locate(self.model.primary().head, window);
        let row_height = line.row_height(line_height);
        let above = Top {
            line: line.index,
            offset: row_height * row,
        };
        if (above.line, above.offset) <= (self.top.line, self.top.offset) {
            self.top = above;
            return;
        }
        // Walk down from the top until the caret or the bottom edge.
        let mut y = -self.top.offset;
        let mut at = self.top.line;
        while at != line.index && y < height * 2. {
            y += self.shape(at, window).height(line_height);
            match self.model.next_line(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        let bottom = y + row_height * (row + 1);
        if at == line.index && bottom <= height {
            return;
        }
        // A far jump lands in the middle, a near one just at the edge.
        let far = at != line.index || bottom > height * 1.5;
        self.top = above;
        let back = if far {
            height / 2.
        } else {
            (height - row_height).max(px(0.))
        };
        self.scroll_by(-back, height, window);
    }
}

impl Top {
    /// Turn an offset longer than its line into a later line.
    fn walk(mut self, editor: &Editor, window: &Window) -> Self {
        loop {
            let tall = editor
                .shape(self.line, window)
                .height(editor.style.line_height);
            match editor.model.next_line(self.line) {
                Some(next) if self.offset >= tall => {
                    self.line = next;
                    self.offset -= tall;
                }
                _ => return self,
            }
        }
    }
}
