//! Theme, layout and optional window, control and font settings.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Div, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb,
};
use iris_app::PluginThemeOption;
use iris_core::locale::UiLocale;
use iris_core::settings::{Settings, UiSize};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented, setting_row};
use super::super::kit::text_field::FormEnterCallback;
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, text_label, vstack};
use super::super::state::{AppearanceView, settings_keys};
use super::super::strings::chrome::reset_appearance_label;
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use super::{
    Rows, Setting, SettingsTarget, font_section_header, font_text_field, subpage_link,
    wb_listener as workbench_listener, wb_segmented_row, wb_toggle_row,
};

use crate::theme::{
    BUILTIN_THEMES, BuiltinThemeInfo, SPACE_MD, SPACE_XS, ThemeTokens, builtin_theme_id,
    theme_preview_colors,
};

const THEME_ROW_GAP: f32 = 6.;
fn render_theme_card(
    card_ix: usize,
    th: &BuiltinThemeInfo,
    active: bool,
    loc: UiLocale,
    t: ThemeTokens,
    model: &Entity<WindowShell>,
) -> AnyElement {
    let (bg_hex, acc_hex) = theme_preview_colors(th.id);
    let th_copy = *th;
    vstack(5.)
        .id(("theme-card", card_ix))
        .flex_1()
        .min_w(px(86.))
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .on_click(model_listener(model, move |this, _, w, cx| {
            if this.select_theme_id(th_copy.id, Some(w), cx) {
                let loc = this.ui_locale();
                this.show_toast(
                    s_str::theme_switched_toast(loc, th_copy.display_name(loc)),
                    cx,
                );
            }
        }))
        .child(
            div()
                .w_full()
                .h(px(43.))
                .border_1()
                .border_color(if active { t.accent } else { t.line_strong })
                .bg(rgb(bg_hex))
                .flex()
                .items_end()
                .p(px(7.))
                .child(div().w(gpui::relative(0.6)).h(px(4.)).bg(rgb(acc_hex))),
        )
        .child(
            ellipsis_text(th.display_name(loc))
                .w_full()
                .text_center()
                .text_size(t.text_sm)
                .text_color(if active { t.text } else { t.text_dim }),
        )
        .into_any_element()
}

fn bordered_section(t: ThemeTokens) -> Div {
    vstack(8.)
        .w_full()
        .pb(px(SPACE_MD))
        .border_b_1()
        .border_color(t.line)
}

fn is_active_theme(theme_id: &str, th: &BuiltinThemeInfo) -> bool {
    if theme_id.starts_with("plugin:") {
        return false;
    }
    builtin_theme_id(theme_id).unwrap_or("graphite") == th.id
}

fn plugin_theme_chip_id(plugin_id: &str) -> String {
    format!("plugin-theme-chip:{plugin_id}")
}

fn theme_section(
    model: &Entity<WindowShell>,
    theme_id: &str,
    plugin_themes: Vec<PluginThemeOption>,
    has_plugin_theme: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let theme_rows = BUILTIN_THEMES
        .iter()
        .enumerate()
        .map(|(i, th)| render_theme_card(i, th, is_active_theme(theme_id, th), loc, t, model));
    let actions = hstack(6.)
        .flex_shrink_0()
        .max_w_full()
        .flex_wrap()
        .when(has_plugin_theme, |d| {
            d.child(badge_pill(
                s_str::plugin_theme_override_badge(loc),
                true,
                t,
                cx,
            ))
        })
        .child(
            chip_button(
                "reset-appearance-btn",
                reset_appearance_label(loc),
                false,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                this.reset_appearance_from_settings(cx);
            })),
        );
    let active_plugin_id = theme_id.strip_prefix("plugin:");
    bordered_section(t)
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(THEME_ROW_GAP))
                .child(text_label(Setting::Theme.title(loc), t.text_md, t.text))
                .child(actions),
        )
        .child(
            hstack(THEME_ROW_GAP)
                .w_full()
                .flex_wrap()
                .children(theme_rows),
        )
        .when(!plugin_themes.is_empty(), |d| {
            let chips = plugin_themes.into_iter().map(|opt| {
                let active =
                    active_plugin_id.is_some_and(|cur| cur.eq_ignore_ascii_case(&opt.plugin_id));
                let target_id = opt.theme_id;
                let toast_name = opt.display_name.clone();
                chip_button(
                    plugin_theme_chip_id(&opt.plugin_id),
                    opt.display_name,
                    active,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    if this.select_theme_id(&target_id, Some(w), cx) {
                        let cur = this.ui_locale();
                        this.show_toast(s_str::plugin_theme_switched_toast(cur, &toast_name), cx);
                    }
                }))
            });
            d.child(
                vstack(SPACE_XS)
                    .w_full()
                    .pt(px(SPACE_XS))
                    .child(text_label(
                        s_str::enabled_plugin_themes_label(loc),
                        t.text_xs,
                        t.text_faint,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(THEME_ROW_GAP))
                            .children(chips),
                    ),
            )
        })
        .into_any_element()
}

