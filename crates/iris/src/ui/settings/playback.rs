//! Common playback preferences and grouped advanced options.
use gpui::{App, Div, Entity, ParentElement, SharedString, Styled, div, prelude::FluentBuilder};

use iris_core::locale::UiLocale;
use iris_core::settings::Settings;
use iris_core::store::FolderSkip;

use super::super::WindowShell;
use super::super::kit::form::{
    StepAvailability, chip_button, segmented, setting_row, stepper_box, toggle,
};
use super::super::kit::hstack;
use super::super::state::PlaybackView;
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use super::{Rows, Setting, SettingsTarget, wb_segmented_row, wb_toggle_row};
use crate::platform::IS_MACOS;
use crate::theme::ThemeTokens;

const SEEK_STEPS: [(&str, f64); 5] = [
    ("3s", 3.),
    ("5s", 5.),
    ("10s", 10.),
    ("15s", 15.),
    ("30s", 30.),
];

fn seek_step_row_copy(loc: UiLocale, seconds: f64) -> (SharedString, &'static str) {
    let (title, hint) = Setting::Seek.label(loc);
    // Presets and settings.conf also accept fractional and non-preset steps.
    let title = if SEEK_STEPS.iter().any(|&(_, step)| step == seconds) {
        title.into()
    } else {
        format!("{title} · {seconds}s").into()
    };
    (title, hint)
}

fn folder_skip_controls(
    intro: bool,
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    let shell = model.read(cx);
    let (title, hint) = s_media::folder_skip_copy(loc, intro);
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
    let control = control.when(seconds != 0, |row| {
        row.child(
            chip_button((id, 4usize), s_str::reset_default(loc), false, t).on_click(edit(
                if intro {
                    FolderSkip {
                        intro_seconds: 0,
                        ..rule
                    }
                } else {
                    FolderSkip {
                        outro_seconds: 0,
                        ..rule
                    }
                },
            )),
        )
    });
    setting_row(title, hint, control, t)
}

