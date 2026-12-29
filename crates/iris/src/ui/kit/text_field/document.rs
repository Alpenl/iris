//! The note document editor: Markdown styling, pictures and folding.
//! All selection, IME geometry and hit testing use the same wrapped glyph positions.
use super::super::text_buffer::markdown::{Align, Crop, Frame, Projection, Style, read_jpeg};
use super::*;
use gpui::WrappedLine;
use std::{path::PathBuf, sync::Arc};

#[derive(Clone, PartialEq)]
struct RichLayoutKey {
    instance_id: u64,
    revision: u64,
    marked: Option<Range<usize>>,
    marked_text: Option<String>,
    resize: Option<(usize, u8)>,
    cropping: Option<usize>,
    width: Pixels,
    gutter: Pixels,
    scale: f32,
    font: Font,
    size: Pixels,
    lh: Pixels,
    colors: [Rgba; 3],
}

/// The glyphs and the source mapping that produced them always travel together.
pub(super) struct Paragraphs {
    key: RichLayoutKey,
    projection: Option<Rc<Projection>>,
    rows: Vec<Paragraph>,
    height: Pixels,
}

impl Paragraphs {
    fn matches(&self, key: &RichLayoutKey, view: &Option<Rc<Projection>>) -> bool {
        &self.key == key
            && match (&self.projection, view) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

// Callers walk forward through rows or blocks. Keep a crossing inline code
// span for the next row and return coordinates relative to this slice.
fn styles_in<'a>(
    styles: &mut &'a [(Range<usize>, Style)],
    span: Range<usize>,
) -> impl Iterator<Item = (Range<usize>, Style)> + 'a {
    while styles.first().is_some_and(|(r, _)| r.end <= span.start) {
        *styles = &styles[1..];
    }
    styles
        .iter()
        .take_while(move |(r, _)| r.start < span.end)
        .map(move |(r, style)| {
            let mut s = *style;
            if r.start < span.start {
                s.heading = 0;
            }
            (
                r.start.saturating_sub(span.start)..r.end.min(span.end) - span.start,
                s,
            )
        })
}

