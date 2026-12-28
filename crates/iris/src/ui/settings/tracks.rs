//! Subtitles & Audio settings tab: subtitle language/scale/position/style,
//! audio downmix/EQ presets, volume boost, pitch correction, and output devices.

use crate::ui::kit::IconSize;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, prelude::FluentBuilder, px,
};
use iris_app::{PlaybackActionOutcome, WorkbenchDomainChanges};
use iris_core::locale::UiLocale;
use iris_core::player::AudioDevice;
use iris_core::settings::{
    AssOverride, AudioEqPreset, DEFAULT_AUDIO_GAIN_DB, DEFAULT_AUDIO_MIX_DB,
    DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SCALE, DEFAULT_SUB_SHADOW_OFFSET,
    MAX_AUDIO_GAIN_DB, MAX_AUDIO_MIX_DB, MAX_SECONDARY_SUB_GAP, MAX_SUB_BACK_OPACITY,
    MAX_SUB_BORDER_SIZE, MAX_SUB_POS, MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MIN_AUDIO_GAIN_DB,
    MIN_AUDIO_MIX_DB, MIN_SECONDARY_SUB_GAP, MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE,
    MIN_SUB_POS, MIN_SUB_SCALE, MIN_SUB_SHADOW_OFFSET, Settings,
};

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{ellipsis_text, hbetween, hstack, icon, section_label, text_label, vstack};
use super::super::state::{TracksView, settings_keys};
use super::super::strings::settings::{self as s_str, media as s_media};
use super::super::views::model_listener;
use super::{
    font_section_header, font_text_field, pb_segmented_row, pb_stepper_row, pb_toggle_row,
    wb_segmented_row, wb_stepper_row,
};
use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, ThemeFonts, ThemeTokens};

const SUB_STYLE_GAP_Y: f32 = 6.;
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
        self.switch_settings_sub_view(window, cx);
    }
}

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