fn apply_custom_font_fields(this: &mut WindowShell, cx: &mut Context<WindowShell>) {
    let ui_raw = this
        .text_inputs
        .form_fields
        .get(settings_keys::UI_FONT)
        .map_or_else(
            || this.settings().ui_font.clone(),
            |st| st.text().to_owned(),
        );
    let mono_raw = this
        .text_inputs
        .form_fields
        .get(settings_keys::MONO_FONT)
        .map_or_else(
            || this.settings().mono_font.clone(),
            |st| st.text().to_owned(),
        );
    let mut wb = this.app.workbench_mut().set_ui_font(&ui_raw);
    wb.merge(this.app.workbench_mut().set_mono_font(&mono_raw));
    let clean_ui = this.settings().ui_font.clone();
    let clean_mono = this.settings().mono_font.clone();
    this.set_form_value(settings_keys::UI_FONT, clean_ui);
    this.set_form_value(settings_keys::MONO_FONT, clean_mono);
    this.apply_workbench_changes(wb, None, cx);
    let cur = this.ui_locale();
    this.show_toast(s_str::fonts_applied_toast(cur), cx);
}

fn ui_size_row(
    model: &Entity<WindowShell>,
    size: UiSize,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let options = UiSize::ALL.map(|v| (crate::ui::strings::presets::ui_size_name(v, loc), v));
    setting_row(
        s_str::ui_size_title(loc),
        "",
        hstack(8.)
            .child(segmented(
                "set-ui-size",
                &options,
                size,
                t,
                model,
                |this, val, _, cx| {
                    let changes = this.app.workbench_mut().set_ui_size(val);
                    this.apply_workbench_changes(changes, None, cx);
                },
            ))
            .when(size != UiSize::Standard, |d| {
                d.child(
                    chip_button("reset-ui-size", s_str::reset_default(loc), false, t).on_click(
                        workbench_listener(model, |this| this.app.workbench_mut().reset_ui_size()),
                    ),
                )
            }),
        t,
    )
    .into_any_element()
}