impl RichLayoutKey {
    fn runs(&self, styles: &mut &[(Range<usize>, Style)], span: Range<usize>) -> Vec<TextRun> {
        let [text, dim, accent] = self.colors;
        let len = span.len();
        if styles.is_empty() || self.marked.is_some() {
            return build_text_runs(len, self.marked.clone(), self.font.clone(), text, accent);
        }
        let base = build_text_runs(len, None, self.font.clone(), text, accent).remove(0);
        let mut runs = Vec::new();
        let mut last = 0;
        for (r, style) in styles_in(styles, span) {
            if r.start < last {
                continue;
            }
            if last < r.start {
                runs.push(TextRun {
                    len: r.start - last,
                    ..base.clone()
                });
            }
            let mut run = TextRun {
                len: r.len(),
                ..base.clone()
            };
            if style.bold {
                run.font.weight = gpui::FontWeight::BOLD;
            }
            if style.italic {
                run.font.style = gpui::FontStyle::Italic;
            }
            if style.strike {
                run.strikethrough = Some(gpui::StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                });
            }
            if style.code {
                run.font.family = "monospace".into();
            }
            if style.accent || (style.code && !style.muted) {
                run.color = accent.into();
            } else if style.muted {
                run.color = dim.into();
            }
            runs.push(run);
            last = r.end;
        }
        if last < len {
            runs.push(TextRun {
                len: len - last,
                ..base
            });
        }
        runs
    }

    fn lines(
        &self,
        system: &gpui::WindowTextSystem,
        shown: &str,
        view: Option<&Projection>,
        previous: Option<&Paragraphs>,
    ) -> gpui::Result<Vec<Paragraph>> {
        let frames = view.map_or(&[][..], |v| v.frames.as_slice());
        let lh = self.lh;
        let frame_height = (self.width - px(5.)).max(px(1.)) * 0.5625;
        let push =
            |rows: &mut Vec<Paragraph>, line: Rc<WrappedLine>, clock: Option<Rc<WrappedLine>>| {
                let (offset, top) = rows
                    .last()
                    .map_or((0, px(0.)), |r| (r.offset + r.len() + 1, r.top + r.height));
                let frame = frames
                    .binary_search_by_key(&offset, |f| f.offset)
                    .ok()
                    .map(|i| {
                        let mut f = frames[i].clone();
                        if let Some((_, pct)) = self.resize.filter(|(at, _)| *at == offset) {
                            f.picture.percent = pct
                        }
                        if self.cropping == Some(offset) {
                            f.picture.crop = Crop::default()
                        }
                        Box::new(f)
                    });
                let height = if let Some(image) = &frame {
                    let caption = if image.caption.is_empty() {
                        px(0.)
                    } else {
                        line.size(lh).height
                    };
                    let h = (frame_height * image.picture.crop.ratio()).min(px(480.))
                        * (image.picture.percent as f32 / 100.);
                    ((h + px(8.)) / lh).ceil().max(1.) * lh + caption
                } else {
                    line.size(lh).height
                };
                rows.push(Paragraph {
                    top,
                    offset,
                    line,
                    clock,
                    frame,
                    image_rect: Default::default(),
                    height,
                });
            };

        let styles = view.map_or(&[][..], |v| v.styles.as_slice());
        let headings = styles.iter().any(|(_, s)| s.heading > 0);
        let mut remaining = styles;
        let mut shape = |span: Range<usize>, out: &mut Vec<Paragraph>| -> gpui::Result<()> {
            let mut at = span.start;
            let runs = self.runs(&mut remaining, span.clone());
            let block = system.shape_text(
                SharedString::new(&shown[span]),
                self.size,
                &runs,
                Some(self.width),
                None,
            )?;
            out.reserve(block.len());
            for mut line in block {
                if headings
                    && let Ok(i) = styles.binary_search_by_key(&at, |(r, _)| r.start)
                    && let level @ 1.. = styles[i].1.heading
                {
                    let mut font = self.font.clone();
                    font.weight = gpui::FontWeight::BOLD;
                    let size = self.size
                        * match level {
                            1 => 1.36,
                            2 => 1.23,
                            _ => 1.1,
                        };
                    let runs =
                        build_text_runs(line.len(), None, font, self.colors[0], self.colors[2]);
                    if let Ok(mut shaped) =
                        system.shape_text(line.text.clone(), size, &runs, Some(self.width), None)
                        && let Some(heading) = shaped.pop()
                    {
                        line = heading;
                    }
                }
                let end = at + line.len();
                // A leading time link keeps its own glyphs and display offsets.
                // The rest of the paragraph wraps against the same left edge as
                // every ordinary paragraph, including when a cue wraps twice.
                let mut clock = None;
                if self.gutter > px(0.)
                    && let Ok(i) = styles.binary_search_by_key(&at, |(r, _)| r.start)
                    && let (range, style) = &styles[i]
                    && style.timestamp
                    && range.end <= end
                {
                    let clock_runs = self.runs(&mut &styles[i..], range.clone());
                    let stamp = system
                        .shape_text(
                            SharedString::new(&shown[range.clone()]),
                            self.size * 0.85,
                            &clock_runs,
                            None,
                            None,
                        )?
                        .pop();
                    if let Some(stamp) = stamp
                        && stamp.size(lh).width + px(8.) <= self.gutter
                    {
                        let rest = range.end..end;
                        let runs = self.runs(&mut &styles[i + 1..], rest.clone());
                        if let Some(body) = system
                            .shape_text(
                                SharedString::new(&shown[rest]),
                                self.size,
                                &runs,
                                Some(self.width),
                                None,
                            )?
                            .pop()
                        {
                            clock = Some(Rc::new(stamp));
                            line = body;
                        }
                    }
                }
                at = end + 1;
                push(out, Rc::new(line), clock);
            }
            Ok(())
        };

        // Revealing Markdown delimiters can shift byte offsets far beyond
        // the edited line. Only reuse glyphs, never a previous row's geometry.
        let mut start = 0;
        let mut out = Vec::new();
        if self.marked.is_none()
            && view.is_some()
            && let Some(old) = previous.filter(|p| p.key == *self)
            && let Some(prior) = &old.projection
        {
            out.reserve(old.rows.len());
            let mut at = 0;
            let mut current = styles;
            let mut original = prior.styles.as_slice();
            for (text, row) in shown.split('\n').zip(&old.rows) {
                let end = at + text.len();
                if prior.shown.get(row.offset..row.offset + row.len()) == Some(text)
                    && styles_in(&mut current, at..end).eq(styles_in(
                        &mut original,
                        row.offset..row.offset + text.len(),
                    ))
                {
                    if start < at {
                        shape(start..at - 1, &mut out)?;
                    }
                    push(&mut out, row.line.clone(), row.clock.clone());
                    start = end + 1;
                }
                at = end + 1;
            }
        }
        if start <= shown.len() {
            shape(start..shown.len(), &mut out)?;
        }
        Ok(out)
    }

    fn layout(
        self,
        system: &gpui::WindowTextSystem,
        fallback: &str,
        view: Option<Rc<Projection>>,
        previous: Option<&Paragraphs>,
    ) -> Paragraphs {
        let text = view.as_ref().map_or(fallback, |v| v.shown.as_str());
        let rows = self
            .lines(system, text, view.as_deref(), previous)
            .unwrap_or_default();
        Paragraphs {
            key: self,
            projection: view,
            height: rows.last().map_or(px(0.), |r| r.top + r.height),
            rows,
        }
    }
}

