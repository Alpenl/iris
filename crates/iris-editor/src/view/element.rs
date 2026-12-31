//! Lays out and paints the visible part of the text.
use super::{
    Editor,
    layout::{Frame, Line},
};
use gpui::{
    App, Bounds, CursorStyle, Element, ElementId, ElementInputHandler, Entity, GlobalElementId,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, PaintQuad, Pixels, ShapedLine,
    SharedString, Size, Style as BoxStyle, TextAlign, TextRun, Window, fill, point, px, relative,
    size,
};
use std::{ops::Range, rc::Rc};

pub(super) const FOLD_WIDTH: Pixels = px(20.);
const SCROLLBAR: Pixels = px(12.);
/// Keeps a tag clear of the text beside it and of the rows around it.
const TAG_INSET: Size<Pixels> = size(px(2.), px(3.));

pub(super) struct EditorElement {
    editor: Entity<Editor>,
}

pub(super) struct Painted {
    hitbox: Hitbox,
    lines: Vec<(Rc<Line>, Pixels)>,
    text: Bounds<Pixels>,
    under: Vec<PaintQuad>,
    /// Tints pictures that are part of a selection.
    over: Vec<PaintQuad>,
    carets: Vec<PaintQuad>,
    labels: Vec<(ShapedLine, gpui::Point<Pixels>)>,
    thumb: Option<Bounds<Pixels>>,
}

impl EditorElement {
    pub fn new(editor: Entity<Editor>) -> Self {
        Self { editor }
    }
}

impl Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = Painted;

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
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = BoxStyle::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Painted {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.editor.update(cx, |editor, cx| {
            let typing = editor.focus.is_focused(window) && window.is_window_active();
            editor.sync_blink(typing, cx);
            editor.lay_out(bounds, hitbox, typing, window)
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        painted: &mut Painted,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.editor.read(cx).focus.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(painted.text, self.editor.clone()),
            cx,
        );
        let line_height = self.editor.read(cx).style.line_height;
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for quad in painted.under.drain(..) {
                window.paint_quad(quad);
            }
            for (label, at) in &painted.labels {
                let _ = label.paint(*at, line_height, TextAlign::Left, None, window, cx);
            }
            window.with_content_mask(
                Some(gpui::ContentMask {
                    bounds: Bounds::from_corners(
                        point(painted.text.left() - px(2.), bounds.top()),
                        bounds.bottom_right(),
                    ),
                }),
                |window| {
                    for (line, y) in &painted.lines {
                        let origin = point(painted.text.left() - self.editor.read(cx).left, *y);
                        if let Some((image, _)) = &line.picture {
                            if let Some(area) = line.picture_bounds(origin) {
                                let _ = window.paint_image(
                                    area,
                                    area,
                                    gpui::Corners::all(px(6.)),
                                    image.clone(),
                                    0,
                                    false,
                                );
                            }
                            continue;
                        }
                        let _ = line.shaped.paint(
                            origin,
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    for quad in painted.over.drain(..) {
                        window.paint_quad(quad);
                    }
                    for caret in painted.carets.drain(..) {
                        window.paint_quad(caret);
                    }
                },
            );
            if let Some(thumb) = painted.thumb {
                let color = self.editor.read(cx).style.dim.opacity(0.45);
                window.paint_quad(fill(thumb, color).corner_radii(px(3.)));
            }
        });
        self.pointer(&painted.hitbox, window, cx);
        super::mouse::listen(&self.editor, &painted.hitbox, window);
    }
}

impl EditorElement {
    fn pointer(&self, hitbox: &Hitbox, window: &mut Window, cx: &App) {
        let editor = self.editor.read(cx);
        let at = window.mouse_position();
        let over_text = editor
            .frame
            .as_ref()
            .is_none_or(|f| at.x >= f.text.left() && at.x < f.bounds.right() - SCROLLBAR);
        let style = if !over_text || !editor.model.multiline && !hitbox.is_hovered(window) {
            CursorStyle::Arrow
        } else if editor.drag.is_none() && editor.link_at(at).is_some() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        window.set_cursor_style(style, hitbox);
    }
}

