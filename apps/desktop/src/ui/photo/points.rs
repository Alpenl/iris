//! Numbered points that a note puts on a photo, and choosing a new one.
use super::{Change, Desktop, Geometry, MouseDownEvent, Photo};
use crate::ui::kit::{self, tokens::with_alpha};
use gpui::{Context, Div, FocusHandle, Role, Window, div, prelude::*, px};
use iris_app::VideoAction;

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
            VideoAction::FlipHorizontal => self.flip_x ^= true,
            VideoAction::FlipVertical => self.flip_y ^= true,
            _ => {}
        }
    }

    fn flip(self, [x, y]: [f32; 2]) -> [f32; 2] {
        [
            if self.flip_x { 1. - x } else { x },
            if self.flip_y { 1. - y } else { y },
        ]
    }

    fn shown(self, [mut x, mut y]: [f32; 2]) -> [f32; 2] {
        for _ in 0..self.turns {
            (x, y) = (1. - y, x);
        }
        self.flip([x, y])
    }

    fn stored(self, point: [f32; 2]) -> [f32; 2] {
        let [mut x, mut y] = self.flip(point);
        for _ in 0..self.turns {
            (x, y) = (y, 1. - x);
        }
        [x, y]
    }
}

fn fraction(at: [f64; 2], origin: [f64; 2], size: [f64; 2]) -> Option<[f32; 2]> {
    let [x, y] = std::array::from_fn(|axis| (at[axis] - origin[axis]) / size[axis]);
    ((0. ..=1.).contains(&x) && (0. ..=1.).contains(&y)).then_some([x as f32, y as f32])
}

pub(super) struct Pick {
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
        if let Some(back) = self.photo.pick.take().and_then(|p| p.back) {
            window.focus(&back, cx);
        }
        cx.notify();
    }

    pub(in crate::ui) fn apply_photo_point(&mut self, window: &Window) {
        if let Some(point) = self.photo.show
            && let Some(g) = self.photo_geometry(window)
        {
            self.photo.view.change(
                Change::Show(self.photo.orientation.shown(point).map(f64::from)),
                g,
            );
            self.photo.show = None;
        }
    }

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

    pub(super) fn note_points(&self, g: Geometry, a: kit::Appearance) -> Vec<Div> {
        let (points, flash) = (self.notes.points(), self.notes.flash());
        if points.is_empty() && flash.is_none() {
            return Vec::new();
        }
        let t = a.tokens();
        let (side, layout) = ((26. * t.ui_scale).round(), self.photo.view.layout(g));
        let dot = |point: (f32, f32), d: f32| {
            let shown = self.photo.orientation.shown([point.0, point.1]);
            let [x, y] = std::array::from_fn::<f32, 2, _>(|i| {
                (layout.origin[i] + layout.size[i] * f64::from(shown[i])) as f32
            });
            div()
                .absolute()
                .left(px(x - d * 0.5))
                .top(px(y - d * 0.5))
                .size(px(d))
                .rounded(t.r_pill)
        };
        let mut out = Vec::with_capacity(points.len() + usize::from(flash.is_some()));
        if let Some(point) = flash {
            out.push(
                dot(point, side * 2.)
                    .bg(with_alpha(t.accent, 0.35))
                    .border_2()
                    .border_color(t.accent),
            );
        }
        for (i, &point) in points.iter().enumerate() {
            out.push(
                dot(point, side)
                    .bg(t.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(t.text_sm)
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(t.on_accent)
                    .child((i + 1).to_string()),
            );
        }
        out
    }

    pub(super) fn pick_hint(&self, a: kit::Appearance) -> Option<impl IntoElement + use<>> {
        self.photo.pick.as_ref()?;
        let (t, text) = (
            a.tokens(),
            a.label(
                "点一下要标的位置，按 Esc 取消",
                "Click the spot to mark. Esc cancels",
            ),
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
        let mut o = Orientation::default();
        actions.iter().for_each(|&a| o.apply(a));
        o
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
            let o = turned(actions);
            assert!(close(o.shown(at), shown), "{actions:?}");
            assert!(close(o.stored(shown), at), "{actions:?}");
        }
    }

    #[test]
    fn a_click_is_measured_on_the_panned_and_zoomed_picture() {
        let hit = fraction([100., 500.], [-300., 50.], [1600., 900.]).unwrap();
        assert!(close(hit, [0.25, 0.5]));
        assert_eq!(fraction([100., 40.], [-300., 50.], [1600., 900.]), None);
    }
}
