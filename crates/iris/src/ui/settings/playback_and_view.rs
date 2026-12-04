//! Playback, subtitle & audio output devices, and photo viewer settings tabs.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::{PlaybackActionOutcome, WorkbenchDomainChanges};
use iris_core::locale::UiLocale;
use iris_core::player::AudioDevice;
use iris_core::settings::{
    AssOverride, DEFAULT_SUB_BACK_OPACITY, DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS,
    DEFAULT_SUB_SHADOW_OFFSET, Settings,
};

use super::super::WindowShell;
use super::super::actions::ToggleFilmstrip;
use super::super::kit::form::{chip_button, segmented, setting_row, stepper_for, toggle};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{hbetween, hstack, icon, section_label, vstack};
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{FONT_MONO, ThemeTokens};

fn wb_listener<E: 'static>(
    model: &Entity<WindowShell>,
    mutate: impl Fn(&mut WindowShell) -> WorkbenchDomainChanges + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, _, cx| {
        let wb = mutate(this);
        this.apply_workbench_changes(wb, None, cx);
    })
}

fn playback_setting_listener<E: 'static>(
    model: &Entity<WindowShell>,
    mutate: impl Fn(&mut WindowShell) -> (PlaybackActionOutcome, WorkbenchDomainChanges) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, _, cx| {
        let (out, wb) = mutate(this);
        this.apply_playback_action(out, cx);
        this.apply_workbench_changes(wb, None, cx);
    })
}

fn apply_sub_font_field(this: &mut WindowShell, cx: &mut Context<WindowShell>) {
    let raw = this
        .text_inputs
        .form_fields
        .get("settings:sub-font")
        .map_or_else(
            || this.settings().sub_font.clone(),
            |st| st.text().to_owned(),
        );
    let (out, wb) = this.app.set_sub_font(&raw);
    let clean = this.settings().sub_font.clone();
    this.set_form_value("settings:sub-font", clean);
    this.apply_playback_action(out, cx);
    this.apply_workbench_changes(wb, None, cx);
    let loc = this.ui_locale();
    this.show_toast(s_media::sub_font_applied_toast(loc), cx);
}

