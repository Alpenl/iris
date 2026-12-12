//! Typed Video/Audio and Photo transport token builders for the bottom dock.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::player::{TrackKind, format_time};
use iris_core::settings::{DockStyle, Side};

use super::super::super::WindowShell;
use super::super::super::actions::{
    ClearAbLoop, CycleAbLoop, FitImage, FrameBack, FrameForward, RotateCw, ToggleFilmstrip,
    ToggleHFlip, ToggleImageSize, TogglePause, ToggleSlideshow, ZoomIn, ZoomOut,
};
use super::super::super::kit::{
    ghost, hstack, icon_button, icon_button_disabled, icon_on_ghost, text_button, tip,
};
use super::super::super::plugin_ui::render_plugin_status_slot;
use super::super::super::state::PopoverKind;
use super::super::super::views::model_listener;
use super::super::fields::{
    playback_mode_button, render_plugin_toolbar_slot, render_variant_selector, speed_button,
    step_button,
};
use super::super::{anchor_wrap, render_volume};
use super::{
    DockToken, DockVisibility, render_dock_sidebar_button, render_favorite_button,
    render_fullscreen_button, render_info_button, render_more_button, render_time_readout,
};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(super) fn build_av_tokens(
    model: &Entity<WindowShell>,
    kind: Kind,
    style: DockStyle,
    vis: DockVisibility,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Vec<DockToken<AnyElement>> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let dual_video = vis.show_dual_extras;
    let show_dock_sidebar = m.windowed_titlebar_hidden();
    let dir_side = m.settings().directory_side;
    let mut toks: Vec<DockToken<AnyElement>> = Vec::with_capacity(24);

    if show_dock_sidebar && dir_side == Side::Left {
        toks.push(DockToken::Item(render_dock_sidebar_button(model, m, t)));
        toks.push(DockToken::Separator);
    }

    toks.push(DockToken::Item(
        step_button(model, "prev", -1, t, cx).into_any_element(),
    ));
    let (play_glyph, play_lbl) = if state.paused {
        (Icon::Play, loc.pick("播放", "Play"))
    } else {
        (Icon::Pause, loc.pick("暂停", "Pause"))
    };
    toks.push(DockToken::Item(
        ghost(("play", usize::from(state.paused)), false, t)
            .child(icon_on_ghost(play_glyph, t.text, t))
            .tooltip(m.act_tip(play_lbl, "toggle_pause"))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_pause(&TogglePause, w, cx);
            }))
            .into_any_element(),
    ));
    toks.push(DockToken::Item(
        step_button(model, "next", 1, t, cx).into_any_element(),
    ));

    if dual_video && !state.is_live {
        toks.push(DockToken::Item(
            text_button("frame-back", "-1f", t, cx)
                .tooltip(m.act_tip(loc.pick("上一帧", "Previous Frame"), "frame_back"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.frame_back(&FrameBack, w, cx);
                }))
                .into_any_element(),
        ));
        toks.push(DockToken::Item(
            text_button("frame-fwd", "+1f", t, cx)
                .tooltip(m.act_tip(loc.pick("下一帧", "Next Frame"), "frame_forward"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.frame_forward(&FrameForward, w, cx);
                }))
                .into_any_element(),
        ));
    }

    let pres = m.shell_presentation();
    if !super::super::dock_uses_floating_timeline(style, pres.dock_floating) {
        toks.push(DockToken::Item(render_time_readout(
            model,
            m,
            vis.show_time_total,
            vis.compact,
            t,
            cx,
        )));
    }

    if !state.is_live
        && vis.show_loop
        && let Some(ab_start) = state.ab_start
    {
        let a = format_time(ab_start);
        let ab_btn = if let Some(ab_end) = state.ab_end {
            let b = format_time(ab_end);
            let label = if vis.compact {
                "A-B".to_string()
            } else {
                format!("A-B {a}–{b}")
            };
            text_button(("native-ab", 1usize), label, t, cx)
                .text_color(t.accent)
                .tooltip(m.act_tip(
                    format!(
                        "A-B {a}–{b} · {}",
                        loc.pick("点击清除 A-B 循环", "Click to clear A-B loop")
                    ),
                    "clear_ab_loop",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.clear_ab_loop(&ClearAbLoop, w, cx);
                }))
        } else {
            let label = if vis.compact {
                "A".to_string()
            } else {
                format!("A {a}")
            };
            text_button(("native-ab", 0usize), label, t, cx)
                .text_color(t.accent)
                .tooltip(m.act_tip(
                    format!(
                        "A {a} · {}",
                        loc.pick("点击设置 B 点", "Click to set B point")
                    ),
                    "cycle_ab_loop",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.cycle_ab_loop(&CycleAbLoop, w, cx);
                }))
        };
        toks.push(DockToken::Item(ab_btn.into_any_element()));
    } else if !state.is_live && state.ab_start.is_none() && dual_video {
        toks.push(DockToken::Item(
            text_button("native-ab-set", "A-B", t, cx)
                .text_color(t.text_dim)
                .tooltip(m.act_tip(
                    loc.pick("设置 A / B 点循环", "Set A-B Loop Points"),
                    "cycle_ab_loop",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.cycle_ab_loop(&CycleAbLoop, w, cx);
                }))
                .into_any_element(),
        ));
    }

    if vis.show_loop {
        toks.push(DockToken::Separator);
        toks.push(DockToken::Item(
            playback_mode_button(model, m.app.effective_playback_mode(), state.is_live, t, cx)
                .into_any_element(),
        ));
    }

    toks.push(DockToken::Spacer);

    if vis.show_plugin_status
        && let Some(status_el) = render_plugin_status_slot(model, vis.compact, window, cx)
    {
        toks.push(DockToken::Item(status_el.into_any_element()));
        toks.push(DockToken::Separator);
    }

    if vis.show_stream_variant
        && let Some(var_el) = render_variant_selector(model, t, cx)
    {
        toks.push(DockToken::Item(var_el.into_any_element()));
    }

    if vis.show_subtitles && kind == Kind::Video {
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
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::Subtitles, w, cx);
        }));
        toks.push(DockToken::Item(
            anchor_wrap(slot, sub_btn).into_any_element(),
        ));
    }

    if vis.show_audio_track {
        let audio_pop = m.overlays.popover == Some(PopoverKind::Audio);
        let slot = m.chrome.probes.anchor_audio.clone();
        let audio_col = if audio_pop { t.text } else { t.text_dim };
        // A bare track number ("1") says nothing; label the button only with a language.
        let audio_lang = vis
            .show_audio_lang
            .then(|| session.selected_track(TrackKind::Audio))
            .flatten()
            .filter(|tr| !tr.lang.is_empty())
            .map(|tr| tr.lang.to_ascii_uppercase());
        let audio_btn = if let Some(audio) = audio_lang {
            ghost(("audio", usize::from(audio_pop)), audio_pop, t)
                .px(px(6.))
                .gap(px(5.))
                .child(icon_on_ghost(Icon::Audio, audio_col, t))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .font_family(ThemeFonts::of(cx).mono)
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
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_popover(PopoverKind::Audio, w, cx);
                }))
        } else {
            icon_button(("audio", usize::from(audio_pop)), Icon::Audio, audio_pop, t)
                .tooltip(m.act_tip(
                    loc.pick("音轨与输出设备", "Audio Tracks & Output"),
                    "cycle_audio",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_popover(PopoverKind::Audio, w, cx);
                }))
        };
        toks.push(DockToken::Item(
            anchor_wrap(slot, audio_btn).into_any_element(),
        ));
    }

    if vis.show_speed {
        toks.push(DockToken::Item(
            speed_button(model, state.speed, t, cx).into_any_element(),
        ));
    }

    toks.push(DockToken::Separator);
    toks.push(DockToken::Item(
        render_volume(model, !vis.show_volume_bars, vis.compact, t, cx).into_any_element(),
    ));

    if vis.show_favorite
        && let Some(fav) = render_favorite_button(model, m, t)
    {
        toks.push(DockToken::Item(fav));
    }
    if vis.show_info {
        toks.push(DockToken::Item(render_info_button(model, m, t)));
    }

    if vis.show_plugin_toolbar
        && let Some(tb) = render_plugin_toolbar_slot(model, vis.compact, t, window, cx)
    {
        toks.push(DockToken::Separator);
        toks.push(DockToken::Item(tb.into_any_element()));
    }

    toks.push(DockToken::Separator);
    toks.push(DockToken::Item(render_more_button(model, m, kind, t)));
    if show_dock_sidebar && dir_side == Side::Right {
        toks.push(DockToken::Item(render_dock_sidebar_button(model, m, t)));
    }
    toks.push(DockToken::Item(render_fullscreen_button(model, m, t)));
    toks
}

