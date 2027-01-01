//! Clicking, dragging, wheel and scrollbar.
use super::{
    Editor, EditorEvent, Top,
    element::{FOLD_WIDTH, SCROLLBAR},
    layout::Line,
};
use crate::model::Selection;
use gpui::{
    Bounds, Context, DispatchPhase, Entity, Hitbox, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, Window, px,
};
use std::{ops::Range, rc::Rc};

pub(super) enum Drag {
    Text {
        origin: Range<usize>,
        unit: Unit,
        others: Vec<Selection>,
        link: Option<String>,
        at: Point<Pixels>,
    },
    Thumb(Pixels),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Unit {
    Character,
    Word,
    Line,
}

pub(super) fn listen(editor: &Entity<Editor>, hitbox: &Hitbox, w: &mut Window) {
    let (e, h) = (editor.clone(), hitbox.clone());
    w.on_mouse_event(move |ev: &MouseDownEvent, ph, w, cx| {
        if ph == DispatchPhase::Bubble && ev.button == MouseButton::Left && h.is_hovered(w) {
            e.update(cx, |e, cx| e.press(ev, w, cx));
            cx.stop_propagation();
        }
    });
    let e = editor.clone();
    w.on_mouse_event(move |ev: &MouseMoveEvent, ph, w, cx| {
        if ph == DispatchPhase::Bubble && e.read(cx).drag.is_some() {
            e.update(cx, |e, cx| e.pull(ev, w, cx));
            cx.stop_propagation();
        }
    });
    let e = editor.clone();
    w.on_mouse_event(move |ev: &MouseUpEvent, ph, _, cx| {
        if ph == DispatchPhase::Bubble && ev.button == MouseButton::Left {
            e.update(cx, |e, cx| {
                if let Some(Drag::Text { link: Some(l), .. }) = e.drag.take() {
                    cx.emit(EditorEvent::Link(l));
                }
            });
        }
    });
    let (e, h) = (editor.clone(), hitbox.clone());
    w.on_mouse_event(move |ev: &ScrollEvent, ph, w, cx| {
        if ph == DispatchPhase::Bubble && h.should_handle_scroll(w) && e.read(cx).model.multiline {
            e.update(cx, |e, cx| {
                let d = ev.delta.pixel_delta(e.style.line_height);
                e.scroll_by(-d.y, h.bounds.size.height, w);
                cx.notify();
            });
            cx.stop_propagation();
        }
    });
}

impl Editor {
    fn near_line(&self, y_pos: Pixels) -> Option<(&Rc<Line>, Pixels)> {
        let f = self.frame.as_ref()?;
        let i = f
            .lines
            .partition_point(|(_, y)| *y <= y_pos)
            .saturating_sub(1);
        f.lines.get(i).map(|(l, y)| (l, *y))
    }

    fn line_at_y(&self, y_pos: Pixels) -> Option<(&Rc<Line>, Pixels)> {
        self.near_line(y_pos)
            .filter(|(l, y)| y_pos >= *y && y_pos < *y + l.height(self.style.line_height))
    }

    /// Nearest offset to a point, also outside the text.
    pub(super) fn offset_at(&self, at: Point<Pixels>, back: bool) -> Option<usize> {
        let (f, (l, y)) = (self.frame.as_ref()?, self.near_line(at.y)?);
        let rh = l.row_height(self.style.line_height);
        let row = (((at.y - y).max(px(0.)) / rh) as usize).min(l.rows.len() - 1);
        Some(self.hit(l, row, at.x - f.text.left() + self.left, back))
    }

    /// The link whose own text is under the point, not merely the nearest one.
    pub(super) fn link_at(&self, at: Point<Pixels>) -> Option<String> {
        let (frame, (line, y)) = (self.frame.as_ref()?, self.line_at_y(at.y)?);
        if line.picture.is_some() {
            return None;
        }
        let (origin, lh) = (
            gpui::point(frame.text.left() - self.left, y),
            self.style.line_height,
        );
        let hit = |l: &&crate::Link| {
            line.cover(l.range.clone(), false, origin, lh)
                .iter()
                .any(|a| a.contains(&at))
        };
        line.links.iter().find(hit).map(|l| l.target.clone())
    }

