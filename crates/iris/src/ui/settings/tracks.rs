//! Subtitles & Audio settings tab: subtitle language/scale/position/style,
//! audio downmix/EQ presets, volume boost, pitch correction, and output devices.

use crate::ui::kit::IconSize;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::{PlaybackActionOutcome, WorkbenchDomainChanges};
use iris_core::locale::UiLocale;
use iris_core::player::AudioDevice;
use iris_core::settings::{
    AssOverride, AudioEqPreset, DEFAULT_AUDIO_GAIN_DB, DEFAULT_AUDIO_MIX_DB,
    DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SHADOW_OFFSET, MAX_AUDIO_GAIN_DB,
    MAX_AUDIO_MIX_DB, MAX_SECONDARY_SUB_GAP, MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE,
    MAX_SUB_POS, MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MIN_AUDIO_GAIN_DB, MIN_AUDIO_MIX_DB,
    MIN_SECONDARY_SUB_GAP, MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SCALE,
    MIN_SUB_SHADOW_OFFSET, Settings,
};

use super::super::WindowShell;
use super::super::kit::form::{
    StepAvailability, chip_button, segmented, setting_row, stepper_for, toggle,
};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{ellipsis_text, hbetween, hstack, icon, section_label, vstack};
use super::super::state::{TracksView, settings_keys};
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, ThemeFonts, ThemeTokens};

const SUB_STYLE_GAP_Y: f32 = 6.;
const SUB_FONT_HEADING_MIN_W: f32 = 160.;
const SUB_FONT_FIELD_H: f32 = 28.;
const AUDIO_DEV_PAD_X: f32 = 10.;
const AUDIO_DEV_PAD_Y: f32 = 7.;

const VIEWS: [TracksView; 2] = [TracksView::Subtitles, TracksView::Audio];

