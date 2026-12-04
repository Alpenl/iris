//! Video, audio, and photo dock [`HostControlId`] renderers plus the interactive time readout.

use gpui::{
    AnyElement, App, Entity, IntoElement, ParentElement, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{ControlDisplayStyle, HostControlId, TimelineStyle};
use iris_core::library::Kind;
use iris_core::player::{AspectMode, TrackKind, format_time};

use super::super::super::WindowShell;
use super::super::super::actions::{
    ClearAbLoop, CycleAspect, FitImage, FrameBack, FrameForward, RotateCw, SeekBackwardExact,
    SeekForwardExact, TakeScreenshot, ToggleFavorite, ToggleFilmstrip, ToggleHFlip,
    ToggleImageSize, ToggleInfo, ToggleMute, TogglePause, ZoomIn, ZoomOut,
};
use super::super::super::kit::{
    ghost, hstack, icon, icon_button, icon_button_disabled, icon_on_ghost, text_button, tip,
};
use super::super::super::state::PopoverKind;
use super::super::super::views::model_listener;
use super::super::fields::{loop_button, render_variant_selector, speed_button, step_button};
use super::super::timeline::render_timeline_inline;
use super::super::{anchor_wrap, render_volume};
use super::{BarRenderCtx, render_time_readout};
use crate::assets::Icon;
use crate::theme::{FONT_MONO, ThemeTokens};

#[allow(clippy::too_many_arguments)]
pub(super) fn render_media_control(
    model: &Entity<WindowShell>,
    id: HostControlId,
    style: ControlDisplayStyle,
    bar_ctx: BarRenderCtx,
    key: &str,
    t: ThemeTokens,
    window: Option<&Window>,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let kind = session.kind();
    let compact = bar_ctx.compact || style == ControlDisplayStyle::Compact;
    let narrow = bar_ctx.narrow();
    let tiny = bar_ctx.tiny();
    let cur_uri = session.current_media_uri();
    let has_media = cur_uri.is_some();

    let el: AnyElement = match id {
        HostControlId::PrevMedia => {
            if !has_media {
                return None;
            }
            step_button(model, "prev", -1, t, cx).into_any_element()
        }
        HostControlId::NextMedia => {
            if !has_media {
                return None;
            }
            step_button(model, "next", 1, t, cx).into_any_element()
        }
        HostControlId::PlayPause => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let (glyph, lbl) = if state.paused {
                (Icon::Play, loc.pick("播放", "Play"))
            } else {
                (Icon::Pause, loc.pick("暂停", "Pause"))
            };
            ghost(("play", usize::from(state.paused)), false, t)
                .child(icon_on_ghost(glyph, t.text, t))
                .tooltip(m.act_tip(lbl, "toggle_pause"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_pause(&TogglePause, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::SeekBack => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let lbl = format!("-{:.0}s", m.settings().seek_step);
            text_button(SharedString::from(format!("seek-b:{key}")), lbl, t)
                .tooltip(m.act_tip(loc.pick("快退", "Seek Backward"), "seek_back"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.seek_back(&SeekBackwardExact, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::SeekForward => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let lbl = format!("+{:.0}s", m.settings().seek_step);
            text_button(SharedString::from(format!("seek-f:{key}")), lbl, t)
                .tooltip(m.act_tip(loc.pick("快进", "Seek Forward"), "seek_forward"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.seek_forward(&SeekForwardExact, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::FrameBack => {
            if kind != Some(Kind::Video) {
                return None;
            }
            text_button(SharedString::from(format!("frm-b:{key}")), "◀|", t)
                .tooltip(m.act_tip(loc.pick("上一帧", "Previous Frame"), "frame_back"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.frame_back(&FrameBack, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::FrameForward => {
            if kind != Some(Kind::Video) {
                return None;
            }
            text_button(SharedString::from(format!("frm-f:{key}")), "|▶", t)
                .tooltip(m.act_tip(loc.pick("下一帧", "Next Frame"), "frame_forward"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.frame_forward(&FrameForward, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::Timeline => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            render_timeline_inline(model, bar_ctx.timeline_style == TimelineStyle::Pill, t, cx)
        }
        HostControlId::TimeReadout => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let show_total = style == ControlDisplayStyle::Label || !tiny;
            render_time_readout(model, m, show_total, compact, t)
        }
        HostControlId::AbLoop => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) || state.ab_start.is_none() {
                return None;
            }
            let a = format_time(state.ab_start.unwrap_or(0.));
            let label = state.ab_end.map_or_else(
                || format!("A {a}"),
                |b| format!("A-B {a}–{}", format_time(b)),
            );
            text_button("native-ab", label, t)
                .text_color(t.accent)
                .tooltip(tip(
                    loc.pick("点击清除 A-B 循环", "Click to clear A-B loop"),
                    None,
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.clear_ab_loop(&ClearAbLoop, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::StreamVariant => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            render_variant_selector(model, t, cx)?.into_any_element()
        }
        HostControlId::Screenshot => {
            if kind != Some(Kind::Video) {
                return None;
            }
            icon_button("screenshot", Icon::Camera, false, t)
                .tooltip(m.act_tip(
                    loc.pick("保存当前帧截图", "Save Screenshot"),
                    "take_screenshot",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.take_screenshot(&TakeScreenshot, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::LoopToggle => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            loop_button(model, state.loop_file, t, cx).into_any_element()
        }
        HostControlId::AspectCycle => {
            if kind != Some(Kind::Video) {
                return None;
            }
            let aspect_on = state.aspect != AspectMode::Original;
            let aspect_prefix = loc.pick("画面比例", "Aspect Ratio");
            let aspect_tip = format!(
                "{aspect_prefix} · {}",
                super::super::super::strings::chrome::aspect_label(loc, state.aspect)
            );
            icon_button(
                ("aspect", usize::from(aspect_on)),
                Icon::Aspect,
                aspect_on,
                t,
            )
            .tooltip(m.act_tip(aspect_tip, "cycle_aspect"))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.cycle_aspect(&CycleAspect, w, cx);
            }))
            .into_any_element()
        }
        HostControlId::Subtitles => {
            if kind != Some(Kind::Video) {
                return None;
            }
            let subs = state.subs_visible;
            let sub_pop = m.overlays.popover == Some(PopoverKind::Subtitles);
            let slot = m.chrome.probes.anchor_sub.clone();
            let sub_btn = icon_button(
                ("subs", usize::from(subs) * 2 + usize::from(sub_pop)),
                Icon::Subtitles,
                subs || sub_pop,
                t,
            )
            .tooltip(m.act_tip(
                loc.pick("字幕 · 点击选轨与偏移", "Subtitles · Tracks & delay"),
                "cycle_sub",
            ))
            .on_click(model_listener(model, |this, _, _, cx| {
                this.toggle_popover(PopoverKind::Subtitles, cx);
            }));
            anchor_wrap(slot, sub_btn).into_any_element()
        }
        HostControlId::AudioTrack => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let audio_pop = m.overlays.popover == Some(PopoverKind::Audio);
            let slot = m.chrome.probes.anchor_audio.clone();
            let show_lang = style == ControlDisplayStyle::Label
                || (kind == Some(Kind::Video)
                    && !narrow
                    && !compact
                    && style != ControlDisplayStyle::IconOnly);
            let audio_col = if audio_pop { t.text } else { t.text_dim };
            let audio_btn = if show_lang {
                let audio = session.selected_track(TrackKind::Audio).map_or_else(
                    || match state.audio.as_str() {
                        "" | "no" => "—".to_string(),
                        track => track.to_string(),
                    },
                    |tr| {
                        if tr.lang.is_empty() {
                            tr.id.to_string()
                        } else {
                            tr.lang.to_ascii_uppercase()
                        }
                    },
                );
                ghost(("audio", usize::from(audio_pop)), audio_pop, t)
                    .px(px(6.))
                    .gap(px(5.))
                    .child(icon_on_ghost(Icon::Audio, audio_col, t))
                    .child(
                        div()
                            .font_family(FONT_MONO)
                            .text_size(t.text_sm)
                            .child(audio),
                    )
                    .tooltip(m.act_tip(
                        loc.pick(
                            "音轨与输出设备 · 点击选择",
                            "Audio Tracks & Output · Click to choose",
                        ),
                        "cycle_audio",
                    ))
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.toggle_popover(PopoverKind::Audio, cx);
                    }))
            } else {
                icon_button(("audio", usize::from(audio_pop)), Icon::Audio, audio_pop, t)
                    .tooltip(m.act_tip(
                        loc.pick("音轨与输出设备", "Audio Tracks & Output"),
                        "cycle_audio",
                    ))
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.toggle_popover(PopoverKind::Audio, cx);
                    }))
            };
            anchor_wrap(slot, audio_btn).into_any_element()
        }
        HostControlId::Speed => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            speed_button(model, state.speed, kind == Some(Kind::Video), t, cx).into_any_element()
        }
        HostControlId::MoreMenu => {
            if !has_media {
                return None;
            }
            let more_pop = m.overlays.popover == Some(PopoverKind::More);
            let slot = m.chrome.probes.anchor_more.clone();
            let more_tip = if kind == Some(Kind::Photo) {
                loc.pick("画面均衡器 / 镜像 / 详情", "Video EQ / Flip / Info")
            } else {
                loc.pick(
                    "画面比例 / 均衡器 / 旋转 / 截图 / 章节",
                    "Aspect / EQ / Rotate / Screenshot / Chapters",
                )
            };
            let btn = icon_button(("more", usize::from(more_pop)), Icon::More, more_pop, t)
                .tooltip(tip(more_tip, None))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.toggle_popover(PopoverKind::More, cx);
                }));
            anchor_wrap(slot, btn).into_any_element()
        }
        HostControlId::Volume => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let hide_bars = (narrow && style != ControlDisplayStyle::Label)
                || style == ControlDisplayStyle::IconOnly;
            render_volume(model, hide_bars, compact, t, cx).into_any_element()
        }
        HostControlId::MuteOnly => {
            if !matches!(kind, Some(Kind::Video | Kind::Audio)) {
                return None;
            }
            let muted = state.muted;
            let volume = state.volume;
            icon_button(
                ("mute-only", usize::from(muted)),
                if muted || volume <= 0.5 {
                    Icon::VolumeMute
                } else {
                    Icon::Volume
                },
                muted,
                t,
            )
            .tooltip(tip(
                if muted {
                    loc.pick("取消静音", "Unmute")
                } else {
                    loc.pick("静音", "Mute")
                },
                m.key_hint("toggle_mute"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_mute(&ToggleMute, w, cx);
            }))
            .into_any_element()
        }
        HostControlId::MediaInfo => {
            if !has_media {
                return None;
            }
            let open = m.overlays.info_open;
            icon_button(("info", usize::from(open)), Icon::Info, open, t)
                .tooltip(tip(
                    super::super::super::strings::chrome::media_info_label(loc),
                    m.key_hint("toggle_info"),
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_info(&ToggleInfo, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::Favorite => {
            let uri = cur_uri?;
            let favorite = m.catalog().store().is_favorite(&uri);
            ghost(("favorite", usize::from(favorite)), false, t)
                .child(if favorite {
                    icon(Icon::StarFill, 16., t.accent)
                } else {
                    icon_on_ghost(Icon::Star, t.text_dim, t)
                })
                .tooltip(tip(
                    if favorite {
                        loc.pick("取消收藏", "Remove Favorite")
                    } else {
                        loc.pick("收藏", "Favorite")
                    },
                    m.key_hint("toggle_favorite"),
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_favorite(&ToggleFavorite, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::PhotoCounter => {
            if kind != Some(Kind::Photo) {
                return None;
            }
            let (pos_str, total_str) = m.catalog().photo_counter_strings(
                cur_uri.as_ref(),
                session.current().is_some(),
                session.current_uri().is_some(),
            );
            hstack(if compact { 4. } else { 6. })
                .pl(px(if compact { 6. } else { 10. }))
                .font_family(FONT_MONO)
                .text_size(t.text_md)
                .child(div().text_color(t.text).child(pos_str))
                .child(div().text_color(t.text_faint).child("/"))
                .child(div().text_color(t.text_dim).child(total_str))
                .into_any_element()
        }
        HostControlId::PhotoFilmstrip => {
            if kind != Some(Kind::Photo) {
                return None;
            }
            let strip_on = m.settings().photo_filmstrip;
            icon_button(
                ("filmstrip", usize::from(strip_on)),
                Icon::Filmstrip,
                strip_on,
                t,
            )
            .tooltip(m.act_tip(
                if strip_on {
                    loc.pick("隐藏缩略图条", "Hide Filmstrip")
                } else {
                    loc.pick("显示缩略图条", "Show Filmstrip")
                },
                "toggle_filmstrip",
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_filmstrip(&ToggleFilmstrip, w, cx);
            }))
            .into_any_element()
        }
        HostControlId::PhotoFlipH => {
            if !matches!(kind, Some(Kind::Photo | Kind::Video)) {
                return None;
            }
            let (hflip, _) = session.display_flips();
            icon_button(("hflip", usize::from(hflip)), Icon::FlipH, hflip, t)
                .tooltip(m.act_tip(
                    loc.pick("水平镜像翻转", "Flip Horizontally"),
                    "toggle_hflip",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_hflip(&ToggleHFlip, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::PhotoRotateCw => {
            if !matches!(kind, Some(Kind::Photo | Kind::Video)) {
                return None;
            }
            icon_button("rotate", Icon::Rotate, false, t)
                .tooltip(m.act_tip(loc.pick("顺时针旋转 90°", "Rotate 90° CW"), "rotate_cw"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.rotate_cw(&RotateCw, w, cx);
                }))
                .into_any_element()
        }
        HostControlId::PhotoZoomControls => {
            if kind != Some(Kind::Photo) {
                return None;
            }
            let view = &m.active().image;
            let at_min_zoom = view.zoom <= -3.99;
            let at_max_zoom = view.zoom >= 5.99;
            let scale_factor = window.map_or(1.0, |w| w.scale_factor() as f64);
            let (viewport, media) = m.image_geometry();
            let pct_str = (viewport[0] > 0. && state.video_size.0 > 0)
                .then(|| view.pixel_scale(viewport, media, scale_factor) * 100.)
                .map_or_else(|| "—".to_string(), |p| format!("{p:.0}%"));
            let show_pct = style == ControlDisplayStyle::Label
                || (!compact && style != ControlDisplayStyle::IconOnly);
            let zoom_out_btn = if at_min_zoom {
                icon_button_disabled("zoom-out", Icon::Minus, false, t).tooltip(tip(
                    loc.pick("已达最小缩放比例", "Minimum zoom reached"),
                    None,
                ))
            } else {
                icon_button("zoom-out", Icon::Minus, false, t)
                    .tooltip(m.act_tip(loc.pick("缩小", "Zoom Out"), "zoom_out"))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.zoom_out(&ZoomOut, w, cx);
                    }))
            };
            let zoom_in_btn = if at_max_zoom {
                icon_button_disabled("zoom-in", Icon::Plus, false, t).tooltip(tip(
                    loc.pick("已达最大缩放比例", "Maximum zoom reached"),
                    None,
                ))
            } else {
                icon_button("zoom-in", Icon::Plus, false, t)
                    .tooltip(m.act_tip(loc.pick("放大", "Zoom In"), "zoom_in"))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.zoom_in(&ZoomIn, w, cx);
                    }))
            };
            hstack(if compact { 1. } else { 2. })
                .child(zoom_out_btn)
                .when(show_pct, |d| {
                    d.child(
                        div()
                            .w(px(48.))
                            .flex()
                            .justify_center()
                            .font_family(FONT_MONO)
                            .text_size(t.text_md)
                            .text_color(t.text_dim)
                            .child(pct_str),
                    )
                })
                .child(zoom_in_btn)
                .into_any_element()
        }
        HostControlId::PhotoFit => {
            if kind != Some(Kind::Photo) {
                return None;
            }
            let fit_on = !m.active().image.zoomed();
            if fit_on {
                icon_button_disabled(("fit", 1usize), Icon::Fit, true, t)
                    .tooltip(tip(
                        loc.pick("当前已适应窗口", "Already fit to window"),
                        None,
                    ))
                    .into_any_element()
            } else {
                icon_button(("fit", 0usize), Icon::Fit, false, t)
                    .tooltip(m.act_tip(loc.pick("适应窗口", "Fit to Window"), "fit_image"))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.fit_image(&FitImage, w, cx);
                    }))
                    .into_any_element()
            }
        }
        HostControlId::PhotoActualSize => {
            if kind != Some(Kind::Photo) {
                return None;
            }
            text_button("actual", "1:1", t)
                .tooltip(m.act_tip(loc.pick("原始大小", "Actual Size"), "toggle_image_size"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_image_size(&ToggleImageSize, w, cx);
                }))
                .into_any_element()
        }
        _ => return None,
    };
    Some(el)
}