fn custom_fonts_section(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    s: &Settings,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) {
    let ui_seed = s.ui_font.clone();
    let mono_seed = s.mono_font.clone();
    let has_custom = !ui_seed.is_empty() || !mono_seed.is_empty();
    let fonts_dirty = {
        let fields = &model.read(cx).text_inputs.form_fields;
        fields
            .get(settings_keys::UI_FONT)
            .is_some_and(|st| st.text().trim() != s.ui_font)
            || fields
                .get(settings_keys::MONO_FONT)
                .is_some_and(|st| st.text().trim() != s.mono_font)
    };
    let enter_apply: FormEnterCallback = Rc::new(|this, w, cx| {
        apply_custom_font_fields(this, cx);
        this.blur_modal_form_focus(w, cx);
        this.notify_ui(cx);
    });
    rows.plain(font_section_header(
        model,
        s_str::custom_fonts_copy(loc),
        "apply-fonts-btn",
        s_str::apply_fonts_btn(loc),
        fonts_dirty,
        "reset-fonts-btn",
        has_custom,
        loc,
        t,
        apply_custom_font_fields,
        |this, cx| {
            this.set_form_value(settings_keys::UI_FONT, "");
            this.set_form_value(settings_keys::MONO_FONT, "");
            let mut wb = this.app.workbench_mut().set_ui_font("");
            wb.merge(this.app.workbench_mut().set_mono_font(""));
            this.apply_workbench_changes(wb, None, cx);
            let cur = this.ui_locale();
            this.show_toast(s_str::fonts_reset_toast(cur), cx);
        },
    ));
    for (item, label, id, key, seed, placeholder) in [
        (
            Setting::UiFont,
            s_str::ui_font_label(loc),
            "settings-ui-font",
            settings_keys::UI_FONT,
            ui_seed,
            s_str::ui_font_placeholder(loc),
        ),
        (
            Setting::MonoFont,
            s_str::mono_font_label(loc),
            "settings-mono-font",
            settings_keys::MONO_FONT,
            mono_seed,
            s_str::mono_font_placeholder(loc),
        ),
    ] {
        rows.push(
            item,
            setting_row(
                label,
                "",
                gpui::div().w(px(230.)).max_w_full().child(font_text_field(
                    model,
                    id,
                    key,
                    seed,
                    placeholder,
                    enter_apply.clone(),
                    window,
                    cx,
                )),
                t,
            ),
        );
    }
}
fn advanced_changes(s: &Settings) -> [bool; 9] {
    let d = Settings::default();
    [
        s.always_on_top_mode != d.always_on_top_mode,
        s.music_fit_window != d.music_fit_window,
        s.windowed_edge_hover_sidebar != d.windowed_edge_hover_sidebar,
        s.dock_precision_controls != d.dock_precision_controls,
        s.fullscreen_hide_ms != d.fullscreen_hide_ms,
        s.osd_anchor != d.osd_anchor,
        s.fullscreen_clock != d.fullscreen_clock,
        s.ui_font != d.ui_font,
        s.mono_font != d.mono_font,
    ]
}
pub(super) fn settings_appearance(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let presets = SettingsTarget::Appearance(AppearanceView::Presets);
    if m.settings_target() == presets {
        rows.back(model, presets, loc, t);
        rows.push(
            Setting::Presets,
            super::presets::render_presets_page(model, t, cx),
        );
        return;
    }
    rows.push(
        Setting::Theme,
        theme_section(
            model,
            &s.theme_id,
            m.plugins().selectable_plugin_themes(),
            m.app.active_plugin_theme().is_some(),
            loc,
            t,
            cx,
        ),
    );
    rows.push(Setting::Size, ui_size_row(model, s.ui_size, loc, t));
    let (side_t, side_h) = Setting::Side.label(loc);
    rows.push(
        Setting::Frame,
        wb_segmented_row(
            model,
            "set-window-frame",
            Setting::Frame.label(loc),
            &s_str::window_frame_options(loc),
            s.window_frame,
            t,
            |this, val| this.app.workbench_mut().set_window_frame(val),
        ),
    );
    rows.push(
        Setting::Dock,
        wb_segmented_row(
            model,
            "set-dock-style",
            Setting::Dock.label(loc),
            &s_str::dock_style_options(loc),
            s.dock_style,
            t,
            |this, val| this.app.workbench_mut().set_dock_style(val),
        ),
    );
    rows.push(
        Setting::Timeline,
        wb_segmented_row(
            model,
            "set-timeline-visibility",
            Setting::Timeline.label(loc),
            &s_str::timeline_visibility_options(loc),
            s.timeline_visibility,
            t,
            |this, val| this.app.workbench_mut().set_timeline_visibility(val),
        ),
    );
    rows.push(
        Setting::Curve,
        wb_segmented_row(
            model,
            "set-timeline-curve",
            Setting::Curve.label(loc),
            &s_str::timeline_style_options(loc),
            s.timeline_curve,
            t,
            |this, next| this.app.workbench_mut().set_timeline_curve(next),
        ),
    );
    rows.push(
        Setting::Side,
        setting_row(
            side_t,
            side_h,
            segmented(
                "set-dir-side",
                &s_str::side_options(loc),
                s.directory_side,
                t,
                model,
                |this, val, _, cx| this.set_directory_side(val, cx),
            ),
            t,
        ),
    );
    if rows.disclosure(
        model,
        SettingsTarget::Appearance(AppearanceView::Advanced),
        &advanced_changes(s),
        t,
        cx,
    ) {
        advanced_rows(rows, model, window, loc, t, cx);
    }
    rows.plain(subpage_link(model, presets, loc, t));
}

