//! Shaping, wrapping and scrolling. Only lines near the viewport are shaped,
//! and recently shaped lines are reused across frames.
use super::Editor;
use crate::{
    markdown::{self, Class, LineKind, Link, Tone},
    model::Selection,
};
use gpui::{
    Bounds, FontStyle, FontWeight, Pixels, Point, RenderImage, ShapedLine, Size,
    StrikethroughStyle, TextRun, UnderlineStyle, Window, WrappedLine, point, px, size,
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    ops::{Deref, Range},
    rc::Rc,
    sync::Arc,
};

const PICTURE: Size<Pixels> = size(px(720.), px(480.));
const PICTURE_GAP: Pixels = px(4.);
pub(super) const CACHE_GEN: usize = 256;

/// First visible line and how much of it has scrolled past the top edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, PartialOrd)]
pub(super) struct Top {
    pub line: usize,
    pub offset: Pixels,
}

impl Top {
    pub fn new(line: usize, offset: Pixels) -> Self {
        Self { line, offset }
    }
}

/// Content-keyed, line-relative shaped layout cached across frames.
pub(super) struct LineLayout {
    text: String,
    kind: LineKind,
    marks: Vec<Range<usize>>,
    pub rows: Vec<usize>,
    pub links: Vec<Link>,
    hidden: Vec<Range<usize>>,
    scale: f32,
    pub picture: Option<(Arc<RenderImage>, Size<Pixels>)>,
    pub shaped: WrappedLine,
}

/// One text line, broken into the rows it wraps to.
pub(super) struct Line {
    pub index: usize,
    pub start: usize,
    layout: Rc<LineLayout>,
}

impl Deref for Line {
    type Target = LineLayout;
    fn deref(&self) -> &Self::Target {
        &self.layout
    }
}

/// Bounded 2-generation cache of shaped lines and static chrome glyphs.
#[derive(Default)]
pub(super) struct LineCache {
    hot: HashMap<u64, Rc<LineLayout>>,
    cold: HashMap<u64, Rc<LineLayout>>,
    pub labels: HashMap<(u8, usize), ShapedLine>,
}

impl LineCache {
    fn get(
        &mut self,
        key: u64,
        text: &str,
        kind: LineKind,
        marks: &[Range<usize>],
    ) -> Option<Rc<LineLayout>> {
        let eq = |e: &Rc<LineLayout>| e.kind == kind && e.text == text && e.marks == marks;
        if let Some(e) = self.hot.get(&key).filter(|e| eq(e)) {
            return Some(Rc::clone(e));
        }
        let e = self.cold.remove(&key).filter(|e| eq(e))?;
        self.insert(key, Rc::clone(&e));
        Some(e)
    }

    fn insert(&mut self, key: u64, layout: Rc<LineLayout>) {
        if self.hot.len() >= CACHE_GEN {
            self.cold = std::mem::take(&mut self.hot);
        }
        self.hot.insert(key, layout);
    }
}

/// What the last frame showed, for the mouse and input methods.
pub(super) struct Frame {
    pub bounds: Bounds<Pixels>,
    pub text: Bounds<Pixels>,
    pub lines: Vec<(Rc<Line>, Pixels)>,
    pub thumb: Option<Bounds<Pixels>>,
}

impl Line {
    pub fn len(&self) -> usize {
        self.text.len()
    }
    fn row_end(&self, row: usize) -> usize {
        self.rows.get(row + 1).copied().unwrap_or(self.len())
    }
    fn shown(&self, col: usize) -> usize {
        visible(0..col, &self.hidden)
    }
    pub fn row_of(&self, col: usize) -> usize {
        self.rows.partition_point(|s| *s <= col) - 1
    }
    pub fn height(&self, lh: Pixels) -> Pixels {
        self.row_height(lh) * self.rows.len()
    }
    pub fn row_height(&self, lh: Pixels) -> Pixels {
        self.picture
            .as_ref()
            .map_or((lh * self.scale).round(), |(_, s)| {
                lh.max(s.height + PICTURE_GAP * 2.)
            })
    }
    pub fn picture_bounds(&self, origin: Point<Pixels>) -> Option<Bounds<Pixels>> {
        self.picture
            .as_ref()
            .map(|(_, s)| Bounds::new(point(origin.x, origin.y + PICTURE_GAP), *s))
    }