pub(super) fn settings_playback(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let shot_dir_desc = s_media::screenshot_dir_desc(loc, &s.screenshot_dir);
    let has_custom_shot_dir = !s.screenshot_dir.is_empty();
    let mouse_opts = s_media::mouse_action_options(loc);
    let (eof_t, eof_h) = s_media::on_eof_copy(loc);
    let (step_t, step_h) = s_media::seek_step_copy(loc);
    let (click_t, click_h) = s_media::single_click_pause_copy(loc);
    let (wheel_t, wheel_h) = s_media::video_wheel_copy(loc);
    let (ctrl_t, ctrl_h) = s_media::ctrl_wheel_copy(loc);
    let (shift_t, shift_h) = s_media::shift_wheel_copy(loc);
    let (dbl_t, dbl_h) = s_media::video_dbl_copy(loc);
    let (mid_t, mid_h) = s_media::middle_click_copy(loc);
    let (side_t, side_h) = s_media::side_buttons_copy(loc);
    let (hw_t, hw_h) = s_media::hwdec_copy(loc);
    let (deint_t, deint_h) = s_media::deinterlace_copy(loc);
    let (res_t, res_h) = s_media::resume_playback_copy(loc);
    let (spd_t, spd_h) = s_media::remember_speed_copy(loc);
    let (subs_t, subs_h) = s_media::screenshot_subs_copy(loc);
    let (fmt_t, fmt_h) = s_media::screenshot_format_copy(loc);

    vstack(14.)
        .child(setting_row(
            eof_t,
            eof_h,
            segmented(
                "set-eof",
                &s_media::on_eof_options(loc),
                s.on_eof,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.set_on_eof(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            step_t,
            step_h,
            segmented(
                "set-seek-step",
                &[("3s", 3), ("5s", 5), ("10s", 10), ("15s", 15), ("30s", 30)],
                s.seek_step.round() as i32,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_seek_step(val as f64);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            click_t,
            click_h,
            toggle(
                "set-click-pause",
                s.single_click_pause,
                t,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_single_click_pause()
                }),
            ),
            t,
        ))
        .child(
            vstack(10.)
                .pt(px(8.))
                .border_t_1()
                .border_color(t.line)
                .child(section_label(s_media::mouse_gestures_section(loc), t))
                .child(setting_row(
                    wheel_t,
                    wheel_h,
                    segmented(
                        "set-wheel",
                        &s_media::video_wheel_options(loc),
                        s.video_wheel,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_video_wheel(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    ),
                    t,
                ))
                .child(setting_row(
                    ctrl_t,
                    ctrl_h,
                    segmented(
                        "set-ctrl-wheel",
                        &s_media::ctrl_wheel_options(loc),
                        s.ctrl_wheel,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_ctrl_wheel(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    ),
                    t,
                ))
                .child(setting_row(
                    shift_t,
                    shift_h,
                    segmented(
                        "set-shift-wheel",
                        &s_media::shift_wheel_options(loc),
                        s.shift_wheel,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_shift_wheel(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    ),
                    t,
                ))
                .child(setting_row(
                    dbl_t,
                    dbl_h,
                    segmented(
                        "set-vid-dbl",
                        &mouse_opts,
                        s.video_double_click,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_video_double_click(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    ),
                    t,
                ))
                .child(setting_row(
                    mid_t,
                    mid_h,
                    segmented(
                        "set-mid-click",
                        &mouse_opts,
                        s.middle_click,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_middle_click(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    ),
                    t,
                ))
                .child(setting_row(
                    side_t,
                    side_h,
                    segmented(
                        "set-side-btns",
                        &s_media::side_buttons_options(loc),
                        s.side_buttons,
                        t,
                        model,
                        |this, val, _, cx| {
                            let wb = this.app.workbench_mut().set_side_buttons(val);
                            this.apply_workbench_changes(wb, None, cx);
                        },
                    ),
                    t,
                )),
        )
        .child(setting_row(
            hw_t,
            hw_h,
            segmented(
                "set-hwdec",
                &s_media::hwdec_options(loc),
                s.hwdec,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.set_hwdec(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            deint_t,
            deint_h,
            segmented(
                "set-deinterlace",
                &s_media::deinterlace_options(loc),
                s.deinterlace,
                t,
                model,
                |this, val, _, cx| {
                    let (out, wb) = this.app.set_deinterlace(val);
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            res_t,
            res_h,
            toggle(
                "set-resume",
                s.resume_playback,
                t,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_resume_playback()
                }),
            ),
            t,
        ))
        .child(setting_row(
            spd_t,
            spd_h,
            toggle(
                "set-speed",
                s.remember_speed,
                t,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_remember_speed()
                }),
            ),
            t,
        ))
        .child(setting_row(
            subs_t,
            subs_h,
            toggle(
                "set-shot-subs",
                s.screenshot_subs,
                t,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_screenshot_subs()
                }),
            ),
            t,
        ))
        .child(setting_row(
            fmt_t,
            fmt_h,
            segmented(
                "set-shot-fmt",
                &s_media::screenshot_format_options(),
                s.screenshot_format,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.set_screenshot_format(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            s_media::screenshot_dir_title(loc),
            shot_dir_desc,
            hstack(6.)
                .child(
                    chip_button(
                        "set-shot-dir-pick",
                        s_media::choose_folder_btn(loc),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.prompt_screenshot_dir(cx);
                    })),
                )
                .when(has_custom_shot_dir, |d| {
                    d.child(
                        chip_button("set-shot-dir-reset", s_str::reset_default(loc), false, t)
                            .on_click(model_listener(model, |this, _, _, cx| {
                                let wb = this.app.set_screenshot_dir("");
                                this.apply_workbench_changes(wb, None, cx);
                                let cur = this.ui_locale();
                                this.show_toast(s_media::shot_dir_reset_toast(cur), cx);
                            })),
                    )
                }),
            t,
        ))
}

fn sub_style_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let has_custom_font = !s.sub_font.is_empty();
    let has_custom_style = has_custom_font
        || (s.sub_border_size - DEFAULT_SUB_BORDER_SIZE).abs() > 0.01
        || (s.sub_shadow_offset - DEFAULT_SUB_SHADOW_OFFSET).abs() > 0.01
        || s.sub_back_opacity != DEFAULT_SUB_BACK_OPACITY
        || s.sub_ass_override != AssOverride::No;
    let font_seed = s.sub_font.clone();
    let (font_t, font_h) = s_media::sub_font_copy(loc);
    let (border_t, border_h) = s_media::sub_border_copy(loc);
    let (shadow_t, shadow_h) = s_media::sub_shadow_copy(loc);
    let (box_t, box_h) = s_media::sub_back_opacity_copy(loc);
    let (ass_t, ass_h) = s_media::sub_ass_override_copy(loc);

    vstack(10.)
        .pt(px(8.))
        .border_t_1()
        .border_color(t.line)
        .child(
            hbetween(8.)
                .child(section_label(s_media::sub_style_section_label(loc), t))
                .when(has_custom_style, |d| {
                    d.child(
                        chip_button(
                            "reset-sub-style-all",
                            s_media::reset_sub_style_all_btn(loc),
                            false,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                this.set_form_value("settings:sub-font", "");
                                let (out, wb) = this.app.reset_sub_style();
                                this.apply_playback_action(out, cx);
                                this.apply_workbench_changes(wb, None, cx);
                                let cur = this.ui_locale();
                                this.show_toast(s_media::sub_style_reset_toast(cur), cx);
                            },
                        )),
                    )
                }),
        )
        .child(
            vstack(6.)
                .pb(px(12.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    hbetween(8.)
                        .child(
                            vstack(2.)
                                .flex_1()
                                .min_w(px(0.))
                                .child(div().text_size(t.text_md).text_color(t.text).child(font_t))
                                .child(
                                    div()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_faint)
                                        .child(font_h),
                                ),
                        )
                        .child(
                            hstack(6.)
                                .child(
                                    chip_button("apply-sub-font", s_str::apply_label(loc), true, t)
                                        .on_click(model_listener(model, |this, _, _, cx| {
                                            apply_sub_font_field(this, cx);
                                        })),
                                )
                                .when(has_custom_font, |d| {
                                    d.child(
                                        chip_button(
                                            "reset-sub-font",
                                            s_str::reset_default(loc),
                                            false,
                                            t,
                                        )
                                        .on_click(
                                            model_listener(model, |this, _, _, cx| {
                                                this.set_form_value("settings:sub-font", "");
                                                let (out, wb) = this.app.set_sub_font("");
                                                this.apply_playback_action(out, cx);
                                                this.apply_workbench_changes(wb, None, cx);
                                                let cur = this.ui_locale();
                                                this.show_toast(
                                                    s_media::sub_font_reset_toast(cur),
                                                    cx,
                                                );
                                            }),
                                        ),
                                    )
                                }),
                        ),
                )
                .child(render_text_field(
                    model,
                    TextFieldSpec {
                        id: "settings-sub-font".into(),
                        kind: TextFieldKind::Form {
                            key: "settings:sub-font".into(),
                            seed: Some(font_seed),
                            secret: false,
                            on_enter: Some(Rc::new(|this, w, cx| {
                                apply_sub_font_field(this, cx);
                                this.text_inputs.active_form_key = None;
                                this.focus.focus(w);
                                this.notify_ui(cx);
                            })),
                        },
                        placeholder: s_media::sub_font_placeholder(loc).into(),
                        height: px(28.),
                        leading_icon: None,
                        borderless: false,
                    },
                    None,
                    cx,
                )),
        )
        .child(setting_row(
            border_t,
            border_h,
            stepper_for(
                "set-sub-border",
                format!("{:.1}", s.sub_border_size),
                (s.sub_border_size - DEFAULT_SUB_BORDER_SIZE).abs() > 0.01,
                loc,
                t,
                playback_setting_listener(model, |this| this.app.step_sub_border_size(-0.5)),
                playback_setting_listener(model, |this| this.app.step_sub_border_size(0.5)),
                playback_setting_listener(model, |this| this.app.reset_sub_border_size()),
            ),
            t,
        ))
        .child(setting_row(
            shadow_t,
            shadow_h,
            stepper_for(
                "set-sub-shadow",
                format!("{:.1}", s.sub_shadow_offset),
                (s.sub_shadow_offset - DEFAULT_SUB_SHADOW_OFFSET).abs() > 0.01,
                loc,
                t,
                playback_setting_listener(model, |this| this.app.step_sub_shadow_offset(-0.5)),
                playback_setting_listener(model, |this| this.app.step_sub_shadow_offset(0.5)),
                playback_setting_listener(model, |this| this.app.reset_sub_shadow_offset()),
            ),
            t,
        ))
        .child(setting_row(
            box_t,
            box_h,
            stepper_for(
                "set-sub-back-opacity",
                format!("{}%", s.sub_back_opacity),
                s.sub_back_opacity != DEFAULT_SUB_BACK_OPACITY,
                loc,
                t,
                playback_setting_listener(model, |this| this.app.step_sub_back_opacity(-10)),
                playback_setting_listener(model, |this| this.app.step_sub_back_opacity(10)),
                playback_setting_listener(model, |this| this.app.reset_sub_back_opacity()),
            ),
            t,
        ))
        .child(setting_row(
            ass_t,
            ass_h,
            segmented(
                "set-sub-ass-override",
                &s_media::ass_override_options(loc),
                s.sub_ass_override,
                t,
                model,
                |this, val, _, cx| {
                    let (out, wb) = this.app.set_sub_ass_override(val);
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .into_any_element()
}

fn audio_processing_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let (ch_t, ch_h) = s_media::audio_channels_copy(loc);
    let (eq_t, eq_h) = s_media::audio_eq_copy(loc);
    vstack(10.)
        .pt(px(8.))
        .border_t_1()
        .border_color(t.line)
        .child(section_label(s_media::audio_processing_section(loc), t))
        .child(setting_row(
            ch_t,
            ch_h,
            segmented(
                "set-audio-channels",
                &s_media::audio_channels_options(loc),
                s.audio_channels,
                t,
                model,
                |this, val, _, cx| {
                    let (out, wb) = this.app.set_audio_channels(val);
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            eq_t,
            eq_h,
            segmented(
                "set-audio-eq",
                &s_media::audio_eq_options(loc),
                s.audio_eq_preset,
                t,
                model,
                |this, val, _, cx| {
                    let (out, wb) = this.app.set_audio_eq_preset(val);
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .into_any_element()
}

pub(super) fn settings_tracks(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let mut devices = m.playback().audio_devices().to_vec();
    if !devices.iter().any(|d| d.name == "auto") {
        devices.insert(
            0,
            AudioDevice {
                name: "auto".into(),
                description: String::new(),
            },
        );
    }
    let cur_dev = if s.audio_device.trim().is_empty() {
        "auto"
    } else {
        s.audio_device.as_str()
    };
    let (slang_t, slang_h) = s_media::sub_lang_copy(loc);
    let (scale_t, scale_h) = s_media::sub_scale_copy(loc);
    let (pos_t, pos_h) = s_media::sub_pos_copy(loc);
    let (boost_t, boost_h) = s_media::volume_boost_copy(loc);
    let (pitch_t, pitch_h) = s_media::pitch_correction_copy(loc);
    let (dev_t, dev_h) = s_media::audio_device_copy(loc);

    vstack(14.)
        .child(setting_row(
            slang_t,
            slang_h,
            segmented(
                "set-slang",
                &s_media::sub_lang_options(loc),
                s.sub_lang,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.set_sub_lang(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            scale_t,
            scale_h,
            stepper_for(
                "set-sub-scale",
                format!("{:.2}×", s.sub_scale),
                (s.sub_scale - 1.0).abs() > 0.01,
                loc,
                t,
                wb_listener(model, |this| this.app.step_sub_scale(-0.1)),
                wb_listener(model, |this| this.app.step_sub_scale(0.1)),
                wb_listener(model, |this| this.app.reset_sub_scale()),
            ),
            t,
        ))
        .child(setting_row(
            pos_t,
            pos_h,
            stepper_for(
                "set-sub-pos",
                format!("{}%", s.sub_pos),
                s.sub_pos != DEFAULT_SUB_POS,
                loc,
                t,
                playback_setting_listener(model, |this| this.app.step_sub_pos(-5)),
                playback_setting_listener(model, |this| this.app.step_sub_pos(5)),
                playback_setting_listener(model, |this| this.app.reset_sub_pos()),
            ),
            t,
        ))
        .child(sub_style_section(model, s, loc, t, cx))
        .child(audio_processing_section(model, s, loc, t))
        .child(setting_row(
            boost_t,
            boost_h,
            toggle(
                "set-vol-boost",
                s.volume_boost,
                t,
                playback_setting_listener(model, |this| this.app.toggle_volume_boost()),
            ),
            t,
        ))
        .child(setting_row(
            pitch_t,
            pitch_h,
            toggle(
                "set-pitch-corr",
                s.audio_pitch_correction,
                t,
                playback_setting_listener(model, |this| this.app.toggle_audio_pitch_correction()),
            ),
            t,
        ))
        .child(
            vstack(8.)
                .child(
                    vstack(2.)
                        .child(div().text_size(t.text_md).text_color(t.text).child(dev_t))
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_faint)
                                .child(dev_h),
                        ),
                )
                .child(
                    vstack(4.).children(devices.into_iter().enumerate().map(|(di, dev)| {
                        let active = dev.name == cur_dev;
                        let dev_name = dev.name.clone();
                        let desc_toast =
                            super::super::strings::chrome::audio_device_label(loc, &dev, false);
                        let label_txt =
                            super::super::strings::chrome::audio_device_label(loc, &dev, true);
                        hbetween(10.)
                            .id(("audio-dev-row", di))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(t.radius_md)
                            .cursor_pointer()
                            .bg(if active { t.selected } else { t.window_bg })
                            .border_1()
                            .border_color(if active { t.accent } else { t.line })
                            .hover(|st| st.bg(t.hover))
                            .on_click(model_listener(model, move |this, _, _, cx| {
                                let (playback_out, wb) =
                                    this.app.set_audio_device(dev_name.clone());
                                this.apply_playback_action(playback_out, cx);
                                this.apply_workbench_changes(wb, None, cx);
                                let cur = this.ui_locale();
                                this.show_toast(s_media::audio_device_toast(cur, &desc_toast), cx);
                            }))
                            .child(
                                vstack(1.)
                                    .flex_1()
                                    .min_w(px(0.))
                                    .child(
                                        div()
                                            .text_size(t.text_md)
                                            .text_color(if active { t.text } else { t.text_muted })
                                            .truncate()
                                            .child(label_txt),
                                    )
                                    .when(dev.name != "auto", |d| {
                                        d.child(
                                            div()
                                                .font_family(FONT_MONO)
                                                .text_size(t.text_xs)
                                                .text_color(t.text_faint)
                                                .truncate()
                                                .child(dev.name),
                                        )
                                    }),
                            )
                            .when(active, |d| d.child(icon(Icon::Check, 13., t.accent)))
                    })),
                ),
        )
}

pub(super) fn settings_view(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let (def_t, def_h) = s_media::photo_default_copy(loc);
    let (dbl_t, dbl_h) = s_media::photo_dbl_copy(loc);
    let (strip_t, strip_h) = s_media::photo_filmstrip_copy(loc);
    vstack(14.)
        .child(setting_row(
            def_t,
            def_h,
            segmented(
                "set-photo-default",
                &s_media::photo_default_options(loc),
                s.photo_default,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_photo_default(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            dbl_t,
            dbl_h,
            segmented(
                "set-photo-dbl",
                &s_media::photo_dbl_options(loc),
                s.photo_double_click_actual,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_photo_double_click_actual(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            strip_t,
            strip_h,
            toggle(
                "set-filmstrip",
                s.photo_filmstrip,
                t,
                model_listener(model, |this, _, w, cx| {
                    this.toggle_filmstrip(&ToggleFilmstrip, w, cx);
                }),
            ),
            t,
        ))
}
