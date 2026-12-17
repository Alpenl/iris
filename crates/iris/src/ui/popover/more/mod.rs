//! "More" visual tools popover: dynamic narrow-window Overflow Controls section (synced
//! with `DockVisibility::for_width`), aspect ratio & deinterlace, 4-channel video EQ,
//! photo slideshow, transform/screenshot rows, and chapter list, built from a single
//! [`PopoverModel`] source of truth.

mod sections;

use std::time::Instant;

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::playback::deinterlace_label;
use iris_app::{
    EqChannel, PlaybackActionOutcome, SlideshowContext, SlideshowInterval, SlideshowTick, UiLocale,
};
use iris_core::catalog::MediaFilter;
use iris_core::library::Kind;
use iris_core::photo::PhotoBackground;
use iris_core::player::{AspectMode, format_time};
use iris_core::settings::{DeinterlaceMode, VideoEqProfile};

use super::super::WindowShell;
use super::super::actions::{FitImage, ToggleSlideshow};
use super::super::controls::DockOverflowControl;
use super::super::kit::form::segmented;
use super::super::kit::list_row::{select_row, with_kb_focus_ring};
use super::super::kit::modal::menu_row;
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, icon, vstack};
use super::super::views::model_listener;
use super::{
    PluginStatusRow, PopoverAction, PopoverModel, RenderScrollNode, ScrollNode, popover_header,
};
use crate::assets::Icon;
use crate::theme::ThemeTokens;
use sections::{
    ab_loop_primary_label, build_overflow_nodes, render_eq_section, render_overflow_volume_row,
    wrap_row,
};

pub(super) struct MoreActionRow {
    pub(super) id: SharedString,
    pub(super) icon: Option<Icon>,
    pub(super) hint: Option<SharedString>,
    pub(super) active: bool,
    pub(super) pad_x: f32,
}

pub(super) enum MoreStatic {
    OverflowHeader,
    OverflowDivider,
    ReadOnlyStatus(PluginStatusRow),
    VideoAspectAndDeinterlace,
    Transparency,
    SlideshowHeader,
    SlideshowInterval,
    VideoEq,
    ChaptersHeader,
}

pub(super) enum MoreAction {
    OverflowVolume {
        muted: bool,
        volume: f64,
    },
    Action(MoreActionRow),
    Status(PluginStatusRow),
    Chapter {
        index: usize,
        time: f64,
        active: bool,
    },
}

