//! Clicking, dragging, wheel and scrollbar.
use super::{Editor, EditorEvent, element::FOLD_WIDTH};
use crate::model::Selection;
use gpui::{
    Bounds, Context, DispatchPhase, Entity, Hitbox, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollEvent, Window, px,
};
use std::ops::Range;

pub(super) enum Drag {
    Text {
        /// The word, line or caret where the press began.
        origin: Range<usize>,
        unit: Unit,
        /// Carets that were there before an additional one was dragged out.
        others: Vec<Selection>,
        /// A click that never moves follows this link.
        link: Option<String>,
        at: Point<Pixels>,
    },
    Thumb {
        grab: Pixels,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Unit {
    Character,
    Word,
    Line,
}

pub(super) fn listen(editor: &Entity<Editor>, hitbox: &Hitbox, window: &mut Window) {
    window.on_mouse_event({
        let (editor, hitbox) = (editor.clone(), hitbox.clone());
        move |event: &MouseDownEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble
                && event.button == MouseButton::Left
                && hitbox.is_hovered(window)
            {
                editor.update(cx, |editor, cx| editor.press(event, window, cx));
                cx.stop_propagation();
            }
        }
    });
    window.on_mouse_event({
        let editor = editor.clone();
        move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble && editor.read(cx).drag.is_some() {
                editor.update(cx, |editor, cx| editor.pull(event, window, cx));
                cx.stop_propagation();
            }
        }
    });
    window.on_mouse_event({
        let editor = editor.clone();
        move |event: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && event.button == MouseButton::Left {
                editor.update(cx, |editor, cx| {
                    if let Some(Drag::Text {
                        link: Some(link), ..
                    }) = editor.drag.take()
                    {
                        cx.emit(EditorEvent::Link(link));
                    }
                });
            }
        }
    });
    window.on_mouse_event({
        let (editor, hitbox) = (editor.clone(), hitbox.clone());
        move |event: &ScrollEvent, phase, window, cx| {
            if phase == DispatchPhase::Bubble
                && hitbox.should_handle_scroll(window)
                && editor.read(cx).model.multiline
            {
                editor.update(cx, |editor, cx| {
                    let delta = event.delta.pixel_delta(editor.style.line_height);
                    let height = hitbox.bounds.size.height;
                    editor.scroll_by(-delta.y, height, window);
                    cx.notify();
                });
                cx.stop_propagation();
            }
        }
    });
}

impl Editor {
    /// Nearest offset to a point, also outside the text.
    pub(super) fn offset_at(&self, at: Point<Pixels>) -> Option<usize> {
        let frame = self.frame.as_ref()?;
        let index = frame
            .lines
            .partition_point(|(_, y)| *y <= at.y)
            .saturating_sub(1);
        let (line, y) = frame.lines.get(index)?;
        let row = ((at.y - *y).max(px(0.)) / line.row_height(self.style.line_height)) as usize;
        let row = row.min(line.rows.len() - 1);
        Some(self.hit(line, row, at.x - frame.text.left() + self.left, false))
    }

