//! Subtitle defaults and advanced subtitle, audio and downmix settings.
use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{hbetween, section_label, text_label, vstack};
use super::super::state::{TracksView, settings_keys};
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use super::{
    Rows, Setting, SettingsTarget, font_section_header, font_text_field, pb_segmented_row,
    pb_stepper_row, pb_toggle_row, wb_segmented_row,
};
use crate::theme::{SPACE_MD, SPACE_SM, ThemeTokens};
use gpui::{App, Context, Entity, ParentElement, Styled, Window, prelude::FluentBuilder, px};
use iris_app::{PlaybackActionOutcome, WorkbenchDomainChanges};
use iris_core::settings::{
    AudioEqPreset, DEFAULT_AUDIO_GAIN_DB, DEFAULT_AUDIO_MIX_DB, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_SHADOW_OFFSET, MAX_AUDIO_GAIN_DB, MAX_AUDIO_MIX_DB,
    MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_SHADOW_OFFSET, MIN_AUDIO_GAIN_DB,
    MIN_AUDIO_MIX_DB, MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_SHADOW_OFFSET, Settings,
};
use std::rc::Rc;
const SUB_STYLE_GAP_Y: f32 = 6.;
fn playback_setting_listener<E: 'static>(
    model: &Entity<WindowShell>,
    mutate: impl Fn(&mut WindowShell) -> (PlaybackActionOutcome, WorkbenchDomainChanges) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, w, cx| {
        let (out, wb) = mutate(this);
        this.apply_playback_action(out, cx);
        this.apply_workbench_changes(wb, Some(w), cx);
    })
}

fn apply_sub_font_field(this: &mut WindowShell, cx: &mut Context<WindowShell>) {
    let raw = this
        .text_inputs
        .form_fields
        .get(settings_keys::SUB_FONT)
        .map_or_else(
            || this.settings().sub_font.clone(),
            |st| st.text().to_owned(),
        );
    let (out, wb) = this.app.set_sub_font(&raw);
    let clean = this.settings().sub_font.clone();
    this.set_form_value(settings_keys::SUB_FONT, clean);
    this.apply_playback_action(out, cx);
    this.apply_workbench_changes(wb, None, cx);
    let loc = this.ui_locale();
    this.show_toast(s_media::sub_font_applied_toast(loc), cx);
}

fn subtitle_style_value(value: f64, default: f64) -> (String, bool) {
    let mut text = format!("{value:.2}");
    if text.ends_with('0') {
        text.pop();
    }
    (text, value != default)
}

