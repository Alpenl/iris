//! "More" visual tools popover (aspect ratio via `kit::form::segmented`,
//! 4-channel video EQ via `kit::form::stepper`, transform/screenshot rows via
//! `kit::modal::menu_row`, and chapter list) plus titlebar workspace presets.

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::playback::{deinterlace_label_for, video_eq_profile_label_for};
use iris_app::{
    EqChannel, PlaybackActionOutcome, SlideshowContext, SlideshowInterval, SlideshowTick, UiLocale,
};
use iris_core::library::Kind;
use iris_core::player::{AspectMode, Chapter, format_time};
use iris_core::preset::PresetCaptureScope;
use iris_core::settings::{DeinterlaceMode, VideoEqProfile};

use super::super::WindowShell;
use super::super::actions::{
    AddTimeMarker, JumpToTime, RotateCw, TakeScreenshot, ToggleHFlip, ToggleInfo, ToggleSlideshow,
    ToggleVFlip,
};
use super::super::kit::form::{chip_button, segmented, stepper_for};
use super::super::kit::list_row::select_row;
use super::super::kit::modal::menu_row;
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, button, hbetween, hstack, icon, vstack,
};
use super::super::state::{BuiltinDialog, SettingsTab};
use super::super::views::model_listener;
use super::popover_header;
use crate::assets::Icon;
use crate::theme::ThemeTokens;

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

