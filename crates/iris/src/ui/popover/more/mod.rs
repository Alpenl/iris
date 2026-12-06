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
use iris_core::player::{AspectMode, format_time};
use iris_core::settings::{DeinterlaceMode, VideoEqProfile};

use super::super::WindowShell;
use super::super::actions::{
    AddTimeMarker, ClearAbLoop, CycleAbLoop, JumpToTime, RotateCw, TakeScreenshot, ToggleHFlip,
    ToggleInfo, ToggleSlideshow, ToggleVFlip,
};
use super::super::controls::DockOverflowControl;
use super::super::kit::form::segmented;
use super::super::kit::list_row::{select_row, with_kb_focus_ring};
use super::super::kit::modal::menu_row;
use super::super::kit::{badge_pill, hbetween, hstack, icon, vstack};
use super::super::views::model_listener;
use super::popover_header;
use crate::assets::Icon;
use crate::theme::ThemeTokens;
pub(super) use sections::ab_loop_primary_label;
use sections::{render_eq_section, render_overflow_rows};

pub(super) struct MoreLayout {
    pub(super) is_video: bool,
    pub(super) is_photo: bool,
    pub(super) is_visual: bool,
    pub(super) can_jump_time: bool,
    pub(super) overflow: Vec<DockOverflowControl>,
    pub(super) has_overflow_rows: bool,
    pub(super) show_lower_rot: bool,
    pub(super) show_lower_hflip: bool,
    pub(super) show_lower_vflip: bool,
    pub(super) show_lower_shot: bool,
    pub(super) show_lower_info: bool,
}

pub(super) fn active_stream_variant_label(m: &WindowShell) -> Option<String> {
    let meta = m.plugins().active_stream_meta()?;
    if meta
        .plugin_id
        .as_deref()
        .is_some_and(|pid| !m.plugins().is_ready(pid))
        || m.playback_view().current_media_uri().is_none()
    {
        return None;
    }
    meta.active_variant
        .as_deref()
        .and_then(|aid| meta.variants.iter().find(|v| v.id == aid))
        .or_else(|| meta.variants.first())
        .map(|v| v.label.clone())
}

