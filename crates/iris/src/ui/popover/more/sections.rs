//! Dynamic narrow-window overflow controls and 4-channel video EQ sections for the
//! "More" popover.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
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
use crate::ui::kit::modal::menu_row;
use crate::ui::kit::{hbetween, hstack, icon, vstack};
use crate::ui::state::PopoverKind;
use crate::ui::views::model_listener;

pub(super) fn render_overflow_section(
    model: &Entity<WindowShell>,
    overflow: &[DockOverflowControl],
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    if overflow.is_empty() {
        return None;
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
                rows.push(
                    menu_row(
                        "ov-subs",
                        Some(Icon::Subtitles),
                        loc.pick("字幕与时间偏移…", "Subtitles & Delay…"),
                        m.key_hint("cycle_sub"),
                        state.subs_visible,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.popover = Some(PopoverKind::Subtitles);
                        this.overlays.popover_index = None;
                        this.notify_ui(cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::AudioTrack => {
                rows.push(
                    menu_row(
                        "ov-audio",
                        Some(Icon::Audio),
                        loc.pick("音轨与输出设备…", "Audio Tracks & Output…"),
                        m.key_hint("cycle_audio"),
                        false,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.popover = Some(PopoverKind::Audio);
                        this.overlays.popover_index = None;
                        this.notify_ui(cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::Speed => {
                let lbl = format!(
                    "{} ({:.2}×)…",
                    loc.pick("播放速度", "Playback Speed"),
                    state.speed
                );
                rows.push(
                    menu_row(
                        "ov-speed",
                        Some(Icon::Sliders),
                        lbl,
                        m.key_hint("speed_up"),
                        (state.speed - 1.0).abs() > 0.001,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.popover = Some(PopoverKind::Speed);
                        this.overlays.popover_index = None;
                        this.notify_ui(cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::Volume => {
                let muted = state.muted;
                let disp = if muted {
                    loc.pick("静音", "Muted").to_string()
                } else {
                    format!("{:.0}%", state.volume)
                };
                rows.push(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .px(px(6.))
                        .py(px(3.))
                        .child(
                            hstack(6.)
                                .flex_1()
                                .min_w(px(64.))
                                .text_size(t.text_sm)
                                .text_color(t.text_muted)
                                .child(icon(
                                    if muted {
                                        Icon::VolumeMute
                                    } else {
                                        Icon::Volume
                                    },
                                    13.,
                                    if muted { t.accent } else { t.text_dim },
                                ))
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .line_clamp(1)
                                        .text_ellipsis()
                                        .child(loc.pick("音量", "Volume")),
                                ),
                        )
                        .child(stepper_for(
                            "ov-vol",
                            disp,
                            muted,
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
                        ))
                        .into_any_element(),
                );
            }
            DockOverflowControl::Loop => {
                rows.push(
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
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_loop(&ToggleLoop, w, cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::Favorite => {
                rows.push(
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
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_favorite(&ToggleFavorite, w, cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::MediaInfo => {
                rows.push(
                    menu_row(
                        "ov-info",
                        Some(Icon::Info),
                        crate::ui::strings::chrome::media_info_label(loc),
                        m.key_hint("toggle_info"),
                        m.overlays.info_open,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.overlays.popover = None;
                        this.toggle_info(&ToggleInfo, w, cx);
                        this.notify_ui(cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::PhotoFit => {
                rows.push(
                    menu_row(
                        "ov-fit",
                        Some(Icon::Fit),
                        loc.pick("适应窗口", "Fit to Window"),
                        m.key_hint("fit_image"),
                        !m.active().image.zoomed(),
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.fit_image(&FitImage, w, cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::PhotoActualSize => {
                rows.push(
                    menu_row(
                        "ov-actual",
                        None,
                        loc.pick("原始大小 (1:1)", "Actual Size (1:1)"),
                        m.key_hint("toggle_image_size"),
                        false,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_image_size(&ToggleImageSize, w, cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::PhotoRotateCw => {
                rows.push(
                    menu_row(
                        "ov-rot",
                        Some(Icon::Rotate),
                        crate::ui::strings::actions::action_title(loc, "rotate_cw"),
                        m.key_hint("rotate_cw"),
                        false,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.rotate_cw(&RotateCw, w, cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::PhotoFlipH => {
                rows.push(
                    menu_row(
                        "ov-hflip",
                        Some(Icon::FlipH),
                        crate::ui::strings::actions::action_title(loc, "toggle_hflip"),
                        m.key_hint("toggle_hflip"),
                        hflip,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_hflip(&ToggleHFlip, w, cx);
                    }))
                    .into_any_element(),
                );
            }
            DockOverflowControl::PhotoFilmstrip => {
                let on = m.settings().photo_filmstrip;
                rows.push(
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
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_filmstrip(&ToggleFilmstrip, w, cx);
                    }))
                    .into_any_element(),
                );
            }
        }
    }

    Some(
        vstack(2.)
            .w_full()
            .p(px(4.))
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .px(px(6.))
                    .pt(px(2.))
                    .pb(px(2.))
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(loc.pick("折叠控制项", "Overflow Controls")),
            )
            .children(rows)
            .into_any_element(),
    )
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
