//! Lays out and paints the visible part of the text.
use super::{
    Editor, Top,
    layout::{CACHE_GEN, Frame, Line},
};
use gpui::{
    App, Bounds, ContentMask, Corners, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, PaintQuad,
    Pixels, Point, ShapedLine, Style as BoxStyle, TextAlign, TextRun, Window, fill, point, px,
    relative, size,
};
use std::{ops::Range, rc::Rc};

pub(super) const FOLD_WIDTH: Pixels = px(20.);
pub(super) const SCROLLBAR: Pixels = px(12.);

pub(super) struct EditorElement {
    pub editor: Entity<Editor>,
}

pub(super) struct Painted {
    hitbox: Hitbox,
    lines: Vec<(Rc<Line>, Pixels)>,
    text: Bounds<Pixels>,
    under: Vec<PaintQuad>,
    over: Vec<PaintQuad>,
    labels: Vec<(ShapedLine, Point<Pixels>)>,
    thumb: Option<Bounds<Pixels>>,
}

impl EditorElement {
    fn pointer(&self, hitbox: &Hitbox, w: &mut Window, cx: &App) {
        let e = self.editor.read(cx);
        let at = w.mouse_position();
        let over = e
            .frame
            .as_ref()
            .is_none_or(|f| at.x >= f.text.left() && at.x < f.bounds.right() - SCROLLBAR);
        let style = if !over || (!e.model.multiline && !hitbox.is_hovered(w)) {
            CursorStyle::Arrow
        } else if e.drag.is_none() && e.link_at(at).is_some() {
            CursorStyle::PointingHand
        } else {
            CursorStyle::IBeam
        };
        w.set_cursor_style(style, hitbox);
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
        w: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let f = relative(1.).into();
        (
            w.request_layout(
                BoxStyle {
                    size: size(f, f),
                    ..Default::default()
                },
                [],
                cx,
            ),
            (),
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        w: &mut Window,
        cx: &mut App,
    ) -> Painted {
        let hitbox = w.insert_hitbox(bounds, HitboxBehavior::Normal);
        self.editor.update(cx, |e, cx| {
            let typing = e.focus.is_focused(w) && w.is_window_active();
            e.sync_blink(typing, cx);
            e.lay_out(bounds, hitbox, typing, w)
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        p: &mut Painted,
        w: &mut Window,
        cx: &mut App,
    ) {
        let (focus, lh, left_scroll, dim) = {
            let e = self.editor.read(cx);
            (e.focus.clone(), e.style.line_height, e.left, e.style.dim)
        };
        w.handle_input(
            &focus,
            ElementInputHandler::new(p.text, self.editor.clone()),
            cx,
        );
        w.with_content_mask(Some(ContentMask { bounds }), |w| {
            p.under.drain(..).for_each(|q| w.paint_quad(q));
            for (label, at) in &p.labels {
                let _ = label.paint(*at, lh, TextAlign::Left, None, w, cx);
            }
            let tm = Bounds::from_corners(
                point(p.text.left() - px(2.), bounds.top()),
                bounds.bottom_right(),
            );
            w.with_content_mask(Some(ContentMask { bounds: tm }), |w| {
                for (line, y) in &p.lines {
                    let origin = point(p.text.left() - left_scroll, *y);
                    if let Some((img, _)) = &line.picture {
                        if let Some(a) = line.picture_bounds(origin) {
                            let _ =
                                w.paint_image(a, a, Corners::all(px(10.)), img.clone(), 0, false);
                        }
                    } else {
                        let rh = line.row_height(lh);
                        let _ = line.shaped.paint(origin, rh, TextAlign::Left, None, w, cx);
                    }
                }
                p.over.drain(..).for_each(|q| w.paint_quad(q));
            });
            if let Some(thumb) = p.thumb {
                w.paint_quad(fill(thumb, dim.opacity(0.45)).corner_radii(px(3.)));
            }
        });
        self.pointer(&p.hitbox, w, cx);
        super::mouse::listen(&self.editor, &p.hitbox, w);
    }
}

impl Editor {
    fn label(&self, text: String, color: Hsla, w: &Window) -> ShapedLine {
        let r = TextRun {
            len: text.len(),
            font: self.style.font.clone(),
            color,
            ..Default::default()
        };
        w.text_system()
            .shape_line(text.into(), self.style.size - px(1.), &[r], None)
    }

    fn chrome(&self, tag: u8, id: usize, w: &Window) -> ShapedLine {
        if let Some(s) = self.cache.borrow().labels.get(&(tag, id)) {
            return s.clone();
        }
        let color = if tag == 2 {
            self.style.text
        } else {
            self.style.dim
        };
        let text = match tag {
            0 => "0".repeat(id),
            1 | 2 => (id + 1).to_string(),
            _ => if id != 0 { "›" } else { "⌄" }.into(),
        };
        let s = self.label(text, color, w);
        let mut c = self.cache.borrow_mut();
        if c.labels.len() >= CACHE_GEN {
            c.labels.clear();
        }
        c.labels.insert((tag, id), s.clone());
        s
    }

    fn lay_out(
        &mut self,
        bounds: Bounds<Pixels>,
        hitbox: Hitbox,
        typing: bool,
        w: &mut Window,
    ) -> Painted {
        let style = self.style.clone();
        let (lh, multi) = (style.line_height, self.model.multiline);
        let gutter = if !multi {
            px(0.)
        } else if style.line_numbers {
            let digits = self.model.line_count().max(100).ilog10() as usize + 1;
            self.chrome(0, digits, w).width() + px(20.) + FOLD_WIDTH
        } else {
            FOLD_WIDTH
        };
        let right = if multi { SCROLLBAR + px(4.) } else { px(2.) };
        let spare = style.measure.map_or(px(0.), |measure| {
            (bounds.size.width - gutter - right - measure).max(px(0.))
        });
        let tl = bounds.left() + gutter + (spare / 2.).round();
        let tr = (bounds.right() - right - (spare / 2.).round()).max(tl + px(40.));
        let text = Bounds::from_corners(point(tl, bounds.top()), point(tr, bounds.bottom()));
        if self.wrap != text.size.width {
            self.wrap = text.size.width;
            self.clear_cache();
        }
        if multi {
            self.drag_scroll(bounds, w);
            self.settle(bounds.size.height, w);
            if std::mem::take(&mut self.reveal) {
                self.reveal_caret(bounds.size.height, w);
            }
        } else {
            self.top = Top::default();
        }

        let (mut lines, mut y, mut next) = (
            Vec::new(),
            bounds.top() - self.top.offset,
            Some(self.top.line),
        );
        while let Some(index) = next.filter(|_| y < bounds.bottom()) {
            let line = self.shape(index, w);
            let tall = line.height(lh);
            lines.push((line, y));
            y += tall;
            next = self.model.next_line(index);
        }
        if !multi && let Some((line, _)) = lines.first() {
            let (x, room) = (
                line.x(0, self.model.primary().head),
                text.size.width - px(2.),
            );
            let max_left = (line.shaped.width() - room).max(px(0.));
            self.left = self.left.clamp(x - room, x).min(max_left).max(px(0.));
        }

        let left = text.left() - self.left;
        let (mut under, mut over, mut labels) = (Vec::new(), Vec::new(), Vec::new());
        let sels = &self.model.selections;
        let hl_line = sels.len() > 1 || sels[0].is_empty();
        let rect = |o, bw, bh| Bounds::new(o, size(bw, bh));
        for (line, y) in &lines {
            let (origin, span) = (point(left, *y), line.start..line.start + line.len());
            let lo = sels.partition_point(|s| s.range().end < span.start);
            let hi = lo + sels[lo..].partition_point(|s| s.range().start <= span.end);
            let line_sels = &sels[lo..hi];
            let active = line_sels
                .iter()
                .any(|s| (span.start..=span.end).contains(&s.head));
            if multi && active && typing && hl_line {
                let b = rect(point(bounds.left(), *y), bounds.size.width, line.height(lh));
                under.push(fill(b, style.current_line));
            }
            let mut cover = |r: &Range<usize>, past: bool, color| {
                if r.start <= span.end && r.end >= span.start {
                    let p = r.start.max(span.start) - span.start..r.end.min(span.end) - span.start;
                    for q in line.cover(p, past && r.end > span.end, origin, lh) {
                        under.push(fill(q, color));
                    }
                }
            };
            if self.find_bar.is_some() {
                let ms = self.model.find.matches();
                let first = ms.partition_point(|m| m.end <= span.start);
                for found in ms[first..].iter().take_while(|m| m.start < span.end) {
                    cover(found, false, style.matched);
                }
            }
            for s in line_sels {
                if !s.is_empty() {
                    let p = s.range();
                    cover(&p, true, style.selection);
                    if p.start <= span.start
                        && span.end <= p.end
                        && let Some(area) = line.picture_bounds(origin)
                    {
                        over.push(fill(area, style.selection));
                    }
                }
                if typing && self.caret_on && (span.start..=span.end).contains(&s.head) {
                    let col = s.head - span.start;
                    let (row, rh, ins) =
                        (line.row_of(col), line.row_height(lh), (lh * 0.14).round());
                    let at = point(left + line.x(row, col) - px(1.), *y + rh * row + ins);
                    over.push(fill(rect(at, px(2.), rh - ins * 2.), style.caret));
                }
            }
            if multi {
                if style.line_numbers {
                    let num = self.chrome(if active { 2 } else { 1 }, line.index, w);
                    let drop = (line.row_height(lh) - lh) / 2.;
                    let at = point(tl - FOLD_WIDTH - num.width(), *y + drop);
                    labels.push((num.clone(), at));
                }
                if let Some(range) = self.model.fold_range(line.index) {
                    let folded = self.model.is_folded(line.index);
                    let sign = self.chrome(3, usize::from(folded), w);
                    let sx = tl - FOLD_WIDTH + (FOLD_WIDTH - sign.width()) / 2.;
                    let drop = (line.row_height(lh) - lh) / 2.;
                    labels.push((sign, point(sx, *y + drop)));
                    if folded {
                        let row = line.rows.len() - 1;
                        let note = format!("{} {}", range.len(), self.labels.folded);
                        let pos = point(
                            left + line.x(row, line.len()) + px(16.),
                            *y + drop + line.row_height(lh) * row,
                        );
                        labels.push((self.label(note, style.dim, w), pos));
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
            labels,
            thumb,
        }
    }

    fn thumb(&self, bounds: Bounds<Pixels>, shown: usize) -> Option<Bounds<Pixels>> {
        let total = self.model.visible_index(self.model.last_line()) + 1;
        if !self.model.multiline || (shown >= total && self.top == Top::default()) {
            return None;
        }
        let track = bounds.size.height;
        let tall = (track * (shown as f32 / total as f32)).clamp(px(28.).min(track), track);
        let denom = total.saturating_sub(shown).max(1) as f32;
        let part = (self.model.visible_index(self.top.line) as f32 / denom).min(1.);
        let x = bounds.right() - SCROLLBAR + px(3.);
        Some(Bounds::new(
            point(x, bounds.top() + (track - tall) * part),
            size(px(6.), tall),
        ))
    }
}
