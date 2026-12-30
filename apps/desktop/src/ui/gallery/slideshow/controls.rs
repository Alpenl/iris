use super::{Desktop, INTERVALS, Span};
use crate::ui::{
    controls::command_button,
    gallery::{LIBRARY_TAB, Panel},
    kit::{self, ButtonSize, ButtonStyle, ButtonVariant, Glyph},
};
use gpui::{Context, Div, FocusHandle, FontWeight, Role, Stateful, Window, div, prelude::*, px};
use iris_app::QueueStep;
use std::time::Instant;

#[derive(Clone, Copy)]
enum Action {
    Start,
    Shuffle,
    Mark,
    Interval,
    Previous,
    Next,
    Pause,
    Stop,
}

impl Desktop {
    fn slideshow_option(
        &self,
        action: Action,
        focus: &FocusHandle,
        setup: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let slides = &self.gallery.slides;
        let paused = slides
            .active
            .as_ref()
            .is_some_and(|run| run.sequence.paused());
        let (id, caption, label) = match action {
            Action::Start => (
                "slides-start",
                a.label("放映", "Start"),
                a.label("按队列顺序轮播照片", "Start slideshow in queue order"),
            ),
            Action::Shuffle => (
                "slides-shuffle",
                a.label("随机", "Mix"),
                a.label("随机轮播照片", "Shuffle photos"),
            ),
            Action::Mark => match slides.span {
                Span::All => (
                    "slides-mark",
                    a.label("起点", "From"),
                    a.label(
                        "将选中照片设为轮播起点",
                        "Set first slide to selected photo",
                    ),
                ),
                Span::Start(_) => (
                    "slides-mark",
                    a.label("终点", "To"),
                    a.label(
                        "将选中照片设为终点，重复选择起点可取消",
                        "Set last slide or choose the first slide again to cancel",
                    ),
                ),
                Span::Range(..) => (
                    "slides-mark",
                    a.label("清除", "Clear"),
                    a.label("清除轮播选区", "Clear slideshow range"),
                ),
            },
            Action::Interval => (
                "slides-interval",
                "",
                a.label("更改每张照片的停留秒数", "Change seconds per slide"),
            ),
            Action::Previous => (
                "slides-previous",
                "",
                a.label("轮播上一张", "Previous slide"),
            ),
            Action::Next => ("slides-next", "", a.label("轮播下一张", "Next slide")),
            Action::Pause if paused => (
                "slides-pause",
                a.label("继续", "Resume"),
                a.label("继续轮播", "Resume slideshow"),
            ),
            Action::Pause => (
                "slides-pause",
                a.label("暂停", "Pause"),
                a.label("暂停轮播", "Pause slideshow"),
            ),
            Action::Stop => (
                "slides-stop",
                a.label("结束", "End"),
                a.label("结束轮播", "End slideshow"),
            ),
        };
        let (caption, label) = if matches!(action, Action::Interval) {
            let seconds = INTERVALS[slides.interval];
            (format!("{seconds}s"), format!("{label} · {seconds}"))
        } else {
            (caption.to_owned(), label.to_owned())
        };
        let mount = self.gallery.mount.clone();
        let slot = self.gallery.rows.selected();
        let span = slides.span;
        let identity = focus.clone();
        let enabled =
            !matches!(action, Action::Start | Action::Shuffle) || !matches!(span, Span::Start(_));
        let base = command_button(id, label, focus, cx, move |view, window, cx| {
            if !enabled {
                return;
            }
            if setup {
                if !view.slideshow_live(window)
                    || !view.gallery_live(&mount)
                    || view.gallery.slideshow_active()
                    || view.gallery.slides.span != span
                    || view.gallery.rows.selected() != slot
                    || !view
                        .gallery
                        .panel
                        .as_ref()
                        .is_some_and(|panel| panel.slide_buttons.contains(&identity))
                {
                    return;
                }
                if let Some(panel) = view.gallery.panel.as_mut() {
                    panel.preview = false;
                }
            } else if !view
                .gallery
                .slides
                .active
                .as_ref()
                .is_some_and(|run| run.buttons.contains(&identity))
            {
                return;
            } else if !view.slideshow_live(window) {
                return view.stop_slideshow(window, cx);
            }
            view.slideshow_action(action, window, cx);
        })
        .when(!enabled, |el| {
            el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        });

        match action {
            Action::Previous | Action::Next => kit::style_icon_button(
                base,
                if matches!(action, Action::Previous) {
                    Glyph::Prev
                } else {
                    Glyph::Next
                },
                true,
                false,
                false,
                !enabled,
                t,
            )
            .h(px(22.))
            .min_w(px(22.)),
            _ => {
                let mark_active = matches!(action, Action::Mark) && !matches!(span, Span::All);
                let variant = match action {
                    Action::Start => ButtonVariant::Primary,
                    Action::Stop => ButtonVariant::Danger,
                    Action::Mark if mark_active => ButtonVariant::Chip,
                    Action::Pause if paused => ButtonVariant::Chip,
                    _ => ButtonVariant::Secondary,
                };
                let style = ButtonStyle::new(variant, ButtonSize::Xs)
                    .selected(mark_active || (matches!(action, Action::Pause) && paused))
                    .disabled(!enabled);
                let glyph = match action {
                    Action::Start => Some(Glyph::Play),
                    Action::Shuffle => Some(Glyph::Shuffle),
                    Action::Pause => Some(if paused { Glyph::Play } else { Glyph::Pause }),
                    _ => None,
                };
                let glyph_color = match variant {
                    ButtonVariant::Primary => t.on_accent,
                    ButtonVariant::Danger => t.danger,
                    ButtonVariant::Chip => t.accent,
                    _ => t.text_dim,
                };
                kit::style_button(base, style, t)
                    .h(px(22.))
                    .px(px(6.))
                    .gap(px(4.))
                    .when(matches!(action, Action::Interval), |el| {
                        el.font_family(t.font_mono)
                    })
                    .when_some(glyph, |el, g| {
                        el.child(kit::icons::render_px(g, px(11.), glyph_color))
                    })
                    .child(caption)
            }
        }
    }