fn render_eq_section(
    model: &Entity<WindowShell>,
    eq_rows: [(&'static str, EqChannel, i64); 4],
    eq_dirty: bool,
    active_profile: Option<VideoEqProfile>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let header = hbetween(6.)
        .child(
            hstack(6.)
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(icon(Icon::Sliders, 12., t.text_faint))
                .child(loc.pick("画面均衡器", "Video Equalizer")),
        )
        .child(
            div()
                .id("eq-reset-all")
                .text_size(t.text_xs)
                .text_color(if eq_dirty { t.accent } else { t.text_faint })
                .cursor_pointer()
                .hover(|s| s.text_color(t.text))
                .child(loc.pick("重置均衡", "Reset EQ"))
                .on_click(model_listener(model, |this, _, _, cx| {
                    let out = this.app.playback_mut().reset_video_eq();
                    this.apply_video_eq(out, cx);
                })),
        );

    let profile_chips = div().flex().flex_wrap().gap(px(4.)).children(
        VideoEqProfile::ALL
            .into_iter()
            .enumerate()
            .map(|(i, profile)| {
                let active = active_profile == Some(profile);
                chip_button(
                    ("eq-profile", i),
                    video_eq_profile_label_for(loc, profile),
                    active,
                    t,
                )
                .px(px(6.))
                .text_size(t.text_xs)
                .on_click(model_listener(model, move |this, _, _, cx| {
                    let out = this.app.playback_mut().apply_video_eq_profile(profile);
                    this.apply_video_eq(out, cx);
                }))
            }),
    );

    let channels: Vec<AnyElement> = eq_rows
        .into_iter()
        .map(|(id, ch, val)| {
            let disp = if val == 0 {
                "0".into()
            } else {
                format!("{val:+}")
            };
            hbetween(8.)
                .min_h(t.control_h_sm)
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(if val != 0 { t.text } else { t.text_muted })
                        .child(ch.label_for(loc)),
                )
                .child(stepper_for(
                    id,
                    disp,
                    val != 0,
                    loc,
                    t,
                    model_listener(model, move |this, _, _, cx| {
                        let out = this.app.playback_mut().step_video_eq(ch, -5);
                        this.apply_video_eq(out, cx);
                    }),
                    model_listener(model, move |this, _, _, cx| {
                        let out = this.app.playback_mut().step_video_eq(ch, 5);
                        this.apply_video_eq(out, cx);
                    }),
                    model_listener(model, move |this, _, _, cx| {
                        let out = this.app.playback_mut().set_video_eq(ch, 0);
                        this.apply_video_eq(out, cx);
                    }),
                ))
                .into_any_element()
        })
        .collect();

    vstack(5.)
        .px(px(10.))
        .py(px(8.))
        .border_b_1()
        .border_color(t.line)
        .child(header)
        .child(profile_chips)
        .children(channels)
        .into_any_element()
}

fn render_chapter_section(
    model: &Entity<WindowShell>,
    chapters: Vec<Chapter>,
    current_ch: i64,
    loc: UiLocale,
    t: ThemeTokens,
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
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let aspect = state.aspect;
    let (hflip, vflip) = session.display_flips();
    let (chapters, current_ch) = (state.chapters.clone(), state.current_chapter);
    let is_video = session.kind() == Some(Kind::Video);
    let is_photo = session.kind() == Some(Kind::Photo);
    let is_visual = matches!(session.kind(), Some(Kind::Video | Kind::Photo));
    let can_jump_time = matches!(session.kind(), Some(Kind::Video | Kind::Audio))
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

    let eq_sec =
        is_visual.then(|| render_eq_section(model, eq_rows, eq_dirty, active_eq_profile, loc, t));
    let ch_sec =
        (!chapters.is_empty()).then(|| render_chapter_section(model, chapters, current_ch, loc, t));
    let act = |id: &'static str, lbl: &'static str, hint: &str, on: bool| {
        menu_row(id, None, lbl, m.key_hint(hint), on, t)
    };
    let actions = vstack(0.)
        .p(px(4.))
        .child(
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
        .child(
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
        .child(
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
        );

    let aspect_opts = aspect_options(loc);
    let deinterlace_opts = deinterlace_options(loc);
    let aspect_sec = is_video.then(|| {
        vstack(6.)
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
                    .pt(px(2.))
                    .child(
                        div()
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
            .px(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(t.line)
            .child(
                hbetween(6.)
                    .child(
                        hstack(6.)
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(icon(Icon::Photo, 12., t.text_faint))
                            .child(loc.pick("照片幻灯片", "Photo Slideshow")),
                    )
                    .when(ss_active, |d| {
                        d.child(badge_pill(loc.pick("运行中", "Active"), true, t))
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
        ))
        .child(
            vstack(0.)
                .id("more-scroll")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .children(aspect_sec)
                .children(slideshow_sec)
                .children(eq_sec)
                .child(actions)
                .children(ch_sec),
        )
}

pub(super) fn render_presets_popover(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let active_id = if m.settings().active_preset.trim().is_empty() {
        "default".to_string()
    } else {
        m.settings().active_preset.clone()
    };
    let active_is_custom = m.presets().get(&active_id).is_some_and(|p| !p.builtin);
    let presets: Vec<_> = m.presets().list().to_vec();
    let cycle_hint = m
        .key_hint("cycle_preset")
        .map(|k| SharedString::from(format!("{k} {}", loc.pick("循环切换", "Cycle"))));
    let update_id = active_id.clone();

    let rows: Vec<AnyElement> = presets
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let active = p.id == active_id;
            let name = super::super::strings::presets::preset_name(loc, &p).to_string();
            let desc = super::super::strings::presets::preset_description(loc, &p).to_string();
            let (pid, builtin) = (p.id, p.builtin);
            let title_col = if active { t.text } else { t.text_muted };
            div()
                .id(("preset-row", i))
                .px(px(10.))
                .py(px(6.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .cursor_pointer()
                .when(active, |d| d.bg(t.selected))
                .when(!active, |d| d.hover(|s| s.bg(t.hover)))
                .child(
                    vstack(2.)
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            hstack(6.)
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .truncate()
                                        .text_size(t.text_md)
                                        .text_color(title_col)
                                        .child(name),
                                )
                                .child(badge_pill(
                                    if builtin {
                                        loc.pick("内置", "Built-in")
                                    } else {
                                        loc.pick("自定义", "Custom")
                                    },
                                    !builtin,
                                    t,
                                )),
                        )
                        .when(!desc.is_empty(), |d| {
                            d.child(
                                div()
                                    .truncate()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_dim)
                                    .child(desc),
                            )
                        }),
                )
                .when(active, |d| d.child(icon(Icon::Check, 12., t.accent)))
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.activate_preset(&pid, w, cx);
                }))
                .into_any_element()
        })
        .collect();

    // The variant owns the hover style: gpui debug builds abort when `.hover`
    // is set twice on one element (#83).
    let fbtn = |id: &'static str, label: &'static str, accent: bool| {
        let variant = if accent {
            ButtonVariant::GhostAccent
        } else {
            ButtonVariant::Ghost
        };
        button(id, label, variant, ButtonSize::Sm, t)
            .w_full()
            .justify_start()
            .px(px(10.))
            .rounded(px(0.))
    };

    vstack(0.)
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .child(popover_header(
            loc.pick("工作区预设", "Workspace Presets"),
            cycle_hint,
            t,
        ))
        .child(
            vstack(0.)
                .id("presets-list")
                .flex_1()
                .min_h(px(0.))
                .max_h(px(280.))
                .overflow_y_scroll()
                .py(px(4.))
                .children(rows),
        )
        .child(
            vstack(0.)
                .flex_none()
                .border_t_1()
                .border_color(t.line)
                .py(px(4.))
                .child(
                    fbtn(
                        "preset-save-new",
                        loc.pick(
                            "+ 将当前状态保存为新预设…",
                            "+ Save Current State as New Preset…",
                        ),
                        true,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        let scope = PresetCaptureScope::default();
                        this.open_builtin_dialog(BuiltinDialog::SavePreset { scope }, w, cx);
                    })),
                )
                .when(active_is_custom, |d| {
                    d.child(
                        fbtn(
                            "preset-update-cur",
                            loc.pick(
                                "↻ 将当前变更更新到此预设",
                                "↻ Update This Preset from Current",
                            ),
                            false,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                this.overlays.popover = None;
                                let scope = PresetCaptureScope::default();
                                this.update_preset_from_current(&update_id, scope, w, cx);
                            },
                        )),
                    )
                })
                .child(
                    fbtn(
                        "preset-manage-all",
                        loc.pick("管理全部预设…", "Manage All Presets…"),
                        false,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.open_settings(Some(SettingsTab::Presets));
                        this.notify_ui(cx);
                    })),
                ),
        )
}
