//! Native rich text. Source positions are UTF-8 byte offsets into the copied
//! document. Soft wraps, list decorations and the fold control have no bytes.
use super::{
    WindowShell,
    widgets::{WidgetRenderCtx, resolve_widget_thumbnail},
};
use crate::{
    theme::{ThemeFonts, ThemeTokens},
    ui::{
        actions::{OsCopy, OsSelectAll},
        kit::modal::menu_row,
    },
};
use gpui::{
    AccessibleAction, AnyElement, App, AvailableSpace, Bounds, ClipboardItem, ContentMask, Context,
    Element, ElementId, FocusHandle, FontStyle, FontWeight, GlobalElementId, InspectorElementId,
    InteractiveElement, IntoElement, LayoutId, MouseButton, ParentElement, Pixels, Point,
    RenderImage, Rgba, ShapedLine, SharedString, StatefulInteractiveElement, StrikethroughStyle,
    Style, Styled, TextAlign, TextRun, UnderlineStyle, Window, div, fill, font, point, px, size,
};
use iris_api::{
    RemoteResource,
    content::{BlockKind, SpanStyle, TextAction, TextBlock, TextContent, TextSpan},
};
use iris_core::locale::UiLocale;
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::Rc,
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;

type PreviewCopy = Rc<dyn Fn(usize, &mut App)>;
#[cfg(any(debug_assertions, feature = "devtools"))]
type PreviewProbe = Rc<dyn Fn(&'static str, Bounds<Pixels>)>;
type Activate = Rc<dyn Fn(TextAction, &mut Window, &mut App)>;

pub(super) fn render(
    rctx: &mut WidgetRenderCtx<'_>,
    scope: String,
    id: String,
    content: TextContent,
    max_lines: Option<u16>,
    expandable: bool,
    on_action: impl Fn(&mut WindowShell, TextAction, &mut Window, &mut Context<WindowShell>) + 'static,
) -> AnyElement {
    let images = content
        .spans()
        .map(|span| {
            let image = span.image.as_ref()?;
            resolve_widget_thumbnail(
                rctx,
                Some(&RemoteResource {
                    url: image.url.clone(),
                    headers: Vec::new(),
                    origin_grant: None,
                }),
            )
        })
        .collect();
    let shell = rctx.model.read(rctx.cx);
    let generation = shell.plugins().generation();
    let identity = shell
        .plugins()
        .window()
        .content_owner(rctx.pid)
        .map(|owner| (owner, generation.context.0, generation.media.0));
    let model = rctx.model.downgrade();
    RichText {
        id: SharedString::from(format!("rich:{}:{scope}:{id}", scope.len())).into(),
        content,
        images,
        identity,
        max_lines,
        expandable,
        theme: rctx.t,
        locale: shell.ui_locale(),
        preview_copy: None,
        #[cfg(any(debug_assertions, feature = "devtools"))]
        probe: None,
        activate: Rc::new(move |action, window, cx| {
            let _ = model.update(cx, |shell, cx| on_action(shell, action, window, cx));
        }),
    }
    .into_any_element()
}

/// Host-owned playback text can be selected and copied but has no embedded
/// actions, rich markup or remote resources.
pub(in crate::ui) fn plain_text(
    id: impl Into<ElementId>,
    text: String,
    theme: ThemeTokens,
    locale: UiLocale,
) -> AnyElement {
    RichText {
        id: id.into(),
        content: TextContent::Plain { text },
        images: Vec::new(),
        identity: None,
        max_lines: None,
        expandable: false,
        theme,
        locale,
        preview_copy: None,
        #[cfg(any(debug_assertions, feature = "devtools"))]
        probe: None,
        activate: Rc::new(|_, _, _| {}),
    }
    .into_any_element()
}

struct RichText {
    id: ElementId,
    content: TextContent,
    identity: Option<(String, u64, u64)>,
    images: Vec<Option<Arc<RenderImage>>>,
    max_lines: Option<u16>,
    expandable: bool,
    theme: ThemeTokens,
    locale: UiLocale,
    activate: Activate,
    preview_copy: Option<PreviewCopy>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    probe: Option<PreviewProbe>,
}

struct Document {
    blocks: Vec<TextBlock>,
    source: SharedString,
    images: Vec<Range<usize>>,
}
impl Document {
    fn new(content: &TextContent) -> Self {
        let blocks = match content {
            TextContent::Blocks { blocks } => blocks.clone(),
            // A preview without actor preparation remains inert.
            TextContent::Plain { text } | TextContent::Markdown { text } => vec![TextBlock {
                spans: vec![TextSpan::new(text)],
                ..Default::default()
            }],
        };
        let mut source = String::new();
        let mut images = Vec::new();
        for (i, block) in blocks.iter().enumerate() {
            if i != 0 {
                source.push('\n');
            }
            for span in &block.spans {
                let start = source.len();
                source.push_str(&span.text);
                if span.image.is_some() {
                    images.push(start..source.len());
                }
            }
        }
        Self {
            blocks,
            source: source.into(),
            images,
        }
    }

    fn matches(&self, content: &TextContent) -> bool {
        match content {
            TextContent::Blocks { blocks } => self.blocks == *blocks,
            TextContent::Plain { text } | TextContent::Markdown { text } => {
                let [block] = self.blocks.as_slice() else {
                    return false;
                };
                let [span] = block.spans.as_slice() else {
                    return false;
                };
                block.kind == BlockKind::Paragraph
                    && span.style == SpanStyle::default()
                    && span.action.is_none()
                    && span.image.is_none()
                    && span.text == *text
            }
        }
    }

    // The source keeps both bytes for copying. A CR before LF is part
    // of the hard break even when the spans have different styles.
    fn line_part(&self, range: Range<usize>) -> &str {
        let text = &self.source[range.clone()];
        if self.source.as_bytes().get(range.end) == Some(&b'\n') {
            text.strip_suffix('\r').unwrap_or(text)
        } else {
            text
        }
    }

    // Formatting can change inside a grapheme. Only images interrupt
    // segmentation, and their copyable alternative text is one unit.
    fn units(&self, range: Range<usize>) -> impl Iterator<Item = (usize, Option<&str>)> {
        let mut start = range.start;
        let end = range.end;
        self.images
            .iter()
            .filter(move |img| range.contains(&img.start))
            .map(Some)
            .chain([None])
            .flat_map(move |image| {
                let base = start;
                let stop = image.map_or(end, |img| img.start);
                if let Some(img) = image {
                    start = img.end;
                }
                self.source[base..stop]
                    .grapheme_indices(true)
                    .map(move |(i, g)| (base + i, Some(g)))
                    .chain(image.map(|img| (img.start, None)))
            })
    }
}

#[derive(Clone, Copy, Default)]
struct Hit {
    caret: usize,
    target: Option<usize>,
}

#[derive(Clone, Copy)]
struct Press {
    down: Point<Pixels>,
    origin: Point<Pixels>,
    hit: Hit,
    dragged: bool,
}

impl Press {
    fn update(&mut self, position: Point<Pixels>, origin: Point<Pixels>, caret: usize) {
        let moved = position - self.down;
        self.dragged |= origin != self.origin
            || caret != self.hit.caret
            || moved.x.abs().max(moved.y.abs()) > px(3.);
    }
    fn released_on(self, hit: Hit) -> Option<usize> {
        self.hit
            .target
            .filter(|i| !self.dragged && Some(*i) == hit.target)
    }
}

struct Reader {
    document: Document,
    identity: Option<(String, u64, u64)>,
    fonts: ThemeFonts,
    theme: ThemeTokens,
    scale: f32,
    max_lines: Option<u16>,
    expandable: bool,
    focus: FocusHandle,
    expanded: Cell<bool>,
    copy_menu: Cell<Option<Point<Pixels>>>,
    press: Cell<Option<Press>>,
    last_bounds: Cell<Option<Bounds<Pixels>>>,
    selection: Cell<(usize, usize)>,
    layout: RefCell<Option<Rc<Layout>>>,
}

impl Reader {
    fn layout(&self, width: Pixels, window: &Window) -> Rc<Layout> {
        let width = width.max(px(1.));
        if let Some(cached) = self.layout.borrow().as_ref()
            && cached.width == width
        {
            return cached.clone();
        }
        let result = Rc::new(Layout::new(self, width, window));
        *self.layout.borrow_mut() = Some(result.clone());
        result
    }

    fn selection(&self) -> Range<usize> {
        let (start, end) = self.selection.get();
        start.min(end)..start.max(end)
    }

    fn copy(&self, preview_copy: Option<&PreviewCopy>, cx: &mut App) {
        self.copy_menu.set(None);
        if let Some(text) = self.document.source.get(self.selection())
            && !text.is_empty()
        {
            if let Some(report) = preview_copy {
                report(text.graphemes(true).count(), cx);
            } else {
                cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
            }
        }
    }

    fn menu(
        self: &Rc<Self>,
        at: Point<Pixels>,
        spec: &RichText,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let t = self.theme;
        let label = spec.locale.pick("复制", "Copy");
        let reader = self.clone();
        let preview = spec.preview_copy.clone();
        let dismiss = self.clone();
        let close = move |_: &gpui::MouseDownEvent, w: &mut Window, cx: &mut App| {
            dismiss.copy_menu.set(None);
            cx.stop_propagation();
            w.refresh();
        };
        let row = menu_row("copy-rich", None, label, None, false, t, cx)
            .role(gpui::Role::MenuItem)
            .aria_label(label)
            .on_click(move |_, w, cx| {
                reader.copy(preview.as_ref(), cx);
                cx.stop_propagation();
                w.refresh();
            });
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let row = if let Some(probe) = spec.probe.clone() {
            row.relative().child(
                gpui::canvas(
                    move |rect, _, _| probe("rich_copy_menu", rect),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        } else {
            row
        };
        let panel = div()
            .id("rich-context")
            .role(gpui::Role::Menu)
            .occlude()
            .w(px(124.) * t.ui_scale)
            .p(px(4.))
            .rounded(t.radius_md)
            .bg(t.panel)
            .border_1()
            .border_color(t.line_strong)
            .on_mouse_down_out(close)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(row);
        gpui::deferred(gpui::anchored().position(at).snap_to_window().child(panel))
    }

    fn run(&self, kind: BlockKind, style: SpanStyle, actionable: bool) -> TextRun {
        let t = self.theme;
        let mut face = font(if style.mono || kind == BlockKind::Code {
            self.fonts.mono.clone()
        } else {
            self.fonts.ui.clone()
        });
        if style.bold || matches!(kind, BlockKind::Heading { .. }) {
            face.weight = FontWeight::BOLD;
        }
        if style.italic {
            face.style = FontStyle::Italic;
        }
        // An action can be muted, such as a timestamp on every line of a transcript.
        let color = if style.accent || (actionable && !style.muted && !style.quiet) {
            t.accent
        } else if style.muted || kind == BlockKind::Quote {
            t.text_muted
        } else {
            t.text
        };
        TextRun {
            font: face,
            color: color.into(),
            underline: (actionable && !style.quiet || style.underline).then_some(UnderlineStyle {
                thickness: px(1.),
                ..Default::default()
            }),
            strikethrough: style.strike.then_some(StrikethroughStyle {
                thickness: px(1.),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

fn shape(window: &Window, text: &str, font_size: Pixels, mut run: TextRun) -> ShapedLine {
    run.len = text.len();
    window
        .text_system()
        .shape_line(text.into(), font_size, &[run], None)
}

// A span has exactly one style. Only request GPUI's full ShapedLine
// (32 inline decorations) when the glyph cursor needs to split a span.
fn measure(
    window: &Window,
    text: &str,
    font_size: Pixels,
    run: &mut TextRun,
) -> Arc<gpui::LineLayout> {
    run.len = text.len();
    window
        .text_system()
        .layout_line(text, font_size, std::slice::from_ref(run), None)
}

struct Piece {
    span: usize,
    source: Range<usize>,
    line: Arc<gpui::LineLayout>,
    image: bool,
    x: Pixels,
    width: Pixels,
    height: Pixels,
}

impl Piece {
    fn x(&self, byte: usize) -> Pixels {
        if byte <= self.source.start {
            return self.x;
        }
        if byte >= self.source.end {
            return self.x + self.width;
        }
        if self.image {
            return self.x;
        }
        self.x + self.line.x_for_index(byte - self.source.start)
    }

    fn index(&self, x: Pixels) -> usize {
        if x <= self.x {
            return self.source.start;
        }
        if x >= self.x + self.width {
            return self.source.end;
        }
        if self.image {
            if x < self.x + self.width / 2. {
                self.source.start
            } else {
                self.source.end
            }
        } else {
            self.source.start + self.line.closest_index_for_x(x - self.x)
        }
    }
}

#[derive(Default)]
struct Row {
    carets: std::cell::OnceCell<Vec<usize>>,
    y: Pixels,
    height: Pixels,
    left: Pixels,
    start: usize,
    pieces: Vec<Piece>,
    prefix: Option<Arc<gpui::LineLayout>>,
    kind: BlockKind,
}

impl Row {
    // Wraps never divide a grapheme. The first pointer event in a row
    // indexes just that row, including across independent style runs.
    fn nearest(&self, doc: &Document, offset: usize) -> usize {
        let end = self.end();
        if offset <= self.start || offset >= end {
            return offset.clamp(self.start, end);
        }
        let carets = self.carets.get_or_init(|| {
            let range = self.start..end;
            let text = &doc.source[range.clone()];
            if doc.images.is_empty() && text.is_ascii() && !text.contains("\r\n") {
                return Vec::new();
            }
            doc.units(range)
                .map(|(byte, _)| byte)
                .chain([end])
                .collect()
        });
        if carets.is_empty() {
            return offset;
        }
        let i = carets.partition_point(|at| *at < offset);
        let (before, after) = (carets[i - 1], carets[i]);
        if offset - before < after - offset {
            before
        } else {
            after
        }
    }

    fn x(&self) -> Pixels {
        self.pieces
            .last()
            .map_or(self.left, |piece| piece.x + piece.width)
    }
    fn end(&self) -> usize {
        self.pieces
            .last()
            .map_or(self.start, |piece| piece.source.end)
    }
    fn rect(&self, piece: &Piece) -> Bounds<Pixels> {
        Bounds::new(
            point(piece.x, self.y + self.height - piece.height),
            size(piece.width, piece.height),
        )
    }
    fn wrap(&mut self, rows: &mut Vec<Self>, start: usize, height: Pixels, limit: usize) -> bool {
        let next = Row {
            y: self.y + self.height,
            height,
            left: self.left,
            start,
            kind: self.kind,
            ..Default::default()
        };
        rows.push(std::mem::replace(self, next));
        rows.len() >= limit
    }

    /// Place one hard line, splitting glyphs only across soft wraps.
    /// Returns true once another row would exceed the visible limit.
    fn flow(
        &mut self,
        rows: &mut Vec<Self>,
        full: Pixels,
        limit: usize,
        doc: &Document,
        shape_piece: impl Fn(&Piece) -> ShapedLine,
    ) -> bool {
        let height = self.height;
        let width = self.pieces.iter().fold(px(0.), |w, piece| w + piece.width);
        if width <= full {
            let mut x = self.left;
            for piece in &mut self.pieces {
                piece.x = x;
                self.height = self.height.max(piece.height);
                x += piece.width;
            }
            return false;
        }
        let line = std::mem::take(&mut self.pieces);
        let mut breaks = breaks(atoms(&line, doc), full, limit - rows.len())
            .into_iter()
            .peekable();
        for (index, piece) in line.into_iter().enumerate() {
            let mut start = piece.source.start;
            if breaks.next_if_eq(&(index, start)).is_some() && self.wrap(rows, start, height, limit)
            {
                return true;
            }
            // GPUI's cursor copies glyphs even when taking an entire span.
            if breaks.peek().is_none_or(|(i, _)| *i != index) {
                self.height = self.height.max(piece.height);
                self.pieces.push(Piece {
                    x: self.x(),
                    ..piece
                });
                continue;
            }
            let shaped = shape_piece(&piece);
            let mut cursor = shaped.cursor();
            loop {
                let next = breaks.next_if(|(i, _)| *i == index).map(|(_, at)| at);
                let end = next.unwrap_or(piece.source.end);
                let line = cursor.take_until(end - piece.source.start);
                self.pieces.push(Piece {
                    span: piece.span,
                    source: start..end,
                    line: Arc::clone(&line),
                    width: line.width().max(px(0.)),
                    image: false,
                    x: self.x(),
                    height,
                });
                if next.is_none() {
                    break;
                }
                if self.wrap(rows, end, height, limit) {
                    return true;
                }
                start = end;
            }
        }
        false
    }
}

// Each run references the original span so resizing doesn't duplicate labels or actions.
struct Run {
    block: usize,
    index: usize,
    style: TextRun,
}
impl Run {
    fn span<'a>(&self, doc: &'a Document) -> &'a TextSpan {
        &doc.blocks[self.block].spans[self.index]
    }
}

struct Layout {
    width: Pixels,
    rows: Vec<Row>,
    runs: Vec<Run>,
    fold: bool,
    height: Pixels,
    aria_label: SharedString,
}

impl Layout {
    fn new(reader: &Reader, width: Pixels, window: &Window) -> Self {
        let t = reader.theme;
        let mut rows = Vec::new();
        let mut runs = Vec::new();
        let source = &reader.document.source;
        let limit = reader.max_lines.map_or(usize::MAX, usize::from);
        let visible = if reader.expanded.get() {
            usize::MAX
        } else {
            limit
        };
        let flow = |row: &mut Row, rows: &mut Vec<Row>, runs: &[Run]| {
            row.flow(rows, width - row.left, visible, &reader.document, |piece| {
                shape(
                    window,
                    &source[piece.source.clone()],
                    piece.line.font_size,
                    runs[piece.span].style.clone(),
                )
            })
        };
        let mut offset = 0;
        let mut y = px(0.);
        // Stop at the first hard or soft wrap beyond the visible rows.
        let clipped = 'layout: {
            for (ix, block) in reader.document.blocks.iter().enumerate() {
                if rows.len() >= visible {
                    break 'layout true;
                }
                let kind = block.kind;
                if ix > 0 {
                    offset += 1;
                    y += t.text_md
                        * if matches!(kind, BlockKind::ListItem { .. }) {
                            0.15
                        } else {
                            0.45
                        };
                }
                let font_size = match kind {
                    BlockKind::Heading { level } => t.text_md * (1.7 - f32::from(level) * 0.1),
                    BlockKind::Code => t.text_sm,
                    _ => t.text_md,
                };
                let height = (font_size * 1.5).ceil();
                let (left, prefix) = match kind {
                    BlockKind::ListItem { depth, ordinal } => {
                        let text = ordinal.map_or_else(|| "•".to_owned(), |n| format!("{n}."));
                        let bullet = measure(
                            window,
                            &text,
                            font_size,
                            &mut reader.run(kind, SpanStyle::default(), false),
                        );
                        (font_size * f32::from(depth) + bullet.width, Some(bullet))
                    }
                    BlockKind::Quote | BlockKind::Code => (font_size * 0.7, None),
                    _ => (px(0.), None),
                };
                let left = left.min(width / 2.);
                let mut row = Row {
                    y,
                    height,
                    left,
                    start: offset,
                    prefix,
                    kind,
                    ..Default::default()
                };
                for (part, span) in block.spans.iter().enumerate() {
                    let index = runs.len();
                    runs.push(Run {
                        block: ix,
                        index: part,
                        style: reader.run(kind, span.style, span.action.is_some()),
                    });
                    if let Some(img) = &span.image {
                        let w = px(f32::from(img.width) * t.ui_scale).min(width - left);
                        let h = w * (f32::from(img.height) / f32::from(img.width.max(1)));
                        row.pieces.push(Piece {
                            span: index,
                            source: offset..offset + span.text.len(),
                            line: measure(window, &span.text, t.text_sm, &mut runs[index].style),
                            image: true,
                            x: px(0.),
                            width: w,
                            height: h,
                        });
                        offset += span.text.len();
                        continue;
                    }
                    for (part, text) in span.text.split('\n').enumerate() {
                        if part > 0 {
                            offset += 1;
                            if flow(&mut row, &mut rows, &runs)
                                || row.wrap(&mut rows, offset, height, visible)
                            {
                                break 'layout true;
                            }
                        }
                        let start = offset;
                        offset += text.len();
                        let text = reader.document.line_part(start..offset);
                        if text.is_empty() {
                            continue;
                        }
                        let shaped = measure(window, text, font_size, &mut runs[index].style);
                        row.pieces.push(Piece {
                            span: index,
                            source: start..start + text.len(),
                            width: shaped.width,
                            line: shaped,
                            image: false,
                            x: px(0.),
                            height,
                        });
                    }
                }
                if flow(&mut row, &mut rows, &runs) {
                    break 'layout true;
                }
                y = row.y + row.height;
                rows.push(row);
            }
            false
        };
        let fold = reader.expandable && (clipped || rows.len() > limit);
        let height = rows.last().map_or(t.text_md, |row| row.y + row.height)
            + if fold { t.control_h_md } else { px(0.) };
        let end = rows.last().map_or(0, Row::end);
        let aria_label = if end == source.len() {
            source.clone()
        } else {
            SharedString::from(&source[..end])
        };
        Self {
            width,
            rows,
            runs,
            fold,
            height,
            aria_label,
        }
    }

    fn hit(&self, p: Point<Pixels>, doc: &Document) -> Hit {
        let idx = self.rows.partition_point(|row| row.y + row.height <= p.y);
        let Some(row) = self.rows.get(idx) else {
            return Hit {
                caret: self.end(),
                target: None,
            };
        };
        let Some(piece) = row.pieces.iter().find(|piece| p.x < piece.x + piece.width) else {
            return Hit {
                caret: row.end(),
                target: None,
            };
        };
        let target = (row.rect(piece).contains(&p)
            && self.runs[piece.span].span(doc).action.is_some())
        .then_some(piece.span);
        Hit {
            caret: row.nearest(doc, piece.index(p.x)),
            target,
        }
    }

    fn end(&self) -> usize {
        self.rows.last().map_or(0, Row::end)
    }
}

/// One grapheme, or an inline image, and the room it takes.
struct Atom {
    /// The piece it belongs to and its byte in the document.
    at: (usize, usize),
    /// `None` for an image.
    ch: Option<char>,
    width: Pixels,
}

fn atoms(pieces: &[Piece], doc: &Document) -> impl Iterator<Item = Atom> {
    let glyphs = |i: usize| {
        pieces[i]
            .line
            .runs
            .iter()
            .flat_map(|r| &r.glyphs)
            .peekable()
    };
    let mut index = 0;
    let mut left = px(0.);
    let mut current = glyphs(index);
    let range = pieces[0].source.start..pieces.last().unwrap().source.end;
    doc.units(range).map(move |(byte, g)| {
        let at = (index, byte);
        let end = g.map_or(pieces[index].source.end, |g| byte + g.len());
        let mut width = px(0.);
        // One grapheme may span several independently shaped runs.
        while let Some(piece) = pieces.get(index)
            && end >= piece.source.end
        {
            width += piece.width - left;
            left = px(0.);
            index += 1;
            if index < pieces.len() {
                current = glyphs(index);
            }
        }
        if let Some(piece) = pieces.get(index)
            && end > piece.source.start
        {
            while current
                .peek()
                .is_some_and(|g| g.index < end - piece.source.start)
            {
                current.next();
            }
            let right = current.peek().map_or(piece.width, |g| g.position.x);
            width += right - left;
            left = right;
        }
        Atom {
            at,
            ch: g.and_then(|g| g.chars().next()),
            width,
        }
    })
}

/// Closing marks, which stay with the text before them.
const NEVER_FIRST: &str = "、。，．：；！？）］｝〉》」』】〕〗〙〛｡､｣・ー々％…‥—·”’,.:;!?)]}";
/// Opening marks, which stay with the text after them.
const NEVER_LAST: &str = "（［｛〈《「『【〔〖〘〚｢“‘([{";

/// Whether a row may end between two neighbours. Latin words break at spaces
/// and hyphens, Chinese and Japanese text and images at any side that does not
/// strand a mark.
fn breakable(before: Option<char>, after: Option<char>) -> bool {
    if after.is_some_and(char::is_whitespace) {
        return false;
    }
    if before.is_some_and(|c| c.is_whitespace() || c == '-') {
        return true;
    }
    let loose = |c: Option<char>| c.is_none_or(|c| c >= '\u{2e80}');
    (loose(before) || loose(after))
        && !after.is_some_and(|c| NEVER_FIRST.contains(c))
        && !before.is_some_and(|c| NEVER_LAST.contains(c))
}

/// Where each row after the first starts. A stretch wider than a whole row is
/// cut wherever the row fills up.
fn breaks(
    atoms: impl IntoIterator<Item = Atom>,
    full: Pixels,
    limit: usize,
) -> Vec<(usize, usize)> {
    let mut result = Vec::new();
    let mut previous = None;
    let mut used = px(0.);
    let mut preferred = None;
    atoms.into_iter().enumerate().try_for_each(|(i, atom)| {
        if i > 0 && breakable(previous, atom.ch) {
            preferred = Some((atom.at, used));
        }
        if i > 0 && used + atom.width > full {
            let (at, before) = preferred.take().unwrap_or((atom.at, used));
            result.push(at);
            used -= before;
            if at != atom.at && used + atom.width > full {
                result.push(atom.at);
                used = px(0.);
            }
            if result.len() >= limit {
                return None;
            }
        }
        used += atom.width;
        previous = atom.ch;
        Some(())
    });
    result
}

fn decoration(run: &TextRun, len: usize) -> gpui::DecorationRun {
    gpui::DecorationRun {
        len: len as u32,
        color: run.color,
        background_color: run.background_color,
        underline: run.underline,
        strikethrough: run.strikethrough,
    }
}
impl Layout {
    fn paint(
        &self,
        reader: &Reader,
        images: &[Option<Arc<RenderImage>>],
        origin: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let t = reader.theme;
        let selected = if reader.focus.contains_focused(window, cx) {
            reader.selection()
        } else {
            0..0
        };
        let mask = window.content_mask().bounds;
        let highlight = Rgba {
            a: 0.30,
            ..t.accent
        };
        let first = self
            .rows
            .partition_point(|row| origin.y + row.y + row.height <= mask.top());
        for row in &self.rows[first..] {
            let top = origin + point(px(0.), row.y);
            if top.y > mask.bottom() {
                break;
            }
            if let Some(prefix) = &row.prefix {
                let p = top + point((row.left - prefix.width - px(4.)).max(px(0.)), px(0.));
                let style = reader.run(row.kind, SpanStyle::default(), false);
                let _ = prefix.paint(
                    p,
                    row.height,
                    TextAlign::Left,
                    None,
                    &[decoration(&style, prefix.len)],
                    window,
                    cx,
                );
            }
            if row.kind == BlockKind::Quote {
                window.paint_quad(fill(
                    Bounds::new(top, size(px(2.), row.height)),
                    t.line_strong,
                ));
            } else if row.kind == BlockKind::Code {
                window.paint_quad(fill(
                    Bounds::new(top, size(self.width, row.height)),
                    t.hover,
                ));
            }
            for piece in &row.pieces {
                let mut rect = row.rect(piece);
                rect.origin += origin;
                let selection = (!selected.is_empty()
                    && selected.start < piece.source.end
                    && selected.end > piece.source.start)
                    .then(|| {
                        let x = piece.x(selected.start);
                        Bounds::new(
                            point(origin.x + x, rect.origin.y),
                            size((piece.x(selected.end) - x).max(px(1.)), piece.height),
                        )
                    });
                if !piece.image {
                    if let Some(ink) = selection {
                        window.paint_quad(fill(ink, highlight));
                    }
                    let _ = piece.line.paint(
                        rect.origin,
                        piece.height,
                        TextAlign::Left,
                        None,
                        &[decoration(&self.runs[piece.span].style, piece.source.len())],
                        window,
                        cx,
                    );
                    continue;
                }
                if let Some(Some(img)) = images.get(piece.span) {
                    let native = img.size(0);
                    let w = native.width.0.max(1) as f32;
                    let h = native.height.0.max(1) as f32;
                    let scale = (piece.width / w).min(piece.height / h);
                    let target = Bounds::centered_at(rect.center(), size(scale * w, scale * h));
                    let _ =
                        window.paint_image(rect, target, Default::default(), img.clone(), 0, false);
                } else {
                    window.paint_quad(fill(rect, t.hover));
                    window.with_content_mask(Some(ContentMask { bounds: rect }), |window| {
                        let _ = piece.line.paint(
                            rect.origin,
                            piece.height,
                            TextAlign::Center,
                            Some(piece.width),
                            &[decoration(&self.runs[piece.span].style, piece.source.len())],
                            window,
                            cx,
                        );
                    });
                }
                if let Some(ink) = selection {
                    window.paint_quad(fill(ink, highlight));
                }
            }
        }
    }

    fn pointer(
        self: &Rc<Self>,
        reader: &Rc<Reader>,
        spec: &RichText,
        bounds: Bounds<Pixels>,
    ) -> gpui::Stateful<gpui::Div> {
        let view = self.clone();
        let down = reader.clone();
        let context = reader.clone();
        let up = reader.clone();
        let release_view = self.clone();
        let leave = reader.clone();
        let exit = reader.clone();
        let scroll = reader.clone();
        let activate = spec.activate.clone();
        let os_copy = reader.clone();
        let preview_os = spec.preview_copy.clone();
        let preview_key = spec.preview_copy.clone();
        let select = reader.clone();
        let key = reader.clone();
        let end = self.end();
        let size = bounds.size;
        let origin = bounds.origin;
        let body_h = self.rows.last().map_or(px(0.), |row| row.y + row.height);
        div()
            .id("document")
            .relative()
            .w(size.width)
            .h(size.height)
            .track_focus(&reader.focus)
            .tab_stop(true)
            .role(gpui::Role::Document)
            .aria_label(self.aria_label.clone())
            .cursor(gpui::CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                context.press.set(None);
                cx.stop_propagation();
                if !event.first_mouse
                    && context.focus.is_focused(window)
                    && !context.selection().is_empty()
                {
                    context.copy_menu.set(Some(event.position));
                    window.refresh();
                }
            })
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                let p = event.position - origin;
                if p.y >= body_h || event.first_mouse {
                    return;
                }
                let hit = view.hit(p, &down.document);
                down.focus.focus(window, cx);
                down.selection.set((hit.caret, hit.caret));
                down.press.set(Some(Press {
                    down: event.position,
                    origin,
                    hit,
                    dragged: false,
                }));
                cx.stop_propagation();
                window.refresh();
            })
            .on_mouse_up(MouseButton::Left, move |event, window, cx| {
                let Some(mut press) = up.press.take() else {
                    return;
                };
                cx.stop_propagation();
                if !window.is_window_active() || !up.focus.is_focused(window) {
                    return;
                }
                let hit = release_view.hit(event.position - origin, &up.document);
                press.update(event.position, origin, hit.caret);
                up.selection.set((press.hit.caret, hit.caret));
                window.refresh();
                if let Some(i) = press.released_on(hit)
                    && let Some(action) = &release_view.runs[i].span(&up.document).action
                {
                    activate(action.clone(), window, cx);
                }
            })
            .on_mouse_exit(move |_, _, _| {
                if let Some(mut press) = exit.press.get() {
                    press.dragged = true;
                    exit.press.set(Some(press));
                }
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, _| leave.press.set(None))
            .on_scroll(move |_, w, _| {
                scroll.press.set(None);
                if scroll.copy_menu.take().is_some() {
                    w.refresh();
                }
            })
            .on_action(move |_: &OsCopy, w, cx| {
                os_copy.copy(preview_os.as_ref(), cx);
                w.refresh();
                cx.stop_propagation();
            })
            .on_action(move |_: &OsSelectAll, window, cx| {
                select.selection.set((0, end));
                window.refresh();
                cx.stop_propagation();
            })
            .on_key_down(move |event, window, cx| {
                let mods = event.keystroke.modifiers;
                match event.keystroke.key.as_str() {
                    "escape" if key.copy_menu.take().is_some() => {}
                    "enter" | "space" if key.copy_menu.get().is_some() => {
                        key.copy(preview_key.as_ref(), cx)
                    }
                    "c" if mods.platform || mods.control => key.copy(preview_key.as_ref(), cx),
                    "a" if mods.platform || mods.control => key.selection.set((0, end)),
                    "escape" if !key.selection().is_empty() => {
                        key.selection.set((0, 0));
                        key.press.set(None);
                    }
                    _ => return,
                }
                window.refresh();
                cx.stop_propagation();
            })
    }

    fn overlay(
        self: &Rc<Self>,
        reader: &Rc<Reader>,
        spec: &RichText,
        bounds: Bounds<Pixels>,
        cx: &App,
    ) -> AnyElement {
        let mut root = self.pointer(reader, spec, bounds);
        // Wrapping preserves document order: all boxes of one link are adjacent.
        let mut last = None;
        let t = reader.theme;
        let rows = if self
            .runs
            .iter()
            .any(|r| r.span(&reader.document).action.is_some())
        {
            self.rows.as_slice()
        } else {
            &[]
        };
        for row in rows {
            for piece in &row.pieces {
                let span = self.runs[piece.span].span(&reader.document);
                let Some(action) = &span.action else {
                    continue;
                };
                let rect = row.rect(piece);
                let area = div()
                    .absolute()
                    .left(rect.origin.x)
                    .top(rect.origin.y)
                    .w(rect.size.width)
                    .h(rect.size.height)
                    .cursor_pointer();
                if last.replace(piece.span) == Some(piece.span) {
                    root = root.child(area);
                    continue;
                }
                let action_key = action.clone();
                let action_click = action.clone();
                let key = spec.activate.clone();
                let click = spec.activate.clone();
                let role = if matches!(action, TextAction::Link { .. }) {
                    gpui::Role::Link
                } else {
                    gpui::Role::Button
                };

                root = root.child(
                    area.id(("span", piece.span))
                        .role(role)
                        .aria_label(span.text.clone())
                        .focusable()
                        .tab_stop(true)
                        .focus_visible(move |d| d.border_1().border_color(t.accent))
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            click(action_click.clone(), window, cx);
                        })
                        .on_key_down(move |ev, window, cx| {
                            let mods = ev.keystroke.modifiers;
                            if !mods.platform
                                && !mods.alt
                                && !mods.control
                                && matches!(ev.keystroke.key.as_str(), "enter" | "space")
                            {
                                cx.stop_propagation();
                                if !ev.is_held {
                                    key(action_key.clone(), window, cx);
                                }
                            }
                        }),
                );
            }
        }
        if self.fold {
            let fold = reader.clone();
            let expanded = reader.expanded.get();
            let label = if expanded {
                spec.locale.pick("收起", "Collapse")
            } else {
                spec.locale.pick("展开全文", "Show more")
            };
            let toggle = move |window: &mut Window| {
                fold.expanded.set(!expanded);
                fold.layout.borrow_mut().take();
                fold.press.set(None);
                fold.selection.set((0, 0));
                window.refresh();
            };
            let accessible = toggle.clone();
            root = root.child(
                div()
                    .id("expand")
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .h(t.control_h_md)
                    .px(px(4.))
                    .text_size(t.text_sm)
                    .text_color(t.accent)
                    .child(label)
                    .role(gpui::Role::Button)
                    .aria_label(label)
                    .aria_expanded(expanded)
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .focus_visible(move |d| d.border_1().border_color(t.accent))
                    .on_a11y_action(AccessibleAction::Click, move |_, w, _| accessible(w))
                    .on_click(move |_, w, cx| {
                        cx.stop_propagation();
                        toggle(w);
                    })
                    // GPUI triggers on_click on key-up. Swallow the key-down
                    // so the player does not handle the same Enter or Space.
                    .on_key_down(|ev, _, cx| {
                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                        }
                    }),
            );
        }
        if let Some(at) = reader.copy_menu.get() {
            root = root.child(reader.menu(at, spec, cx));
        }
        root.into_any_element()
    }
}

