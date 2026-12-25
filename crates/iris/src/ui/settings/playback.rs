//! Playback & Photo View settings tab split into three sub-pages:
//! `Video` (EOF, seek step, decoding, resume, screenshots), `Gestures`
//! (click/wheel/side-button actions), and `Photo` (view defaults & filmstrip).

use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_app::EqChannel;
use iris_core::locale::UiLocale;
use iris_core::settings::{MAX_VIDEO_EQ, Settings};
use iris_core::store::FolderSkip;

use super::super::WindowShell;
use super::super::kit::form::{
    StepAvailability, chip_button, segmented, setting_row, stepper_box, stepper_for, toggle,
};
use super::super::kit::{hstack, section_label, vstack};
use super::super::state::PlaybackView;
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use crate::platform::IS_MACOS;
use crate::theme::ThemeTokens;

const VIEWS: [PlaybackView; 3] = [
    PlaybackView::Video,
    PlaybackView::Gestures,
    PlaybackView::Photo,
];

impl WindowShell {
    pub(super) fn show_playback_view(
        &mut self,
        view: PlaybackView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.playback_view = view;
        self.blur_modal_form_focus(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
    }
}

use super::wb_listener;

fn folder_skip_controls(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let shell = model.read(cx);
    let title = s_media::folder_skip_title(loc);
    let Some((folder, rule)) = shell.app.current_folder_skip() else {
        let hint = s_media::folder_skip_unavailable(loc, shell.settings().privacy_mode);
        return setting_row(title, hint, div(), t);
    };
    let Some(rule) = rule else {
        return setting_row(title, s_media::folder_skip_blocked(loc), div(), t);
    };
    let edit = |next| {
        let folder = folder.to_path_buf();
        model_listener(model, move |this, _, _, cx| {
            if this.app.set_folder_skip(&folder, rule, next) {
                WindowManager::broadcast_folder_skip(this.window_id, cx);
            } else {
                this.show_error_toast(s_media::folder_skip_save_failed(this.ui_locale()), cx);
            }
            this.notify_ui(cx);
        })
    };
    let reset = hstack(6.).when(rule != FolderSkip::default(), |row| {
        row.child(
            chip_button("folder-skip-reset", s_str::reset_default(loc), false, t)
                .on_click(edit(FolderSkip::default())),
        )
    });
    vstack(12.)
        .w_full()
        .child(setting_row(
            title,
            folder.to_string_lossy().into_owned(),
            reset,
            t,
        ))
        .children([true, false].map(|intro| {
            let (id, seconds) = if intro {
                ("folder-intro", rule.intro_seconds)
            } else {
                ("folder-outro", rule.outro_seconds)
            };
            let steps = StepAvailability::between(seconds, 0, u16::MAX);
            let step = |delta: i16| {
                let value = seconds.saturating_add_signed(delta);
                edit(if intro {
                    FolderSkip {
                        intro_seconds: value,
                        ..rule
                    }
                } else {
                    FolderSkip {
                        outro_seconds: value,
                        ..rule
                    }
                })
            };
            let display = s_media::folder_skip_value(loc, seconds);
            let (label, hint) = s_media::folder_skip_copy(loc, intro);
            let control = hstack(6.)
                .child(
                    chip_button((id, 2usize), "−10s", false, t)
                        .disabled(!steps.decrease)
                        .on_click(step(-10)),
                )
                .child(stepper_box(
                    (id, 0usize),
                    (id, 1usize),
                    display,
                    steps,
                    t.window_bg,
                    t,
                    cx,
                    step(-1),
                    step(1),
                ))
                .child(
                    chip_button((id, 3usize), "+10s", false, t)
                        .disabled(!steps.increase)
                        .on_click(step(10)),
                );
            setting_row(label, hint, control, t)
        }))
}

fn video_equalizer_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let values = [
        s.video_eq_brightness,
        s.video_eq_contrast,
        s.video_eq_saturation,
        s.video_eq_gamma,
    ];
    let channels = EqChannel::ALL;
    let rows = channels
        .into_iter()
        .zip(values)
        .enumerate()
        .map(|(index, (channel, value))| {
            let id = [
                "settings-eq-brightness",
                "settings-eq-contrast",
                "settings-eq-saturation",
                "settings-eq-gamma",
            ][index];
            setting_row(
                channel.label(loc),
                if value == 0 {
                    s_media::video_equalizer_original_value(loc)
                } else {
                    s_media::video_equalizer_adjusted_value(loc)
                },
                stepper_for(
                    id,
                    if value == 0 {
                        "0".into()
                    } else {
                        format!("{value:+}")
                    },
                    StepAvailability::between(value, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
                    value != 0,
                    loc,
                    t,
                    cx,
                    model_listener(model, move |this, _, _, cx| {
                        let (out, changes) = this.app.step_video_eq(channel, -5);
                        this.apply_playback_action(out, cx);
                        this.apply_workbench_changes(changes, None, cx);
                    }),
                    model_listener(model, move |this, _, _, cx| {
                        let (out, changes) = this.app.step_video_eq(channel, 5);
                        this.apply_playback_action(out, cx);
                        this.apply_workbench_changes(changes, None, cx);
                    }),
                    model_listener(model, move |this, _, _, cx| {
                        let (out, changes) = this.app.set_video_eq(channel, 0);
                        this.apply_playback_action(out, cx);
                        this.apply_workbench_changes(changes, None, cx);
                    }),
                ),
                t,
            )
        });

    vstack(10.)
        .w_full()
        .pt(px(8.))
        .border_t_1()
        .border_color(t.line)
        .child(section_label(s_media::video_equalizer_section(loc), t))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(s_media::video_equalizer_hint(loc)),
        )
        .children(rows)
        .into_any_element()
}