pub(super) struct MoreLayout {
    pub(super) is_video: bool,
    pub(super) is_photo: bool,
    pub(super) is_visual: bool,
    pub(super) can_jump_time: bool,
    pub(super) can_frame_step: bool,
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
    let can_frame_step = is_video && state.loaded && !state.is_live;
    let vis = m.current_dock_visibility(window);
    let overflow = kind
        .and_then(|k| vis.map(|v| v.overflow_controls(k)))
        .unwrap_or_default();
    let has_stream_variant = active_stream_variant_label(m).is_some();
    let has_plugin_toolbar = !m.visible_toolbar_buttons().is_empty();
    let has_overflow_rows = overflow.iter().any(|ctrl| match ctrl {
        DockOverflowControl::StreamVariant => has_stream_variant,
        DockOverflowControl::PluginToolbar => has_plugin_toolbar,
        DockOverflowControl::PluginStatus => !m.visible_status_badges().is_empty(),
        DockOverflowControl::PhotoFilmstrip => m.photo_filmstrip_available(),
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
        can_frame_step,
        overflow,
        has_overflow_rows,
        show_lower_rot,
        show_lower_hflip,
        show_lower_vflip,
        show_lower_shot,
        show_lower_info,
    }
}

pub(super) fn build_more_model(
    m: &WindowShell,
    window: &Window,
) -> (bool, PopoverModel<MoreStatic, MoreAction>) {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let (hflip, vflip) = session.display_flips();
    let (ab_start, ab_end) = (state.ab_start, state.ab_end);
    let layout = compute_more_layout(m, window);
    let mut nodes: Vec<ScrollNode<MoreStatic, MoreAction>> = Vec::new();

    if layout.has_overflow_rows {
        let ov_nodes = build_overflow_nodes(m, &layout.overflow, window);
        if !ov_nodes.is_empty() {
            nodes.push(ScrollNode::Static(MoreStatic::OverflowHeader));
            nodes.extend(ov_nodes);
            nodes.push(ScrollNode::Static(MoreStatic::OverflowDivider));
        }
    }

    if layout.is_video {
        nodes.push(ScrollNode::Static(MoreStatic::VideoAspectAndDeinterlace));
    } else if layout.is_photo && m.photo_ready() {
        nodes.push(ScrollNode::Static(MoreStatic::Transparency));
    }

    if layout.is_photo && (m.catalog_ui.slideshow.is_active() || m.can_step_photo(1)) {
        let ss_active = m.catalog_ui.slideshow.is_active();
        nodes.push(ScrollNode::Static(MoreStatic::SlideshowHeader));
        nodes.push(ScrollNode::Action {
            label: if ss_active {
                loc.pick("暂停幻灯片", "Pause Slideshow")
            } else {
                loc.pick("开始幻灯片", "Start Slideshow")
            }
            .into(),
            action: PopoverAction::ToggleSlideshow,
            row: MoreAction::Action(MoreActionRow {
                id: "more-slideshow-toggle".into(),
                icon: Some(if ss_active { Icon::Pause } else { Icon::Play }),
                hint: m.key_hint("toggle_slideshow"),
                active: ss_active,
                pad_x: 6.,
            }),
        });
        if m.app.photo_selection_path().is_some() {
            nodes.push(ScrollNode::Action {
                label: loc.pick("随机播放照片", "Shuffle Photos").into(),
                action: PopoverAction::ShuffleSlideshow,
                row: MoreAction::Action(MoreActionRow {
                    id: "more-slideshow-shuffle".into(),
                    icon: Some(Icon::Shuffle),
                    hint: m.key_hint("photo_shuffle"),
                    active: m.catalog_ui.slideshow.shuffled(),
                    pad_x: 6.,
                }),
            });
        }
        nodes.push(ScrollNode::Static(MoreStatic::SlideshowInterval));
    }

    if layout.is_visual {
        nodes.push(ScrollNode::Static(MoreStatic::VideoEq));
    }

    let push_lower = |nodes: &mut Vec<ScrollNode<MoreStatic, MoreAction>>,
                      id: &'static str,
                      label: SharedString,
                      hint: Option<SharedString>,
                      active: bool,
                      action: PopoverAction| {
        nodes.push(ScrollNode::Action {
            label,
            action,
            row: MoreAction::Action(MoreActionRow {
                id: id.into(),
                icon: None,
                hint,
                active,
                pad_x: 4.,
            }),
        });
    };

    if layout.show_lower_rot {
        push_lower(
            &mut nodes,
            "more-rot",
            super::super::strings::actions::action_title(loc, "rotate_cw").into(),
            m.key_hint("rotate_cw"),
            false,
            PopoverAction::RotateCw,
        );
    }
    if layout.show_lower_hflip {
        push_lower(
            &mut nodes,
            "more-hflip",
            super::super::strings::actions::action_title(loc, "toggle_hflip").into(),
            m.key_hint("toggle_hflip"),
            hflip,
            PopoverAction::ToggleHFlip,
        );
    }
    if layout.show_lower_vflip {
        push_lower(
            &mut nodes,
            "more-vflip",
            super::super::strings::actions::action_title(loc, "toggle_vflip").into(),
            m.key_hint("toggle_vflip"),
            vflip,
            PopoverAction::ToggleVFlip,
        );
    }
    if layout.can_jump_time {
        push_lower(
            &mut nodes,
            "more-jump-time",
            super::super::strings::actions::action_title(loc, "jump_to_time").into(),
            m.key_hint("jump_to_time"),
            false,
            PopoverAction::JumpToTime,
        );
        push_lower(
            &mut nodes,
            "more-add-marker",
            super::super::strings::actions::action_title(loc, "add_time_marker").into(),
            m.key_hint("add_time_marker"),
            false,
            PopoverAction::AddTimeMarker,
        );
        let ab_both = ab_start.is_some() && ab_end.is_some();
        let ab_hint = if ab_both {
            m.key_hint("clear_ab_loop")
                .or_else(|| m.key_hint("cycle_ab_loop"))
        } else {
            m.key_hint("cycle_ab_loop")
        };
        push_lower(
            &mut nodes,
            "more-ab-loop",
            ab_loop_primary_label(loc, ab_start, ab_end).into(),
            ab_hint,
            ab_start.is_some(),
            if ab_both {
                PopoverAction::ClearAbLoop
            } else {
                PopoverAction::CycleAbLoop
            },
        );
        if ab_start.is_some() && ab_end.is_none() {
            push_lower(
                &mut nodes,
                "more-ab-clear",
                super::super::strings::actions::action_title(loc, "clear_ab_loop").into(),
                m.key_hint("clear_ab_loop"),
                false,
                PopoverAction::ClearAbLoop,
            );
        }
    }
    if layout.can_frame_step {
        push_lower(
            &mut nodes,
            "more-frame-back",
            super::super::strings::actions::action_title(loc, "frame_back").into(),
            m.key_hint("frame_back"),
            false,
            PopoverAction::FrameBack,
        );
        push_lower(
            &mut nodes,
            "more-frame-forward",
            super::super::strings::actions::action_title(loc, "frame_forward").into(),
            m.key_hint("frame_forward"),
            false,
            PopoverAction::FrameForward,
        );
    }
    if layout.show_lower_shot {
        push_lower(
            &mut nodes,
            "more-shot",
            super::super::strings::actions::action_title(loc, "take_screenshot").into(),
            m.key_hint("take_screenshot"),
            false,
            PopoverAction::TakeScreenshot,
        );
    }
    if layout.show_lower_info {
        push_lower(
            &mut nodes,
            "more-info",
            m.info_label().into(),
            m.key_hint("toggle_info"),
            m.overlays.info_open,
            PopoverAction::ToggleInfo,
        );
    }

    if !state.chapters.is_empty() {
        nodes.push(ScrollNode::Static(MoreStatic::ChaptersHeader));
        for (i, ch) in state.chapters.iter().enumerate() {
            nodes.push(ScrollNode::Action {
                label: super::super::strings::chrome::chapter_title(loc, i, &ch.title).into(),
                action: PopoverAction::SelectChapter(i),
                row: MoreAction::Chapter {
                    index: i,
                    time: ch.time,
                    active: state.current_chapter == i as i64,
                },
            });
        }
    }

    (layout.is_visual, PopoverModel::scroll_only(nodes))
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
        (SlideshowInterval::Sec3.label(loc), SlideshowInterval::Sec3),
        (SlideshowInterval::Sec5.label(loc), SlideshowInterval::Sec5),
        (
            SlideshowInterval::Sec10.label(loc),
            SlideshowInterval::Sec10,
        ),
    ]
}