pub(in crate::ui) struct NoteFrame;
impl gpui::Asset for NoteFrame {
    type Source = (PathBuf, String, Crop);
    type Output = Option<Arc<gpui::RenderImage>>;
    fn load(
        (dir, key, crop): Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        cx.background_executor().spawn(async move {
            let bytes = read_jpeg(&dir.join(format!("{key}.jpg")), &key)?;
            let mut pixels = crop
                .apply(image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?)
                .thumbnail(800, 450)
                .to_rgba8();
            for p in pixels.pixels_mut() {
                p.0.swap(0, 2)
            }
            Some(Arc::new(gpui::RenderImage::new([image::Frame::new(
                pixels,
            )])))
        })
    }
}

struct Paragraph {
    offset: usize,
    top: Pixels,
    line: Rc<WrappedLine>,
    clock: Option<Rc<WrappedLine>>,
    frame: Option<Box<Frame>>,
    image_rect: std::cell::Cell<Option<Bounds<Pixels>>>,
    height: Pixels,
}
impl Paragraph {
    fn prefix(&self) -> usize {
        self.clock.as_ref().map_or(0, |clock| clock.len())
    }

    fn len(&self) -> usize {
        self.prefix() + self.line.len()
    }
}

impl Paragraphs {
    pub(super) fn index_at(&self, painted: &PaintedTextLayout, p: Point<Pixels>) -> usize {
        let local = p - painted.origin;
        let line_height = painted.line_height;
        let i = self
            .rows
            .partition_point(|row| row.top <= local.y)
            .saturating_sub(1);
        let Some(row) = self.rows.get(i) else {
            return 0;
        };
        if local.y < px(0.) {
            return 0;
        }
        if let Some(rect) = row.image_rect.get() {
            return if p.x < rect.origin.x {
                row.offset
            } else {
                row.offset + row.len()
            };
        }
        if local.y >= row.top + row.line.size(line_height).height {
            return row.offset + row.len();
        }
        if let Some(clock) = &row.clock
            && local.x < self.key.gutter
            && local.y < row.top + line_height
        {
            return row.offset
                + clock
                    .closest_index_for_position(
                        point(local.x.max(px(0.)), local.y - row.top),
                        line_height,
                    )
                    .unwrap_or_else(|i| i);
        }
        row.offset
            + row.prefix()
            + row
                .line
                .closest_index_for_position(
                    point((local.x - self.key.gutter).max(px(0.)), local.y - row.top),
                    line_height,
                )
                .unwrap_or_else(|i| i)
    }
    pub(super) fn position(&self, painted: &PaintedTextLayout, index: usize) -> Point<Pixels> {
        let i = self
            .rows
            .partition_point(|row| row.offset <= index)
            .saturating_sub(1);
        let Some(row) = self.rows.get(i) else {
            return painted.origin;
        };
        let index = index.saturating_sub(row.offset);
        let (line, index, indent) = match &row.clock {
            Some(clock) if index < clock.len() => (clock, index, px(0.)),
            _ => (
                &row.line,
                (index - row.prefix()).min(row.line.len()),
                self.key.gutter,
            ),
        };
        let local = line
            .position_for_index(index, painted.line_height)
            .unwrap_or_default();
        painted.origin + point(indent + local.x, row.top + local.y)
    }
}

impl PaintedTextLayout {
    fn document_for(&self, input: &TextInputState) -> Option<&Paragraphs> {
        let FieldLines::Document(doc) = &self.lines else {
            return None;
        };
        let area = input.area.as_ref()?;
        if area.instance_id != doc.key.instance_id
            || input.marked_range.is_some() != doc.key.marked.is_some()
            || !input.is_markdown()
            || area.source_mode
        {
            return None;
        }
        Some(doc)
    }