    fn slideshow_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Stop => self.stop_slideshow(window, cx),
            Action::Pause => {
                self.slideshow_command(false, window, cx);
            }
            Action::Previous | Action::Next => {
                self.step_slideshow(
                    if matches!(action, Action::Next) {
                        QueueStep::Next
                    } else {
                        QueueStep::Previous
                    },
                    window,
                    cx,
                );
            }
            Action::Interval => {
                let slides = &mut self.gallery.slides;
                slides.interval = (slides.interval + 1) % INTERVALS.len();
                let interval = slides.interval();
                if let Some(run) = slides.active.as_mut() {
                    run.sequence.reset_interval(Instant::now(), interval);
                    self.schedule_slide(window, cx);
                }
            }
            Action::Mark | Action::Start | Action::Shuffle => {
                let span = self.gallery.slides.span;
                let selected = self
                    .gallery
                    .rows
                    .selected()
                    .filter(|row| row.photo)
                    .map(|row| row.slot);
                let slot = match span {
                    Span::Range(first, _) => first,
                    _ => {
                        let Some(slot) = selected else {
                            self.message = Some(
                                self.appearance
                                    .label("请先选中一张照片", "Select a photo first"),
                            );
                            cx.notify();
                            return;
                        };
                        slot
                    }
                };
                self.gallery.focus_list(window, cx);
                if matches!(action, Action::Mark) {
                    self.gallery.slides.span = span.mark(slot);
                    self.gallery.refresh_slideshow_buttons(window, cx);
                } else {
                    self.begin_slideshow(slot, matches!(action, Action::Shuffle), window, cx);
                    if self.gallery.slideshow_active() {
                        window.focus(&self.focus, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(in crate::ui::gallery) fn slideshow_setup(
        &self,
        panel: &Panel,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let label = match self.gallery.slides.span {
            Span::All => a
                .label("轮播当前队列中的照片", "Slideshow in the selected queue")
                .to_owned(),
            Span::Start(slot) => format!("{} {} …", a.label("轮播起点", "First slide"), slot + 1),
            Span::Range(first, last) => format!(
                "{} {}–{}",
                a.label("轮播选区", "Slide range"),
                first + 1,
                last + 1
            ),
        };
        let options = [
            Action::Start,
            Action::Shuffle,
            Action::Mark,
            Action::Interval,
        ];
        div()
            .id("slides-setup")
            .role(Role::Group)
            .aria_label(label.clone())
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .px(px(8.))
            .py(px(5.))
            .bg(t.bg)
            .border_t_1()
            .border_color(t.line)
            .text_size(t.text_xs)
            .when(!matches!(self.gallery.slides.span, Span::All), |el| {
                el.child(
                    div()
                        .id("slides-range")
                        .role(Role::Status)
                        .accessibility_id("slides-range")
                        .aria_label(label.clone())
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(t.r_sm)
                        .bg(t.accent_tint)
                        .border_1()
                        .border_color(t.accent)
                        .font_family(t.font_mono)
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_xs)
                        .text_color(t.accent)
                        .truncate()
                        .child(label),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .children(
                        options
                            .into_iter()
                            .zip(&panel.slide_buttons)
                            .map(|(action, focus)| self.slideshow_option(action, focus, true, cx)),
                    ),
            )
    }

    pub(in crate::ui) fn slideshow_controls(&self, cx: &Context<Self>) -> Option<Div> {
        let show = self.gallery.slides.active.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let paused = show.sequence.paused();
        let (current, count) = show.sequence.position();
        let mode = if paused {
            a.label("轮播已暂停", "Slideshow paused")
        } else if show.sequence.shuffled() {
            a.label("随机轮播", "Shuffle")
        } else {
            a.label("轮播", "Slideshow")
        };
        let status = format!("{current}/{count} · {mode}");
        let options = [
            Action::Previous,
            Action::Pause,
            Action::Next,
            Action::Interval,
            Action::Stop,
        ];
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .text_size(t.text_xs)
                .child(
                    div()
                        .id("slides-status")
                        .role(Role::Status)
                        .accessibility_id("slides-status")
                        .aria_label(status.clone())
                        .max_w(px(124.))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(t.r_sm)
                        .bg(if paused { t.surface } else { t.accent_tint })
                        .border_1()
                        .border_color(if paused { t.line_strong } else { t.accent })
                        .font_family(t.font_mono)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if paused { t.text_muted } else { t.accent })
                        .truncate()
                        .child(status),
                )
                .children(
                    options
                        .into_iter()
                        .zip(&show.buttons)
                        .map(|(action, focus)| self.slideshow_option(action, focus, false, cx)),
                ),
        )
    }
}

pub(in crate::ui::gallery) fn setup_buttons(cx: &Context<Desktop>) -> [FocusHandle; 4] {
    std::array::from_fn(|_| cx.focus_handle().tab_index(LIBRARY_TAB + 3).tab_stop(true))
}
