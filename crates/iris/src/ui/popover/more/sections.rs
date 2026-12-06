//! Dynamic narrow-window overflow controls and 4-channel video EQ sections for the
//! "More" popover.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_app::playback::video_eq_profile_label_for;
use iris_app::{EqChannel, UiLocale};
use iris_core::settings::VideoEqProfile;

use crate::assets::Icon;
use crate::theme::ThemeTokens;
use crate::ui::WindowShell;
use crate::ui::actions::{
    FitImage, RotateCw, ToggleFavorite, ToggleFilmstrip, ToggleHFlip, ToggleImageSize, ToggleInfo,
    ToggleLoop, ToggleMute,
};
use crate::ui::controls::DockOverflowControl;
use crate::ui::kit::form::{chip_button, stepper_for};
use crate::ui::kit::list_row::with_kb_focus_ring;
use crate::ui::kit::modal::menu_row;
use crate::ui::kit::{hbetween, hstack, icon, vstack};
use crate::ui::state::PopoverKind;
use crate::ui::views::model_listener;

fn take_kb_focus(focused_ix: Option<usize>, entry_ix: &mut usize) -> bool {
    let cur = *entry_ix;
    *entry_ix += 1;
    focused_ix == Some(cur)
}

fn wrap_row(row: impl IntoElement) -> AnyElement {
    div()
        .w_full()
        .px(px(4.))
        .py(px(1.))
        .child(row)
        .into_any_element()
}

pub(in super::super) fn ab_loop_primary_label(
    loc: UiLocale,
    ab_start: Option<f64>,
    ab_end: Option<f64>,
) -> String {
    match (ab_start, ab_end) {
        (Some(a), Some(b)) => format!(
            "{} · {}–{}",
            loc.pick("清除 A-B 循环", "Clear A-B Loop"),
            iris_core::player::format_time(a),
            iris_core::player::format_time(b),
        ),
        (Some(a), None) => format!(
            "{} · A {}",
            loc.pick("设置 A-B 终点 (B)", "Set A-B Point B"),
            iris_core::player::format_time(a),
        ),
        _ => loc.pick("设置 A-B 起点 (A)", "Set A-B Point A").to_string(),
    }
}

