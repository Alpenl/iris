//! Numbered points that a note puts on a photo, and choosing a new one.
//! They are stored for the file as opened, before any turn made in the player.
use super::{Change, Desktop, Geometry, MouseDownEvent, Photo};
use crate::ui::kit::{self, tokens::with_alpha};
use gpui::{Context, Div, FocusHandle, Role, Window, div, prelude::*, px};
use iris_app::VideoAction;

/// Turns and mirrors that the player applied to the opened picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Orientation {
    turns: u8,
    flip_x: bool,
    flip_y: bool,
}

impl Orientation {
    fn apply(&mut self, action: VideoAction) {
        match action {
            VideoAction::RotateClockwise | VideoAction::RotateCounterclockwise => {
                let step = if action == VideoAction::RotateClockwise {
                    1
                } else {
                    3
                };
                self.turns = (self.turns + step) % 4;
                std::mem::swap(&mut self.flip_x, &mut self.flip_y);
            }
            VideoAction::FlipHorizontal => self.flip_x = !self.flip_x,
            VideoAction::FlipVertical => self.flip_y = !self.flip_y,
            _ => {}
        }
    }

    /// From fractions of the file to fractions of what is shown.
    fn shown(self, [mut x, mut y]: [f32; 2]) -> [f32; 2] {
        for _ in 0..self.turns {
            (x, y) = (1. - y, x);
        }
        [
            if self.flip_x { 1. - x } else { x },
            if self.flip_y { 1. - y } else { y },
        ]
    }

    fn stored(self, [x, y]: [f32; 2]) -> [f32; 2] {
        let mut x = if self.flip_x { 1. - x } else { x };
        let mut y = if self.flip_y { 1. - y } else { y };
        for _ in 0..self.turns {
            (x, y) = (y, 1. - x);
        }
        [x, y]
    }
}

/// Where a click in the stage lies in the shown picture, if it hit it.
fn fraction(at: [f64; 2], origin: [f64; 2], size: [f64; 2]) -> Option<[f32; 2]> {
    let [x, y] = std::array::from_fn(|axis| (at[axis] - origin[axis]) / size[axis]);
    ((0. ..=1.).contains(&x) && (0. ..=1.).contains(&y)).then_some([x as f32, y as f32])
}

pub(super) struct Pick {
    /// Focus to give back when the user changes their mind.
    back: Option<FocusHandle>,
}

impl Photo {
    pub(in crate::ui) fn turned(&mut self, action: VideoAction) {
        self.orientation.apply(action);
    }

    pub(in crate::ui) fn picking(&self) -> bool {
        self.pick.is_some()
    }

    pub(in crate::ui) fn show(&mut self, point: [f32; 2]) {
        self.show = Some(point);
    }

    pub(in crate::ui) fn cancel_pick(&mut self) {
        self.pick = None;
    }
}