fn advanced_rows(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) {
    let s = model.read(cx).settings();
    rows.section(loc.pick("窗口", "Window"), t);
    rows.push(
        Setting::Top,
        wb_segmented_row(
            model,
            "set-always-on-top-mode",
            Setting::Top.label(loc),
            &s_str::always_on_top_options(loc),
            s.always_on_top_mode,
            t,
            |this, val| this.app.workbench_mut().set_always_on_top_mode(val),
        ),
    );
    rows.push(
        Setting::Music,
        wb_toggle_row(
            model,
            "set-music-fit-window",
            s_str::music_fit_window_copy(loc),
            s.music_fit_window,
            None,
            t,
            |this, next| this.app.workbench_mut().set_music_fit_window(next),
        ),
    );
    rows.push(
        Setting::Edge,
        wb_toggle_row(
            model,
            "set-windowed-edge-hover-sidebar",
            s_str::windowed_edge_hover_sidebar_copy(loc),
            s.windowed_edge_hover_sidebar,
            None,
            t,
            |this, next| {
                this.app
                    .workbench_mut()
                    .set_windowed_edge_hover_sidebar(next)
            },
        ),
    );
    rows.section(loc.pick("控制栏与提示", "Controls & Notifications"), t);
    rows.push(
        Setting::Precision,
        wb_toggle_row(
            model,
            "set-dock-precision-controls",
            s_str::dock_precision_controls_copy(loc),
            s.dock_precision_controls,
            None,
            t,
            |this, next| this.app.workbench_mut().set_dock_precision_controls(next),
        ),
    );
    rows.push(
        Setting::Hide,
        wb_segmented_row(
            model,
            "set-hide-ms",
            s_str::fullscreen_hide_copy(loc),
            &[("1.5s", 1500), ("2s", 2000), ("3s", 3000), ("5s", 5000)],
            s.fullscreen_hide_ms,
            t,
            |this, val| this.app.workbench_mut().set_fullscreen_hide_ms(val),
        ),
    );
    rows.push(
        Setting::Osd,
        wb_segmented_row(
            model,
            "set-osd-anchor",
            Setting::Osd.label(loc),
            &s_str::osd_anchor_options(loc),
            s.osd_anchor,
            t,
            |this, val| this.app.workbench_mut().set_osd_anchor(val),
        ),
    );
    rows.push(
        Setting::Clock,
        wb_segmented_row(
            model,
            "set-fullscreen-clock",
            Setting::Clock.label(loc),
            &s_str::fullscreen_clock_options(loc),
            s.fullscreen_clock,
            t,
            |this, val| this.app.workbench_mut().set_fullscreen_clock(val),
        ),
    );
    custom_fonts_section(rows, model, s, window, loc, t, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_saved_fonts_and_window_changes_but_excludes_common_settings() {
        let mut s = Settings::default();
        assert_eq!(advanced_changes(&s), [false; 9]);
        s.ui_font = "Test".into();
        s.mono_font = "Fixed".into();
        s.timeline_curve = !s.timeline_curve;
        s.music_fit_window = !s.music_fit_window;
        assert_eq!(advanced_changes(&s).into_iter().filter(|v| *v).count(), 3);
    }

    #[test]
    fn exactly_the_rendered_theme_card_is_marked_active() {
        let active = |id: &str| -> Vec<&str> {
            BUILTIN_THEMES
                .iter()
                .filter(|th| is_active_theme(id, th))
                .map(|th| th.id)
                .collect()
        };
        for th in BUILTIN_THEMES {
            assert_eq!(active(th.id), [th.id]);
        }
        assert_eq!(active("unknown-theme"), ["graphite"]);
        assert!(active("plugin:demo.theme").is_empty());
    }

    #[test]
    fn plugin_theme_chip_ids_follow_plugin_identity() {
        assert_eq!(
            plugin_theme_chip_id("vendor.dark-room"),
            "plugin-theme-chip:vendor.dark-room"
        );
        assert_ne!(
            plugin_theme_chip_id("vendor.dark-room"),
            plugin_theme_chip_id("vendor.daylight")
        );
    }
}
