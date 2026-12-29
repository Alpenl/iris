//! Read-only, per-document hit targets for the disposable panel-state harness.
//! Never export note text, filenames, attachment IDs or speech endpoints.
use super::*;
use crate::ui::kit::text_buffer::markdown::{Align, Projection};
use gpui::Bounds;
use std::cell::RefCell;

fn rect(b: Bounds<Pixels>) -> [f32; 4] {
    [
        b.origin.x.into(),
        b.origin.y.into(),
        b.size.width.into(),
        b.size.height.into(),
    ]
}

#[derive(Clone, Default)]
pub(super) struct Controls(Rc<RefCell<BTreeMap<String, [f32; 4]>>>);

impl Controls {
    pub(super) fn record(&self, key: impl Into<String>, bounds: Bounds<Pixels>, window: &Window) {
        let visible = bounds.intersect(&window.content_mask().bounds);
        if visible.size.width > px(0.) && visible.size.height > px(0.) {
            self.0.borrow_mut().insert(key.into(), rect(visible));
        }
    }

    pub(super) fn header(&self, row: gpui::Div, detached: bool) -> gpui::Div {
        self.0.borrow_mut().clear();
        let controls = self.clone();
        // Both the dock and page append Close after the document actions.
        // The detached header ends with Reattach instead.
        row.on_children_prepainted(move |bounds, window, _| {
            if !detached && let Some(&close) = bounds.last() {
                controls.record("close", close, window);
            }
        })
    }
}

fn timestamp_span(field: &TextInputState, view: &Projection) -> Option<Range<usize>> {
    let token = view.token_at(0)?;
    field.inline_timestamp(token.clone())?;
    Some(field.display_range(&token, Some(view)))
}

impl Document {
    pub(super) fn measure<T: ParentElement + Styled>(
        &self,
        key: impl Into<String>,
        element: T,
    ) -> T {
        if self.info.local.is_none() {
            return element;
        }
        let controls = self.controls.clone();
        let key = key.into();
        element.relative().child(
            gpui::canvas(
                move |b, window, _| controls.record(key, b, window),
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    }

    pub(super) fn probe_state(&self, shell: &WindowShell, field: &TextInputState) -> String {
        let mut controls = self.controls.0.borrow().clone();
        let mut timestamp_bytes = 0;
        let mut frame_hit = [0_f32; 2];
        let active = shell.text_inputs.active_layout.borrow();
        if self.info.local.is_some()
            && self.tab() == reading::Tab::Body
            && self.show_editor()
            && shell.text_inputs.active_form_key() == Some(&self.key)
            && let Some(layout) = active
                .as_ref()
                .filter(|l| l.form_key.as_ref() == Some(&self.key))
            && let Some(view) = layout.painted.projection(field)
        {
            let painted = &layout.painted;
            // Only report geometry for the first line and the first painted picture.
            if let Some(line) = view.shown.lines().next().filter(|s| !s.is_empty()) {
                controls.insert(
                    "line".into(),
                    rect(painted.range_bounds(0..line.len(), false)),
                );
                if let Some(span) = timestamp_span(field, view) {
                    timestamp_bytes = span.len();
                    controls.insert("timestamp".into(), rect(painted.range_bounds(span, false)));
                }
            }
            if let Some(frame) = view.frames.first()
                && let Some(len) = view.shown[frame.offset..].find('\n')
            {
                let start = frame.offset;
                let next = start + len + 1;
                let top = painted.range_bounds(start..start, false).top();
                let bottom = painted.range_bounds(next..next, false).top();
                let y = (top + bottom) * 0.5;
                let width = painted.bounds.size.width * (f32::from(frame.picture.percent) / 100.);
                let x = match frame.picture.align {
                    Align::Left => painted.bounds.left() + width * 0.5,
                    Align::Center => painted.bounds.center().x,
                    Align::Right => painted.bounds.right() - width * 0.5,
                };
                let point = gpui::point(x, y);
                if painted.frame_at(point) == Some(start) {
                    frame_hit = [x.into(), y.into()];
                }
            }
        }
        let area = field.area.as_ref().unwrap();
        let menu = self.menu.map(|m| format!("{m:?}")).unwrap_or_default();
        let conflict = self.delivery.error == Some(DeliveryError::Conflict);
        format!(
            r#""controls":{controls:?},"menu":"{menu}","searching":{},"caption":{},"conflict":{conflict},"timestamp_bytes":{timestamp_bytes},"selected":{},"frame_hit":{frame_hit:?},"zoom":{},"slash":{},"dragging":{}"#,
            self.searching(shell),
            self.caption_target.is_some(),
            field.selected_range.len(),
            area.zoom,
            area.slash_index,
            shell.text_inputs.is_dragging()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kit::text_buffer::markdown::FORMATS;

    #[test]
    fn timestamp_hit_uses_the_displayed_range_and_preserves_the_exact_target() {
        let source = "[00:00:01.250](#t=1250) body";
        let mut field = TextInputState::document(source.into(), false, 1024);
        field.area.as_mut().unwrap().markdown = true;
        let view = field.projection().unwrap();
        let span = timestamp_span(&field, view).unwrap();
        assert_eq!(&view.shown[span.clone()], "00:01");
        assert_eq!(field.timestamp_at(span.end - 1), Some((1250, None)));
        assert_eq!(field.timestamp_at(span.end), None);
        assert_eq!(field.text(), source);
    }

    #[test]
    fn slash_menu_has_twelve_block_actions_and_selects_task_on_the_fourth_row() {
        let mut field = TextInputState::document("/".into(), false, 1024);
        field.area.as_mut().unwrap().markdown = true;
        field.move_end(false);
        assert_eq!(FORMATS.len(), 12);
        for _ in 0..3 {
            field.slash_key("down");
        }
        assert_eq!(field.slash_menu(), Some(3));
        field.slash_key("enter");
        assert_eq!(field.text(), "- [ ] ");
        assert_eq!(field.slash_menu(), None);
    }
}
