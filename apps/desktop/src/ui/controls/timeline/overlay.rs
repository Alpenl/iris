use super::{
    Desktop,
    rail::{Rail, marker_color},
    scale,
    scrub::{Preview, Scale},
    time_label,
};
use crate::ui::kit::{
    ellipsis_text,
    surface::{BadgeTone, badge},
    tokens::{ThemeTokens, with_alpha},
};
use gpui::{Context, Div, ObjectFit, Role, div, img, prelude::*, px, relative};
use iris_app::State;
use std::time::Duration;

const PREVIEW_MAX_W: f32 = 160.;
const PREVIEW_MAX_H: f32 = 90.;
const MARKER_DOT_SIZE: f32 = 5.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BubbleAlign {
    Start,
    Center,
    End,
}

fn precise(time: Duration) -> String {
    format!("{}.{:03}", time_label(time), time.subsec_millis())
}

/// Computes aspect-fitted `(width, height)` for a hover video preview frame inside `(max_w, max_h)`.
fn preview_card_size(frame_w: i32, frame_h: i32, max_w: f32, max_h: f32) -> Option<(f32, f32)> {
    if frame_w <= 0
        || frame_h <= 0
        || !max_w.is_finite()
        || !max_h.is_finite()
        || max_w < 16.
        || max_h < 16.
    {
        return None;
    }
    let fw = frame_w as f32;
    let fh = frame_h as f32;
    let scale = (max_w / fw).min(max_h / fh);
    if !scale.is_finite() || scale <= 0. {
        return None;
    }
    Some((
        (fw * scale).round().clamp(16., max_w),
        (fh * scale).round().clamp(16., max_h),
    ))
}

fn bubble_alignment(pointer_x: f32, box_left: f32, box_w: f32) -> BubbleAlign {
    if !pointer_x.is_finite() || !box_left.is_finite() || !box_w.is_finite() || box_w <= 1. {
        return BubbleAlign::Center;
    }
    let rel = (pointer_x - box_left) / box_w;
    if rel <= 0.30 {
        BubbleAlign::Start
    } else if rel >= 0.70 {
        BubbleAlign::End
    } else {
        BubbleAlign::Center
    }
}