    pub(in crate::ui) fn projection(&self, input: &TextInputState) -> Option<&Projection> {
        // A matching label may hide a different timestamp or attachment.
        let revision = input.area.as_ref()?.revision;
        self.document_for(input)
            .filter(|doc| doc.key.revision == revision)?
            .projection
            .as_deref()
    }

    pub(in crate::ui) fn toggle_task(&self, input: &mut TextInputState, display: usize) -> bool {
        self.document_for(input)
            .and_then(|doc| doc.projection.as_deref())
            .is_some_and(|view| input.toggle_task(display, view))
    }

    pub(in crate::ui) fn frame_at(&self, p: Point<Pixels>) -> Option<usize> {
        let FieldLines::Document(doc) = &self.lines else {
            return None;
        };
        let rows = &doc.rows;
        let y = p.y - self.origin.y;
        let row = rows.get(rows.partition_point(|r| r.top <= y).checked_sub(1)?)?;
        row.image_rect.get()?.contains(&p).then_some(row.offset)
    }
    /// The display index one visual row or page away, or `from` outside a document.
    pub(in crate::ui) fn document_step(&self, from: usize, key: &str) -> usize {
        let FieldLines::Document(paragraphs) = &self.lines else {
            return from;
        };
        let rows = &paragraphs.rows;
        let mut p = paragraphs.position(self, from);
        let i = rows.partition_point(|r| r.offset <= from).saturating_sub(1);
        if let Some(row) = rows.get(i) {
            if key == "down"
                && row.frame.is_some()
                && p.y + self.line_height
                    >= self.origin.y + row.top + row.line.size(self.line_height).height
            {
                p.y += row.height - row.line.size(self.line_height).height;
            }
            if key == "up" && i > 0 && p.y == self.origin.y + row.top {
                let prev = &rows[i - 1];
                p.y -= prev.height - prev.line.size(self.line_height).height;
            }
        }
        let page = (self.bounds.size.height / self.line_height).floor().max(1.);
        match key {
            "up" => p.y -= self.line_height,
            "down" => p.y += self.line_height,
            "pageup" => p.y -= self.line_height * page,
            "pagedown" => p.y += self.line_height * page,
            "home" => p.x = self.origin.x,
            _ => p.x = self.origin.x + self.bounds.size.width,
        }
        p.y += self.line_height * 0.45;
        paragraphs.index_at(self, p)
    }
}
pub(super) fn render(
    model: &Entity<WindowShell>,
    snap: &TextFieldSnapshot,
    placeholder: SharedString,
    t: ThemeTokens,
    layout: Rc<RefCell<Option<PaintedTextLayout>>>,
    area: &super::super::text_buffer::AreaState,
    cx: &App,
) -> AnyElement {
    let font_size = (t.text_md + px(f32::from(area.zoom) * 2.)).max(px(10.));
    let rich = area.markdown && !area.source_mode;
    let expanded = rich && model.read(cx).page_open();
    let center = area.typewriter;
    let dim = area.paragraph_focus;
    let lh = px((f32::from(font_size) * if area.markdown { 1.7 } else { 1.5 }).ceil());
    let scroll = area.scroll.clone();
    let read_only = area.read_only;
    let empty = snap.is_empty;
    let shown = if empty {
        placeholder
    } else {
        snap.shown.clone()
    };
    let view = if empty { None } else { snap.projection.clone() };
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let stats = scroll.clone();
    let instance_id = area.instance_id;
    let revision = area.revision;
    let cache_id = snap
        .form_key_for_layout
        .clone()
        .map(|k| SharedString::from(format!("rich-layout-{k}")));
    let dir = area.attachments.clone();
    let marked = snap.marked_display.clone();
    let marked_text = snap.marked_text.clone();
    let caret = snap.caret_display;
    let sel = snap.sel_display.clone();
    let focused = snap.focused;
    let resize = model
        .read(cx)
        .text_inputs
        .active_drag
        .as_ref()
        .filter(|drag| drag.form_key == snap.form_key_for_layout)
        .and_then(|drag| drag.picture)
        .filter(|drag| {
            drag.crop.is_none() && drag.matches(area) && !sel.is_empty() && drag.offset == sel.start
        })
        .map(|drag| (drag.offset, drag.percent));
    let crop = area
        .crop
        .filter(|(offset, _)| *offset == sel.start && focused && !sel.is_empty());
    let cropping = crop.map(|(offset, _)| offset);
    let searching = area.searching;
    let key = snap.form_key_for_layout.clone();
    let layout_key = key.clone();
    let active = snap.active_layout.clone();
    let handle = snap.focus_handle.clone();
    let entity = model.clone();
    let layout_model = model.clone();
    canvas(
        move |bounds, w, cx| {
            let gutter = if expanded && bounds.size.width >= font_size * 32. {
                font_size * 5.5
            } else {
                px(0.)
            };
            let width = (bounds.size.width - gutter - px(5.)).max(px(1.));
            let font = w.text_style().font();
            let scale = w.scale_factor();
            let colors = [
                if empty { t.text_dim } else { t.text },
                t.text_dim,
                t.accent,
            ];
            #[cfg(any(debug_assertions, feature = "devtools"))]
            stats.paints.update(|v| v.saturating_add(1));
            let cache = cache_id
                .filter(|_| !empty)
                .map(|id| w.use_keyed_state(id, cx, |_, _| RefCell::new(None::<Rc<Paragraphs>>)));
            let cache_key = RichLayoutKey {
                instance_id,
                revision,
                marked,
                marked_text,
                resize,
                cropping,
                width,
                gutter,
                scale,
                font,
                size: font_size,
                lh,
                colors,
            };
            let previous = cache.as_ref().and_then(|c| c.read(cx).borrow().clone());
            if let Some(layout) = &previous
                && layout.matches(&cache_key, &view)
            {
                return layout.clone();
            }
            #[cfg(any(debug_assertions, feature = "devtools"))]
            stats.layouts.update(|v| v.saturating_add(1));
            let fallback;
            let text: &str = if !empty
                && view.is_none()
                && shown.is_empty()
                && let Some(k) = layout_key.as_deref()
                && let Some(st) = layout_model.read(cx).text_inputs.form_fields.get(k)
            {
                fallback = st.display_text();
                &fallback
            } else {
                shown.as_ref()
            };
            let paragraphs =
                Rc::new(cache_key.layout(w.text_system(), text, view, previous.as_deref()));
            if let Some(cache) = cache {
                *cache.read(cx).borrow_mut() = Some(paragraphs.clone());
            }
            paragraphs
        },
        move |bounds, paragraphs, w, cx| {
            let rows = &paragraphs.rows;
            let height = paragraphs.height;
            let mut painted = PaintedTextLayout {
                bounds,
                origin: bounds.origin,
                line_height: lh,
                lines: FieldLines::Document(paragraphs.clone()),
                scroll: None,
            };
            let max = (height - bounds.size.height * if center { 0.5 } else { 1. }).max(px(0.));
            #[cfg(any(debug_assertions, feature = "devtools"))]
            scroll.bounds.set([
                bounds.origin.x.into(),
                bounds.origin.y.into(),
                bounds.size.width.into(),
                bounds.size.height.into(),
            ]);

            scroll.max.set(max.into());
            let mut y = px(scroll.y.get()).clamp(px(0.), max);
            let changed = scroll.caret.replace(Some(caret)) != Some(caret);
            let reveal = (focused || searching) && scroll.reveal.replace(false);
            if (focused || searching) && (changed || reveal) && !empty {
                let cy = paragraphs.position(&painted, caret).y - bounds.origin.y;
                y = if center {
                    cy - (bounds.size.height - lh) * 0.5
                } else {
                    y.min(cy).max(cy + lh - bounds.size.height)
                }
                .clamp(px(0.), max);
            }
            scroll.y.set(f32::from(y));
            #[cfg(any(debug_assertions, feature = "devtools"))]
            scroll.painted_revision.set(revision);
            painted.origin.y -= y;
            scroll.image_rect.set(None);
            let selected_frame = rows
                .get(rows.partition_point(|r| r.offset < sel.start))
                .filter(|r| {
                    r.offset == sel.start && r.frame.is_some() && r.offset + r.len() == sel.end
                });
            w.with_content_mask(Some(ContentMask { bounds }), |w| {
                if (focused || searching) && !sel.is_empty() && selected_frame.is_none() {
                    let start = paragraphs.position(&painted, sel.start);
                    let end = paragraphs.position(&painted, sel.end);
                    let mut row_y = start
                        .y
                        .max(bounds.origin.y - ((bounds.origin.y - start.y).max(px(0.)) % lh));
                    while row_y <= end.y && row_y < bounds.bottom() {
                        let x = if row_y == start.y {
                            start.x
                        } else {
                            bounds.origin.x
                        };
                        let right = if row_y == end.y {
                            end.x
                        } else {
                            bounds.right()
                        };
                        w.paint_quad(fill(
                            Bounds::new(point(x, row_y), size((right - x).max(px(1.)), lh)),
                            Rgba {
                                a: 0.30,
                                ..t.accent
                            },
                        ));
                        row_y += lh;
                    }
                }
                let first = rows.partition_point(|r| r.top + r.height <= y);
                for row in &rows[first..] {
                    let origin = painted.origin + point(paragraphs.key.gutter, row.top);
                    if origin.y >= bounds.bottom() {
                        break;
                    }
                    if let (Some(frame), Some(dir)) = (&row.frame, &dir) {
                        row.image_rect.set(None);
                        let top = origin.y + px(4.);
                        let full = (paragraphs.key.width - px(5.)).max(px(1.));
                        let width = full * (frame.picture.percent as f32 / 100.);
                        let caption = if frame.caption.is_empty() {
                            px(0.)
                        } else {
                            row.line.size(lh).height
                        };
                        let height = row.height - px(8.) - caption;
                        if let Some(Some(image)) = w.use_asset::<NoteFrame>(
                            &(dir.clone(), frame.digest.clone(), frame.picture.crop),
                            cx,
                        ) {
                            let dims = image.size(0);
                            let scale =
                                (width / dims.width.0 as f32).min(height / dims.height.0 as f32);
                            let fit =
                                size(scale * dims.width.0 as f32, scale * dims.height.0 as f32);
                            let rect = Bounds::new(
                                point(
                                    origin.x
                                        + px(4.)
                                        + (full - fit.width)
                                            * match frame.picture.align {
                                                Align::Left => 0.,
                                                Align::Center => 0.5,
                                                Align::Right => 1.,
                                            },
                                    top + (height - fit.height) * 0.5,
                                ),
                                fit,
                            );
                            if w.paint_image(rect, rect, px(6.).into(), image, 0, false)
                                .is_ok()
                            {
                                row.image_rect.set(Some(rect));
                                if focused && selected_frame.is_some_and(|r| r.offset == row.offset)
                                {
                                    scroll.image_rect.set(Some(rect));
                                    super::picture::paint_handles(
                                        w,
                                        rect,
                                        crop.map(|(_, c)| c),
                                        t.accent,
                                    );
                                }
                                if !frame.caption.is_empty() {
                                    let span =
                                        row.line.size(lh).width.max(rect.size.width).min(full);
                                    let left = caption_left(
                                        origin.x,
                                        full,
                                        rect.origin.x,
                                        rect.size.width,
                                        span,
                                    );
                                    let at = point(left, top + height + px(2.));
                                    let _ = row.line.paint(
                                        at,
                                        lh,
                                        TextAlign::Center,
                                        Some(Bounds::new(at, size(span, caption))),
                                        w,
                                        cx,
                                    );
                                }
                                continue;
                            }
                        }
                    }
                    if let Some(clock) = &row.clock {
                        let start = point(painted.origin.x, origin.y);
                        let _ = clock.paint(start, lh, TextAlign::Left, None, w, cx);
                    }
                    let _ = row.line.paint(origin, lh, TextAlign::Left, None, w, cx);
                }
                if dim && focused && !empty && sel.is_empty() {
                    let index = rows
                        .partition_point(|r| r.offset <= caret)
                        .saturating_sub(1);
                    if let Some(active) = rows.get(index) {
                        let shade = Rgba {
                            a: 0.56,
                            ..t.window_bg
                        };
                        let top = painted.origin.y + active.top;
                        let end = top + active.height;
                        if top > bounds.origin.y {
                            w.paint_quad(fill(
                                Bounds::new(
                                    bounds.origin,
                                    size(bounds.size.width, top - bounds.origin.y),
                                ),
                                shade,
                            ));
                        }
                        if end < bounds.bottom() {
                            w.paint_quad(fill(
                                Bounds::new(
                                    point(bounds.origin.x, end),
                                    size(bounds.size.width, bounds.bottom() - end),
                                ),
                                shade,
                            ));
                        }
                    }
                }
                if focused && w.is_window_active() && !read_only && sel.is_empty() {
                    let mut at = paragraphs.position(&painted, caret);
                    if let Some(row) = rows.get(
                        rows.partition_point(|r| r.offset <= caret)
                            .saturating_sub(1),
                    ) && row.frame.is_some()
                    {
                        at.x = if caret == row.offset {
                            bounds.origin.x
                        } else {
                            bounds.right() - px(3.)
                        };
                    }
                    w.paint_quad(fill(Bounds::new(at, size(px(1.5), lh - px(1.))), t.accent));
                }
                if max > px(0.) {
                    let h = bounds.size.height;
                    let thumb = (h * (h / (max + h))).max(px(12.)).min(h);
                    w.paint_quad(fill(
                        Bounds::new(
                            point(
                                bounds.right() - px(3.),
                                bounds.origin.y + (h - thumb) * (y / max),
                            ),
                            size(px(3.), thumb),
                        ),
                        t.text_faint,
                    ));
                }
            });
            // Publish actual wrapped coordinates, including image height, after scroll and reflow.
            let anchor = if rich && focused && !sel.is_empty() {
                let start = paragraphs.position(&painted, sel.start) - bounds.origin;
                let end = paragraphs.position(&painted, sel.end) - bounds.origin;
                let row = selected_frame;
                let bottom = row.map_or(end.y + lh, |r| start.y + r.height);
                (bottom > px(0.) && start.y < bounds.size.height).then(|| {
                    super::super::text_buffer::SelectionAnchor {
                        center: if let Some(rect) = scroll.image_rect.get() {
                            rect.origin.x - bounds.origin.x + rect.size.width * 0.5
                        } else if row.is_some() || start.y != end.y {
                            bounds.size.width * 0.5
                        } else {
                            (start.x + end.x) * 0.5
                        }
                        .into(),
                        top: start.y.into(),
                        bottom: bottom.into(),
                        width: bounds.size.width.into(),
                        height: bounds.size.height.into(),
                    }
                })
            } else {
                None
            };
            if scroll.anchor.replace(anchor) != anchor {
                let weak = entity.downgrade();
                w.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| s.notify_ui(cx));
                });
            }
            *layout.borrow_mut() = Some(painted.clone());
            if focused {
                *active.borrow_mut() = Some(ActiveTextLayout {
                    slot: ActiveSlot::Form,
                    form_key: key,
                    painted,
                });
                if !read_only {
                    w.handle_input(&handle, ElementInputHandler::new(bounds, entity), cx);
                }
            }
        },
    )
    .flex_1()
    .min_w(px(0.))
    .h_full()
    .into_any_element()
}

