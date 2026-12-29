//! Measure only the currently painted literal. A retained anchor denotes
//! a UTF-8 byte in the original page, never an old pixel scroll offset.
use super::navigation::Anchor;
use gpui::{ScrollHandle, TextLayout, Window, point, px};
use std::{cell::Cell, ops::Range, rc::Rc};

#[derive(Clone, Copy, Default)]
struct Measured {
    geometry: Option<(f32, f32, f32, usize)>,
    anchor: Option<Anchor>,
}

#[derive(Clone, Default)]
pub(in crate::ui::plugins::viewers) struct Viewport(Rc<Cell<Measured>>);

impl Viewport {
    pub(super) fn resume(anchor: Option<Anchor>) -> Self {
        Self(Rc::new(Cell::new(Measured {
            geometry: None,
            anchor,
        })))
    }

    pub(super) fn anchor(&self) -> Option<Anchor> {
        self.0.get().anchor
    }

    /// Called by the parent div after this text has been measured and
    /// prepainted. A new document or selection has a fresh viewport.
    pub(in crate::ui::plugins::viewers) fn measured(
        &self,
        layout: &TextLayout,
        source: Range<usize>,
        scroll: &ScrollHandle,
        window: &Window,
    ) {
        let Some(header) = layout.len().checked_sub(source.len()) else {
            return;
        };
        let bounds = layout.bounds();
        let line = f32::from(layout.line_height());
        let width = f32::from(scroll.bounds().size.width);
        let height = f32::from(bounds.size.height);
        if line <= 0. || width <= 0. || height <= 0. {
            return;
        }
        let geometry = Some((width, line, height, header));
        let previous = self.0.get();
        let mut offset = scroll.offset();
        let top = scroll.bounds().top();
        // Just outside the row GPUI returns its start byte as the nearest
        // edge. A hit inside the first glyph can miss zero-width characters.
        let row_start = |y| match layout.index_for_position(point(bounds.left() - px(1.), y)) {
            Ok(byte) | Err(byte) => byte,
        };
        if geometry != previous.geometry
            && let Some(anchor) = previous.anchor.filter(|a| source.contains(&a.byte))
        {
            let index = header + (anchor.byte - source.start);
            if let Some(position) = layout.position_for_index(index) {
                // At soft wraps the preceding line's end insertion point
                // and the next line's first glyph have the same byte index.
                let next = position.y + px(line * 1.5);
                let next_byte = (next < bounds.bottom())
                    .then(|| row_start(next))
                    .and_then(|i| i.checked_sub(header))
                    .map(|i| source.start + i);
                let wanted = px(-anchor.reflow(
                    -f32::from(offset.y),
                    scroll.max_offset().y.into(),
                    (position.y - top).into(),
                    line,
                    next_byte,
                ));
                if f32::from(wanted - offset.y).abs() > 0.5 {
                    offset.y = wanted;
                    scroll.set_offset(offset);
                    self.0.set(Measured {
                        geometry,
                        anchor: Some(anchor),
                    });
                    window.request_animation_frame();
                    return;
                }
            }
        }
        let lines = f32::from(top - bounds.top()) / line;
        let anchor = if lines >= 0. && offset.y < px(0.) {
            let center = bounds.top() + px((lines.floor() + 0.5) * line);
            row_start(center)
                .checked_sub(header)
                .filter(|relative| *relative < source.len())
                .map(|relative| Anchor {
                    byte: source.start + relative,
                    clipped: lines.fract(),
                })
        } else {
            None
        };
        self.0.set(Measured { geometry, anchor });
    }
}