    fn press(&mut self, ev: &MouseDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        w.focus(&self.focus, cx);
        if !self.model.marks.is_empty() {
            self.step(w, cx, |m| _ = m.commit());
        }
        let (at, m, n) = (ev.position, ev.modifiers, ev.click_count);
        let Some(frame) = &self.frame else { return };
        if at.x >= frame.bounds.right() - SCROLLBAR
            && let Some(t) = frame.thumb
        {
            let on = t.top() <= at.y && at.y <= t.bottom();
            let grab = if on {
                at.y - t.top()
            } else {
                t.size.height / 2.
            };
            self.drag = Some(Drag::Thumb(grab));
            return self.drag_thumb(at, grab, cx);
        }
        let in_fold = at.x < frame.text.left() && at.x >= frame.text.left() - FOLD_WIDTH;
        if in_fold
            && self.model.multiline
            && let Some((line, _)) = self.line_at_y(at.y)
            && self.model.fold_range(line.index).is_some()
        {
            let idx = line.index;
            self.model.toggle_fold(idx);
            return cx.notify();
        }
        let unit = match n {
            _ if self.model.multiline && at.x < frame.text.left() => Unit::Line,
            1 => Unit::Character,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let Some(offset) = self.offset_at(at, unit == Unit::Word) else {
            return;
        };
        let a = self.model.primary().anchor;
        let origin = if m.shift {
            a..a
        } else {
            self.unit_at(offset, unit)
        };
        let others = if !m.shift && m.alt {
            self.model.selections.clone()
        } else {
            Vec::new()
        };
        let link = ((!m.modified() || m.secondary(cx)) && n == 1)
            .then(|| self.link_at(at))
            .flatten();
        self.drag = Some(Drag::Text {
            origin,
            unit,
            others,
            link,
            at,
        });
        self.extend(offset, w, cx);
    }

    fn unit_at(&self, at: usize, unit: Unit) -> Range<usize> {
        match unit {
            Unit::Character => at..at,
            Unit::Word => self.model.word_at(at),
            Unit::Line => {
                let r = self.model.line_range(self.model.line_of(at));
                r.start..(r.end + 1).min(self.model.text.len())
            }
        }
    }

    fn stretch_selection(&mut self, to: usize) -> bool {
        let Some(Drag::Text {
            origin,
            unit,
            others,
            ..
        }) = &self.drag
        else {
            return false;
        };
        let end = self.unit_at(to, *unit);
        let sel = if end.start < origin.start {
            Selection::new(origin.end, end.start)
        } else {
            Selection::new(origin.start, end.end.max(origin.end))
        };
        let mut all = others.clone();
        all.push(sel);
        let p = all.len() - 1;
        self.model.select(all, p);
        true
    }

    fn extend(&mut self, to: usize, w: &mut Window, cx: &mut Context<Self>) {
        if self.stretch_selection(to) {
            self.moved(w, cx);
            self.reveal = false;
        }
    }

    fn pull(&mut self, event: &MouseMoveEvent, w: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let to = event.position;
        match &mut self.drag {
            Some(Drag::Thumb(grab)) => {
                let g = *grab;
                self.drag_thumb(to, g, cx);
            }
            Some(Drag::Text { link, at, unit, .. }) => {
                if (to.x - at.x).abs() + (to.y - at.y).abs() > px(3.) {
                    *link = None;
                }
                if link.is_none() {
                    *at = to;
                    let back = *unit == Unit::Word;
                    if let Some(offset) = self.offset_at(to, back) {
                        self.extend(offset, w, cx);
                    }
                }
            }
            None => {}
        }
    }

    fn drag_thumb(&mut self, at: Point<Pixels>, grab: Pixels, cx: &mut Context<Self>) {
        let Some(frame) = &self.frame else { return };
        let Some(thumb) = frame.thumb else { return };
        let track = (frame.bounds.size.height - thumb.size.height).max(px(1.));
        let part = ((at.y - grab - frame.bounds.top()) / track).clamp(0., 1.);
        self.top = if part >= 1. {
            Top::new(self.model.last_line(), px(1e6))
        } else {
            let total = self.model.visible_index(self.model.last_line()) + 1;
            let l = part * total.saturating_sub(frame.lines.len()) as f32;
            Top::new(
                self.model.visible_line(l as usize),
                self.style.line_height * l.fract(),
            )
        };
        cx.notify();
    }

    /// While text is dragged past an edge, keep scrolling and selecting.
    pub(super) fn drag_scroll(&mut self, bounds: Bounds<Pixels>, w: &mut Window) {
        let Some(&Drag::Text { at, link: None, .. }) = self.drag.as_ref() else {
            return;
        };
        let past = (at.y - bounds.top()).min(px(0.)) + (at.y - bounds.bottom()).max(px(0.));
        if past == px(0.) {
            return;
        }
        let before = self.top;
        self.scroll_by((past / 4.).clamp(px(-24.), px(24.)), bounds.size.height, w);
        if self.top == before {
            return;
        }
        let entity = w.current_view();
        w.on_next_frame(move |_, cx| cx.notify(entity));
        let lh = self.style.line_height;
        let x = at.x - self.frame.as_ref().map_or(bounds.left(), |f| f.text.left()) + self.left;
        let (mut l, mut y) = (self.shape(self.top.line, w), bounds.top() - self.top.offset);
        let (dy, back) = if past < px(0.) {
            (self.top.offset, true)
        } else {
            while let Some(ix) = self.model.next_line(l.index) {
                let ny = y + l.height(lh);
                if ny >= bounds.bottom() {
                    break;
                }
                (y, l) = (ny, self.shape(ix, w));
            }
            (bounds.bottom() - y, false)
        };
        let row = ((dy.max(px(0.)) / l.row_height(lh)) as usize).min(l.rows.len() - 1);
        if self.stretch_selection(self.hit(&l, row, x, back)) {
            w.notify_text_selection_changed(&self.focus);
        }
    }
}