fn render_video_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let shot_dir_desc = s_media::screenshot_dir_desc(loc, &s.screenshot_dir, IS_MACOS);
    let has_custom_shot_dir = !s.screenshot_dir.is_empty();
    let (eof_t, eof_h) = s_media::on_eof_copy(loc);
    let (step_t, step_h) = s_media::seek_step_copy(loc);
    let (speed_step_t, speed_step_h) = s_media::speed_step_copy(loc);
    let (hw_t, hw_h) = s_media::hwdec_copy(loc);
    let (deint_t, deint_h) = s_media::deinterlace_copy(loc);
    let (res_t, res_h) = s_media::resume_playback_copy(loc);
    let (single_win_t, single_win_h) = s_media::single_window_copy(loc);
    let (simul_t, simul_h) = s_media::simultaneous_playback_copy(loc);
    let (hold_spd_t, hold_spd_h) = s_media::hold_right_speed_boost_copy(loc);
    let (hold_rate_t, hold_rate_h) = s_media::hold_speed_boost_rate_copy(loc);
    let (subs_t, subs_h) = s_media::screenshot_subs_copy(loc);
    let (clip_t, clip_h) = s_media::screenshot_copy_clipboard_copy(loc);
    let (fmt_t, fmt_h) = s_media::screenshot_format_copy(loc);

    vstack(14.)
        .w_full()
        .child(section_label(s_media::video_playback_section(loc), t))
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
                    let state_out = this
                        .app
                        .broadcast_plugin_state_changed(std::time::Instant::now());
                    this.apply_plugin_outcome(state_out, None, cx);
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
            speed_step_t,
            speed_step_h,
            segmented(
                "set-speed-step",
                &s_media::speed_step_options(),
                s.speed_step,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_speed_step(val);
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
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_resume_playback()
                }),
            ),
            t,
        ))
        .child(setting_row(
            single_win_t,
            single_win_h,
            toggle(
                "set-single-window",
                s.single_window,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_single_window()
                }),
            ),
            t,
        ))
        .child(setting_row(
            simul_t,
            simul_h,
            toggle(
                "set-simultaneous-playback",
                s.simultaneous_playback,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_simultaneous_playback()
                }),
            ),
            t,
        ))
        .child(setting_row(
            hold_spd_t,
            hold_spd_h,
            toggle(
                "set-hold-right-speed",
                s.hold_right_speed_boost,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_hold_right_speed_boost()
                }),
            ),
            t,
        ))
        .child(setting_row(
            hold_rate_t,
            hold_rate_h,
            segmented(
                "set-hold-speed-rate",
                &s_media::hold_speed_boost_rate_options(),
                s.hold_speed_boost_rate,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_hold_speed_boost_rate(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(folder_skip_controls(model, loc, t, cx))
        .child(section_label(s_media::video_decoding_section(loc), t))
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
        .child(video_equalizer_section(model, s, loc, t, cx))
        .child(section_label(s_media::video_screenshots_section(loc), t))
        .child(setting_row(
            subs_t,
            subs_h,
            toggle(
                "set-shot-subs",
                s.screenshot_subs,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_screenshot_subs()
                }),
            ),
            t,
        ))
        .child(setting_row(
            clip_t,
            if s.privacy_mode {
                s_media::screenshot_copy_clipboard_privacy_hint(loc)
            } else {
                clip_h
            },
            toggle(
                "set-shot-copy-clipboard",
                s.screenshot_copy_clipboard,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_screenshot_copy_clipboard()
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
                                let wb = match this.app.set_screenshot_dir("") {
                                    Ok(wb) => wb,
                                    Err(message) => {
                                        this.show_error_toast(message, cx);
                                        return;
                                    }
                                };
                                this.apply_workbench_changes(wb, None, cx);
                                let cur = this.ui_locale();
                                this.show_toast(s_media::shot_dir_reset_toast(cur), cx);
                            })),
                    )
                }),
            t,
        ))
        .into_any_element()
}