pub(super) fn build_photo_tokens(
    model: &Entity<WindowShell>,
    vis: DockVisibility,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Vec<DockToken<AnyElement>> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let cur_uri = session.current_media_uri();
    let show_dock_sidebar = m.windowed_titlebar_hidden();
    let dir_side = m.settings().directory_side;
    let mut toks: Vec<DockToken<AnyElement>> = Vec::with_capacity(20);

    if show_dock_sidebar && dir_side == Side::Left {
        toks.push(DockToken::Item(render_dock_sidebar_button(model, m, t)));
        toks.push(DockToken::Separator);
    }

    toks.push(DockToken::Item(
        step_button(model, "prev", -1, t, cx).into_any_element(),
    ));
    let (pos_str, total_str, counter_tip) = if let Some(index) = m.app.selected_photo_index() {
        let photo_total = m.catalog().photo_paths().len();
        let photo_pos = index + 1;
        let playable_total = m.catalog().playable_count();
        let tip_text = (playable_total > photo_total).then(|| match loc {
            iris_core::locale::UiLocale::ZhHans => {
                format!("照片 {photo_pos} / {photo_total}（当前目录共 {playable_total} 项媒体）")
            }
            iris_core::locale::UiLocale::En => {
                format!(
                    "Photo {photo_pos} / {photo_total} ({playable_total} total items in folder)"
                )
            }
        });
        (photo_pos.to_string(), photo_total.to_string(), tip_text)
    } else {
        let (p, tot) = m.catalog().photo_counter_strings(
            cur_uri.as_ref(),
            session.current().is_some(),
            session.current_uri().is_some(),
        );
        let tip = m
            .catalog()
            .is_queue_active(cur_uri.as_ref())
            .then(|| match loc {
                iris_core::locale::UiLocale::ZhHans => {
                    format!("队列位置 {p} / {tot} · 切图时跳过其他媒体")
                }
                iris_core::locale::UiLocale::En => {
                    format!("Queue position {p} / {tot} · Photo navigation skips other media")
                }
            });
        (p, tot, tip)
    };
    let filtering = m.catalog().photo_filter().active();
    let counter_tip = if filtering {
        Some(
            loc.pick(
                "正在筛选照片，点击清除筛选",
                "Photo filters active. Click to clear",
            )
            .to_owned(),
        )
    } else {
        counter_tip
    };
    toks.push(DockToken::Item(
        hstack(if vis.compact { 4. } else { 6. })
            .id("photo-counter")
            .when(filtering, |d| {
                d.bg(t.selected)
                    .rounded(t.radius_sm)
                    .cursor_pointer()
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.change_photo_filter(Default::default(), cx);
                    }))
            })
            .flex_none()
            .whitespace_nowrap()
            .px(px(if vis.compact { 4. } else { 6. }))
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .when_some(counter_tip, |d, text| d.tooltip(tip(text, None)))
            .child(div().text_color(t.text).child(pos_str))
            .child(div().text_color(t.text_faint).child("/"))
            .child(div().text_color(t.text_dim).child(total_str))
            .into_any_element(),
    ));
    toks.push(DockToken::Item(
        step_button(model, "next", 1, t, cx).into_any_element(),
    ));

    let playing = m.catalog_ui.slideshow.is_active();
    if m.photo_animated() {
        let paused = m.photo_animation_paused();
        let (icon, label) = if paused {
            (Icon::Play, loc.pick("播放动图", "Play Animation"))
        } else {
            (Icon::Pause, loc.pick("暂停动图", "Pause Animation"))
        };
        toks.push(DockToken::Item(
            icon_button(("photo-animation", usize::from(paused)), icon, !paused, t)
                .tooltip(m.act_tip(label, "toggle_pause"))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.toggle_photo_animation(cx);
                }))
                .into_any_element(),
        ));
    } else if vis.show_photo_slideshow && (playing || m.can_step_photo(1)) {
        let (glyph, label) = if playing {
            (Icon::Pause, loc.pick("暂停幻灯片", "Pause Slideshow"))
        } else {
            (Icon::Play, loc.pick("播放幻灯片", "Start Slideshow"))
        };
        let interval = m.catalog_ui.slideshow.interval().label_for(loc);
        toks.push(DockToken::Item(
            icon_button(("photo-slideshow", usize::from(playing)), glyph, playing, t)
                .tooltip(tip(
                    format!("{label} · {interval}"),
                    m.key_hint("toggle_slideshow"),
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_slideshow(&ToggleSlideshow, w, cx);
                }))
                .into_any_element(),
        ));
    }

    toks.push(DockToken::Spacer);

    if vis.show_plugin_status
        && let Some(status_el) = render_plugin_status_slot(model, vis.compact, window, cx)
    {
        toks.push(DockToken::Item(status_el.into_any_element()));
        toks.push(DockToken::Separator);
    }

    let scale_factor = f64::from(window.scale_factor());
    let (at_min_zoom, at_max_zoom) = m.photo_zoom_edges(scale_factor);
    let pct_str = m.photo_zoom_label(scale_factor);
    let is_actual = m.photo_at_actual_size(scale_factor);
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
    let zoom_pct_min_w = (f32::from(t.text_sm) * 3.8 + 4.).ceil().max(44.);
    toks.push(DockToken::Item(
        hstack(if vis.compact { 1. } else { 2. })
            .flex_none()
            .child(zoom_out_btn)
            .when(vis.show_photo_zoom_pct, |d| {
                let open = m.overlays.popover == Some(PopoverKind::PhotoZoom);
                let button = text_button(("photo-zoom", usize::from(open)), pct_str, t, cx)
                    .min_w(px(zoom_pct_min_w))
                    .px(px(2.))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .whitespace_nowrap()
                    .when(open, |d| d.bg(t.selected).text_color(t.text))
                    .tooltip(tip(
                        loc.pick(
                            "选择缩放比例 · 右键适应窗口",
                            "Choose zoom · Right-click to fit",
                        ),
                        m.paired_key_hint("zoom_out", "zoom_in"),
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_popover(PopoverKind::PhotoZoom, w, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        model_listener(model, |this, _, w, cx| {
                            this.dismiss_popover(cx);
                            this.fit_image(&FitImage, w, cx);
                            this.notify_ui(cx);
                            cx.stop_propagation();
                        }),
                    );
                d.child(anchor_wrap(
                    m.chrome.probes.anchor_photo_zoom.clone(),
                    button,
                ))
            })
            .child(zoom_in_btn)
            .into_any_element(),
    ));

    if vis.show_photo_fit {
        let fit_on = m.photo_fits_window();
        let fit_el = if fit_on {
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
        };
        toks.push(DockToken::Item(fit_el));
    }

    if vis.show_photo_actual {
        toks.push(DockToken::Item(
            text_button(("actual", usize::from(is_actual)), "1:1", t, cx)
                .when(is_actual, |d| d.bg(t.selected).text_color(t.accent))
                .tooltip(m.act_tip(
                    if is_actual {
                        loc.pick("适应窗口 (当前 1:1)", "Fit to Window (at 1:1)")
                    } else {
                        loc.pick("原始大小 (1:1)", "Actual Size (1:1)")
                    },
                    "toggle_image_size",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_image_size(&ToggleImageSize, w, cx);
                }))
                .into_any_element(),
        ));
    }

    if vis.show_photo_rotate {
        toks.push(DockToken::Item(
            icon_button("rotate", Icon::Rotate, false, t)
                .tooltip(m.act_tip(loc.pick("顺时针旋转 90°", "Rotate 90° CW"), "rotate_cw"))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.rotate_cw(&RotateCw, w, cx);
                }))
                .into_any_element(),
        ));
    }

    if vis.show_photo_flip_h {
        let (hflip, _) = session.display_flips();
        toks.push(DockToken::Item(
            icon_button(("hflip", usize::from(hflip)), Icon::FlipH, hflip, t)
                .tooltip(m.act_tip(
                    loc.pick("水平镜像翻转", "Flip Horizontally"),
                    "toggle_hflip",
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_hflip(&ToggleHFlip, w, cx);
                }))
                .into_any_element(),
        ));
    }

    if vis.show_photo_filmstrip && m.photo_filmstrip_available() {
        let strip_on = m.settings().photo_filmstrip;
        toks.push(DockToken::Item(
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
            .into_any_element(),
        ));
    }

    if vis.show_favorite
        && let Some(fav) = render_favorite_button(model, m, t)
    {
        toks.push(DockToken::Item(fav));
    }
    if vis.show_info {
        toks.push(DockToken::Item(render_info_button(model, m, t)));
    }

    if vis.show_plugin_toolbar
        && let Some(tb) = render_plugin_toolbar_slot(model, vis.compact, t, window, cx)
    {
        toks.push(DockToken::Separator);
        toks.push(DockToken::Item(tb.into_any_element()));
    }

    toks.push(DockToken::Separator);
    toks.push(DockToken::Item(render_more_button(
        model,
        m,
        Kind::Photo,
        t,
    )));
    if show_dock_sidebar && dir_side == Side::Right {
        toks.push(DockToken::Item(render_dock_sidebar_button(model, m, t)));
    }
    toks.push(DockToken::Item(render_fullscreen_button(model, m, t)));
    toks
}