impl WindowShell {
    pub(super) fn show_tracks_view(
        &mut self,
        view: TracksView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.tracks_view = view;
        self.blur_modal_form_focus(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
    }
}

use super::wb_listener;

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

fn sub_style_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let has_custom_font = !s.sub_font.is_empty();
    // Highlight Apply only while the field holds an unapplied edit.
    let font_dirty = model
        .read(cx)
        .text_inputs
        .form_fields
        .get(settings_keys::SUB_FONT)
        .is_some_and(|st| st.text().trim() != s.sub_font);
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
        .w_full()
        .pt(px(SPACE_SM))
        .border_t_1()
        .border_color(t.line)
        .child(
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
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                this.set_form_value(settings_keys::SUB_FONT, "");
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
            vstack(SUB_STYLE_GAP_Y)
                .w_full()
                .pb(px(SPACE_MD))
                .border_b_1()
                .border_color(t.line)
                .child(
                    hbetween(SPACE_SM)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(SUB_STYLE_GAP_Y))
                        .child(
                            vstack(2.)
                                .flex_1()
                                .min_w(px(SUB_FONT_HEADING_MIN_W))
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
                                .flex_shrink_0()
                                .max_w_full()
                                .flex_wrap()
                                .child(
                                    chip_button(
                                        "apply-sub-font",
                                        s_str::apply_label(loc),
                                        font_dirty,
                                        t,
                                    )
                                    .on_click(model_listener(
                                        model,
                                        |this, _, _, cx| {
                                            apply_sub_font_field(this, cx);
                                        },
                                    )),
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
                                                this.set_form_value(settings_keys::SUB_FONT, "");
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
                            key: settings_keys::SUB_FONT.into(),
                            seed: Some(font_seed),
                            secret: false,
                            on_enter: Some(Rc::new(|this, w, cx| {
                                apply_sub_font_field(this, cx);
                                this.blur_modal_form_focus(w, cx);
                                this.notify_ui(cx);
                            })),
                        },
                        placeholder: s_media::sub_font_placeholder(loc).into(),
                        height: px(SUB_FONT_FIELD_H),
                        leading_icon: None,
                        borderless: false,
                    },
                    Some(window),
                    cx,
                )),
        )
        .child(setting_row(
            border_t,
            border_h,
            stepper_for(
                "set-sub-border",
                format!("{:.1}", s.sub_border_size),
                StepAvailability::between(
                    s.sub_border_size,
                    MIN_SUB_BORDER_SIZE,
                    MAX_SUB_BORDER_SIZE,
                ),
                (s.sub_border_size - DEFAULT_SUB_BORDER_SIZE).abs() > 0.01,
                loc,
                t,
                cx,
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
                StepAvailability::between(
                    s.sub_shadow_offset,
                    MIN_SUB_SHADOW_OFFSET,
                    MAX_SUB_SHADOW_OFFSET,
                ),
                (s.sub_shadow_offset - DEFAULT_SUB_SHADOW_OFFSET).abs() > 0.01,
                loc,
                t,
                cx,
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
                StepAvailability::between(
                    s.sub_back_opacity,
                    MIN_SUB_BACK_OPACITY,
                    MAX_SUB_BACK_OPACITY,
                ),
                s.sub_back_opacity != DEFAULT_SUB_BACK_OPACITY,
                loc,
                t,
                cx,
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

fn format_db_value(db: f64) -> String {
    if db.abs() < 0.05 {
        "0.0 dB".into()
    } else {
        format!("{db:+.1} dB")
    }
}

fn audio_processing_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let (ch_t, ch_h) = s_media::audio_channels_copy(loc);
    let (pt_t, pt_h) = s_media::audio_passthrough_copy(loc);
    let (norm_t, norm_h) = s_media::audio_normalize_downmix_copy(loc);
    let (lfe_t, lfe_h) = s_media::audio_lfe_downmix_copy(loc);
    let (center_t, center_h) = s_media::audio_center_mix_copy(loc);
    let (surr_t, surr_h) = s_media::audio_surround_mix_copy(loc);
    let (gain_t, gain_h) = s_media::audio_gain_copy(loc);
    let (eq_t, eq_h) = s_media::audio_eq_copy(loc);
    let has_custom_processing = s.audio_normalize_downmix
        || s.audio_lfe_downmix
        || (s.audio_center_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05
        || (s.audio_surround_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05
        || (s.audio_gain_db - DEFAULT_AUDIO_GAIN_DB).abs() >= 0.05
        || s.audio_eq_preset != AudioEqPreset::Flat;

    vstack(10.)
        .w_full()
        .child(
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
        )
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
            pt_t,
            pt_h,
            segmented(
                "set-audio-passthrough",
                &s_media::audio_passthrough_options(loc),
                s.audio_passthrough,
                t,
                model,
                |this, val, _, cx| {
                    let (out, wb) = this.app.set_audio_passthrough(val);
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            norm_t,
            norm_h,
            toggle(
                "set-audio-normalize-downmix",
                s.audio_normalize_downmix,
                t,
                None,
                playback_setting_listener(model, |this| this.app.toggle_audio_normalize_downmix()),
            ),
            t,
        ))
        .child(setting_row(
            lfe_t,
            lfe_h,
            toggle(
                "set-audio-lfe-downmix",
                s.audio_lfe_downmix,
                t,
                None,
                playback_setting_listener(model, |this| this.app.toggle_audio_lfe_downmix()),
            ),
            t,
        ))
        .child(setting_row(
            center_t,
            center_h,
            stepper_for(
                "set-audio-center-mix",
                format_db_value(s.audio_center_mix_db),
                StepAvailability::between(
                    s.audio_center_mix_db,
                    MIN_AUDIO_MIX_DB,
                    MAX_AUDIO_MIX_DB,
                ),
                (s.audio_center_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05,
                loc,
                t,
                cx,
                playback_setting_listener(model, |this| this.app.step_audio_center_mix_db(-0.5)),
                playback_setting_listener(model, |this| this.app.step_audio_center_mix_db(0.5)),
                playback_setting_listener(model, |this| this.app.reset_audio_center_mix_db()),
            ),
            t,
        ))
        .child(setting_row(
            surr_t,
            surr_h,
            stepper_for(
                "set-audio-surround-mix",
                format_db_value(s.audio_surround_mix_db),
                StepAvailability::between(
                    s.audio_surround_mix_db,
                    MIN_AUDIO_MIX_DB,
                    MAX_AUDIO_MIX_DB,
                ),
                (s.audio_surround_mix_db - DEFAULT_AUDIO_MIX_DB).abs() >= 0.05,
                loc,
                t,
                cx,
                playback_setting_listener(model, |this| this.app.step_audio_surround_mix_db(-0.5)),
                playback_setting_listener(model, |this| this.app.step_audio_surround_mix_db(0.5)),
                playback_setting_listener(model, |this| this.app.reset_audio_surround_mix_db()),
            ),
            t,
        ))
        .child(setting_row(
            gain_t,
            gain_h,
            stepper_for(
                "set-audio-gain",
                format_db_value(s.audio_gain_db),
                StepAvailability::between(s.audio_gain_db, MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB),
                (s.audio_gain_db - DEFAULT_AUDIO_GAIN_DB).abs() >= 0.05,
                loc,
                t,
                cx,
                playback_setting_listener(model, |this| this.app.step_audio_gain_db(-0.5)),
                playback_setting_listener(model, |this| this.app.step_audio_gain_db(0.5)),
                playback_setting_listener(model, |this| this.app.reset_audio_gain_db()),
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

fn render_subtitles_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let (slang_t, slang_h) = s_media::sub_lang_copy(loc);
    let (scale_t, scale_h) = s_media::sub_scale_copy(loc);
    let (pos_t, pos_h) = s_media::sub_pos_copy(loc);
    let (secondary_pos_t, secondary_pos_h) = s_media::secondary_sub_pos_copy(loc);
    let (secondary_follow_t, secondary_follow_h) = s_media::secondary_sub_follow_copy(loc);
    let (secondary_gap_t, secondary_gap_h) = s_media::secondary_sub_gap_copy(loc);

    vstack(14.)
        .w_full()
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
                StepAvailability::between(s.sub_scale, MIN_SUB_SCALE, MAX_SUB_SCALE),
                (s.sub_scale - 1.0).abs() > 0.01,
                loc,
                t,
                cx,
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
                StepAvailability::between(s.sub_pos, MIN_SUB_POS, MAX_SUB_POS),
                s.sub_pos != DEFAULT_SUB_POS,
                loc,
                t,
                cx,
                playback_setting_listener(model, |this| this.app.step_sub_pos(-5)),
                playback_setting_listener(model, |this| this.app.step_sub_pos(5)),
                playback_setting_listener(model, |this| this.app.reset_sub_pos()),
            ),
            t,
        ))
        .child(setting_row(
            secondary_follow_t,
            secondary_follow_h,
            segmented(
                "set-secondary-sub-follow",
                &s_media::secondary_sub_follow_options(loc),
                s.secondary_sub_follow_primary,
                t,
                model,
                |this, val, _, cx| {
                    let (out, wb) = this.app.set_secondary_sub_follow_primary(val);
                    this.apply_playback_action(out, cx);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .when(s.secondary_sub_follow_primary, |d| {
            d.child(setting_row(
                secondary_gap_t,
                secondary_gap_h,
                stepper_for(
                    "set-secondary-sub-gap",
                    format!("{}%", s.secondary_sub_gap),
                    StepAvailability::between(
                        s.secondary_sub_gap,
                        MIN_SECONDARY_SUB_GAP,
                        MAX_SECONDARY_SUB_GAP,
                    ),
                    s.secondary_sub_gap != DEFAULT_SECONDARY_SUB_GAP,
                    loc,
                    t,
                    cx,
                    playback_setting_listener(model, |this| this.app.step_secondary_sub_gap(-1)),
                    playback_setting_listener(model, |this| this.app.step_secondary_sub_gap(1)),
                    playback_setting_listener(model, |this| this.app.reset_secondary_sub_gap()),
                ),
                t,
            ))
        })
        .when(!s.secondary_sub_follow_primary, |d| {
            d.child(setting_row(
                secondary_pos_t,
                secondary_pos_h,
                stepper_for(
                    "set-secondary-sub-pos",
                    format!("{}%", s.secondary_sub_pos),
                    StepAvailability::between(s.secondary_sub_pos, MIN_SUB_POS, MAX_SUB_POS),
                    s.secondary_sub_pos != DEFAULT_SECONDARY_SUB_POS,
                    loc,
                    t,
                    cx,
                    playback_setting_listener(model, |this| this.app.step_secondary_sub_pos(-5)),
                    playback_setting_listener(model, |this| this.app.step_secondary_sub_pos(5)),
                    playback_setting_listener(model, |this| this.app.reset_secondary_sub_pos()),
                ),
                t,
            ))
        })
        .child(sub_style_section(model, s, window, loc, t, cx))
        .into_any_element()
}

fn render_audio_page(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let mono_font = ThemeFonts::of(cx).mono;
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
    let (boost_t, boost_h) = s_media::volume_boost_copy(loc);
    let (pitch_t, pitch_h) = s_media::pitch_correction_copy(loc);
    let (dev_t, dev_h) = s_media::audio_device_copy(loc);

    vstack(14.)
        .w_full()
        .child(audio_processing_section(model, s, loc, t, cx))
        .child(setting_row(
            boost_t,
            boost_h,
            toggle(
                "set-vol-boost",
                s.volume_boost,
                t,
                None,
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
                None,
                playback_setting_listener(model, |this| this.app.toggle_audio_pitch_correction()),
            ),
            t,
        ))
        .child(
            vstack(8.)
                .w_full()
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
                    vstack(4.)
                        .w_full()
                        .children(devices.into_iter().enumerate().map(|(di, dev)| {
                            let active = dev.name == cur_dev;
                            let dev_name = dev.name.clone();
                            let desc_toast =
                                super::super::strings::chrome::audio_device_label(loc, &dev, false);
                            let label_txt =
                                super::super::strings::chrome::audio_device_label(loc, &dev, true);
                            hbetween(AUDIO_DEV_PAD_X)
                                .id(("audio-dev-row", di))
                                .w_full()
                                .px(px(AUDIO_DEV_PAD_X))
                                .py(px(AUDIO_DEV_PAD_Y))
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
                                    this.show_toast(
                                        s_media::audio_device_toast(cur, &desc_toast),
                                        cx,
                                    );
                                }))
                                .child(
                                    vstack(1.)
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            hstack(0.).w_full().child(
                                                ellipsis_text(label_txt)
                                                    .flex_1()
                                                    .text_size(t.text_md)
                                                    .text_color(if active {
                                                        t.text
                                                    } else {
                                                        t.text_muted
                                                    }),
                                            ),
                                        )
                                        .when(dev.name != "auto", |d| {
                                            d.child(
                                                hstack(0.).w_full().child(
                                                    ellipsis_text(dev.name)
                                                        .flex_1()
                                                        .font_family(mono_font.clone())
                                                        .text_size(t.text_xs)
                                                        .text_color(t.text_faint),
                                                ),
                                            )
                                        }),
                                )
                                .when(active, |d| {
                                    d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                                })
                        })),
                ),
        )
        .into_any_element()
}

pub(super) fn settings_tracks(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let view = m.overlays.tracks_view;
    let page = match view {
        TracksView::Subtitles => render_subtitles_page(model, s, window, loc, t, cx),
        TracksView::Audio => render_audio_page(model, m, s, loc, t, cx),
    };

    vstack(14.)
        .w_full()
        .child(super::render_sub_view_tabs(
            model,
            super::SubViewTabStrip {
                id_prefix: "tracks-view",
                views: &VIEWS,
                current: view,
                view_ix: |v| v as usize,
                on_select: WindowShell::show_tracks_view,
            },
            |v| s_media::tracks_view_label(loc, v),
            |_| None,
            t,
            cx,
        ))
        .child(page)
}
