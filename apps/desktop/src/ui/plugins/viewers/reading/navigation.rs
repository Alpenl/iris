//! Transient positions for the current picker only. No plaintext, guest
//! locators, source handles or permissions survive navigation here.
use std::collections::VecDeque;

const RETAINED: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Anchor {
    pub byte: usize,
    pub clipped: f32,
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub(super) struct Position {
    pub section: Option<usize>,
    pub anchor: Option<Anchor>,
}

struct Page {
    key: [u8; 32],
    rendering: [u8; 32],
    position: Position,
}

#[derive(Default)]
pub(super) struct Visits {
    current: Option<Page>,
    recent: VecDeque<Page>,
}

impl Visits {
    pub fn leave(&mut self, position: Position) {
        if let Some(mut page) = self.current.take() {
            page.position = position;
            if self.recent.len() == RETAINED {
                self.recent.pop_front();
            }
            self.recent.push_back(page);
        }
    }

    // A changed rendering invalidates even the old byte index. Do not
    // silently transfer a position to another occurrence of the same text.
    pub fn enter(&mut self, key: [u8; 32], rendering: [u8; 32]) -> Option<Position> {
        self.current = Some(Page {
            key,
            rendering,
            position: Position::default(),
        });
        let previous = self
            .recent
            .iter()
            .position(|p| p.key == key)
            .and_then(|i| self.recent.remove(i));
        match previous {
            None => Some(Position::default()),
            Some(page) if page.rendering == rendering => Some(page.position),
            Some(_) => None,
        }
    }
}

impl Anchor {
    /// Distance from the viewport top to the insertion point returned
    /// by the shaper. Prefer the following glyph at a soft wrap.
    pub fn reflow(
        self,
        current: f32,
        limit: f32,
        distance: f32,
        line: f32,
        next_byte: Option<usize>,
    ) -> f32 {
        let correction = if next_byte == Some(self.byte) {
            line
        } else {
            0.
        };
        (current + distance + correction + self.clipped * line).clamp(0., limit.max(0.))
    }
}

/// Positive distance from the top. Keep a short overlap across screenfuls.
pub fn scroll(key: &str, offset: f32, limit: f32, height: f32) -> f32 {
    if !offset.is_finite() || !limit.is_finite() || limit <= 0. {
        return 0.;
    }
    let height = if height.is_finite() {
        height.max(1.)
    } else {
        1.
    };
    let page = (height - 32.).max(height * 0.75);
    let step = 48_f32.min(page);
    match key {
        "up" => offset - step,
        "down" => offset + step,
        "pageup" => offset - page,
        "pagedown" => offset + page,
        "home" => 0.,
        "end" => limit,
        _ => offset,
    }
    .clamp(0., limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_soft_wrap_uses_the_first_glyph_and_keeps_a_partial_line() {
        let target = Anchor {
            byte: 237,
            clipped: 0.25,
        };
        assert_eq!(target.reflow(50., 500., 120., 20., Some(237)), 195.);
        assert_eq!(target.reflow(50., 500., 120., 20., Some(240)), 175.);
        assert_eq!(target.reflow(50., 500., -80., 20., None), 0.);
        assert_eq!(target.reflow(50., 100., 120., 20., None), 100.);
    }

    #[test]
    fn screenful_has_overlap_and_cannot_scroll_past_either_edge() {
        assert_eq!(scroll("down", 0., 1200., 400.), 48.);
        assert_eq!(scroll("pagedown", 0., 1200., 400.), 368.);
        assert_eq!(scroll("pageup", 368., 1200., 400.), 0.);
        assert_eq!(scroll("pagedown", 1100., 1200., 400.), 1200.);
        assert_eq!(scroll("pagedown", 0., 1200., 64.), 48.);
        assert_eq!(scroll("up", 9., 1200., 400.), 0.);
        assert_eq!(scroll("end", 1., 2., 0.), 2.);
        assert_eq!(scroll("home", 1., 2., 0.), 0.);
        assert_eq!(scroll("down", f32::NAN, 10., 100.), 0.);
    }

    #[test]
    fn retains_a_bounded_number_of_exact_visits_only() {
        let mut visits = Visits::default();
        let position = Position {
            section: Some(713),
            anchor: Some(Anchor {
                byte: 12345,
                clipped: 0.25,
            }),
        };
        for key in 0..=RETAINED {
            let _ = visits.enter([key as u8; 32], [1; 32]);
            visits.leave(position);
        }
        assert_eq!(visits.recent.len(), RETAINED);
        assert_eq!(visits.enter([0; 32], [1; 32]), Some(Position::default()));
        assert_eq!(visits.enter([1; 32], [2; 32]), None);
        assert_eq!(visits.enter([1; 32], [1; 32]), Some(Position::default()));
        assert_eq!(visits.enter([2; 32], [1; 32]), Some(position));
        visits.leave(Position::default());
        assert_eq!(visits.enter([2; 32], [1; 32]), Some(Position::default()));
    }
}
