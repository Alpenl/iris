//! Text services: typing, input methods and the candidate window.
use super::Editor;
use crate::model::Kind;
use gpui::{
    Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window, point, size,
};
use std::ops::Range;

impl Editor {
    fn utf16_at(&self, at: usize) -> usize {
        self.model.text()[..at].encode_utf16().count()
    }

    fn byte_at(&self, at: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.model.text().char_indices() {
            if units >= at {
                return i;
            }
            units += c.len_utf16();
        }
        self.model.text().len()
    }

    fn units(&self, range: Range<usize>) -> Range<usize> {
        let start = self.utf16_at(range.start);
        start..start + self.model.text()[range].encode_utf16().count()
    }

    fn bytes(&self, range: Range<usize>) -> Range<usize> {
        let start = self.byte_at(range.start);
        start..self.byte_at(range.end).max(start)
    }

    fn aim(&mut self, range: Option<Range<usize>>) {
        if let Some(range) = range {
            let range = self.bytes(range);
            self.model.retarget(range);
        }
    }
}

impl EntityInputHandler for Editor {
    /// macOS offers printable keys to a Chinese, Japanese or Korean input
    /// method before the app sees them, so a shortcut on Option would only type
    /// "†". While Option is held the app looks first; keys nobody takes are
    /// typed as before.
    fn accepts_text_input(&self, window: &mut Window, _: &mut Context<Self>) -> bool {
        !(cfg!(target_os = "macos") && window.modifiers().alt)
    }

    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.bytes(range);
        *adjusted = Some(self.units(range.clone()));
        Some(self.model.text()[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let selection = self.model.primary();
        Some(UTF16Selection {
            range: self.units(selection.range()),
            reversed: selection.head < selection.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.bytes(range);
        self.model
            .select_one(crate::Selection::new(range.start, range.end));
        self.moved(window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.utf16_at(self.model.text().len()))
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.model.primary_mark().map(|mark| self.units(mark))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.commit() {
            self.moved(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.aim(range);
        self.edit(window, cx, |model| model.insert(text, Kind::Type));
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.aim(range);
        // The inner selection counts UTF-16 units of the new text.
        let selected = selected.map(|range| {
            let byte = |units: usize| {
                let mut seen = 0;
                text.char_indices()
                    .find(|(_, c)| {
                        let here = seen >= units;
                        seen += c.len_utf16();
                        here
                    })
                    .map_or(text.len(), |(i, _)| i)
            };
            byte(range.start)..byte(range.end)
        });
        self.edit(window, cx, |model| model.compose(text, selected));
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.bytes(range);
        let frame = self.frame.as_ref()?;
        let (line, y) = frame
            .lines
            .iter()
            .find(|(line, _)| line.start <= range.start && range.start <= line.start + line.len)?;
        let column = range.start - line.start;
        let row = line.row_of(column);
        let x = line.x(row, column);
        let end = (range.end - line.start).min(line.len);
        let width = if line.row_of(end) == row {
            line.x(row, end) - x
        } else {
            gpui::px(0.)
        };
        let line_height = line.row_height(self.style.line_height);
        Some(Bounds::new(
            point(frame.text.left() - self.left + x, *y + line_height * row),
            size(width, line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.offset_at(point).map(|at| self.utf16_at(at))
    }
}
