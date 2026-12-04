//! "More" visual tools popover: dynamic narrow-window Overflow Controls section (synced
//! with `DockVisibility::for_width`), aspect ratio & deinterlace, 4-channel video EQ,
//! photo slideshow, transform/screenshot rows, and chapter list.

mod sections;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::playback::deinterlace_label_for;
use iris_app::{
    EqChannel, PlaybackActionOutcome, SlideshowContext, SlideshowInterval, SlideshowTick, UiLocale,
};
use iris_core::library::Kind;
use iris_core::player::{AspectMode, Chapter, format_time};
use iris_core::settings::{DeinterlaceMode, VideoEqProfile};

use super::super::WindowShell;
use super::super::actions::{
    AddTimeMarker, JumpToTime, RotateCw, TakeScreenshot, ToggleHFlip, ToggleInfo, ToggleSlideshow,
    ToggleVFlip,
};
use super::super::controls::DockOverflowControl;
use super::super::kit::form::segmented;
use super::super::kit::list_row::select_row;
use super::super::kit::modal::menu_row;
use super::super::kit::{badge_pill, hbetween, hstack, icon, vstack};
use super::super::views::model_listener;
use super::popover_header;
use crate::assets::Icon;
use crate::theme::ThemeTokens;
use sections::{render_eq_section, render_overflow_section};

const EQ_ROW_IDS: [&str; 4] = ["eq-bri", "eq-con", "eq-sat", "eq-gam"];