fn deinterlace_options(loc: UiLocale) -> [(&'static str, DeinterlaceMode); 3] {
    [
        (
            deinterlace_label(loc, DeinterlaceMode::Auto),
            DeinterlaceMode::Auto,
        ),
        (
            deinterlace_label(loc, DeinterlaceMode::Yes),
            DeinterlaceMode::Yes,
        ),
        (
            deinterlace_label(loc, DeinterlaceMode::No),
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
            media_kind: if self.photo_open_failed() {
                Some(Kind::Photo)
            } else {
                self.playback_view().kind()
            },
            zoomed_or_panned: zoomed_or_panned && !self.photo_open_failed(),
            overlay_open: self.has_blocking_overlay() || self.overlays.info_open,
            load_pending: self.media_load_pending() || self.playback_view().photo_decode_pending(),
        }
    }

    pub(in crate::ui) fn toggle_slideshow_shuffle(&mut self, cx: &mut Context<Self>) {
        if self.app.photo_selection_path().is_none() || self.gallery_open() {
            return;
        }
        self.catalog_ui.slideshow.toggle_shuffle();
        let loc = self.ui_locale();
        self.show_toast(
            if self.catalog_ui.slideshow.shuffled() {
                loc.pick("幻灯片 · 随机播放", "Slideshow · Shuffle")
            } else {
                loc.pick("幻灯片 · 顺序播放", "Slideshow · In order")
            },
            cx,
        );
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn stop_slideshow(&mut self) {
        self.catalog_ui.slideshow.stop();
        self.catalog_ui.slideshow_task = None;
    }

    pub(in crate::ui) fn toggle_slideshow(
        &mut self,
        _: &ToggleSlideshow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        if !self.catalog_ui.slideshow.is_active() {
            if !self.photo_open_failed() && self.playback_view().kind() != Some(Kind::Photo) {
                self.show_toast(
                    loc.pick(
                        "请先打开照片再开启幻灯片",
                        "Open a photo before starting a slideshow",
                    ),
                    cx,
                );
                return;
            }
            if !self.can_step_photo(1) {
                self.show_toast(
                    loc.pick("当前列表没有其他照片", "No other photos in this list"),
                    cx,
                );
                return;
            }
        }
        let active = self.catalog_ui.slideshow.toggle();
        if active && self.active().image.zoomed() {
            self.fit_image(&FitImage, window, cx);
        }
        let interval = self.catalog_ui.slideshow.interval().label(loc);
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
                interval.label(loc)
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
        let from_queue = self.app.photo_queue_active();
        let folder = if from_queue || self.catalog().filter() == MediaFilter::FavoritesOnly {
            None
        } else {
            self.app
                .photo_selection_path()
                .and_then(|path| path.parent())
                .map(|p| p.to_owned())
        };
        let interval = self.catalog_ui.slideshow.interval().duration();
        self.catalog_ui.slideshow_task = Some(cx.spawn(async move |this, cx| {
            let mut delay = interval;
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(Some(next)) = this.update(cx, |this, cx| {
                    let ctx = this.slideshow_context();
                    match this
                        .catalog_ui
                        .slideshow
                        .on_tick(generation, ctx, Instant::now())
                    {
                        SlideshowTick::Advance => {
                            // Clearing the queue or opening another folder must not silently
                            // turn the running slideshow into one of the newly visible photos.
                            let in_queue = this.app.photo_queue_active();
                            let same_folder = folder.as_ref().is_none_or(|folder| {
                                this.app.photo_selection_path().and_then(|p| p.parent())
                                    == Some(folder.as_path())
                            });
                            if in_queue == from_queue
                                && same_folder
                                && let Some(target) =
                                    this.app.slideshow_target(&mut this.catalog_ui.slideshow)
                            {
                                this.photos.direction = 1;
                                this.apply_step_action(target, true, cx);
                                Some(interval)
                            } else {
                                this.catalog_ui.slideshow.stop();
                                this.notify_ui(cx);
                                None
                            }
                        }
                        SlideshowTick::Hold(remaining) => Some(remaining),
                        SlideshowTick::StopNonPhoto => {
                            this.notify_ui(cx);
                            None
                        }
                        SlideshowTick::Inactive => None,
                    }
                }) else {
                    break;
                };
                delay = next;
            }
            let _ = this.update(cx, |this, _| {
                if !this.catalog_ui.slideshow.is_active() {
                    this.catalog_ui.slideshow_task = None;
                }
            });
        }));
    }
}

pub(super) fn render_more_popover(
    model: &Entity<WindowShell>,
    is_visual: bool,
    more_model: PopoverModel<MoreStatic, MoreAction>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let aspect = state.aspect;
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
    let focused_ix = m.overlays.popover_index;
    let scroll_handle = m.overlays.menu_scroll.clone();
    let aspect_opts = aspect_options(loc);
    let deinterlace_opts = deinterlace_options(loc);
    let slideshow_opts = slideshow_options(loc);

    let scroll_nodes = more_model.into_render_parts(focused_ix).scroll;

    let scroll_children: Vec<AnyElement> = scroll_nodes
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Static(MoreStatic::OverflowHeader) => div()
                .w_full()
                .px(px(10.))
                .pt(px(6.))
                .pb(px(2.))
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(loc.pick("折叠控制项", "Overflow Controls"))
                .into_any_element(),
            RenderScrollNode::Static(MoreStatic::ReadOnlyStatus(row)) => {
                row.render(model, None, t, cx)
            }
            RenderScrollNode::Static(MoreStatic::OverflowDivider) => div()
                .w_full()
                .h(px(1.))
                .mt(px(4.))
                .bg(t.line)
                .into_any_element(),
            RenderScrollNode::Static(MoreStatic::VideoAspectAndDeinterlace) => vstack(6.)
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    hstack(6.)
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(icon(Icon::Aspect, IconSize::Sm, t.text_faint, t))
                        .child(loc.pick("画面比例", "Aspect Ratio")),
                )
                .child(segmented(
                    "aspect-opt",
                    &aspect_opts,
                    aspect,
                    t,
                    model,
                    |this, mode, _, cx| {
                        let out = this.app.playback_mut().set_aspect(mode);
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
                            ellipsis_text(loc.pick("去隔行", "Deinterlace"))
                                .flex_1()
                                .min_w(px(72.))
                                .text_size(t.text_xs)
                                .text_color(t.text_dim),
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
            RenderScrollNode::Static(MoreStatic::Transparency) => vstack(6.)
                .w_full()
                .flex_none()
                .px(px(10.))
                .py(px(8.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    ellipsis_text(loc.pick("透明区域背景", "Transparency background"))
                        .text_size(t.text_xs)
                        .text_color(t.text_dim),
                )
                .child(segmented(
                    "photo-background",
                    &[
                        (loc.pick("深色", "Dark"), PhotoBackground::Dark),
                        (loc.pick("浅色", "Light"), PhotoBackground::Light),
                        (loc.pick("棋盘格", "Checker"), PhotoBackground::Checker),
                    ],
                    m.playback_view().photo_background(),
                    t,
                    model,
                    |this, mode, _, cx| {
                        this.set_photo_background(mode, cx);
                    },
                ))
                .into_any_element(),
            RenderScrollNode::Static(MoreStatic::SlideshowHeader) => hbetween(6.)
                .w_full()
                .flex_none()
                .px(px(10.))
                .pt(px(8.))
                .pb(px(4.))
                .child(
                    hstack(6.)
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(icon(Icon::Photo, IconSize::Sm, t.text_faint, t))
                        .child(ellipsis_text(loc.pick("照片幻灯片", "Photo Slideshow")).flex_1()),
                )
                .when(ss_active, |d| {
                    d.child(badge_pill(loc.pick("运行中", "Active"), true, t, cx))
                })
                .into_any_element(),
            RenderScrollNode::Static(MoreStatic::SlideshowInterval) => div()
                .w_full()
                .flex_none()
                .px(px(10.))
                .pt(px(4.))
                .pb(px(8.))
                .border_b_1()
                .border_color(t.line)
                .flex()
                .flex_col()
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
            RenderScrollNode::Static(MoreStatic::VideoEq) => {
                render_eq_section(model, eq_rows, eq_dirty, active_eq_profile, loc, t, cx)
            }
            RenderScrollNode::Static(MoreStatic::ChaptersHeader) => div()
                .w_full()
                .flex_none()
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
            RenderScrollNode::Action(item) => {
                let action = item.action;
                match item.row {
                    MoreAction::Status(row) => {
                        row.render(model, Some((action, item.kb_focused)), t, cx)
                    }
                    MoreAction::OverflowVolume { muted, volume } => render_overflow_volume_row(
                        model,
                        muted,
                        volume,
                        item.kb_focused,
                        loc,
                        t,
                        cx,
                    ),
                    MoreAction::Action(row) => {
                        let rendered = with_kb_focus_ring(
                            menu_row(row.id, row.icon, item.label, row.hint, row.active, t, cx),
                            item.kb_focused,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                this.execute_popover_action(action.clone(), w, cx);
                            },
                        ));
                        if (row.pad_x - 4.).abs() < 0.01 {
                            wrap_row(rendered)
                        } else {
                            div()
                                .w_full()
                                .px(px(row.pad_x))
                                .child(rendered)
                                .into_any_element()
                        }
                    }
                    MoreAction::Chapter {
                        index,
                        time,
                        active,
                    } => select_row(
                        ("ch-row", index),
                        item.label,
                        Some(format_time(time).into()),
                        active,
                        item.kb_focused,
                        false,
                        t,
                        cx,
                    )
                    .text_size(t.text_sm)
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.execute_popover_action(action.clone(), w, cx);
                    }))
                    .into_any_element(),
                }
            }
        })
        .collect();

    vstack(0.)
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .child(popover_header(
            if m.playback_view().kind() == Some(Kind::Photo) {
                loc.pick("照片工具", "Photo Tools")
            } else if is_visual {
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
        .child(super::super::kit::list_row::scroll_indicator(
            scroll_handle,
            t,
        ))
}