impl Desktop {
    pub(in crate::ui) fn pick_note_point(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.photo.frame.is_none() {
            return;
        }
        self.photo.pick = Some(Pick {
            back: window.focused(cx).filter(|_| self.notes.docked()),
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(in crate::ui) fn stop_picking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.photo.pick.take().and_then(|pick| pick.back) {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    /// Only a frame knows the room there is, and a file that a note has just
    /// opened has no size before its picture arrives.
    pub(in crate::ui) fn draw_photo_point(&mut self, window: &Window) {
        if let Some(point) = self.photo.show
            && let Some(g) = self.photo_geometry(window)
        {
            let shown = self.photo.orientation.shown(point).map(f64::from);
            self.photo.view.change(Change::Show(shown), g);
            self.photo.show = None;
        }
    }

    /// Takes the press while a point is being chosen. A press beside the
    /// picture is ignored, so a near miss does not end the choice.
    pub(super) fn pick_press(
        &mut self,
        event: &MouseDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.photo.pick.is_none() {
            return false;
        }
        crate::ui::window_drag::keep_press();
        cx.stop_propagation();
        let hit = self
            .photo_geometry(window)
            .zip(self.photo_anchor(window, event.position))
            .and_then(|(g, at)| {
                let layout = self.photo.view.layout(g);
                fraction(at, layout.origin, layout.size)
            });
        if let Some(shown) = hit {
            let [x, y] = self.photo.orientation.stored(shown);
            self.photo.pick = None;
            self.note_point(x, y, cx);
            cx.notify();
        }
        true
    }

    /// Dots in stage coordinates. They let every press through to the photo.
    pub(super) fn note_points(&self, g: Geometry, a: kit::Appearance) -> Vec<Div> {
        let t = a.tokens();
        let side = (26. * t.ui_scale).round();
        let layout = self.photo.view.layout(g);
        let place = |point: (f32, f32)| {
            let shown = self.photo.orientation.shown([point.0, point.1]);
            std::array::from_fn::<f32, 2, _>(|axis| {
                (layout.origin[axis] + layout.size[axis] * f64::from(shown[axis])) as f32
            })
        };
        let points = self.notes.points();
        let halo = self.notes.flash().map(|point| {
            let [x, y] = place(point);
            let side = side * 2.;
            div()
                .absolute()
                .left(px(x - side * 0.5))
                .top(px(y - side * 0.5))
                .size(px(side))
                .rounded(t.r_pill)
                .bg(with_alpha(t.accent, 0.35))
                .border_2()
                .border_color(t.accent)
        });
        halo.into_iter()
            .chain(points.iter().enumerate().map(|(index, point)| {
                let [x, y] = place(*point);
                let number = (index + 1).to_string();
                div()
                    .absolute()
                    .left(px(x - side * 0.5))
                    .top(px(y - side * 0.5))
                    .size(px(side))
                    .rounded(t.r_pill)
                    .bg(t.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(t.text_sm)
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(t.on_accent)
                    .child(number)
            }))
            .collect()
    }

    pub(super) fn pick_hint(&self, a: kit::Appearance) -> Option<impl IntoElement + use<>> {
        self.photo.pick.as_ref()?;
        let t = a.tokens();
        let text = a.label(
            "点一下要标的位置，按 Esc 取消",
            "Click the spot to mark. Esc cancels",
        );
        Some(
            div()
                .id("photo-pick")
                .accessibility_id("photo-pick")
                .role(Role::Status)
                .aria_label(text)
                .absolute()
                .top(t.sp_4)
                .px(t.sp_3)
                .py(px(6.))
                .rounded(t.r_md)
                .bg(t.surface_raised)
                .border_1()
                .border_color(t.line_strong)
                .shadow(t.popover_shadow())
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(text),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use VideoAction::*;

    fn turned(actions: &[VideoAction]) -> Orientation {
        let mut orientation = Orientation::default();
        for action in actions {
            orientation.apply(*action);
        }
        orientation
    }

    fn close(a: [f32; 2], b: [f32; 2]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    #[test]
    fn a_point_follows_turns_and_mirrors_in_the_order_they_were_made() {
        let at = [0.2, 0.1];
        for (actions, shown) in [
            (&[][..], [0.2, 0.1]),
            (&[RotateClockwise], [0.9, 0.2]),
            (&[RotateCounterclockwise], [0.1, 0.8]),
            (&[RotateClockwise, RotateClockwise], [0.8, 0.9]),
            (&[FlipHorizontal], [0.8, 0.1]),
            (&[FlipVertical], [0.2, 0.9]),
            (&[RotateClockwise, FlipHorizontal], [0.1, 0.2]),
            (&[FlipHorizontal, RotateClockwise], [0.9, 0.8]),
            (
                &[RotateClockwise, FlipVertical, RotateClockwise],
                [0.2, 0.9],
            ),
        ] {
            let orientation = turned(actions);
            assert!(close(orientation.shown(at), shown), "{actions:?}");
            assert!(close(orientation.stored(shown), at), "{actions:?}");
        }
    }

    #[test]
    fn a_click_is_measured_on_the_panned_and_zoomed_picture() {
        // Twice the stage, panned so that its left part is out of view.
        let (origin, size) = ([-300., 50.], [1600., 900.]);
        let hit = fraction([100., 500.], origin, size).unwrap();
        assert!(close(hit, [0.25, 0.5]));
        assert_eq!(fraction([100., 40.], origin, size), None);
    }
}