fn caption_left(
    origin_x: Pixels,
    full: Pixels,
    rect_x: Pixels,
    rect_w: Pixels,
    span: Pixels,
) -> Pixels {
    // Compute the nonnegative remaining span first so IEEE-754 rounding under
    // fractional DPI (e.g. 175%) never makes `(origin_x + full) - span < origin_x`.
    let max_left = origin_x + (full - span).max(px(0.));
    (rect_x + (rect_w - span) * 0.5).clamp(origin_x, max_left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_left_never_panics_under_fractional_dpi_rounding() {
        // Reproduce 175% DPI logical coordinates where `(origin + full) - full < origin`
        // in f32, which previously panicked inside `Pixels::clamp(origin, origin + full - span)`.
        let origin = px(842.2857);
        let full = px(294.85715);
        assert!(origin + full - full < origin);
        let left = caption_left(origin, full, origin + px(4.), full, full);
        assert_eq!(left, origin);

        let narrower = px(120.0);
        let centered = caption_left(origin, full, origin + px(100.), narrower, narrower);
        assert!(centered >= origin && centered <= origin + (full - narrower));
    }

    fn key(field: &TextInputState) -> RichLayoutKey {
        RichLayoutKey {
            instance_id: field.area.as_ref().unwrap().instance_id,
            revision: 0,
            marked: None,
            marked_text: None,
            resize: None,
            cropping: None,
            width: px(320.),
            gutter: px(0.),
            scale: 2.0,
            font: gpui::font("system-ui"),
            size: px(14.),
            lh: px(21.),
            colors: [gpui::rgb(0xffffff); 3],
        }
    }

    #[test]
    fn expanded_cues_keep_projection_and_caret_positions_in_the_same_coordinate_space() {
        let system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(Arc::new(
            gpui::NoopTextSystem::new(),
        ))));
        let raw = "[00:11:40.250](#t=700250) 台词\n下一段 [00:01](#t=1000)";
        let mut field = TextInputState::document(raw.into(), false, 256);
        field.area.as_mut().unwrap().markdown = true;
        let view = field.projection().cloned();
        let inline = key(&field).layout(&system, "", view.clone(), None);
        let mut wide = key(&field);
        wide.gutter = px(82.);
        let expanded = Rc::new(wide.layout(&system, "", view, Some(&inline)));
        assert!(inline.rows[0].clock.is_none());
        assert_eq!(expanded.rows[0].prefix(), "11:40".len());
        assert_eq!(expanded.rows[1].prefix(), 0);
        assert_eq!(expanded.rows[1].offset, inline.rows[1].offset);
        assert_eq!(field.timestamp_at(2), Some((700250, None)));
        let painted = PaintedTextLayout {
            bounds: Default::default(),
            origin: point(px(20.), px(10.)),
            line_height: px(21.),
            lines: FieldLines::Document(expanded.clone()),
            scroll: None,
        };
        assert_eq!(expanded.position(&painted, 0).x, px(20.));
        assert_eq!(expanded.position(&painted, 5).x, px(102.));
        assert_eq!(
            expanded.position(&painted, expanded.rows[1].offset).x,
            px(102.)
        );
        assert_eq!(field.text(), raw);
    }

    #[test]
    fn moving_between_bold_rows_only_reshapes_changed_lines() {
        let system = gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(Arc::new(
            gpui::NoopTextSystem::new(),
        ))));
        let mut field = TextInputState::document(
            "**旧**\n\n[link](https://example.org/)\n**新**".into(),
            false,
            256,
        );
        field.area.as_mut().unwrap().markdown = true;
        let key = key(&field);
        let old = key
            .clone()
            .layout(&system, "", field.projection().cloned(), None);
        field.set_cursor_from_display(0, old.projection.as_deref(), false);
        let view = field.projection().cloned();
        let current = key.clone().layout(&system, "", view.clone(), Some(&old));
        let fresh = key.clone().layout(&system, "", view.clone(), None);
        assert_eq!(current.rows.len(), 4);
        assert_ne!(current.rows[2].offset, old.rows[2].offset);
        for (i, row) in current.rows.iter().enumerate() {
            let actual = &fresh.rows[i];
            assert_eq!(
                (row.offset, row.top, row.height, &row.line.text),
                (actual.offset, actual.top, actual.height, &actual.line.text)
            );
            assert_eq!(Rc::ptr_eq(&row.line, &old.rows[i].line), i == 1 || i == 2);
        }
        let narrow = RichLayoutKey {
            width: px(40.),
            ..key
        };
        let resized = narrow.layout(&system, "", view, Some(&current));
        assert!(!Rc::ptr_eq(&resized.rows[2].line, &current.rows[2].line));
    }

    #[test]
    fn rich_layout_cache_invalidates_on_line_height_or_buffer_instance_change() {
        let mut field = TextInputState::document("- [ ] tas".into(), false, 64);
        field.area.as_mut().unwrap().markdown = true;
        let base_key = key(&field);
        let cached = Paragraphs {
            key: base_key.clone(),
            projection: None,
            rows: Vec::new(),
            height: px(42.),
        };
        assert!(cached.matches(&base_key, &None));

        // Toggling `area.markdown` while in `source_mode` (`view == None`) changes `lh` (1.5x -> 1.7x).
        let markdown_lh_key = RichLayoutKey {
            lh: px(24.),
            ..base_key.clone()
        };
        assert!(!cached.matches(&markdown_lh_key, &None));

        // Replacing a plain-text / source_mode `TextInputState` under the same `form_key` keeps
        // `revision == 0` and `view == None`, so `instance_id` must invalidate stale rows.
        let replaced_instance_key = RichLayoutKey {
            instance_id: base_key.instance_id + 1,
            ..base_key
        };
        assert!(!cached.matches(&replaced_instance_key, &None));

        let painted = PaintedTextLayout {
            bounds: Default::default(),
            origin: Default::default(),
            line_height: px(21.),
            lines: FieldLines::Document(Rc::new(Paragraphs {
                projection: field.projection().cloned(),
                ..cached
            })),
            scroll: None,
        };
        assert!(painted.projection(&field).unwrap().token_at(0).is_some());
        field.insert_paste("k");
        assert!(painted.projection(&field).is_none());
        let mut reopened = TextInputState::document(field.text().into(), false, 64);
        reopened.area.as_mut().unwrap().markdown = true;
        assert!(painted.projection(&reopened).is_none());
        assert!(!painted.toggle_task(&mut reopened, 0));
        assert!(painted.toggle_task(&mut field, 0));
        assert_eq!(field.text(), "- [x] task");
        assert!(!painted.toggle_task(&mut field, 0));
    }
}