impl Element for RichText {
    type RequestLayoutState = Rc<Reader>;
    type PrepaintState = (Rc<Layout>, AnyElement);

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let fonts = ThemeFonts::of(cx);
        let scale = window.scale_factor();
        let reader = window.with_element_state(
            id.expect("rich text has a stable id"),
            |last: Option<Rc<Reader>>, _| {
                let state = last
                    .filter(|s| {
                        s.identity == self.identity
                            && s.theme == self.theme
                            && s.scale == scale
                            && s.fonts.ui == fonts.ui
                            && s.fonts.mono == fonts.mono
                            && s.max_lines == self.max_lines
                            && s.expandable == self.expandable
                            && s.document.matches(&self.content)
                    })
                    .unwrap_or_else(|| {
                        Rc::new(Reader {
                            document: Document::new(&self.content),
                            fonts,
                            theme: self.theme,
                            scale,
                            identity: self.identity.clone(),
                            max_lines: self.max_lines,
                            expandable: self.expandable,
                            focus: cx.focus_handle(),
                            expanded: Cell::new(false),
                            copy_menu: Cell::new(None),
                            press: Cell::new(None),
                            last_bounds: Cell::new(None),
                            selection: Cell::new((0, 0)),
                            layout: RefCell::new(None),
                        })
                    });
                (state.clone(), state)
            },
        );
        let measure = reader.clone();
        let id =
            window.request_measured_layout(Style::default(), move |known, space, window, _| {
                let width = match (known.width, space.width) {
                    (Some(w), _) | (None, AvailableSpace::Definite(w)) => w,
                    // A min-content probe only needs our shrinkable minimum.
                    // Shaping a whole document at 1 px builds one row per glyph.
                    (None, AvailableSpace::MinContent) => {
                        return size(px(1.), measure.theme.text_md);
                    }
                    (None, AvailableSpace::MaxContent) => px(480.),
                };
                let layout = measure.layout(width, window);
                size(width, layout.height)
            });
        (id, reader)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        reader: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if reader.last_bounds.replace(Some(bounds)) != Some(bounds)
            || !reader.focus.is_focused(window)
            || !window.is_window_active()
        {
            reader.press.set(None);
            reader.copy_menu.set(None);
        }
        let layout = reader.layout(bounds.size.width, window);
        // A narrower folded document can hide the tail of the selection.
        // Do not silently copy text past the last visible grapheme.
        let end = layout.end();
        let (a, b) = reader.selection.get();
        reader.selection.set((a.min(end), b.min(end)));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(probe) = &self.probe {
            let mut links = 0;
            for row in &layout.rows {
                for piece in &row.pieces {
                    let name = match &layout.runs[piece.span].span(&reader.document).action {
                        Some(TextAction::Seek { .. }) => "rich_seek",
                        Some(TextAction::Link { .. }) if links < 2 => {
                            links += 1;
                            if links == 1 {
                                "rich_link"
                            } else {
                                "rich_link2"
                            }
                        }
                        _ if piece.image => "rich_image",
                        _ => continue,
                    };
                    let mut rect = row.rect(piece);
                    rect.origin += bounds.origin;
                    probe(name, rect);
                }
            }
            if layout.fold {
                let h = reader.theme.control_h_md;
                probe(
                    "rich_fold",
                    Bounds::new(point(bounds.left(), bounds.bottom() - h), size(h, h)),
                );
            }
        }
        let mut overlay = layout.overlay(reader, self, bounds, cx);
        overlay.prepaint_as_root(
            bounds.origin,
            size(
                AvailableSpace::Definite(bounds.size.width),
                AvailableSpace::Definite(bounds.size.height),
            ),
            window,
            cx,
        );
        (layout, overlay)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        reader: &mut Self::RequestLayoutState,
        (layout, overlay): &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if !reader.focus.is_focused(window) || !window.is_window_active() {
            reader.press.set(None);
        }
        // Mouse moves must keep their original owner when the pointer
        // leaves the document. A drag that returns to a link is still a drag.
        let drag = reader.clone();
        let motion_layout = layout.clone();
        let origin = bounds.origin;
        window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, _| {
            if !phase.capture() {
                return;
            }
            let Some(mut press) = drag.press.take() else {
                return;
            };
            if event.pressed_button != Some(MouseButton::Left) || !drag.focus.is_focused(window) {
                return;
            }
            let hit = motion_layout.hit(event.position - origin, &drag.document);
            press.update(event.position, origin, hit.caret);
            drag.press.set(Some(press));
            let next = (press.hit.caret, hit.caret);
            if drag.selection.replace(next) != next {
                window.refresh();
            }
        });
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            layout.paint(reader, &self.images, bounds.origin, window, cx);
            overlay.paint(window, cx);
        });
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) fn preview(
    model: &gpui::Entity<WindowShell>,
    t: ThemeTokens,
    probe: impl Fn(&'static str, Bounds<Pixels>) + 'static,
) -> AnyElement {
    use iris_api::content::InlineImage;
    let model = model.downgrade();
    let record = move |name, cx: &mut App| {
        let _ = model.update(cx, |shell, cx| {
            if let Some(preview) = &mut shell.control_preview {
                preview.record(name);
                shell.notify_ui(cx);
            }
        });
    };
    let copy = record.clone();
    let link = || TextSpan {
        action: Some(TextAction::Link {
            url: "https://example.org/".into(),
        }),
        ..TextSpan::new("参考资料")
    };
    RichText {
        id: "rich-preview".into(),
        content: TextContent::Blocks {
            blocks: vec![
                TextBlock {
                    kind: BlockKind::Heading { level: 2 },
                    spans: vec![TextSpan::new("阅读与时间点 · Notes")],
                },
                TextBlock {
                    kind: BlockKind::Paragraph,
                    spans: vec![
                        TextSpan::new("从 "),
                        TextSpan {
                            action: Some(TextAction::Seek { seconds: 72.0 }),
                            ..TextSpan::new("01:12")
                        },
                        TextSpan::new(
                            " 开始，拖选中文、Cafe\u{301} 和 👩🏽‍💻，复制时保留图像的替代文字 ",
                        ),
                        TextSpan {
                            image: Some(InlineImage {
                                url: "https://example.org/preview.png".into(),
                                width: 36,
                                height: 18,
                            }),
                            ..TextSpan::new("配图")
                        },
                        TextSpan::new("。"),
                        link(),
                        TextSpan::new(" · "),
                        link(),
                    ],
                },
                TextBlock {
                    kind: BlockKind::Quote,
                    spans: vec![TextSpan::new(
                        "选区跨越段落时保留显式换行。\n这里是一段引文。",
                    )],
                },
                TextBlock {
                    kind: BlockKind::Code,
                    spans: vec![TextSpan::new("let sample = 72;")],
                },
            ],
        },
        identity: None,
        images: vec![],
        max_lines: Some(4),
        expandable: true,
        theme: t,
        locale: UiLocale::ZhHans,
        probe: Some(Rc::new(probe)),
        activate: Rc::new(move |action, _, cx| {
            record(
                if matches!(action, TextAction::Seek { .. }) {
                    "rich_seek"
                } else {
                    "rich_link"
                },
                cx,
            );
        }),
        preview_copy: Some(Rc::new(move |_, cx| copy("rich_copy", cx))),
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection_row(doc: &Document) -> Row {
        Row {
            pieces: vec![Piece {
                span: 0,
                source: 0..doc.source.len(),
                line: Arc::default(),
                image: false,
                x: px(0.),
                width: px(0.),
                height: px(0.),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn copy_preserves_clusters_alt_text_and_only_real_line_breaks() {
        let doc = Document::new(&TextContent::Blocks {
            blocks: vec![
                TextBlock {
                    spans: vec![TextSpan::new("中👩🏽‍💻"), TextSpan::new("a\u{301}")],
                    ..Default::default()
                },
                TextBlock::default(),
                TextBlock {
                    spans: vec![
                        TextSpan {
                            image: Some(iris_api::content::InlineImage {
                                url: "https://example.org/i".into(),
                                width: 18,
                                height: 18,
                            }),
                            ..TextSpan::new("图")
                        },
                        TextSpan::new("文\n"),
                    ],
                    ..Default::default()
                },
            ],
        });
        assert_eq!(doc.source, "中👩🏽‍💻a\u{301}\n\n图文\n");
        let row = selection_row(&doc);
        for offset in 0..=doc.source.len() {
            let pos = row.nearest(&doc, offset);
            assert!(
                pos == doc.source.len() || doc.source.grapheme_indices(true).any(|(i, _)| i == pos)
            );
        }
    }

    /// Rows of `|`-separated pieces, ten units a character; `图` is an image.
    fn rows(source: &str, full: f32) -> Vec<String> {
        let mut atoms = Vec::new();
        let mut text = String::new();
        for (index, piece) in source.split('|').enumerate() {
            for ch in piece.chars() {
                atoms.push(Atom {
                    at: (index, text.len()),
                    ch: (ch != '图').then_some(ch),
                    width: px(10.),
                });
                text.push(ch);
            }
        }
        let mut start = 0;
        let mut rows = Vec::new();
        for (_, at) in breaks(atoms, px(full), usize::MAX) {
            rows.push(text[start..at].to_owned());
            start = at;
        }
        rows.push(text[start..].to_owned());
        rows
    }

    #[test]
    fn intact_spans_keep_their_shaping_and_offsets_at_a_wrap_boundary() {
        for (width, wrapped) in [(20., false), (19., true)] {
            let mut row = Row {
                y: px(0.),
                height: px(12.),
                left: px(3.),
                start: 0,
                ..Default::default()
            };
            row.pieces = ["一", "二"]
                .into_iter()
                .enumerate()
                .map(|(span, text)| {
                    let line = Arc::new(gpui::LineLayout {
                        len: text.len(),
                        width: px(10.),
                        ..Default::default()
                    });
                    Piece {
                        span,
                        source: span * 3..span * 3 + 3,
                        line,
                        image: false,
                        x: px(0.),
                        width: px(10.),
                        height: px(12.),
                    }
                })
                .collect::<Vec<_>>();
            let second = row.pieces[1].line.clone();
            let mut rows = Vec::new();
            assert!(!row.flow(
                &mut rows,
                px(width),
                usize::MAX,
                &Document::new(&TextContent::plain("一二")),
                |_| panic!("intact span reshaped")
            ));
            assert_eq!(rows.len(), usize::from(wrapped));
            let last = row.pieces.last().unwrap();
            assert!(Arc::ptr_eq(&second, &last.line));
            assert_eq!(last.source, 3..6);
            assert_eq!(last.x, px(if wrapped { 3. } else { 13. }));
            assert_eq!(row.start, if wrapped { 3 } else { 0 });
        }
    }

    #[test]
    fn folds_keep_styled_graphemes_and_image_alternatives_together() {
        let mut flag = TextSpan::new("🇳");
        flag.style.bold = true;
        let image = TextSpan {
            image: Some(iris_api::content::InlineImage {
                url: "https://example.org/flag.png".into(),
                width: 20,
                height: 20,
            }),
            ..TextSpan::new("map")
        };
        let doc = Document::new(&TextContent::Blocks {
            blocks: vec![TextBlock {
                spans: vec![TextSpan::new("🇨"), flag, image, TextSpan::new("\u{301}x")],
                ..Default::default()
            }],
        });
        let mut offset = 0;
        let pieces = doc.blocks[0]
            .spans
            .iter()
            .enumerate()
            .map(|(span, text)| {
                let start = offset;
                offset += text.text.len();
                Piece {
                    span,
                    source: start..offset,
                    line: Arc::default(),
                    image: text.image.is_some(),
                    x: px(0.),
                    width: px(10.),
                    height: px(12.),
                }
            })
            .collect::<Vec<_>>();
        let mut units = atoms(&pieces, &doc);
        let flag = units.next().unwrap();
        assert_eq!((flag.at, flag.width), ((0, 0), px(20.)));
        assert_eq!(units.next().unwrap().ch, None);
        assert_eq!(units.next().unwrap().at, (3, 11));
        assert_eq!(breaks(atoms(&pieces, &doc), px(1.), 1), [(2, 8)]);
        let row = selection_row(&doc);
        assert_eq!(row.nearest(&doc, 4), 8);
        assert_eq!(row.nearest(&doc, 9), 8);
        assert_eq!(row.nearest(&doc, 10), 11);
    }

    #[test]
    fn hard_breaks_keep_crlf_in_copies_but_out_of_both_rows() {
        let doc = Document::new(&TextContent::plain("A\r\nB\r"));
        assert_eq!(doc.line_part(0..2), "A");
        assert_eq!(doc.line_part(1..2), "");
        assert_eq!(doc.line_part(3..5), "B\r");
        assert_eq!(doc.source, "A\r\nB\r");
    }

    #[test]
    fn fold_stops_scanning_at_the_first_hidden_row() {
        let atoms = (0..2)
            .map(|i| Atom {
                at: (0, i),
                ch: Some('a'),
                width: px(10.),
            })
            .chain(std::iter::once_with(|| panic!("scanned past the fold")));
        assert_eq!(breaks(atoms, px(1.), 1), [(0, 1)]);
    }

    #[test]
    fn rows_do_not_strand_punctuation() {
        assert_eq!(rows("一二三四，五六", 40.), ["一二三", "四，五六"]);
        assert_eq!(rows("一二三四。”五", 50.), ["一二三", "四。”五"]);
        assert_eq!(rows("一二三（四五）", 40.), ["一二三", "（四五）"]);
        // The mark may sit in the next span, or follow an image.
        assert_eq!(rows("一二|三四|。五", 40.), ["一二三", "四。五"]);
        assert_eq!(rows("一二三图，四", 40.), ["一二三", "图，四"]);
        // A mark that fits stays where it is.
        assert_eq!(rows("一二三，四", 40.), ["一二三，", "四"]);
    }

    #[test]
    fn rows_keep_words_whole_and_fill_up_next_to_chinese() {
        assert_eq!(rows("ab cd ef", 50.), ["ab ", "cd ef"]);
        assert_eq!(rows("ab cd|ef", 60.), ["ab ", "cdef"]);
        assert_eq!(rows("ab 一二三四", 50.), ["ab 一二", "三四"]);
        assert_eq!(rows("一二abc", 40.), ["一二", "abc"]);
        assert_eq!(rows("abcdefg", 30.), ["abc", "def", "g"]);
        assert_eq!(rows("一。。。。", 30.), ["一。。", "。。"]);
        assert_eq!(rows("", 30.), [""]);
    }

    #[test]
    fn selection_rounds_to_the_closest_grapheme_across_span_boundaries() {
        let text = "e\u{301}🇨🇳👩🏽‍💻\r\nक्ष";
        let doc = Document::new(&TextContent::Blocks {
            blocks: vec![TextBlock {
                spans: text.chars().map(|c| TextSpan::new(c.to_string())).collect(),
                ..Default::default()
            }],
        });
        let row = selection_row(&doc);
        for (i, g) in text.grapheme_indices(true) {
            for j in 0..g.len() {
                assert_eq!(
                    row.nearest(&doc, i + j),
                    if j * 2 < g.len() { i } else { i + g.len() }
                );
            }
        }
        assert_eq!(row.nearest(&doc, usize::MAX), text.len());
    }

    #[test]
    fn adjacent_links_have_distinct_hit_boxes_and_reserve_inline_image_space() {
        let span = TextSpan {
            text: "图".into(),
            action: Some(TextAction::Link {
                url: "https://example.org/".into(),
            }),
            ..Default::default()
        };
        let doc = Document::new(&TextContent::Blocks {
            blocks: vec![TextBlock {
                spans: vec![span.clone(), span],
                ..Default::default()
            }],
        });
        let layout = Layout {
            width: px(60.),
            aria_label: doc.source.clone(),
            runs: (0..2)
                .map(|index| Run {
                    block: 0,
                    index,
                    style: TextRun::default(),
                })
                .collect(),
            rows: vec![Row {
                y: px(8.),
                height: px(40.),
                left: px(4.),
                start: 0,
                pieces: (0..2)
                    .map(|i| Piece {
                        span: i,
                        source: i * 3..(i + 1) * 3,
                        line: Arc::default(),
                        image: true,
                        x: px(4. + 20. * i as f32),
                        width: px(20.),
                        height: px(20.),
                    })
                    .collect(),
                ..Default::default()
            }],
            fold: false,
            height: px(48.),
        };
        let hit = |x, y| layout.hit(point(px(x), px(y)), &doc);
        assert_eq!(hit(3., 32.).target, None);
        assert_eq!(hit(6., 26.).target, None);
        assert_eq!(hit(6., 32.).target, Some(0));
        assert_eq!(hit(6., 32.).caret, 0);
        assert_eq!(hit(18., 32.).caret, 3);
        assert_eq!(hit(24., 32.).target, Some(1));
        assert_eq!(hit(42., 32.).caret, 6);
        assert_eq!(hit(48., 32.).target, None);
        assert_eq!(hit(26., 50.).target, None);
    }

    #[test]
    fn action_requires_same_occurrence_and_no_drag_or_scroll() {
        let origin = point(px(0.), px(0.));
        let one = Hit {
            caret: 2,
            target: Some(1),
        };
        let mut press = Press {
            down: origin,
            hit: one,
            dragged: false,
            origin,
        };
        assert_eq!(press.released_on(one), Some(1));
        assert_eq!(
            press.released_on(Hit {
                target: Some(2),
                ..one
            }),
            None
        );
        let mut shifted = press;
        shifted.update(origin, point(px(0.), px(1.)), 2);
        assert_eq!(shifted.released_on(one), None);
        press.update(point(px(10.), px(0.)), origin, 3);
        press.update(origin, origin, 2);
        assert_eq!(press.released_on(one), None);
    }
}