pub(super) fn render_overflow_rows(
    model: &Entity<WindowShell>,
    overflow: &[DockOverflowControl],
    focused_ix: Option<usize>,
    entry_ix: &mut usize,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    if overflow.is_empty() {
        return Vec::new();
    }
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let (hflip, _) = session.display_flips();
    let is_fav = session
        .current_media_uri()
        .is_some_and(|u| m.catalog().store().is_favorite(&u));
    let mut rows: Vec<AnyElement> = Vec::with_capacity(overflow.len());

    for &ctrl in overflow {
        match ctrl {
            DockOverflowControl::Subtitles => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-subs",
                            Some(Icon::Subtitles),
                            loc.pick("字幕与时间偏移…", "Subtitles & Delay…"),
                            m.key_hint("cycle_sub"),
                            state.subs_visible,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.popover = Some(PopoverKind::Subtitles);
                        this.overlays.popover_index = None;
                        this.overlays.reset_menu_scroll();
                        this.notify_ui(cx);
                    })),
                ));
            }
            DockOverflowControl::AudioTrack => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-audio",
                            Some(Icon::Audio),
                            loc.pick("音轨与输出设备…", "Audio Tracks & Output…"),
                            m.key_hint("cycle_audio"),
                            false,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.popover = Some(PopoverKind::Audio);
                        this.overlays.popover_index = None;
                        this.overlays.reset_menu_scroll();
                        this.notify_ui(cx);
                    })),
                ));
            }
            DockOverflowControl::Speed => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                let lbl = format!(
                    "{} ({:.2}×)…",
                    loc.pick("播放速度", "Playback Speed"),
                    state.speed
                );
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-speed",
                            Some(Icon::Sliders),
                            lbl,
                            m.paired_key_hint("speed_down", "speed_up"),
                            (state.speed - 1.0).abs() > 0.001,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.popover = Some(PopoverKind::Speed);
                        this.overlays.popover_index = None;
                        this.overlays.reset_menu_scroll();
                        this.notify_ui(cx);
                    })),
                ));
            }
            DockOverflowControl::StreamVariant => {
                if let Some(var_label) = super::active_stream_variant_label(m) {
                    let kb = take_kb_focus(focused_ix, entry_ix);
                    let lbl = format!("{} ({var_label})…", loc.pick("清晰度", "Quality"));
                    rows.push(wrap_row(
                        with_kb_focus_ring(
                            menu_row("ov-variants", Some(Icon::Layers), lbl, None, false, t, cx),
                            kb,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                this.overlays.popover = Some(PopoverKind::Variants);
                                this.overlays.popover_index = None;
                                this.overlays.reset_menu_scroll();
                                this.notify_ui(cx);
                            },
                        )),
                    ));
                }
            }
            DockOverflowControl::Volume => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                let muted = state.muted;
                let silent = muted || state.volume <= 0.5;
                let disp = if muted {
                    loc.pick("静音", "Muted").to_string()
                } else {
                    format!("{:.0}%", state.volume)
                };
                rows.push(wrap_row(with_kb_focus_ring(
                    hbetween(8.)
                        .id("ov-vol-row")
                        .w_full()
                        .flex_wrap()
                        .rounded(t.radius_sm)
                        .px(px(6.))
                        .py(px(3.))
                        .child(
                            hstack(6.)
                                .flex_1()
                                .min_w(px(64.))
                                .text_size(t.text_sm)
                                .text_color(t.text_muted)
                                .child(icon(
                                    if silent {
                                        Icon::VolumeMute
                                    } else {
                                        Icon::Volume
                                    },
                                    13.,
                                    if silent { t.accent } else { t.text_dim },
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .line_clamp(1)
                                        .text_ellipsis()
                                        .child(loc.pick("音量", "Volume")),
                                ),
                        )
                        .child(stepper_for(
                            "ov-vol",
                            disp,
                            silent,
                            loc,
                            t,
                            cx,
                            model_listener(model, |this, _, _, cx| {
                                this.adjust_volume_by(-5., cx);
                            }),
                            model_listener(model, |this, _, _, cx| {
                                this.adjust_volume_by(5., cx);
                            }),
                            model_listener(model, |this, _, w, cx| {
                                this.toggle_mute(&ToggleMute, w, cx);
                            }),
                        )),
                    kb,
                    t,
                )));
            }
            DockOverflowControl::Loop => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-loop",
                            Some(Icon::Repeat),
                            if state.loop_file {
                                loc.pick("关闭单曲循环", "Disable Loop")
                            } else {
                                loc.pick("单曲循环", "Loop")
                            },
                            m.key_hint("toggle_loop"),
                            state.loop_file,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_loop(&ToggleLoop, w, cx);
                    })),
                ));
            }
            DockOverflowControl::Favorite => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-fav",
                            Some(if is_fav { Icon::StarFill } else { Icon::Star }),
                            if is_fav {
                                loc.pick("取消收藏", "Remove Favorite")
                            } else {
                                loc.pick("收藏", "Favorite")
                            },
                            m.key_hint("toggle_favorite"),
                            is_fav,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_favorite(&ToggleFavorite, w, cx);
                    })),
                ));
            }
            DockOverflowControl::MediaInfo => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-info",
                            Some(Icon::Info),
                            crate::ui::strings::chrome::media_info_label(loc),
                            m.key_hint("toggle_info"),
                            m.overlays.info_open,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.dismiss_popover(cx);
                        this.toggle_info(&ToggleInfo, w, cx);
                        this.notify_ui(cx);
                    })),
                ));
            }
            DockOverflowControl::PluginToolbar => {
                let buttons: Vec<(String, iris_api::ToolbarButton)> = m
                    .plugins()
                    .toolbar_buttons()
                    .into_iter()
                    .map(|(pid, b)| (pid.to_string(), b.clone()))
                    .collect();
                for (pid, btn) in buttons {
                    let kb = take_kb_focus(focused_ix, entry_ix);
                    let glyph = btn
                        .icon
                        .as_deref()
                        .and_then(Icon::from_name)
                        .or(Some(Icon::Puzzle));
                    let stable_id = SharedString::from(format!("ov-plugin-tb:{pid}:{}", btn.id));
                    let act = btn.action_id;
                    rows.push(wrap_row(
                        with_kb_focus_ring(
                            menu_row(
                                stable_id,
                                glyph,
                                btn.label,
                                None,
                                btn.active || btn.accent,
                                t,
                                cx,
                            ),
                            kb,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                this.dismiss_popover(cx);
                                this.invoke_plugin_action(&pid, &act, w, cx);
                            },
                        )),
                    ));
                }
            }
            DockOverflowControl::PhotoFit => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-fit",
                            Some(Icon::Fit),
                            loc.pick("适应窗口", "Fit to Window"),
                            m.key_hint("fit_image"),
                            !m.active().image.zoomed(),
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.fit_image(&FitImage, w, cx);
                    })),
                ));
            }
            DockOverflowControl::PhotoActualSize => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                let scale_factor = window.scale_factor() as f64;
                let (viewport, media) = m.image_geometry();
                let is_actual =
                    (viewport[0] > 0. && state.video_size.0 > 0 && media[0] > 0. && media[1] > 0.)
                        .then(|| m.active().image.pixel_scale(viewport, media, scale_factor))
                        .is_some_and(|s| (s - 1.0).abs() < 0.02);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-actual",
                            None,
                            loc.pick("原始大小 (1:1)", "Actual Size (1:1)"),
                            m.key_hint("toggle_image_size"),
                            is_actual,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_image_size(&ToggleImageSize, w, cx);
                    })),
                ));
            }
            DockOverflowControl::PhotoRotateCw => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-rot",
                            Some(Icon::Rotate),
                            crate::ui::strings::actions::action_title(loc, "rotate_cw"),
                            m.key_hint("rotate_cw"),
                            false,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.rotate_cw(&RotateCw, w, cx);
                    })),
                ));
            }
            DockOverflowControl::PhotoFlipH => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-hflip",
                            Some(Icon::FlipH),
                            crate::ui::strings::actions::action_title(loc, "toggle_hflip"),
                            m.key_hint("toggle_hflip"),
                            hflip,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_hflip(&ToggleHFlip, w, cx);
                    })),
                ));
            }
            DockOverflowControl::PhotoFilmstrip => {
                let kb = take_kb_focus(focused_ix, entry_ix);
                let on = m.settings().photo_filmstrip;
                rows.push(wrap_row(
                    with_kb_focus_ring(
                        menu_row(
                            "ov-filmstrip",
                            Some(Icon::Filmstrip),
                            if on {
                                loc.pick("隐藏缩略图条", "Hide Filmstrip")
                            } else {
                                loc.pick("显示缩略图条", "Show Filmstrip")
                            },
                            m.key_hint("toggle_filmstrip"),
                            on,
                            t,
                            cx,
                        ),
                        kb,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_filmstrip(&ToggleFilmstrip, w, cx);
                    })),
                ));
            }
        }
    }

    rows
}

pub(super) fn render_eq_section(
    model: &Entity<WindowShell>,
    eq_rows: [(&'static str, EqChannel, i64); 4],
    eq_dirty: bool,
    active_profile: Option<VideoEqProfile>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let header = hbetween(6.)
        .w_full()
        .child(
            hstack(6.)
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(icon(Icon::Sliders, 12., t.text_faint))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(loc.pick("画面均衡器", "Video Equalizer")),
                ),
        )
        .child(
            div()
                .id("eq-reset-all")
                .flex_none()
                .whitespace_nowrap()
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
                .w_full()
                .flex_wrap()
                .min_h(t.control_h_sm)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(72.))
                        .line_clamp(1)
                        .text_ellipsis()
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
                    cx,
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
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .border_b_1()
        .border_color(t.line)
        .child(header)
        .child(profile_chips)
        .children(channels)
        .into_any_element()
}