impl Desktop {
    fn fine_track(
        &self,
        p: Preview,
        scale: Scale,
        rail: Rail,
        state: State,
        t: ThemeTokens,
    ) -> Div {
        let track_h = 6.;
        let track_r = t.timeline_end_radius();
        let committed = scale.position(state.timeline_position());
        let line = div()
            .relative()
            .w_full()
            .h(px(track_h))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(track_r)
                    .overflow_hidden()
                    .bg(t.timeline_track)
                    .child(rail.clone().buffered_canvas(scale)),
            )
            .child(rail.marks_canvas(scale, track_h))
            .when_some(committed, |d, pos| {
                d.child(
                    div()
                        .absolute()
                        .left(relative(pos))
                        .ml(px(-1.))
                        .top(px(-2.))
                        .w(px(2.))
                        .h(px(track_h + 4.))
                        .bg(with_alpha(t.text, 0.7)),
                )
            })
            .child(
                div()
                    .absolute()
                    .left(relative(p.pointer()))
                    .ml(px(-1.))
                    .top(px(-4.))
                    .w(px(2.))
                    .h(px(track_h + 8.))
                    .rounded(px(1.))
                    .bg(t.timeline_fill),
            );
        let begin = precise(scale.start);
        let end = precise(scale.end);
        let stacked = (begin.len() + end.len()) as f32 * f32::from(t.text_xs) * 0.63 + 28.
            > self.timeline.tip.width;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .mt(px(4.))
            .child(div().w_full().py(px(4.)).child(line))
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_between()
                    .when(stacked, |d| d.flex_col())
                    .font_family(t.font_mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(begin)
                    .child(end),
            )
    }

    pub(super) fn timeline_tip(
        &self,
        p: Preview,
        rail: Rail,
        state: State,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let at = p.at();
        let frame = self.timeline.frame.as_ref();
        let picture = frame.and_then(|f| f.picture.as_ref());
        let chapter = rail.chapter(at);
        let width = self.timeline.tip.width;
        let left = self.timeline.tip.left;
        let wide = width >= 144.;

        let marker = rail.notes.as_ref().and_then(|notes| {
            if p.fine.is_some() || p.dragged {
                return None;
            }
            let mark = scale::nearest(notes.playable(), at, p.range.duration, p.width)?;
            let label = if mark.label.trim().is_empty() {
                a.label("标记", "Marker").to_owned()
            } else {
                mark.label.trim().to_owned()
            };
            Some((label, marker_color(mark.color, t)))
        });

        let thumb_box = wide.then_some(picture).flatten().and_then(|pic| {
            let sz = pic.image.size(0);
            let avail_w = PREVIEW_MAX_W.min((width - 4.).max(0.));
            let (card_w, card_h) = preview_card_size(
                i32::from(sz.width),
                i32::from(sz.height),
                avail_w,
                PREVIEW_MAX_H,
            )?;
            Some(
                div()
                    .w(px(card_w))
                    .h(px(card_h))
                    .rounded(t.r_md)
                    .overflow_hidden()
                    .bg(t.bg)
                    .border_1()
                    .border_color(t.line_strong)
                    .shadow(t.popover_shadow())
                    .child(
                        img(pic.image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
        });

        // Shift fine-scrub card: dedicated Direction C elevated surface showing
        // the magnified local track, precise timestamp, and optional frame preview.
        if let Some(fine_scale) = p.fine {
            let card = div()
                .id("seek-preview")
                .role(Role::Group)
                .a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                .absolute()
                .bottom(px(16.))
                .left(px(left))
                .w(px(width))
                .p(t.sp_2)
                .flex()
                .flex_col()
                .items_center()
                .gap(t.sp_1)
                .rounded(t.r_md)
                .bg(t.overlay)
                .border_1()
                .border_color(t.line_strong)
                .shadow(t.popover_shadow())
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(t.sp_2)
                        .child(badge(a.label("精调", "Fine"), BadgeTone::Accent, t))
                        .child(
                            div()
                                .font_family(t.font_mono)
                                .text_size(t.text_sm)
                                .text_color(t.text)
                                .whitespace_nowrap()
                                .child(precise(at)),
                        ),
                )
                .when_some(thumb_box, |d, thumb| d.child(thumb))
                .when_some(chapter.filter(|_| wide), |d, (index, total)| {
                    d.child(
                        div()
                            .w_full()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .text_center()
                            .child(format!("{} {index} / {total}", a.label("章节", "Chapter"))),
                    )
                })
                .child(self.fine_track(p, fine_scale, rail, state, t));
            return card;
        }

        // Standard hover / scrub floating timestamp pill (with optional stacked thumbnail).
        let align = bubble_alignment(p.pointer() * p.width, left, width);
        let has_both = marker.is_some() && chapter.is_some();
        let marker_max_w = if has_both {
            (width * 0.42).max(48.)
        } else {
            (width - 64.).max(48.)
        };

        let pill = div()
            .min_h(t.control_h_sm)
            .max_w(px(width))
            .px(px(8.))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(6.))
            .rounded(t.r_md)
            .bg(t.overlay)
            .border_1()
            .border_color(if p.pressed { t.accent } else { t.line_strong })
            .shadow(t.popover_shadow())
            .font_family(t.font_mono)
            .text_size(t.text_sm)
            .text_color(t.text)
            .when(p.pressed, |d| {
                d.child(
                    div()
                        .size(px(5.))
                        .flex_none()
                        .rounded(t.r_pill)
                        .bg(t.accent),
                )
            })
            .child(div().flex_none().whitespace_nowrap().child(time_label(at)))
            .when_some(marker.filter(|_| wide), |d, (lbl, ink)| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(t.sp_1)
                        .min_w_0()
                        .max_w(px(marker_max_w))
                        .overflow_hidden()
                        .child(
                            div()
                                .size(px(MARKER_DOT_SIZE))
                                .flex_none()
                                .rounded(t.r_pill)
                                .bg(ink),
                        )
                        .child(
                            ellipsis_text(lbl)
                                .font_family(t.font_ui)
                                .text_size(t.text_xs)
                                .text_color(ink),
                        ),
                )
            })
            .when_some(chapter.filter(|_| wide), |d, (index, total)| {
                d.child(
                    ellipsis_text(format!("{} {index}/{total}", a.label("章", "Ch")))
                        .font_family(t.font_ui)
                        .text_size(t.text_xs)
                        .text_color(t.text_dim),
                )
            });

        let wrap = div()
            .id("seek-preview")
            .role(Role::Group)
            .a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
            .absolute()
            .bottom(px(16.))
            .left(px(left))
            .w(px(width))
            .flex();
        let wrap = match align {
            BubbleAlign::Start => wrap.justify_start(),
            BubbleAlign::Center => wrap.justify_center(),
            BubbleAlign::End => wrap.justify_end(),
        };

        if let Some(thumb) = thumb_box {
            let col = div().max_w(px(width)).flex().flex_col().gap(t.sp_1);
            let col = match align {
                BubbleAlign::Start => col.items_start(),
                BubbleAlign::Center => col.items_center(),
                BubbleAlign::End => col.items_end(),
            };
            wrap.child(col.child(thumb).child(pill))
        } else {
            wrap.child(pill)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_card_size_preserves_aspect_ratio_and_guards_edges() {
        assert_eq!(preview_card_size(240, 135, 160., 90.), Some((160., 90.)));
        assert_eq!(preview_card_size(240, 120, 160., 90.), Some((160., 80.)));
        assert_eq!(preview_card_size(240, 426, 160., 90.), Some((51., 90.)));
        assert_eq!(preview_card_size(0, 135, 160., 90.), None);
        assert_eq!(preview_card_size(240, 135, 10., 90.), None);
    }

    #[test]
    fn bubble_alignment_tracks_pointer_near_left_center_and_right_edges() {
        assert_eq!(bubble_alignment(8., 0., 208.), BubbleAlign::Start);
        assert_eq!(bubble_alignment(104., 0., 208.), BubbleAlign::Center);
        assert_eq!(bubble_alignment(200., 0., 208.), BubbleAlign::End);
        assert_eq!(bubble_alignment(f32::NAN, 0., 208.), BubbleAlign::Center);
    }
}