    /// The link whose own text is under the point, not merely the nearest one.
    pub(super) fn link_at(&self, at: Point<Pixels>) -> Option<String> {
        let frame = self.frame.as_ref()?;
        let line_height = self.style.line_height;
        let (line, y) = frame
            .lines
            .iter()
            .find(|(line, y)| at.y >= *y && at.y < *y + line.height(line_height))?;
        let origin = gpui::point(frame.text.left() - self.left, *y);
        if line.picture.is_some() {
            return None;
        }
        line.links
            .iter()
            .find(|link| {
                line.cover(link.range.clone(), false, origin, line_height)
                    .iter()
                    .any(|area| area.contains(&at))
            })
            .map(|link| link.target.clone())
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let at = event.position;
        let Some(frame) = &self.frame else { return };
        if at.x >= frame.bounds.right() - px(12.)
            && let Some(thumb) = frame.thumb
        {
            let grab = if thumb.top() <= at.y && at.y <= thumb.bottom() {
                at.y - thumb.top()
            } else {
                thumb.size.height / 2.
            };
            self.drag = Some(Drag::Thumb { grab });
            self.drag_thumb(at, grab, cx);
            return;
        }
        let in_fold = at.x < frame.text.left() && at.x >= frame.text.left() - FOLD_WIDTH;
        let Some(offset) = self.offset_at(at) else {
            return;
        };
        let line = self.model.line_of(offset);
        if in_fold && self.model.multiline && self.model.fold_range(line).is_some() {
            self.model.toggle_fold(line);
            cx.notify();
            return;
        }
        let numbers = self.model.multiline && at.x < frame.text.left();
        let unit = match event.click_count {
            _ if numbers => Unit::Line,
            1 => Unit::Character,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let mut origin = self.unit_at(offset, unit);
        let mut others = Vec::new();
        if event.modifiers.shift {
            let anchor = self.model.primary().anchor;
            origin = anchor..anchor;
        } else if event.modifiers.alt {
            others = self.model.selections().to_vec();
        }
        let plain = !event.modifiers.modified() || event.modifiers.secondary(cx);
        self.drag = Some(Drag::Text {
            origin,
            unit,
            others,
            link: (plain && event.click_count == 1)
                .then(|| self.link_at(at))
                .flatten(),
            at,
        });
        self.extend(offset, window, cx);
        // Clicking near an edge must not move the text under the pointer.
        self.reveal = false;
    }

    fn unit_at(&self, at: usize, unit: Unit) -> Range<usize> {
        match unit {
            Unit::Character => at..at,
            Unit::Word => self.model.word_at(at),
            Unit::Line => {
                let range = self.model.line_range(self.model.line_of(at));
                range.start..(range.end + 1).min(self.model.text().len())
            }
        }
    }

    /// Stretch the pressed unit to the one under the pointer.
    fn extend(&mut self, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Drag::Text {
            origin,
            unit,
            others,
            ..
        }) = &self.drag
        else {
            return;
        };
        let end = self.unit_at(to, *unit);
        let selection = if end.start < origin.start {
            Selection::new(origin.end, end.start)
        } else {
            Selection::new(origin.start, end.end.max(origin.end))
        };
        let mut all = others.clone();
        all.push(selection);
        let primary = all.len() - 1;
        self.model.select(all, primary);
        self.moved(window, cx);
        self.reveal = false;
    }

    fn pull(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            // The release happened outside the window.
            self.drag = None;
            return;
        }
        let to = event.position;
        match &mut self.drag {
            Some(Drag::Thumb { grab }) => {
                let grab = *grab;
                self.drag_thumb(to, grab, cx);
            }
            Some(Drag::Text { link, at, .. }) => {
                if (to.x - at.x).abs() + (to.y - at.y).abs() > px(3.) {
                    *link = None;
                }
                if link.is_none() {
                    *at = to;
                    if let Some(offset) = self.offset_at(to) {
                        self.extend(offset, window, cx);
                    }
                }
            }
            None => {}
        }
    }

    fn drag_thumb(&mut self, at: Point<Pixels>, grab: Pixels, cx: &mut Context<Self>) {
        let Some(frame) = &self.frame else { return };
        let Some(thumb) = frame.thumb else { return };
        let room = frame.bounds.size.height - thumb.size.height;
        let part = ((at.y - grab - frame.bounds.top()) / room.max(px(1.))).clamp(0., 1.);
        let total = self.model.visible_index(self.model.last_line()) + 1;
        let last = total.saturating_sub(frame.lines.len());
        let line = part * last as f32;
        self.top = super::Top {
            line: self.model.visible_line(line as usize),
            offset: self.style.line_height * line.fract(),
        };
        cx.notify();
    }

    /// While text is dragged past an edge, keep scrolling and selecting.
    pub(super) fn drag_scroll(&mut self, bounds: Bounds<Pixels>, window: &mut Window) {
        let Some(Drag::Text { at, link: None, .. }) = &self.drag else {
            return;
        };
        let at = *at;
        let past = if at.y < bounds.top() {
            at.y - bounds.top()
        } else if at.y > bounds.bottom() {
            at.y - bounds.bottom()
        } else {
            return;
        };
        let before = self.top;
        let step = (past / 4.).clamp(px(-24.), px(24.));
        self.scroll_by(step, bounds.size.height, window);
        if self.top != before {
            let entity = window.current_view();
            window.on_next_frame(move |window, cx| {
                let _ = window;
                cx.notify(entity);
            });
            // Select what just came into view, using the lines of this frame.
            let edge = if past < px(0.) {
                self.shape(self.top.line, window).start
            } else {
                self.offset_at(at).unwrap_or(0)
            };
            if let Some(Drag::Text { origin, unit, .. }) = &self.drag {
                let end = self.unit_at(edge, *unit);
                let selection = if end.start < origin.start {
                    Selection::new(origin.end, end.start)
                } else {
                    Selection::new(origin.start, end.end.max(origin.end))
                };
                self.model.select_one(selection);
            }
        }
    }
}
