//! Playback & Photo View settings tab split into three sub-pages:
//! `Video` (EOF, seek step, decoding, resume, screenshots), `Gestures`
//! (click/wheel/side-button actions), and `Photo` (view defaults & filmstrip).

use gpui::{
    AnyElement, App, Context, Div, Entity, IntoElement, ParentElement, SharedString, Styled,
    Window, div, prelude::FluentBuilder, px,
};
use iris_app::EqChannel;
use iris_core::locale::UiLocale;
use iris_core::settings::{MAX_VIDEO_EQ, Settings};
use iris_core::store::FolderSkip;

use super::super::WindowShell;
use super::super::kit::form::{
    StepAvailability, chip_button, segmented, setting_row, stepper_box, toggle,
};
use super::super::kit::{hstack, section_label, text_label, vstack};
use super::super::state::PlaybackView;
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use super::{pb_segmented_row, pb_stepper_row, wb_segmented_row, wb_toggle_row};
use crate::platform::IS_MACOS;
use crate::theme::ThemeTokens;

const VIEWS: [PlaybackView; 3] = [
    PlaybackView::Video,
    PlaybackView::Gestures,
    PlaybackView::Photo,
];

const SEEK_STEPS: [(&str, f64); 5] = [
    ("3s", 3.),
    ("5s", 5.),
    ("10s", 10.),
    ("15s", 15.),
    ("30s", 30.),
];

fn seek_step_row_copy(loc: UiLocale, seconds: f64) -> (SharedString, &'static str) {
    let (title, hint) = s_media::seek_step_copy(loc);
    // Presets and settings.conf also accept fractional and non-preset steps.
    let title = if SEEK_STEPS.iter().any(|&(_, step)| step == seconds) {
        title.into()
    } else {
        format!("{title} · {seconds}s").into()
    };
    (title, hint)
}