fn sub_style_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let has_custom_font = !s.sub_font.is_empty();
    let font_dirty = model
        .read(cx)
        .text_inputs
        .form_fields
        .get(settings_keys::SUB_FONT)
        .is_some_and(|st| st.text().trim() != s.sub_font);
    let (border, border_changed) = subtitle_style_value(s.sub_border_size, DEFAULT_SUB_BORDER_SIZE);
    let (shadow, shadow_changed) =
        subtitle_style_value(s.sub_shadow_offset, DEFAULT_SUB_SHADOW_OFFSET);
    let opacity_changed = s.sub_back_opacity != DEFAULT_SUB_BACK_OPACITY;
    let has_custom_style = has_custom_font
        || border_changed
        || shadow_changed
        || opacity_changed
        || s.sub_ass_override != AssOverride::No;
    let font_seed = s.sub_font.clone();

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
        )
        .child(pb_stepper_row(
            model,
            "set-sub-border",
            s_media::sub_border_copy(loc),
            border,
            (s.sub_border_size, MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE),
            border_changed,
            loc,
            t,
            cx,
            |this, dir| this.app.step_sub_border_size(dir as f64 * 0.5),
            |this| this.app.reset_sub_border_size(),
        ))
        .child(pb_stepper_row(
            model,
            "set-sub-shadow",
            s_media::sub_shadow_copy(loc),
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
        ))
        .child(pb_stepper_row(
            model,
            "set-sub-back-opacity",
            s_media::sub_back_opacity_copy(loc),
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
        ))
        .child(pb_segmented_row(
            model,
            "set-sub-ass-override",
            s_media::sub_ass_override_copy(loc),
            &s_media::ass_override_options(loc),
            s.sub_ass_override,
            t,
            |this, val| this.app.set_sub_ass_override(val),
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
        .child(pb_segmented_row(
            model,
            "set-audio-channels",
            s_media::audio_channels_copy(loc),
            &s_media::audio_channels_options(loc),
            s.audio_channels,
            t,
            |this, val| this.app.set_audio_channels(val),
        ))
        .child(pb_segmented_row(
            model,
            "set-audio-passthrough",
            s_media::audio_passthrough_copy(loc),
            &s_media::audio_passthrough_options(loc),
            s.audio_passthrough,
            t,
            |this, val| this.app.set_audio_passthrough(val),
        ))
        .child(pb_toggle_row(
            model,
            "set-audio-normalize-downmix",
            s_media::audio_normalize_downmix_copy(loc),
            s.audio_normalize_downmix,
            t,
            |this, next| this.app.set_audio_normalize_downmix(next),
        ))
        .child(pb_toggle_row(
            model,
            "set-audio-lfe-downmix",
            s_media::audio_lfe_downmix_copy(loc),
            s.audio_lfe_downmix,
            t,
            |this, next| this.app.set_audio_lfe_downmix(next),
        ))
        .child(pb_stepper_row(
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
        ))
        .child(pb_stepper_row(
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
        ))
        .child(pb_stepper_row(
            model,
            "set-audio-gain",
            s_media::audio_gain_copy(loc),
            format_db_value(s.audio_gain_db),
            (s.audio_gain_db, MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB),
            (s.audio_gain_db - DEFAULT_AUDIO_GAIN_DB).abs() >= 0.05,
            loc,
            t,
            cx,
            |this, dir| this.app.step_audio_gain_db(dir as f64 * 0.5),
            |this| this.app.reset_audio_gain_db(),
        ))
        .child(pb_segmented_row(
            model,
            "set-audio-eq",
            s_media::audio_eq_copy(loc),
            &s_media::audio_eq_options(loc),
            s.audio_eq_preset,
            t,
            |this, val| this.app.set_audio_eq_preset(val),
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
    vstack(14.)
        .w_full()
        .child(wb_segmented_row(
            model,
            "set-slang",
            s_media::sub_lang_copy(loc),
            &s_media::sub_lang_options(loc),
            s.sub_lang,
            t,
            |this, val| this.app.set_sub_lang(val),
        ))
        .child(wb_stepper_row(
            model,
            "set-sub-scale",
            s_media::sub_scale_copy(loc),
            format!("{:.2}×", s.sub_scale),
            (s.sub_scale, MIN_SUB_SCALE, MAX_SUB_SCALE),
            s.sub_scale != DEFAULT_SUB_SCALE,
            loc,
            t,
            cx,
            |this, dir| this.app.step_sub_scale(dir as f64 * 0.1),
            |this| this.app.reset_sub_scale(),
        ))
        .child(pb_stepper_row(
            model,
            "set-sub-pos",
            s_media::sub_pos_copy(loc),
            format!("{}%", s.sub_pos),
            (s.sub_pos, MIN_SUB_POS, MAX_SUB_POS),
            s.sub_pos != DEFAULT_SUB_POS,
            loc,
            t,
            cx,
            |this, dir| this.app.step_sub_pos(dir as i64 * 5),
            |this| this.app.reset_sub_pos(),
        ))
        .child(pb_segmented_row(
            model,
            "set-secondary-sub-follow",
            s_media::secondary_sub_follow_copy(loc),
            &s_media::secondary_sub_follow_options(loc),
            s.secondary_sub_follow_primary,
            t,
            |this, val| this.app.set_secondary_sub_follow_primary(val),
        ))
        .when(s.secondary_sub_follow_primary, |d| {
            d.child(pb_stepper_row(
                model,
                "set-secondary-sub-gap",
                s_media::secondary_sub_gap_copy(loc),
                format!("{}%", s.secondary_sub_gap),
                (
                    s.secondary_sub_gap,
                    MIN_SECONDARY_SUB_GAP,
                    MAX_SECONDARY_SUB_GAP,
                ),
                s.secondary_sub_gap != DEFAULT_SECONDARY_SUB_GAP,
                loc,
                t,
                cx,
                |this, dir| this.app.step_secondary_sub_gap(dir as i64),
                |this| this.app.reset_secondary_sub_gap(),
            ))
        })
        .when(!s.secondary_sub_follow_primary, |d| {
            d.child(pb_stepper_row(
                model,
                "set-secondary-sub-pos",
                s_media::secondary_sub_pos_copy(loc),
                format!("{}%", s.secondary_sub_pos),
                (s.secondary_sub_pos, MIN_SUB_POS, MAX_SUB_POS),
                s.secondary_sub_pos != DEFAULT_SECONDARY_SUB_POS,
                loc,
                t,
                cx,
                |this, dir| this.app.step_secondary_sub_pos(dir as i64 * 5),
                |this| this.app.reset_secondary_sub_pos(),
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
    let (dev_t, dev_h) = s_media::audio_device_copy(loc);

    vstack(14.)
        .w_full()
        .child(audio_processing_section(model, s, loc, t, cx))
        .child(pb_toggle_row(
            model,
            "set-vol-boost",
            s_media::volume_boost_copy(loc),
            s.volume_boost,
            t,
            |this, next| this.app.set_volume_boost(next),
        ))
        .child(pb_toggle_row(
            model,
            "set-pitch-corr",
            s_media::pitch_correction_copy(loc),
            s.audio_pitch_correction,
            t,
            |this, next| this.app.set_audio_pitch_correction(next),
        ))
        .child(
            vstack(8.)
                .w_full()
                .child(
                    vstack(2.)
                        .child(text_label(dev_t, t.text_md, t.text))
                        .child(text_label(dev_h, t.text_sm, t.text_faint)),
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
            |v| s_str::tracks_view_label(loc, v),
            |_| None,
            t,
            cx,
        ))
        .child(page)
}

#[cfg(test)]
mod tests {
    use super::subtitle_style_value;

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