fn advanced_changes(s: &Settings) -> [bool; 11] {
    let d = Settings::default();
    [
        s.sub_border_size != d.sub_border_size,
        s.sub_shadow_offset != d.sub_shadow_offset,
        s.sub_back_opacity != d.sub_back_opacity,
        s.sub_ass_override != d.sub_ass_override,
        s.audio_passthrough != d.audio_passthrough,
        s.audio_pitch_correction != d.audio_pitch_correction,
        s.audio_gain_db != d.audio_gain_db,
        s.audio_normalize_downmix != d.audio_normalize_downmix,
        s.audio_lfe_downmix != d.audio_lfe_downmix,
        s.audio_center_mix_db != d.audio_center_mix_db,
        s.audio_surround_mix_db != d.audio_surround_mix_db,
    ]
}
pub(super) fn settings_tracks(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    rows.push(
        Setting::Lang,
        wb_segmented_row(
            model,
            "set-slang",
            Setting::Lang.label(loc),
            &s_media::sub_lang_options(loc),
            s.sub_lang,
            t,
            |this, val| this.app.set_sub_lang(val),
        ),
    );
    let has_custom_font = !s.sub_font.is_empty();
    let font_dirty = model
        .read(cx)
        .text_inputs
        .form_fields
        .get(settings_keys::SUB_FONT)
        .is_some_and(|st| st.text().trim() != s.sub_font);
    let font_seed = s.sub_font.clone();
    rows.push(
        Setting::SubFont,
        vstack(SUB_STYLE_GAP_Y)
            .w_full()
            .pb(px(SPACE_MD))
            .border_b_1()
            .border_color(t.line)
            .child(font_section_header(
                model,
                s_media::sub_font_copy(loc),
                "apply-sub-font",
                s_str::apply_label(loc),
                font_dirty,
                "reset-sub-font",
                has_custom_font,
                loc,
                t,
                apply_sub_font_field,
                |this, cx| {
                    this.set_form_value(settings_keys::SUB_FONT, "");
                    let (out, wb) = this.app.set_sub_font("");
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                    let cur = this.ui_locale();
                    this.show_toast(s_media::sub_font_reset_toast(cur), cx);
                },
            ))
            .child(font_text_field(
                model,
                "settings-sub-font",
                settings_keys::SUB_FONT,
                font_seed,
                s_media::sub_font_placeholder(loc),
                Rc::new(|this, w, cx| {
                    apply_sub_font_field(this, cx);
                    this.blur_modal_form_focus(w, cx);
                    this.notify_ui(cx);
                }),
                window,
                cx,
            )),
    );
    let panel_hint=loc.pick(
        "播放时，在字幕和音轨面板调整字号、位置、第二字幕、声道和输出设备。",
        "During playback, use Subtitles and Audio for size, position, second subtitles, channels and output devices.",
    );
    rows.plain(text_label(panel_hint, t.text_sm, t.text_muted));
    if !rows.disclosure(
        model,
        SettingsTarget::Tracks(TracksView::Advanced),
        &advanced_changes(s),
        t,
        cx,
    ) {
        return;
    }
    let (border, border_changed) = subtitle_style_value(s.sub_border_size, DEFAULT_SUB_BORDER_SIZE);
    let (shadow, shadow_changed) =
        subtitle_style_value(s.sub_shadow_offset, DEFAULT_SUB_SHADOW_OFFSET);
    let opacity_changed = s.sub_back_opacity != DEFAULT_SUB_BACK_OPACITY;
    let has_custom_style = has_custom_font
        || border_changed
        || shadow_changed
        || opacity_changed
        || s.sub_ass_override != Settings::default().sub_ass_override;
    rows.plain(
        hbetween(SPACE_SM)
            .w_full()
            .flex_wrap()
            .gap_y(px(SUB_STYLE_GAP_Y))
            .child(
                section_label(s_media::sub_style_section_label(loc), t)
                    .flex_1()
                    .min_w_0(),
            )
            .when(has_custom_style, |d| {
                d.child(
                    chip_button(
                        "reset-sub-style-all",
                        s_media::reset_sub_style_all_btn(loc),
                        false,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.set_form_value(settings_keys::SUB_FONT, "");
                        let (out, wb) = this.app.reset_sub_style();
                        this.apply_playback_action(out, cx);
                        this.apply_workbench_changes(wb, None, cx);
                        let cur = this.ui_locale();
                        this.show_toast(s_media::sub_style_reset_toast(cur), cx);
                    })),
                )
            }),
    );
    rows.push(
        Setting::Border,
        pb_stepper_row(
            model,
            "set-sub-border",
            Setting::Border.label(loc),
            border,
            (s.sub_border_size, MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE),
            border_changed,
            loc,
            t,
            cx,
            |this, dir| this.app.step_sub_border_size(dir as f64 * 0.5),
            |this| this.app.reset_sub_border_size(),
        ),
    );
    rows.push(
        Setting::Shadow,
        pb_stepper_row(
            model,
            "set-sub-shadow",
            Setting::Shadow.label(loc),
            shadow,
            (
                s.sub_shadow_offset,
                MIN_SUB_SHADOW_OFFSET,
                MAX_SUB_SHADOW_OFFSET,
            ),
            shadow_changed,
            loc,
            t,
            cx,
            |this, dir| this.app.step_sub_shadow_offset(dir as f64 * 0.5),
            |this| this.app.reset_sub_shadow_offset(),
        ),
    );
    rows.push(
        Setting::Opacity,
        pb_stepper_row(
            model,
            "set-sub-back-opacity",
            Setting::Opacity.label(loc),
            format!("{}%", s.sub_back_opacity),
            (
                s.sub_back_opacity,
                MIN_SUB_BACK_OPACITY,
                MAX_SUB_BACK_OPACITY,
            ),
            opacity_changed,
            loc,
            t,
            cx,
            |this, dir| this.app.step_sub_back_opacity(dir as i16 * 10),
            |this| this.app.reset_sub_back_opacity(),
        ),
    );
    rows.push(
        Setting::Ass,
        pb_segmented_row(
            model,
            "set-sub-ass-override",
            s_media::sub_ass_override_copy(loc),
            &s_media::ass_override_options(loc),
            s.sub_ass_override,
            t,
            |this, val| this.app.set_sub_ass_override(val),
        ),
    );
    let has_custom_processing = s.audio_normalize_downmix
        || s.audio_lfe_downmix
        || (s.audio_center_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05
        || (s.audio_surround_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05
        || (s.audio_gain_db - DEFAULT_AUDIO_GAIN_DB).abs() >= 0.05
        || s.audio_eq_preset != AudioEqPreset::Flat;

    rows.plain(
        hbetween(SPACE_SM)
            .w_full()
            .flex_wrap()
            .gap_y(px(SUB_STYLE_GAP_Y))
            .child(
                section_label(s_media::audio_processing_section(loc), t)
                    .flex_1()
                    .min_w_0(),
            )
            .when(has_custom_processing, |d| {
                d.child(
                    chip_button(
                        "reset-audio-processing",
                        s_media::reset_audio_processing_btn(loc),
                        false,
                        t,
                    )
                    .on_click(playback_setting_listener(model, |this| {
                        this.app.reset_audio_processing()
                    })),
                )
            }),
    );
    rows.push(
        Setting::Passthrough,
        pb_segmented_row(
            model,
            "set-audio-passthrough",
            s_media::audio_passthrough_copy(loc),
            &s_media::audio_passthrough_options(loc),
            s.audio_passthrough,
            t,
            |this, val| this.app.set_audio_passthrough(val),
        ),
    );
    rows.push(
        Setting::Pitch,
        pb_toggle_row(
            model,
            "set-pitch-corr",
            Setting::Pitch.label(loc),
            s.audio_pitch_correction,
            t,
            |this, next| this.app.set_audio_pitch_correction(next),
        ),
    );
    rows.push(
        Setting::Gain,
        pb_stepper_row(
            model,
            "set-audio-gain",
            Setting::Gain.label(loc),
            format_db_value(s.audio_gain_db),
            (s.audio_gain_db, MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB),
            (s.audio_gain_db - DEFAULT_AUDIO_GAIN_DB).abs() >= 0.05,
            loc,
            t,
            cx,
            |this, dir| this.app.step_audio_gain_db(dir as f64 * 0.5),
            |this| this.app.reset_audio_gain_db(),
        ),
    );
    rows.section(loc.pick("多声道转立体声", "Downmix to Stereo"), t);
    rows.push(
        Setting::Normalize,
        pb_toggle_row(
            model,
            "set-audio-normalize-downmix",
            s_media::audio_normalize_downmix_copy(loc),
            s.audio_normalize_downmix,
            t,
            |this, next| this.app.set_audio_normalize_downmix(next),
        ),
    );
    rows.push(
        Setting::Bass,
        pb_toggle_row(
            model,
            "set-audio-lfe-downmix",
            s_media::audio_lfe_downmix_copy(loc),
            s.audio_lfe_downmix,
            t,
            |this, next| this.app.set_audio_lfe_downmix(next),
        ),
    );
    rows.push(
        Setting::Center,
        pb_stepper_row(
            model,
            "set-audio-center-mix",
            s_media::audio_center_mix_copy(loc),
            format_db_value(s.audio_center_mix_db),
            (s.audio_center_mix_db, MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB),
            (s.audio_center_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05,
            loc,
            t,
            cx,
            |this, dir| this.app.step_audio_center_mix_db(dir as f64 * 0.5),
            |this| this.app.reset_audio_center_mix_db(),
        ),
    );
    rows.push(
        Setting::Surround,
        pb_stepper_row(
            model,
            "set-audio-surround-mix",
            s_media::audio_surround_mix_copy(loc),
            format_db_value(s.audio_surround_mix_db),
            (s.audio_surround_mix_db, MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB),
            (s.audio_surround_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05,
            loc,
            t,
            cx,
            |this, dir| this.app.step_audio_surround_mix_db(dir as f64 * 0.5),
            |this| this.app.reset_audio_surround_mix_db(),
        ),
    );
}
fn format_db_value(db: f64) -> String {
    if db.abs() < 0.05 {
        "0.0 dB".into()
    } else {
        format!("{db:+.1} dB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn advanced_count_excludes_subtitle_font_and_playback_panel_choices() {
        let mut s = Settings::default();
        assert_eq!(advanced_changes(&s), [false; 11]);
        s.sub_font = "Test".into();
        s.volume_boost = !s.volume_boost;
        s.sub_border_size += 0.01;
        s.audio_pitch_correction = !s.audio_pitch_correction;
        assert_eq!(advanced_changes(&s).into_iter().filter(|v| *v).count(), 2);
    }

    #[test]
    fn subtitle_style_displays_and_resets_hundredth_steps() {
        for (value, default, text, changed) in [
            (3., 3., "3.0", false),
            (3.01, 3., "3.01", true),
            (2.99, 3., "2.99", true),
            (0.01, 0., "0.01", true),
            (0.1 + 0.2, 0., "0.3", true),
        ] {
            assert_eq!(subtitle_style_value(value, default), (text.into(), changed));
        }
    }
}
