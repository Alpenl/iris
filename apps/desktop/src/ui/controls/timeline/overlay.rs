use super::{
    Desktop,
    rail::Rail,
    scale,
    scrub::{Preview, Scale},
    time_label,
};
use gpui::{Div, ObjectFit, Role, div, img, prelude::*, px, relative, rgb, rgba};
use iris_app::State;
use std::time::Duration;

fn precise(time: Duration) -> String {
    format!("{}.{:03}", time_label(time), time.subsec_millis())
}

impl Desktop {
    fn fine_track(&self, p: Preview, scale: Scale, rail: Rail) -> Div {
        let a = self.appearance;
        let colors = a.colors();
        let line = div()
            .relative()
            .w_full()
            .h(px(4.))
            .bg(rgb(colors.track))
            .child(rail.canvas(scale))
            .child(
                div()
                    .absolute()
                    .left(relative(p.pointer()))
                    .ml(px(-1.))
                    .top(px(-5.))
                    .w(px(2.))
                    .h(px(14.))
                    .bg(rgb(colors.accent)),
            );
        let begin = precise(scale.start);
        let end = precise(scale.end);
        let stacked = (begin.len() + end.len()) as f32 * a.metrics().small * 0.63 + 28.
            > self.timeline.tip.width;
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.))
            .mt(px(4.))
            .child(line)
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_between()
                    .when(stacked, |d| d.flex_col())
                    .font_family(a.mono())
                    .text_color(rgb(colors.muted))
                    .child(begin)
                    .child(end),
            )
    }

    pub(super) fn timeline_tip(
        &self,
        p: Preview,
        rail: Rail,
        state: State,
    ) -> impl IntoElement + use<> {
        let a = self.appearance;
        let colors = a.colors();
        let at = p.at();
        let frame = self.timeline.frame.as_ref();
        let picture = frame.and_then(|f| f.picture.as_ref());
        let chapter = rail.chapter(at);
        let width = self.timeline.tip.width;
        let wide = width >= 144.;
        let heading = if p.fine.is_some() {
            a.label("精调", "Fine")
        } else if p.pressed {
            a.label("定位", "Seek")
        } else {
            a.label("预览", "Preview")
        };
        let title = if wide {
            format!("{heading}  {}", precise(at))
        } else if width >= 116. {
            precise(at)
        } else {
            time_label(at)
        };
        let card = div()
            .id("seek-preview")
            .role(Role::Group)
            .a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
            .absolute()
            .bottom(px(14.))
            .left(px(self.timeline.tip.left))
            .w(px(width))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(3.))
            .rounded(px(5.))
            .p(px(6.))
            .border_1()
            .border_color(rgb(colors.line))
            .bg(rgba((colors.panel << 8) | 0xfa))
            .text_size(px(a.metrics().small))
            .text_color(rgb(colors.text))
            .text_center()
            .child(div().w_full().truncate().font_family(a.mono()).child(title));
        let caption = if let Some(picture) = picture {
            Some(format!(
                "{}  {}",
                a.label("画面", "Frame"),
                precise(picture.at)
            ))
        } else if frame.is_some_and(|f| f.finished) {
            Some(a.label("画面不可用", "Frame unavailable").to_owned())
        } else if state.can_step_frames && frame.is_none() {
            Some(a.label("仅显示时间", "Time only").to_owned())
        } else {
            None
        };
        let note = rail.notes.as_ref().and_then(|notes| {
            if p.fine.is_some() || p.dragged {
                return None;
            }
            let mark = scale::nearest(notes.playable(), at, p.range.duration, p.width)?;
            let label = if mark.label.trim().is_empty() {
                a.label("标记", "Marker")
            } else {
                mark.label.trim()
            };
            Some(format!(
                "{label}  {}",
                precise(Duration::from_millis(mark.position_ms))
            ))
        });
        card.when(wide, |card| {
            let image_width = (width - 14.).min(192.);
            card.when_some(picture, |card, pic| {
                card.child(
                    img(pic.image.clone())
                        .w(px(image_width))
                        .h(px(image_width * 9. / 16.))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when_some(caption, |card, text| {
                card.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(rgb(colors.muted))
                        .child(text),
                )
            })
            .when_some(chapter, |card, (index, total)| {
                card.child(format!("{} {index} / {total}", a.label("章节", "Chapter")))
            })
            .when_some(note, |card, label| {
                card.child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(rgb(colors.accent))
                        .child(label),
                )
            })
        })
        .when_some(p.fine, |card, scale| {
            card.child(self.fine_track(p, scale, rail))
        })
    }
}
