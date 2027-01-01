//! Text services: typing, input methods and the candidate window.
use super::Editor;
use crate::model::Kind;
use gpui::{
    Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window, point, size,
};
use std::ops::Range;

impl Editor {
    fn units(&self, r: Range<usize>) -> Range<usize> {
        self.model.utf16_at(r.start)..self.model.utf16_at(r.end)
    }
    fn bytes(&self, r: Range<usize>) -> Range<usize> {
        let s = self.model.byte_at_utf16(r.start);
        s..self.model.byte_at_utf16(r.end).max(s)
    }
}

impl EntityInputHandler for Editor {
    /// On macOS, let the app check Option shortcuts before CJK IMEs consume them.
    fn accepts_text_input(&self, w: &mut Window, _: &mut Context<Self>) -> bool {
        !(cfg!(target_os = "macos") && w.modifiers().alt)
    }
    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.model.total_utf16())
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.model.primary_mark().map(|m| self.units(m))
    }
    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.model.marks.is_empty() {
            self.step(w, cx, |m| _ = m.commit());
        }
    }
    fn character_index_for_point(
        &mut self,
        pt: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.offset_at(pt, false).map(|at| self.model.utf16_at(at))
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let r = self.bytes(range);
        *adjusted = Some(self.units(r.clone()));
        Some(self.model.text[r].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let s = self.model.primary();
        Some(UTF16Selection {
            range: self.units(s.range()),
            reversed: s.head < s.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sel = crate::Selection::from_range(self.bytes(range));
        self.step(w, cx, |m| m.select_one(sel));
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|r| self.bytes(r));
        self.edit(w, cx, |m| {
            // X11 and Wayland cancel by replacing the marked range with "".
            // Keep a concrete delete outside the mark distinct.
            let delete = text.is_empty() && range.is_some() && range != m.primary_mark();
            if (!text.is_empty() || delete)
                && let Some(range) = range
            {
                m.retarget(range);
            }
            m.insert(text, if delete { Kind::Other } else { Kind::Type })
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range.map(|r| self.bytes(r));
        self.edit(w, cx, |m| {
            if !text.is_empty()
                && let Some(range) = range
            {
                m.retarget(range);
            }
            m.compose(text, selected)
        });
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (r, f) = (self.bytes(range), self.frame.as_ref()?);
        let (l, y) = f
            .lines
            .iter()
            .find(|(l, _)| l.start <= r.start && r.start <= l.start + l.len())?;
        let (col, end) = (r.start - l.start, (r.end - l.start).min(l.len()));
        let (row, lh) = (l.row_of(col), l.row_height(self.style.line_height));
        let x = l.x(row, col);
        let w = if l.row_of(end) == row {
            l.x(row, end) - x
        } else {
            gpui::px(0.)
        };
        Some(Bounds::new(
            point(f.text.left() - self.left + x, *y + lh * row),
            size(w, lh),
        ))
    }
}