fn render_gestures_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let mouse_opts = s_media::mouse_action_options(loc);
    let (click_t, click_h) = s_media::single_click_pause_copy(loc);
    let (gesture_t, gesture_h) = s_media::plugin_gestures_copy(loc);
    let (wheel_t, wheel_h) = s_media::video_wheel_copy(loc);
    let (ctrl_t, ctrl_h) = s_media::ctrl_wheel_copy(loc, IS_MACOS);
    let (shift_t, shift_h) = s_media::shift_wheel_copy(loc);
    let (dbl_t, dbl_h) = s_media::video_dbl_copy(loc);
    let (mid_t, mid_h) = s_media::middle_click_copy(loc);
    let (side_t, side_h) = s_media::side_buttons_copy(loc);

    vstack(14.)
        .w_full()
        .child(setting_row(
            click_t,
            click_h,
            toggle(
                "set-click-pause",
                s.single_click_pause,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_single_click_pause()
                }),
            ),
            t,
        ))
        .child(setting_row(
            gesture_t,
            gesture_h,
            toggle(
                "set-plugin-gestures",
                s.plugin_gestures,
                t,
                None,
                wb_listener(model, |this| {
                    this.app.workbench_mut().toggle_plugin_gestures()
                }),
            ),
            t,
        ))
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
        ))
        .into_any_element()
}

fn render_photo_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let (photo_def_t, photo_def_h) = s_media::photo_default_copy(loc);
    let (photo_dbl_t, photo_dbl_h) = s_media::photo_dbl_copy(loc);
    let (strip_t, strip_h) = s_media::photo_filmstrip_copy(loc);

    vstack(14.)
        .w_full()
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
                None,
                model_listener(model, |this, _, _, cx| {
                    this.toggle_filmstrip_preference(cx);
                }),
            ),
            t,
        ))
        .into_any_element()
}

pub(super) fn settings_playback(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let view = m.overlays.playback_view;
    let page = match view {
        PlaybackView::Video => render_video_page(model, s, loc, t, cx),
        PlaybackView::Gestures => render_gestures_page(model, s, loc, t),
        PlaybackView::Photo => render_photo_page(model, s, loc, t),
    };

    vstack(14.)
        .w_full()
        .child(super::render_sub_view_tabs(
            model,
            super::SubViewTabStrip {
                id_prefix: "playback-view",
                views: &VIEWS,
                current: view,
                view_ix: |v| v as usize,
                on_select: WindowShell::show_playback_view,
            },
            |v| s_media::playback_view_label(loc, v),
            |_| None,
            t,
            cx,
        ))
        .child(page)
}