pub(super) fn compute_more_layout(m: &WindowShell, window: &Window) -> MoreLayout {
    let session = m.playback_view();
    let state = session.state();
    let kind = session.kind();
    let is_video = kind == Some(Kind::Video);
    let is_photo = kind == Some(Kind::Photo);
    let is_visual = matches!(kind, Some(Kind::Video | Kind::Photo));
    let can_jump_time = matches!(kind, Some(Kind::Video | Kind::Audio))
        && state.loaded
        && !state.is_live
        && state.duration.is_finite()
        && state.duration > 0.;
    let vis = m.current_dock_visibility(window);
    let overflow = kind
        .and_then(|k| vis.map(|v| v.overflow_controls(k)))
        .unwrap_or_default();
    let has_stream_variant = active_stream_variant_label(m).is_some();
    let has_plugin_toolbar = !m.plugins().toolbar_buttons().is_empty();
    let has_overflow_rows = overflow.iter().any(|ctrl| match ctrl {
        DockOverflowControl::StreamVariant => has_stream_variant,
        DockOverflowControl::PluginToolbar => has_plugin_toolbar,
        _ => true,
    });
    let has_ov_rot = overflow.contains(&DockOverflowControl::PhotoRotateCw);
    let has_ov_hflip = overflow.contains(&DockOverflowControl::PhotoFlipH);
    let has_ov_info = overflow.contains(&DockOverflowControl::MediaInfo);
    let dock_has_rot = vis.is_some_and(|v| v.show_photo_rotate);
    let dock_has_hflip = vis.is_some_and(|v| v.show_photo_flip_h);
    let dock_has_info = vis.is_some_and(|v| v.show_info);
    let show_lower_rot = is_visual && !has_ov_rot && !dock_has_rot;
    let show_lower_hflip = is_visual && !has_ov_hflip && !dock_has_hflip;
    let show_lower_vflip = is_visual;
    let show_lower_shot = is_visual;
    let show_lower_info = !has_ov_info
        && (!dock_has_info
            || (!is_visual && !can_jump_time && !has_overflow_rows && state.chapters.is_empty()));
    MoreLayout {
        is_video,
        is_photo,
        is_visual,
        can_jump_time,
        overflow,
        has_overflow_rows,
        show_lower_rot,
        show_lower_hflip,
        show_lower_vflip,
        show_lower_shot,
        show_lower_info,
    }
}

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
    let (ab_start, ab_end) = (state.ab_start, state.ab_end);
    let (chapters, current_ch) = (state.chapters.clone(), state.current_chapter);
    let layout = compute_more_layout(m, window);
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
    let focused_ix = m.overlays.popover_index;
    let scroll_handle = m.overlays.menu_scroll.clone();
    let mut entry_ix = 0usize;
    let mut scroll_children: Vec<AnyElement> = Vec::new();

    if layout.has_overflow_rows {
        let ov_rows = render_overflow_rows(
            model,
            &layout.overflow,
            focused_ix,
            &mut entry_ix,
            t,
            window,
            cx,
        );
        if !ov_rows.is_empty() {
            scroll_children.push(
                div()
                    .w_full()
                    .px(px(10.))
                    .pt(px(6.))
                    .pb(px(2.))
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(loc.pick("折叠控制项", "Overflow Controls"))
                    .into_any_element(),
            );
            scroll_children.extend(ov_rows);
            scroll_children.push(
                div()
                    .w_full()
                    .h(px(1.))
                    .mt(px(4.))
                    .bg(t.line)
                    .into_any_element(),
            );
        }
    }

    let aspect_opts = aspect_options(loc);
    let deinterlace_opts = deinterlace_options(loc);
    if layout.is_video {
        scroll_children.push(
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
                .into_any_element(),
        );
    }

    let slideshow_opts = slideshow_options(loc);
    if layout.is_photo {
        scroll_children.push(
            hbetween(6.)
                .w_full()
                .px(px(10.))
                .pt(px(8.))
                .pb(px(4.))
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(icon(Icon::Photo, 12., t.text_faint))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(loc.pick("照片幻灯片", "Photo Slideshow")),
                        ),
                )
                .when(ss_active, |d| {
                    d.child(badge_pill(loc.pick("运行中", "Active"), true, t, cx))
                })
                .into_any_element(),
        );
        let ss_kb = focused_ix == Some(entry_ix);
        entry_ix += 1;
        scroll_children.push(
            div()
                .w_full()
                .px(px(6.))
                .child(
                    with_kb_focus_ring(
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
                        ),
                        ss_kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.dismiss_popover(cx);
                        this.toggle_slideshow(&ToggleSlideshow, w, cx);
                    })),
                )
                .into_any_element(),
        );
        scroll_children.push(
            div()
                .w_full()
                .px(px(10.))
                .pt(px(4.))
                .pb(px(8.))
                .border_b_1()
                .border_color(t.line)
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
                .into_any_element(),
        );
    }

    if layout.is_visual {
        scroll_children.push(render_eq_section(
            model,
            eq_rows,
            eq_dirty,
            active_eq_profile,
            loc,
            t,
            cx,
        ));
    }

    let make_action = |id: &'static str,
                       lbl: &'static str,
                       hint: &str,
                       on: bool,
                       entry_ix: &mut usize|
     -> gpui::Stateful<gpui::Div> {
        let kb = focused_ix == Some(*entry_ix);
        *entry_ix += 1;
        with_kb_focus_ring(menu_row(id, None, lbl, m.key_hint(hint), on, t, cx), kb, t)
    };
    let wrap_action = |row: gpui::Stateful<gpui::Div>| -> AnyElement {
        div()
            .w_full()
            .px(px(4.))
            .py(px(1.))
            .child(row)
            .into_any_element()
    };

    if layout.show_lower_rot {
        let row = make_action(
            "more-rot",
            super::super::strings::actions::action_title(loc, "rotate_cw"),
            "rotate_cw",
            false,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.rotate_cw(&RotateCw, w, cx);
        }));
        scroll_children.push(wrap_action(row));
    }
    if layout.show_lower_hflip {
        let row = make_action(
            "more-hflip",
            super::super::strings::actions::action_title(loc, "toggle_hflip"),
            "toggle_hflip",
            hflip,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_hflip(&ToggleHFlip, w, cx);
        }));
        scroll_children.push(wrap_action(row));
    }
    if layout.show_lower_vflip {
        let row = make_action(
            "more-vflip",
            super::super::strings::actions::action_title(loc, "toggle_vflip"),
            "toggle_vflip",
            vflip,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_vflip(&ToggleVFlip, w, cx);
        }));
        scroll_children.push(wrap_action(row));
    }
    if layout.can_jump_time {
        let jump_row = make_action(
            "more-jump-time",
            super::super::strings::actions::action_title(loc, "jump_to_time"),
            "jump_to_time",
            false,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.dismiss_popover(cx);
            this.jump_to_time(&JumpToTime, w, cx);
        }));
        scroll_children.push(wrap_action(jump_row));
        let marker_row = make_action(
            "more-add-marker",
            super::super::strings::actions::action_title(loc, "add_time_marker"),
            "add_time_marker",
            false,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.dismiss_popover(cx);
            this.add_time_marker(&AddTimeMarker, w, cx);
            this.notify_ui(cx);
        }));
        scroll_children.push(wrap_action(marker_row));
        let ab_both = ab_start.is_some() && ab_end.is_some();
        let ab_hint = if ab_both {
            m.key_hint("clear_ab_loop")
                .or_else(|| m.key_hint("cycle_ab_loop"))
        } else {
            m.key_hint("cycle_ab_loop")
        };
        let ab_kb = focused_ix == Some(entry_ix);
        entry_ix += 1;
        let ab_row = with_kb_focus_ring(
            menu_row(
                "more-ab-loop",
                None,
                ab_loop_primary_label(loc, ab_start, ab_end),
                ab_hint,
                ab_start.is_some(),
                t,
                cx,
            ),
            ab_kb,
            t,
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.dismiss_popover(cx);
            if ab_both {
                this.clear_ab_loop(&ClearAbLoop, w, cx);
            } else {
                this.cycle_ab_loop(&CycleAbLoop, w, cx);
            }
            this.notify_ui(cx);
        }));
        scroll_children.push(wrap_action(ab_row));
        if ab_start.is_some() && ab_end.is_none() {
            let clear_ab_row = make_action(
                "more-ab-clear",
                super::super::strings::actions::action_title(loc, "clear_ab_loop"),
                "clear_ab_loop",
                false,
                &mut entry_ix,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.dismiss_popover(cx);
                this.clear_ab_loop(&ClearAbLoop, w, cx);
                this.notify_ui(cx);
            }));
            scroll_children.push(wrap_action(clear_ab_row));
        }
    }
    if layout.show_lower_shot {
        let row = make_action(
            "more-shot",
            super::super::strings::actions::action_title(loc, "take_screenshot"),
            "take_screenshot",
            false,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.dismiss_popover(cx);
            this.take_screenshot(&TakeScreenshot, w, cx);
            this.notify_ui(cx);
        }));
        scroll_children.push(wrap_action(row));
    }
    if layout.show_lower_info {
        let row = make_action(
            "more-info",
            super::super::strings::chrome::media_info_label(loc),
            "toggle_info",
            info_open,
            &mut entry_ix,
        )
        .on_click(model_listener(model, |this, _, w, cx| {
            this.dismiss_popover(cx);
            this.toggle_info(&ToggleInfo, w, cx);
            this.notify_ui(cx);
        }));
        scroll_children.push(wrap_action(row));
    }

    if !chapters.is_empty() {
        scroll_children.push(
            div()
                .w_full()
                .mt(px(4.))
                .border_t_1()
                .border_color(t.line)
                .px(px(10.))
                .pt(px(6.))
                .pb(px(4.))
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(loc.pick("章节", "Chapters"))
                .into_any_element(),
        );
        for (i, ch) in chapters.into_iter().enumerate() {
            let active = current_ch == i as i64;
            let kb = focused_ix == Some(entry_ix);
            entry_ix += 1;
            scroll_children.push(
                select_row(
                    ("ch-row", i),
                    super::super::strings::chrome::chapter_title(loc, i, &ch.title),
                    Some(format_time(ch.time).into()),
                    active,
                    kb,
                    false,
                    t,
                    cx,
                )
                .text_size(t.text_sm)
                .on_click(model_listener(model, move |this, _, _, cx| {
                    let out = this.app.playback_mut().select_chapter(i);
                    this.dismiss_popover(cx);
                    this.apply_playback_action(out, cx);
                    this.notify_ui(cx);
                }))
                .into_any_element(),
            );
        }
    }

    vstack(0.)
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .child(popover_header(
            if layout.is_visual {
                loc.pick("画面与工具", "Video & Tools")
            } else {
                loc.pick("更多与工具", "More & Tools")
            },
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
                .track_scroll(&scroll_handle)
                .py(px(3.))
                .children(scroll_children),
        )
}