fn aspect_options(loc: UiLocale) -> [(&'static str, AspectMode); 5] {
    [
        (loc.pick("原始", "Orig"), AspectMode::Original),
        ("16:9", AspectMode::Ratio16x9),
        ("4:3", AspectMode::Ratio4x3),
        ("21:9", AspectMode::Ratio21x9),
        (loc.pick("裁剪", "Crop"), AspectMode::FillCrop),
    ]
}

fn slideshow_options(loc: UiLocale) -> [(&'static str, SlideshowInterval); 3] {
    [
        (
            SlideshowInterval::Sec3.label_for(loc),
            SlideshowInterval::Sec3,
        ),
        (
            SlideshowInterval::Sec5.label_for(loc),
            SlideshowInterval::Sec5,
        ),
        (
            SlideshowInterval::Sec10.label_for(loc),
            SlideshowInterval::Sec10,
        ),
    ]
}

fn deinterlace_options(loc: UiLocale) -> [(&'static str, DeinterlaceMode); 3] {
    [
        (
            deinterlace_label_for(loc, DeinterlaceMode::Auto),
            DeinterlaceMode::Auto,
        ),
        (
            deinterlace_label_for(loc, DeinterlaceMode::Yes),
            DeinterlaceMode::Yes,
        ),
        (
            deinterlace_label_for(loc, DeinterlaceMode::No),
            DeinterlaceMode::No,
        ),
    ]
}

impl WindowShell {
    fn apply_video_eq(&mut self, out: PlaybackActionOutcome, cx: &mut Context<Self>) {
        self.apply_playback_action(out, cx);
        self.notify_ui(cx);
    }

    fn slideshow_context(&self) -> SlideshowContext {
        let image = &self.active().image;
        let zoomed_or_panned = image.zoomed()
            || image.pan[0].abs() > 1e-4
            || image.pan[1].abs() > 1e-4
            || self.active().drag_origin.is_some();
        SlideshowContext {
            media_kind: self.playback_view().kind(),
            zoomed_or_panned,
            overlay_open: self.has_blocking_overlay() || self.overlays.info_open,
            load_pending: self.media_load_pending(),
        }
    }

    pub(in crate::ui) fn toggle_slideshow(
        &mut self,
        _: &ToggleSlideshow,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        if !self.catalog_ui.slideshow.is_active() {
            if self.playback_view().kind() != Some(Kind::Photo) {
                self.show_toast(
                    loc.pick(
                        "请先打开照片再开启幻灯片",
                        "Open a photo before starting a slideshow",
                    ),
                    cx,
                );
                return;
            }
            if !self.app.can_step_media(1) {
                self.show_toast(
                    loc.pick("当前列表仅有 1 张照片", "Only 1 photo in the current list"),
                    cx,
                );
                return;
            }
        }
        let active = self.catalog_ui.slideshow.toggle();
        let interval = self.catalog_ui.slideshow.interval().label_for(loc);
        self.reschedule_slideshow_timer(cx);
        let msg = if active {
            match loc {
                UiLocale::ZhHans => format!("幻灯片播放 · 每 {interval}"),
                UiLocale::En => format!("Slideshow · every {interval}"),
            }
        } else {
            loc.pick("幻灯片已暂停", "Slideshow paused").into()
        };
        self.show_osd(msg, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn set_slideshow_interval(
        &mut self,
        interval: SlideshowInterval,
        cx: &mut Context<Self>,
    ) {
        if !self.catalog_ui.slideshow.set_interval(interval) {
            return;
        }
        if self.catalog_ui.slideshow.is_active() {
            self.reschedule_slideshow_timer(cx);
        }
        let loc = self.ui_locale();
        self.show_osd(
            format!(
                "{} · {}",
                loc.pick("幻灯片间隔", "Slideshow Interval"),
                interval.label_for(loc)
            ),
            cx,
        );
        self.notify_ui(cx);
    }

    fn reschedule_slideshow_timer(&mut self, cx: &mut Context<Self>) {
        self.catalog_ui.slideshow_task = None;
        if !self.catalog_ui.slideshow.is_active() {
            return;
        }
        let generation = self.catalog_ui.slideshow.generation();
        let interval = self.catalog_ui.slideshow.interval().duration();
        self.catalog_ui.slideshow_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                let keep_going = this
                    .update(cx, |this, cx| {
                        let ctx = this.slideshow_context();
                        match this.catalog_ui.slideshow.on_tick(generation, ctx) {
                            SlideshowTick::Advance => {
                                if this.app.can_step_media(1) {
                                    this.step(1, true, cx);
                                    true
                                } else {
                                    this.catalog_ui.slideshow.stop();
                                    this.notify_ui(cx);
                                    false
                                }
                            }
                            SlideshowTick::Hold => true,
                            SlideshowTick::StopNonPhoto => {
                                this.notify_ui(cx);
                                false
                            }
                            SlideshowTick::Inactive => false,
                        }
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| {
                if this.catalog_ui.slideshow.generation() == generation
                    && !this.catalog_ui.slideshow.is_active()
                {
                    this.catalog_ui.slideshow_task = None;
                }
            });
        }));
    }
}

fn render_chapter_section(
    model: &Entity<WindowShell>,
    chapters: Vec<Chapter>,
    current_ch: i64,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let rows: Vec<AnyElement> = chapters
        .into_iter()
        .enumerate()
        .map(|(i, ch)| {
            let active = current_ch == i as i64;
            select_row(
                ("ch-row", i),
                super::super::strings::chrome::chapter_title(loc, i, &ch.title),
                Some(format_time(ch.time).into()),
                active,
                false,
                false,
                t,
                cx,
            )
            .text_size(t.text_sm)
            .on_click(model_listener(model, move |this, _, _, cx| {
                let out = this.app.playback_mut().select_chapter(i);
                this.overlays.popover = None;
                this.apply_playback_action(out, cx);
                this.notify_ui(cx);
            }))
            .into_any_element()
        })
        .collect();

    vstack(0.)
        .w_full()
        .border_t_1()
        .border_color(t.line)
        .child(
            div()
                .px(px(10.))
                .pt(px(6.))
                .pb(px(4.))
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(loc.pick("章节", "Chapters")),
        )
        .child(
            vstack(0.)
                .id("chapter-list")
                .w_full()
                .max_h(px(120.))
                .overflow_y_scroll()
                .pb(px(4.))
                .children(rows),
        )
        .into_any_element()
}

pub(super) fn render_more_popover(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let aspect = state.aspect;
    let (hflip, vflip) = session.display_flips();
    let (chapters, current_ch) = (state.chapters.clone(), state.current_chapter);
    let kind = session.kind();
    let is_video = kind == Some(Kind::Video);
    let is_photo = kind == Some(Kind::Photo);
    let is_visual = matches!(kind, Some(Kind::Video | Kind::Photo));
    let can_jump_time = matches!(kind, Some(Kind::Video | Kind::Audio))
        && state.loaded
        && !state.is_live
        && state.duration.is_finite()
        && state.duration > 0.;
    let ss_active = m.catalog_ui.slideshow.is_active();
    let ss_interval = m.catalog_ui.slideshow.interval();
    let eq_dirty = EqChannel::ALL.iter().any(|ch| ch.value(state) != 0);
    let active_eq_profile = VideoEqProfile::from_eq_values(
        state.eq_brightness,
        state.eq_contrast,
        state.eq_saturation,
        state.eq_gamma,
    );
    let eq_rows = std::array::from_fn(|i| {
        let ch = EqChannel::ALL[i];
        (EQ_ROW_IDS[i], ch, ch.value(state))
    });
    let deinterlace = m.settings().deinterlace;
    let info_open = m.overlays.info_open;

    let overflow = kind
        .and_then(|k| {
            m.current_dock_visibility(window)
                .map(|vis| vis.overflow_controls(k))
        })
        .unwrap_or_default();
    let has_ov_rot = overflow.contains(&DockOverflowControl::PhotoRotateCw);
    let has_ov_hflip = overflow.contains(&DockOverflowControl::PhotoFlipH);
    let has_ov_info = overflow.contains(&DockOverflowControl::MediaInfo);

    let overflow_sec = render_overflow_section(model, &overflow, t, cx);
    let eq_sec = is_visual
        .then(|| render_eq_section(model, eq_rows, eq_dirty, active_eq_profile, loc, t, cx));
    let ch_sec = (!chapters.is_empty())
        .then(|| render_chapter_section(model, chapters, current_ch, loc, t, cx));
    let act = |id: &'static str, lbl: &'static str, hint: &str, on: bool| {
        menu_row(id, None, lbl, m.key_hint(hint), on, t, cx)
    };
    let actions = vstack(0.)
        .w_full()
        .p(px(4.))
        .when(!has_ov_rot, |d| {
            d.child(
                act(
                    "more-rot",
                    super::super::strings::actions::action_title(loc, "rotate_cw"),
                    "rotate_cw",
                    false,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.rotate_cw(&RotateCw, w, cx);
                })),
            )
        })
        .when(!has_ov_hflip, |d| {
            d.child(
                act(
                    "more-hflip",
                    super::super::strings::actions::action_title(loc, "toggle_hflip"),
                    "toggle_hflip",
                    hflip,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_hflip(&ToggleHFlip, w, cx);
                })),
            )
        })
        .child(
            act(
                "more-vflip",
                super::super::strings::actions::action_title(loc, "toggle_vflip"),
                "toggle_vflip",
                vflip,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_vflip(&ToggleVFlip, w, cx);
            })),
        )
        .when(can_jump_time, |d| {
            d.child(
                act(
                    "more-jump-time",
                    super::super::strings::actions::action_title(loc, "jump_to_time"),
                    "jump_to_time",
                    false,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.popover = None;
                    this.jump_to_time(&JumpToTime, w, cx);
                })),
            )
            .child(
                act(
                    "more-add-marker",
                    super::super::strings::actions::action_title(loc, "add_time_marker"),
                    "add_time_marker",
                    false,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.popover = None;
                    this.add_time_marker(&AddTimeMarker, w, cx);
                    this.notify_ui(cx);
                })),
            )
        })
        .when(is_video, |d| {
            d.child(
                act(
                    "more-shot",
                    super::super::strings::actions::action_title(loc, "take_screenshot"),
                    "take_screenshot",
                    false,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.popover = None;
                    this.take_screenshot(&TakeScreenshot, w, cx);
                    this.notify_ui(cx);
                })),
            )
        })
        .when(!has_ov_info, |d| {
            d.child(
                act(
                    "more-info",
                    super::super::strings::chrome::media_info_label(loc),
                    "toggle_info",
                    info_open,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.popover = None;
                    this.toggle_info(&ToggleInfo, w, cx);
                    this.notify_ui(cx);
                })),
            )
        });

    let aspect_opts = aspect_options(loc);
    let deinterlace_opts = deinterlace_options(loc);
    let aspect_sec = is_video.then(|| {
        vstack(6.)
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.line)
            .child(
                hstack(6.)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(icon(Icon::Aspect, 12., t.text_faint))
                    .child(loc.pick("画面比例", "Aspect Ratio")),
            )
            .child(segmented(
                "aspect-opt",
                &aspect_opts,
                aspect,
                t,
                model,
                |this, m, _, cx| {
                    let out = this.app.playback_mut().set_aspect(m);
                    this.apply_playback_action(out, cx);
                    this.notify_ui(cx);
                },
            ))
            .child(
                hbetween(6.)
                    .w_full()
                    .flex_wrap()
                    .pt(px(2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(72.))
                            .line_clamp(1)
                            .text_ellipsis()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(loc.pick("去隔行", "Deinterlace")),
                    )
                    .child(segmented(
                        "more-deinterlace",
                        &deinterlace_opts,
                        deinterlace,
                        t,
                        model,
                        |this, mode, _, cx| {
                            let (out, wb) = this.app.set_deinterlace(mode);
                            this.apply_playback_action(out, cx);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    )),
            )
    });

    let slideshow_opts = slideshow_options(loc);
    let slideshow_sec = is_photo.then(|| {
        vstack(6.)
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.line)
            .child(
                hbetween(6.)
                    .w_full()
                    .child(
                        hstack(6.)
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(icon(Icon::Photo, 12., t.text_faint))
                            .child(
                                div()
                                    .min_w(px(0.))
                                    .line_clamp(1)
                                    .text_ellipsis()
                                    .child(loc.pick("照片幻灯片", "Photo Slideshow")),
                            ),
                    )
                    .when(ss_active, |d| {
                        d.child(badge_pill(loc.pick("运行中", "Active"), true, t, cx))
                    }),
            )
            .child(
                menu_row(
                    "more-slideshow-toggle",
                    Some(if ss_active { Icon::Pause } else { Icon::Play }),
                    if ss_active {
                        loc.pick("暂停幻灯片", "Pause Slideshow")
                    } else {
                        loc.pick("开始幻灯片", "Start Slideshow")
                    },
                    m.key_hint("toggle_slideshow"),
                    ss_active,
                    t,
                    cx,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.popover = None;
                    this.toggle_slideshow(&ToggleSlideshow, w, cx);
                })),
            )
            .child(segmented(
                "slideshow-int",
                &slideshow_opts,
                ss_interval,
                t,
                model,
                |this, interval, _, cx| {
                    this.set_slideshow_interval(interval, cx);
                },
            ))
    });

    vstack(0.)
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .child(popover_header(
            loc.pick("画面与工具", "Video & Tools"),
            None,
            t,
            cx,
        ))
        .child(
            vstack(0.)
                .id("more-scroll")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .children(overflow_sec)
                .children(aspect_sec)
                .children(slideshow_sec)
                .children(eq_sec)
                .child(actions)
                .children(ch_sec),
        )
}
