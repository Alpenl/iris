//! Playback & Photo View settings tab: EOF behavior, seek step, collapsible
//! mouse/wheel gestures sub-group, decoding/screenshots, and merged photo controls.

use gpui::{
    App, Entity, IntoElement, ParentElement, StatefulInteractiveElement, Styled, Window,
    prelude::FluentBuilder, px,
};
use iris_app::WorkbenchDomainChanges;

use super::super::WindowShell;
use super::super::actions::ToggleFilmstrip;
use super::super::kit::form::{chip_button, segmented, setting_row, toggle};
use super::super::kit::{hbetween, hstack, section_label, vstack};
use super::super::strings::settings::{self as s_str, media as s_media, workspace as s_ws};
use super::super::views::model_listener;
use crate::theme::ThemeTokens;

const GESTURES_EXPANDED_KEY: &str = "settings:mouse-gestures-open";

fn wb_listener<E: 'static>(
    model: &Entity<WindowShell>,
    mutate: impl Fn(&mut WindowShell) -> WorkbenchDomainChanges + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, _, cx| {
        let wb = mutate(this);
        this.apply_workbench_changes(wb, None, cx);
    })
}

pub(super) fn settings_playback(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let gestures_open = m.form_value(GESTURES_EXPANDED_KEY) == "1";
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
    let (photo_def_t, photo_def_h) = s_media::photo_default_copy(loc);
    let (photo_dbl_t, photo_dbl_h) = s_media::photo_dbl_copy(loc);
    let (strip_t, strip_h) = s_media::photo_filmstrip_copy(loc);

    vstack(14.)
        .w_full()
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
                .w_full()
                .pt(px(8.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(6.))
                        .child(
                            section_label(s_media::mouse_gestures_section(loc), t)
                                .flex_1()
                                .min_w(px(0.)),
                        )
                        .child(
                            chip_button(
                                "toggle-mouse-gestures",
                                if gestures_open {
                                    s_ws::collapse_btn(loc)
                                } else {
                                    s_ws::expand_btn(loc)
                                },
                                gestures_open,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                move |this, _, _, cx| {
                                    this.set_form_value(
                                        GESTURES_EXPANDED_KEY,
                                        if gestures_open { "" } else { "1" },
                                    );
                                    this.notify_ui(cx);
                                },
                            )),
                        ),
                )
                .when(gestures_open, |d| {
                    d.child(setting_row(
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
                    ))
                }),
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
                .flex_wrap()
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
        .child(
            vstack(10.)
                .w_full()
                .pt(px(8.))
                .border_t_1()
                .border_color(t.line)
                .child(section_label(s_media::photo_browsing_section_title(loc), t))
                .child(setting_row(
                    photo_def_t,
                    photo_def_h,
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
                    photo_dbl_t,
                    photo_dbl_h,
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
                )),
        )
}