impl WindowShell {
    pub(super) fn show_playback_view(
        &mut self,
        view: PlaybackView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.playback_view = view;
        self.switch_settings_sub_view(window, cx);
    }
}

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
    let ids = [
        "settings-eq-brightness",
        "settings-eq-contrast",
        "settings-eq-saturation",
        "settings-eq-gamma",
    ];
    let rows =
        EqChannel::ALL
            .into_iter()
            .zip(values)
            .enumerate()
            .map(|(index, (channel, value))| {
                let hint = if value == 0 {
                    s_media::video_equalizer_original_value(loc)
                } else {
                    s_media::video_equalizer_adjusted_value(loc)
                };
                let disp = if value == 0 {
                    "0".into()
                } else {
                    format!("{value:+}")
                };
                pb_stepper_row(
                    model,
                    ids[index],
                    (channel.label(loc), hint),
                    disp,
                    (value, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
                    value != 0,
                    loc,
                    t,
                    cx,
                    move |this, dir| this.app.step_video_eq(channel, dir as i64 * 5),
                    move |this| this.app.set_video_eq(channel, 0),
                )
            });

    vstack(10.)
        .w_full()
        .pt(px(8.))
        .border_t_1()
        .border_color(t.line)
        .child(section_label(s_media::video_equalizer_section(loc), t))
        .child(text_label(
            s_media::video_equalizer_hint(loc),
            t.text_sm,
            t.text_faint,
        ))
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
    let (clip_t, clip_h) = s_media::screenshot_copy_clipboard_copy(loc);
    let clip_copy = (
        clip_t,
        if s.privacy_mode {
            s_media::screenshot_copy_clipboard_privacy_hint(loc)
        } else {
            clip_h
        },
    );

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
        .child(wb_segmented_row(
            model,
            "set-seek-step",
            seek_step_row_copy(loc, s.seek_step),
            &SEEK_STEPS,
            s.seek_step,
            t,
            |this, val| this.app.workbench_mut().set_seek_step(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-speed-step",
            s_media::speed_step_copy(loc),
            &s_media::speed_step_options(),
            s.speed_step,
            t,
            |this, val| this.app.workbench_mut().set_speed_step(val),
        ))
        .child(wb_toggle_row(
            model,
            "set-resume",
            s_media::resume_playback_copy(loc),
            s.resume_playback,
            None,
            t,
            |this, next| this.app.workbench_mut().set_resume_playback(next),
        ))
        .child(wb_toggle_row(
            model,
            "set-single-window",
            s_media::single_window_copy(loc),
            s.single_window,
            None,
            t,
            |this, next| this.app.workbench_mut().set_single_window(next),
        ))
        .child(wb_toggle_row(
            model,
            "set-simultaneous-playback",
            s_media::simultaneous_playback_copy(loc),
            s.simultaneous_playback,
            None,
            t,
            |this, next| this.app.workbench_mut().set_simultaneous_playback(next),
        ))
        .child(wb_toggle_row(
            model,
            "set-hold-right-speed",
            s_media::hold_right_speed_boost_copy(loc, &model.read(cx).hold_seek_key_label()),
            s.hold_right_speed_boost,
            None,
            t,
            |this, next| this.app.workbench_mut().set_hold_right_speed_boost(next),
        ))
        .child(wb_segmented_row(
            model,
            "set-hold-speed-rate",
            s_media::hold_speed_boost_rate_copy(loc),
            &s_media::hold_speed_boost_rate_options(),
            s.hold_speed_boost_rate,
            t,
            |this, val| this.app.workbench_mut().set_hold_speed_boost_rate(val),
        ))
        .child(folder_skip_controls(model, loc, t, cx))
        .child(section_label(s_media::video_decoding_section(loc), t))
        .child(wb_segmented_row(
            model,
            "set-hwdec",
            s_media::hwdec_copy(loc),
            &s_media::hwdec_options(loc),
            s.hwdec,
            t,
            |this, val| this.app.set_hwdec(val),
        ))
        .child(pb_segmented_row(
            model,
            "set-deinterlace",
            s_media::deinterlace_copy(loc),
            &s_media::deinterlace_options(loc),
            s.deinterlace,
            t,
            |this, val| this.app.set_deinterlace(val),
        ))
        .child(video_equalizer_section(model, s, loc, t, cx))
        .child(section_label(s_media::video_screenshots_section(loc), t))
        .child(wb_toggle_row(
            model,
            "set-shot-subs",
            s_media::screenshot_subs_copy(loc),
            s.screenshot_subs,
            None,
            t,
            |this, next| this.app.workbench_mut().set_screenshot_subs(next),
        ))
        .child(wb_toggle_row(
            model,
            "set-shot-copy-clipboard",
            clip_copy,
            s.screenshot_copy_clipboard,
            None,
            t,
            |this, next| this.app.workbench_mut().set_screenshot_copy_clipboard(next),
        ))
        .child(wb_segmented_row(
            model,
            "set-shot-fmt",
            s_media::screenshot_format_copy(loc),
            &s_media::screenshot_format_options(),
            s.screenshot_format,
            t,
            |this, val| this.app.workbench_mut().set_screenshot_format(val),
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
    vstack(14.)
        .w_full()
        .child(wb_toggle_row(
            model,
            "set-click-pause",
            s_media::single_click_pause_copy(loc),
            s.single_click_pause,
            None,
            t,
            |this, next| this.app.workbench_mut().set_single_click_pause(next),
        ))
        .child(wb_toggle_row(
            model,
            "set-plugin-gestures",
            s_media::plugin_gestures_copy(loc),
            s.plugin_gestures,
            None,
            t,
            |this, next| this.app.workbench_mut().set_plugin_gestures(next),
        ))
        .child(wb_segmented_row(
            model,
            "set-wheel",
            s_media::video_wheel_copy(loc),
            &s_media::video_wheel_options(loc),
            s.video_wheel,
            t,
            |this, val| this.app.workbench_mut().set_video_wheel(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-ctrl-wheel",
            s_media::ctrl_wheel_copy(loc, IS_MACOS),
            &s_media::ctrl_wheel_options(loc),
            s.ctrl_wheel,
            t,
            |this, val| this.app.workbench_mut().set_ctrl_wheel(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-shift-wheel",
            s_media::shift_wheel_copy(loc),
            &s_media::shift_wheel_options(loc),
            s.shift_wheel,
            t,
            |this, val| this.app.workbench_mut().set_shift_wheel(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-vid-dbl",
            s_media::video_dbl_copy(loc),
            &mouse_opts,
            s.video_double_click,
            t,
            |this, val| this.app.workbench_mut().set_video_double_click(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-mid-click",
            s_media::middle_click_copy(loc),
            &mouse_opts,
            s.middle_click,
            t,
            |this, val| this.app.workbench_mut().set_middle_click(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-side-btns",
            s_media::side_buttons_copy(loc),
            &s_media::side_buttons_options(loc),
            s.side_buttons,
            t,
            |this, val| this.app.workbench_mut().set_side_buttons(val),
        ))
        .into_any_element()
}

fn render_photo_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let (strip_t, strip_h) = s_media::photo_filmstrip_copy(loc);
    vstack(14.)
        .w_full()
        .child(wb_segmented_row(
            model,
            "set-photo-default",
            s_media::photo_default_copy(loc),
            &s_media::photo_default_options(loc),
            s.photo_default,
            t,
            |this, val| this.app.workbench_mut().set_photo_default(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-photo-dbl",
            s_media::photo_dbl_copy(loc),
            &s_media::photo_dbl_options(loc),
            s.photo_double_click_actual,
            t,
            |this, val| this.app.workbench_mut().set_photo_double_click_actual(val),
        ))
        .child(setting_row(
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
            |v| s_str::playback_view_label(loc, v),
            |_| None,
            t,
            cx,
        ))
        .child(page)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                s_media::seek_step_copy(loc).0
            );
        }
        assert!(wb.set_seek_step(three).changed);
        assert_eq!(wb.settings().seek_step, 3.);
    }
}