    pub fn x(&self, row: usize, col: usize) -> Pixels {
        if let Some((_, size)) = &self.picture {
            return if col > 0 { size.width } else { px(0.) };
        }
        let l = &self.shaped.unwrapped_layout;
        l.x_for_index(self.shown(col)) - l.x_for_index(self.shown(self.rows[row]))
    }

    /// Rectangles behind part of the line. `past_end` marks the line break.
    pub fn cover(
        &self,
        range: Range<usize>,
        past_end: bool,
        origin: Point<Pixels>,
        lh: Pixels,
    ) -> Vec<Bounds<Pixels>> {
        let lh = self.row_height(lh);
        let mut found = Vec::new();
        for (row, &start) in self.rows.iter().enumerate() {
            let (from, to) = (range.start.max(start), range.end.min(self.row_end(row)));
            let tail = past_end && row + 1 == self.rows.len();
            if from < to || (from == to && tail) {
                let x = self.x(row, from);
                let w = self.x(row, to) - x + if tail { px(6.) } else { px(0.) };
                let pt = point(origin.x + x, origin.y + lh * row);
                found.push(Bounds::new(pt, size(w, lh)));
            }
        }
        found
    }
}

fn column(hidden: &[Range<usize>], mut col: usize) -> usize {
    for r in hidden {
        if r.start <= col {
            col += r.len();
        }
    }
    col
}

fn visible(range: Range<usize>, hidden: &[Range<usize>]) -> usize {
    let (mut skip, lo, hi) = (0, range.start, range.end);
    for h in hidden {
        skip += h.end.min(hi).saturating_sub(h.start.max(lo));
    }
    range.len() - skip
}