fn advanced_changes(s: &Settings, folder: Option<FolderSkip>) -> [bool; 17] {
    let d = Settings::default();
    [
        s.speed_step != d.speed_step,
        s.simultaneous_playback != d.simultaneous_playback,
        s.hwdec != d.hwdec,
        s.screenshot_subs != d.screenshot_subs,
        s.screenshot_copy_clipboard != d.screenshot_copy_clipboard,
        s.video_wheel != d.video_wheel,
        s.ctrl_wheel != d.ctrl_wheel,
        s.shift_wheel != d.shift_wheel,
        s.video_double_click != d.video_double_click,
        s.middle_click != d.middle_click,
        s.side_buttons != d.side_buttons,
        s.plugin_gestures != d.plugin_gestures,
        s.photo_default != d.photo_default,
        s.photo_double_click_actual != d.photo_double_click_actual,
        s.photo_filmstrip != d.photo_filmstrip,
        folder.is_some_and(|f| f.intro_seconds != 0),
        folder.is_some_and(|f| f.outro_seconds != 0),
    ]
}
pub(super) fn settings_playback(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let s = m.settings();
    let loc = m.ui_locale();
    let shot_dir_desc = s_media::screenshot_dir_desc(loc, &s.screenshot_dir, IS_MACOS);
    let has_custom_shot_dir = !s.screenshot_dir.is_empty();
    let (eof_t, eof_h) = Setting::End.label(loc);
    let (clip_t, clip_h) = s_media::screenshot_copy_clipboard_copy(loc);
    let clip_copy = (
        clip_t,
        if s.privacy_mode {
            s_media::screenshot_copy_clipboard_privacy_hint(loc)
        } else {
            clip_h
        },
    );

    rows.push(
        Setting::End,
        setting_row(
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
        ),
    );
    rows.push(
        Setting::Resume,
        wb_toggle_row(
            model,
            "set-resume",
            Setting::Resume.label(loc),
            s.resume_playback,
            None,
            t,
            |this, next| this.app.workbench_mut().set_resume_playback(next),
        ),
    );
    rows.push(
        Setting::Click,
        wb_toggle_row(
            model,
            "set-click-pause",
            Setting::Click.label(loc),
            s.single_click_pause,
            None,
            t,
            |this, next| this.app.workbench_mut().set_single_click_pause(next),
        ),
    );
    rows.push(
        Setting::Seek,
        wb_segmented_row(
            model,
            "set-seek-step",
            seek_step_row_copy(loc, s.seek_step),
            &SEEK_STEPS,
            s.seek_step,
            t,
            |this, val| this.app.workbench_mut().set_seek_step(val),
        ),
    );
    let rates = s_media::hold_speed_boost_rate_options();
    let options = [
        (loc.pick("关", "Off"), None),
        (rates[0].0, Some(rates[0].1)),
        (rates[1].0, Some(rates[1].1)),
        (rates[2].0, Some(rates[2].1)),
    ];
    let (title, hint) = s_media::hold_right_speed_boost_copy(loc, &m.hold_seek_key_label());
    rows.push(
        Setting::Hold,
        wb_segmented_row(
            model,
            "set-hold-speed",
            (title, hint),
            &options,
            s.hold_right_speed_boost.then_some(s.hold_speed_boost_rate),
            t,
            |this, rate| {
                let wb = this.app.workbench_mut();
                let mut changes = wb.set_hold_right_speed_boost(rate.is_some());
                if let Some(rate) = rate {
                    changes.merge(wb.set_hold_speed_boost_rate(rate));
                }
                changes
            },
        ),
    );
    rows.push(
        Setting::Single,
        wb_toggle_row(
            model,
            "set-single-window",
            s_media::single_window_copy(loc),
            s.single_window,
            None,
            t,
            |this, next| this.app.workbench_mut().set_single_window(next),
        ),
    );
    rows.push(
        Setting::Fit,
        wb_segmented_row(
            model,
            "set-fit-window-to-video",
            s_str::fit_window_to_video_copy(loc),
            &s_str::fit_window_to_video_options(loc),
            s.fit_window_to_video,
            t,
            |this, val| this.app.workbench_mut().set_fit_window_to_video(val),
        ),
    );
    rows.push(
        Setting::Open,
        wb_segmented_row(
            model,
            "set-open-window-size",
            s_str::open_window_size_copy(loc),
            &s_str::open_window_size_options(loc),
            s.open_window_size,
            t,
            |this, val| this.app.workbench_mut().set_open_window_size(val),
        ),
    );
    rows.push(
        Setting::ShotDir,
        setting_row(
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
        ),
    );
    rows.push(
        Setting::Format,
        wb_segmented_row(
            model,
            "set-shot-fmt",
            Setting::Format.label(loc),
            &s_media::screenshot_format_options(),
            s.screenshot_format,
            t,
            |this, val| this.app.workbench_mut().set_screenshot_format(val),
        ),
    );
    let folder = m.app.current_folder_skip().and_then(|(_, rule)| rule);
    if !rows.disclosure(
        model,
        SettingsTarget::Playback(PlaybackView::Advanced),
        &advanced_changes(s, folder),
        t,
        cx,
    ) {
        return;
    }
    rows.section(s_media::video_playback_section(loc), t);
    rows.push(
        Setting::Speed,
        wb_segmented_row(
            model,
            "set-speed-step",
            Setting::Speed.label(loc),
            &s_media::speed_step_options(),
            s.speed_step,
            t,
            |this, val| this.app.workbench_mut().set_speed_step(val),
        ),
    );
    rows.push(
        Setting::Simultaneous,
        wb_toggle_row(
            model,
            "set-simultaneous-playback",
            s_media::simultaneous_playback_copy(loc),
            s.simultaneous_playback,
            None,
            t,
            |this, next| this.app.workbench_mut().set_simultaneous_playback(next),
        ),
    );
    rows.push(
        Setting::Intro,
        folder_skip_controls(true, model, loc, t, cx),
    );
    rows.push(
        Setting::Outro,
        folder_skip_controls(false, model, loc, t, cx),
    );
    rows.push(
        Setting::Decode,
        wb_segmented_row(
            model,
            "set-hwdec",
            Setting::Decode.label(loc),
            &s_media::hwdec_options(loc),
            s.hwdec,
            t,
            |this, val| this.app.set_hwdec(val),
        ),
    );
    rows.section(s_media::video_screenshots_section(loc), t);
    rows.push(
        Setting::ShotSubs,
        wb_toggle_row(
            model,
            "set-shot-subs",
            Setting::ShotSubs.label(loc),
            s.screenshot_subs,
            None,
            t,
            |this, next| this.app.workbench_mut().set_screenshot_subs(next),
        ),
    );
    rows.push(
        Setting::CopyShot,
        wb_toggle_row(
            model,
            "set-shot-copy-clipboard",
            clip_copy,
            s.screenshot_copy_clipboard,
            None,
            t,
            |this, next| this.app.workbench_mut().set_screenshot_copy_clipboard(next),
        ),
    );
    rows.section(loc.pick("鼠标与手势", "Mouse & Gestures"), t);
    let mouse_opts = s_media::mouse_action_options(loc);
    rows.push(
        Setting::Wheel,
        wb_segmented_row(
            model,
            "set-wheel",
            Setting::Wheel.label(loc),
            &s_media::video_wheel_options(loc),
            s.video_wheel,
            t,
            |this, val| this.app.workbench_mut().set_video_wheel(val),
        ),
    );
    rows.push(
        Setting::CtrlWheel,
        wb_segmented_row(
            model,
            "set-ctrl-wheel",
            s_media::ctrl_wheel_copy(loc, IS_MACOS),
            &s_media::ctrl_wheel_options(loc),
            s.ctrl_wheel,
            t,
            |this, val| this.app.workbench_mut().set_ctrl_wheel(val),
        ),
    );
    rows.push(
        Setting::ShiftWheel,
        wb_segmented_row(
            model,
            "set-shift-wheel",
            Setting::ShiftWheel.label(loc),
            &s_media::shift_wheel_options(loc),
            s.shift_wheel,
            t,
            |this, val| this.app.workbench_mut().set_shift_wheel(val),
        ),
    );
    rows.push(
        Setting::Double,
        wb_segmented_row(
            model,
            "set-vid-dbl",
            Setting::Double.label(loc),
            &mouse_opts,
            s.video_double_click,
            t,
            |this, val| this.app.workbench_mut().set_video_double_click(val),
        ),
    );
    rows.push(
        Setting::Middle,
        wb_segmented_row(
            model,
            "set-mid-click",
            Setting::Middle.label(loc),
            &mouse_opts,
            s.middle_click,
            t,
            |this, val| this.app.workbench_mut().set_middle_click(val),
        ),
    );
    rows.push(
        Setting::SideButtons,
        wb_segmented_row(
            model,
            "set-side-btns",
            Setting::SideButtons.label(loc),
            &s_media::side_buttons_options(loc),
            s.side_buttons,
            t,
            |this, val| this.app.workbench_mut().set_side_buttons(val),
        ),
    );
    rows.push(
        Setting::Gestures,
        wb_toggle_row(
            model,
            "set-plugin-gestures",
            s_media::plugin_gestures_copy(loc),
            s.plugin_gestures,
            None,
            t,
            |this, next| this.app.workbench_mut().set_plugin_gestures(next),
        ),
    );
    rows.section(loc.pick("照片", "Photos"), t);
    let (strip_t, strip_h) = s_media::photo_filmstrip_copy(loc);
    rows.push(
        Setting::Photo,
        wb_segmented_row(
            model,
            "set-photo-default",
            Setting::Photo.label(loc),
            &s_media::photo_default_options(loc),
            s.photo_default,
            t,
            |this, val| this.app.workbench_mut().set_photo_default(val),
        ),
    );
    rows.push(
        Setting::PhotoDouble,
        wb_segmented_row(
            model,
            "set-photo-dbl",
            Setting::PhotoDouble.label(loc),
            &s_media::photo_dbl_options(loc),
            s.photo_double_click_actual,
            t,
            |this, val| this.app.workbench_mut().set_photo_double_click_actual(val),
        ),
    );
    rows.push(
        Setting::Strip,
        setting_row(
            strip_t,
            strip_h,
            toggle(
                "set-filmstrip",
                s.photo_filmstrip,
                t,
                None,
                model_listener(model, |this, &next, _, cx| {
                    this.set_filmstrip_preference(next, cx);
                }),
            ),
            t,
        ),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn playback_counts_folder_rules_individually_and_excludes_moved_controls() {
        let mut s = Settings::default();
        assert_eq!(advanced_changes(&s, None), [false; 17]);
        s.video_eq_gamma = 5;
        s.single_window = !s.single_window;
        s.screenshot_subs = !s.screenshot_subs;
        let folder = FolderSkip {
            intro_seconds: 5,
            outro_seconds: 10,
        };
        assert_eq!(
            advanced_changes(&s, Some(folder))
                .into_iter()
                .filter(|v| *v)
                .count(),
            3
        );
        assert_eq!(
            advanced_changes(&s, None)
                .into_iter()
                .filter(|v| *v)
                .count(),
            1
        );
    }

    #[test]
    fn custom_seek_steps_stay_visible_and_distinct_from_nearby_presets() {
        let settings = Settings::parse_conf_text("seek_step = 2.5\n").unwrap();
        let mut wb = iris_app::WorkbenchController::new(settings, Default::default());
        let (_, three) = SEEK_STEPS[0];
        assert_ne!(wb.settings().seek_step, three);
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            for seconds in [2.5, 3.01, 7., 60.] {
                assert!(
                    seek_step_row_copy(loc, seconds)
                        .0
                        .ends_with(&format!(" · {seconds}s"))
                );
            }
            assert_eq!(
                seek_step_row_copy(loc, three).0.as_ref(),
                Setting::Seek.label(loc).0
            );
        }
        assert!(wb.set_seek_step(three).changed);
        assert_eq!(wb.settings().seek_step, 3.);
    }
}