impl Editor {
    fn label(&self, text: String, color: Hsla, window: &Window) -> ShapedLine {
        let run = TextRun {
            len: text.len(),
            font: self.style.font.clone(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window.text_system().shape_line(
            SharedString::from(text),
            self.style.size - px(1.),
            &[run],
            None,
        )
    }

    fn lay_out(
        &mut self,
        bounds: Bounds<Pixels>,
        hitbox: Hitbox,
        typing: bool,
        window: &mut Window,
    ) -> Painted {
        let style = self.style.clone();
        let line_height = style.line_height;
        let multiline = self.model.multiline;
        let gutter = if multiline && style.line_numbers {
            let digits = self.model.line_count().max(100).to_string();
            self.label(digits, style.dim, window).width() + px(20.) + FOLD_WIDTH
        } else if multiline {
            FOLD_WIDTH
        } else {
            px(0.)
        };
        let right = if multiline {
            SCROLLBAR + px(4.)
        } else {
            px(2.)
        };
        let text = Bounds::from_corners(
            point(bounds.left() + gutter, bounds.top()),
            point(
                (bounds.right() - right).max(bounds.left() + gutter + px(40.)),
                bounds.bottom(),
            ),
        );
        let height = bounds.size.height;
        self.wrap = text.size.width;
        if multiline {
            self.drag_scroll(bounds, window);
            self.settle(height, window);
            if std::mem::take(&mut self.reveal) {
                self.reveal_caret(height, window);
            }
        } else {
            self.top = super::Top::default();
        }

        let mut lines = Vec::new();
        let mut y = bounds.top() - self.top.offset;
        let mut next = Some(self.top.line);
        while let Some(index) = next.filter(|_| y < bounds.bottom()) {
            let line = self.shape(index, window);
            let tall = line.height(line_height);
            lines.push((line, y));
            y += tall;
            next = self.model.next_line(index);
        }
        if !multiline && let Some((line, _)) = lines.first() {
            let x = line.x(0, self.model.primary().head);
            let room = text.size.width - px(2.);
            let end = (line.shaped.width() - room).max(px(0.));
            self.left = self.left.clamp(x - room, x).min(end).max(px(0.));
        }

        let left = text.left() - self.left;
        let mut under = Vec::new();
        let mut over = Vec::new();
        let mut carets = Vec::new();
        let mut labels = Vec::new();
        let primary = self.model.primary();
        let single = self.model.selections().len() == 1 && primary.is_empty();
        let active: Vec<usize> = self
            .model
            .selections()
            .iter()
            .map(|s| self.model.line_of(s.head))
            .collect();
        for (line, y) in &lines {
            let origin = point(left, *y);
            let span = line.start..line.start + line.len;
            let is_active = active.contains(&line.index);
            if multiline && is_active && typing && (single || active.len() > 1) {
                let area = Bounds::new(
                    point(bounds.left(), *y),
                    size(bounds.size.width, line.height(line_height)),
                );
                under.push(fill(area, style.current_line));
            }
            for tag in &line.tags {
                under.extend(
                    line.cover(tag.clone(), false, origin, line_height)
                        .into_iter()
                        .map(|row| {
                            let area = Bounds::from_corners(
                                row.origin + point(TAG_INSET.width, TAG_INSET.height),
                                row.bottom_right() - point(TAG_INSET.width, TAG_INSET.height),
                            );
                            fill(area, style.link.opacity(0.14)).corner_radii(px(4.))
                        }),
                );
            }
            let mut cover = |range: &Range<usize>, past: bool, color| {
                if range.start > span.end || range.end < span.start {
                    return;
                }
                let part =
                    range.start.max(span.start) - span.start..range.end.min(span.end) - span.start;
                under.extend(
                    line.cover(part, past && range.end > span.end, origin, line_height)
                        .into_iter()
                        .map(|quad| fill(quad, color)),
                );
            };
            if self.find_bar.is_some() {
                // Matches are sorted, so skip straight to this line.
                let matches = self.model.find.matches();
                let first = matches.partition_point(|m| m.end <= span.start);
                for found in matches[first..].iter().take_while(|m| m.start < span.end) {
                    cover(found, false, style.matched);
                }
            }
            for s in self.model.selections() {
                if !s.is_empty() {
                    cover(&s.range(), true, style.selection);
                    let picked = s.range();
                    if picked.start <= span.start
                        && span.end <= picked.end
                        && let Some(area) = line.picture_bounds(origin)
                    {
                        over.push(fill(area, style.selection));
                    }
                }
                if typing && self.caret_on && (span.start..=span.end).contains(&s.head) {
                    let column = s.head - span.start;
                    let row = line.row_of(column);
                    let row_height = line.row_height(line_height);
                    let inset = (line_height * 0.14).round();
                    let at = point(
                        left + line.x(row, column) - px(1.),
                        *y + row_height * row + inset,
                    );
                    carets.push(fill(
                        Bounds::new(at, size(px(2.), row_height - inset * 2.)),
                        style.caret,
                    ));
                }
            }
            if multiline {
                let color = if is_active { style.text } else { style.dim };
                if style.line_numbers {
                    let number = self.label((line.index + 1).to_string(), color, window);
                    let x = text.left() - FOLD_WIDTH - number.width();
                    labels.push((number, point(x, *y)));
                }
                if let Some(range) = self.model.fold_range(line.index) {
                    let folded = self.model.is_folded(line.index);
                    let sign = if folded { "›" } else { "⌄" };
                    let sign = self.label(sign.into(), style.dim, window);
                    let x = text.left() - FOLD_WIDTH + (FOLD_WIDTH - sign.width()) / 2.;
                    labels.push((sign, point(x, *y)));
                    if folded {
                        let note = format!("{} {}", range.len(), self.labels.folded);
                        let row = line.rows.len() - 1;
                        let x = left + line.x(row, line.len) + px(16.);
                        labels.push((
                            self.label(note, style.dim, window),
                            point(x, *y + line_height * row),
                        ));
                    }
                }
            }
        }

        let thumb = self.thumb(bounds, lines.len());
        self.frame = Some(Frame {
            bounds,
            text,
            lines: lines.clone(),
            thumb,
        });
        Painted {
            hitbox,
            lines,
            text,
            under,
            over,
            carets,
            labels,
            thumb,
        }
    }

    /// Lines differ in height once they wrap, so the thumb counts lines.
    fn thumb(&self, bounds: Bounds<Pixels>, shown: usize) -> Option<Bounds<Pixels>> {
        let total = self.model.visible_index(self.model.last_line()) + 1;
        if !self.model.multiline || (shown >= total && self.top == super::Top::default()) {
            return None;
        }
        let track = bounds.size.height;
        let tall = (track * (shown as f32 / total as f32)).clamp(px(28.).min(track), track);
        let first = self.model.visible_index(self.top.line) as f32;
        let part = (first / total.saturating_sub(shown).max(1) as f32).min(1.);
        Some(Bounds::new(
            point(
                bounds.right() - SCROLLBAR + px(3.),
                bounds.top() + (track - tall) * part,
            ),
            size(px(6.), tall),
        ))
    }
}