fn heading_scale(kind: LineKind, first: f32) -> f32 {
    match kind {
        LineKind::Heading(1) => first,
        LineKind::Heading(2) => 1. + (first - 1.) * 0.5,
        LineKind::Heading(3) => 1. + (first - 1.) * 0.25,
        _ => 1.,
    }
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
    fn line_height(&self, line: usize, w: &Window) -> Pixels {
        self.shape(line, w).height(self.style.line_height)
    }

    pub(super) fn shape(&self, index: usize, window: &Window) -> Rc<Line> {
        let range = self.model.line_range(index);
        let (text, kind) = (&self.model.text[range.clone()], self.model.kinds[index]);
        let mut marks = Vec::new();
        if !self.model.marks.is_empty() {
            let lo = self.model.marks.partition_point(|m| m.end < range.start);
            for m in &self.model.marks[lo..] {
                if m.start > range.end {
                    break;
                }
                marks.push(m.start.saturating_sub(range.start)..m.end.min(range.end) - range.start);
            }
        }
        let mut h = DefaultHasher::new();
        (kind, text, &marks).hash(&mut h);
        let key = h.finish();
        let make = |layout| {
            Rc::new(Line {
                index,
                start: range.start,
                layout,
            })
        };
        if let Some(layout) = self.cache.borrow_mut().get(key, text, kind, &marks) {
            return make(layout);
        }

        let mut links = Vec::new();
        if self.model.multiline && !kind.is_code() {
            links = markdown::links(text);
            if let Some(find) = &self.find_links {
                let ok =
                    |l: &Link| l.range.start <= l.range.end && text.get(l.range.clone()).is_some();
                links.extend(find(text).into_iter().filter(ok));
            }
        }
        let atoms = self.model.atoms(index);
        let (mut hidden, mut tags) = (Vec::with_capacity(atoms.len()), Vec::new());
        for a in &atoms {
            // The opening bracket would indent the label.
            if !a.is_picture {
                hidden.push(a.range.start - range.start..a.range.start - range.start + 1);
            }
            hidden.push(a.hidden.start - range.start..a.hidden.end - range.start);
            if !a.is_picture {
                tags.push(a.range.start - range.start..a.hidden.start - range.start);
            }
        }
        let scale = heading_scale(kind, self.style.heading);
        let mut picture = None;
        if let [atom] = &atoms[..]
            && atom.is_picture
            && atom.range == range
            && let Some(image) = self.pictures.get(&atom.target)
        {
            picture = Some((image.clone(), fit(image, self.wrap)));
            hidden[0] = 0..text.len();
        }

        let (shaped, rows) = if picture.is_some() {
            (WrappedLine::default(), vec![0])
        } else {
            let classes = if self.model.multiline {
                markdown::runs(text, kind, &links, &tags)
            } else {
                vec![(text.len(), Class::default())]
            };
            let (mut runs, mut at) = (Vec::with_capacity(classes.len()), 0);
            for (len, class) in classes {
                let end = at + len;
                while at < end {
                    let marked = marks.iter().any(|m| m.contains(&at));
                    let mut next = end;
                    for e in marks.iter().flat_map(|m| [m.start, m.end]) {
                        if e > at && e < next {
                            next = e;
                        }
                    }
                    let shown = visible(at..next, &hidden);
                    if shown > 0 {
                        runs.push(self.run(shown, class, marked));
                    }
                    at = next;
                }
            }
            let (mut drawn, mut from) = (String::with_capacity(text.len()), 0);
            for r in &hidden {
                drawn.push_str(&text[from..r.start]);
                from = r.end;
            }
            drawn.push_str(&text[from..]);
            let wrap = self.model.multiline.then_some(self.wrap);
            let ts = window.text_system();
            let shaped = ts
                .shape_text(drawn.into(), self.style.size * scale, &runs, wrap, None)
                .ok()
                .and_then(|v| v.into_iter().next())
                .unwrap_or_default();
            let mut rows = vec![0];
            for e in shaped.wrap_boundaries() {
                let idx = shaped.runs()[e.run_ix].glyphs[e.glyph_ix].index;
                rows.push(column(&hidden, idx));
            }
            rows.dedup();
            (shaped, rows)
        };
        let layout = Rc::new(LineLayout {
            text: text.to_owned(),
            kind,
            marks,
            rows,
            links,
            hidden,
            scale,
            picture,
            shaped,
        });
        self.cache.borrow_mut().insert(key, Rc::clone(&layout));
        make(layout)
    }

    fn run(&self, len: usize, class: Class, marked: bool) -> TextRun {
        let s = &self.style;
        let color = match class.tone {
            Tone::Text => s.text,
            Tone::Dim => s.dim,
            Tone::Code => s.code,
            Tone::Link => s.link,
            Tone::Clear => gpui::transparent_black(),
        };
        let mut font = match class.tone {
            Tone::Code => s.code_font.clone(),
            _ => s.font.clone(),
        };
        if class.bold {
            font.weight = FontWeight::SEMIBOLD;
        }
        if class.italic {
            font.style = FontStyle::Italic;
        }
        TextRun {
            len,
            font,
            color,
            underline: marked.then(|| UnderlineStyle {
                thickness: px(1.),
                color: Some(s.caret),
                ..Default::default()
            }),
            strikethrough: class.strike.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: Some(color),
            }),
            ..Default::default()
        }
    }

    /// Offset nearest to a horizontal position inside a row.
    pub(super) fn hit(&self, line: &Line, row: usize, x: Pixels, back: bool) -> usize {
        if let Some((_, size)) = &line.picture {
            return line.start + if x > size.width / 2. { line.len() } else { 0 };
        }
        let layout = &line.shaped.unwrapped_layout;
        let (start, end) = (line.rows[row], self.row_last(line, row));
        let shown =
            layout.closest_index_for_x(layout.x_for_index(line.shown(start)) + x.max(px(0.)));
        let col = column(&line.hidden, shown).clamp(start, end);
        self.model.clear(self.model.snap(line.start + col), back)
    }

    fn row_last(&self, line: &Line, row: usize) -> usize {
        let end = line.row_end(row);
        if row + 1 == line.rows.len() {
            return end;
        }
        let last = self.model.previous_grapheme(line.start + end);
        self.model
            .clear(last, true)
            .max(line.start + line.rows[row])
            - line.start
    }

    fn locate(&self, at: usize, w: &Window) -> (Rc<Line>, usize, usize) {
        let line = self.shape(self.model.line_of(at), w);
        let col = at - line.start;
        (line.clone(), line.row_of(col), col)
    }

    /// Move by rows and remember the column across shorter rows.
    pub(super) fn vertical(&self, from: &Selection, rows: isize, w: &Window) -> Selection {
        let (mut line, mut row, col) = self.locate(from.head, w);
        let (goal, down) = (from.goal.map_or_else(|| line.x(row, col), px), rows > 0);
        for _ in 0..rows.unsigned_abs() {
            if down && row + 1 < line.rows.len() {
                row += 1;
            } else if !down && row > 0 {
                row -= 1;
            } else {
                let next = if down {
                    self.model.next_line(line.index)
                } else {
                    self.model.previous_line(line.index)
                };
                let Some(next) = next else {
                    return Selection::caret(if down { line.start + line.len() } else { 0 });
                };
                line = self.shape(next, w);
                row = if down { 0 } else { line.rows.len() - 1 };
            }
        }
        Selection {
            goal: Some(goal.as_f32()),
            ..Selection::caret(self.hit(&line, row, goal, !down))
        }
    }

    /// First press stops at the row or indent; second goes all the way.
    pub(super) fn row_edge(&self, at: usize, end: bool, w: &Window) -> usize {
        let (line, row, col) = self.locate(at, w);
        if end {
            let e = self
                .model
                .clear(line.start + self.row_last(&line, row), false);
            return if at == e { line.start + line.len() } else { e };
        }
        if row > 0 {
            let s = self.model.clear(line.start + line.rows[row], true);
            if at != s {
                return s;
            }
        }
        let t = self.model.line(line.index);
        let indent = t.len() - t.trim_start().len();
        line.start + if col == indent { 0 } else { indent }
    }

    pub(super) fn scroll_by(&mut self, down: Pixels, height: Pixels, w: &Window) {
        self.top.offset += down;
        self.settle(height, w);
    }

    fn advance_top(&self, mut top: Top, w: &Window) -> Top {
        loop {
            let tall = self.line_height(top.line, w);
            match self.model.next_line(top.line) {
                Some(next) if top.offset >= tall => top = Top::new(next, top.offset - tall),
                _ => return top,
            }
        }
    }

    /// Keep the top inside the document and point it at a visible line.
    pub(super) fn settle(&mut self, height: Pixels, w: &Window) {
        let lh = self.style.line_height;
        let mut top = self.top;
        top.line = top.line.min(self.model.last_line());
        if let Some(r) = self.model.hidden_at(top.line) {
            top.line = r.start - 1;
        }
        while top.offset < px(0.) {
            let Some(prev) = self.model.previous_line(top.line) else {
                top.offset = px(0.);
                break;
            };
            top = Top::new(prev, top.offset + self.line_height(prev, w));
        }
        top = self.advance_top(top, w);
        let max_lines = (height / lh.max(px(1.))).ceil().max(0.) as usize + 1;
        let last_v = self.model.visible_index(self.model.last_line());
        if last_v.saturating_sub(self.model.visible_index(top.line)) <= max_lines {
            let limit = self.lowest(height, w);
            if top > limit {
                top = limit;
            }
        }
        self.top = top;
    }

    /// The furthest the text scrolls: a few empty rows below the last line.
    fn lowest(&self, height: Pixels, w: &Window) -> Top {
        let lh = self.style.line_height;
        let (mut line, mut filled, room) =
            (self.model.last_line(), px(0.), (height - lh * 4.).max(lh));
        loop {
            filled += self.line_height(line, w);
            if filled > height {
                return self.advance_top(Top::new(line, (filled - room).max(px(0.))), w);
            }
            let Some(prev) = self.model.previous_line(line) else {
                return Top::default();
            };
            line = prev;
        }
    }

    pub(super) fn reveal_caret(&mut self, height: Pixels, w: &Window) {
        let (line, row, _) = self.locate(self.model.primary().head, w);
        let rh = line.row_height(self.style.line_height);
        let above = Top::new(line.index, rh * row);
        if above <= self.top {
            self.top = above;
            return;
        }
        let (mut y, mut at) = (-self.top.offset, self.top.line);
        while at != line.index && y < height * 2. {
            y += self.line_height(at, w);
            let Some(next) = self.model.next_line(at) else {
                break;
            };
            at = next;
        }
        let bottom = y + rh * (row + 1);
        if at == line.index && bottom <= height {
            return;
        }
        let back = if at != line.index || bottom > height * 1.5 {
            height / 2.
        } else {
            (height - rh).max(px(0.))
        };
        self.top = above;
        self.scroll_by(-back, height, w);
    }
}
