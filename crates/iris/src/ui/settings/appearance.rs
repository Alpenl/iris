//! Appearance settings tab split into two sub-pages:
//! `Theme & Fonts` (built-in & granted plugin themes, `ResetAppearance`, window frame & dock style,
//! UI font scale, and custom UI/monospace fonts) and `Layout & Overlays` (sidebar dock
//! side/width, OSD position, and controls auto-hide delay).

use crate::ui::kit::IconSize;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Div, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb,
};
use iris_app::PluginThemeOption;
use iris_core::locale::UiLocale;
use iris_core::settings::{MAX_DIRECTORY_WIDTH, MIN_DIRECTORY_WIDTH, Settings, UiSize};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented, setting_row};
use super::super::kit::text_field::FormEnterCallback;
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, icon, text_label, vstack};
use super::super::state::{AppearanceView, settings_keys};
use super::super::strings::chrome::reset_appearance_label;
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use super::{
    font_section_header, font_text_field, wb_listener as workbench_listener, wb_segmented_row,
    wb_stepper_row, wb_toggle_row,
};
use crate::assets::Icon;
use crate::theme::{
    BUILTIN_THEMES, BuiltinThemeInfo, SPACE_MD, SPACE_XS, ThemeTokens, builtin_theme_id,
    theme_preview_colors,
};

const SWATCH_W: f32 = 18.;
const SWATCH_PAD: f32 = 2.;
const SWATCH_ACCENT_DOT: f32 = 5.;
const THEME_CARD_PAD: f32 = 9.;
const THEME_ROW_GAP: f32 = 6.;
const SECTION_HEADING_MIN_W: f32 = 180.;

const VIEWS: [AppearanceView; 3] = [
    AppearanceView::ThemeFonts,
    AppearanceView::LayoutOverlays,
    AppearanceView::Presets,
];

impl WindowShell {
    pub(super) fn show_appearance_view(
        &mut self,
        view: AppearanceView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.appearance_view = view;
        self.switch_settings_sub_view(window, cx);
    }
}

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
    let swatch = div()
        .w(px(SWATCH_W))
        .h(px(SPACE_MD))
        .flex_none()
        .border_1()
        .border_color(t.line_strong)
        .bg(rgb(bg_hex))
        .flex()
        .items_center()
        .justify_end()
        .p(px(SWATCH_PAD))
        .child(div().size(px(SWATCH_ACCENT_DOT)).bg(rgb(acc_hex)));

    div()
        .id(("theme-card", card_ix))
        .flex_1()
        .min_w_0()
        .p(px(THEME_CARD_PAD))
        .flex()
        .flex_col()
        .gap(px(SPACE_XS))
        .rounded(t.radius_md)
        .cursor_pointer()
        .bg(if active { t.selected } else { t.window_bg })
        .border_1()
        .border_color(if active { t.accent } else { t.line })
        .hover(|st| st.bg(t.hover))
        .on_click(model_listener(model, move |this, _, w, cx| {
            if this.select_theme_id(th_copy.id, Some(w), cx) {
                let cur = this.ui_locale();
                this.show_toast(
                    s_str::theme_switched_toast(cur, th_copy.display_name(cur)),
                    cx,
                );
            }
        }))
        .child(
            hbetween(THEME_ROW_GAP)
                .w_full()
                .child(
                    hstack(THEME_ROW_GAP)
                        .flex_1()
                        .min_w_0()
                        .child(swatch)
                        .child(
                            ellipsis_text(th.display_name(loc))
                                .flex_1()
                                .text_size(t.text_md)
                                .text_color(t.text),
                        ),
                )
                .when(active, |d| {
                    d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                }),
        )
        .child(
            hstack(0.).w_full().child(
                ellipsis_text(th.display_description(loc))
                    .flex_1()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint),
            ),
        )
        .into_any_element()
}

fn section_heading(title: &'static str, hint: &'static str, t: ThemeTokens) -> Div {
    vstack(2.)
        .flex_1()
        .min_w(px(SECTION_HEADING_MIN_W))
        .child(text_label(title, t.text_md, t.text))
        .child(text_label(hint, t.text_sm, t.text_faint))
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
    let theme_rows = BUILTIN_THEMES.chunks(2).enumerate().map(|(ri, pair)| {
        let cards = pair.iter().enumerate().map(|(ci, th)| {
            render_theme_card(
                ri * 2 + ci,
                th,
                is_active_theme(theme_id, th),
                loc,
                t,
                model,
            )
        });
        div().w_full().flex().gap(px(THEME_ROW_GAP)).children(cards)
    });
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
                .child(section_heading(
                    s_str::theme_section_title(loc),
                    s_str::theme_section_hint(loc),
                    t,
                ))
                .child(actions),
        )
        .child(vstack(6.).w_full().children(theme_rows))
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

fn window_layout_section(
    model: &Entity<WindowShell>,
    settings: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    bordered_section(t)
        .child(
            vstack(2.)
                .child(
                    hstack(6.)
                        .child(icon(Icon::Layers, IconSize::Sm, t.accent, t))
                        .child(text_label(
                            s_str::window_layout_section_title(loc),
                            t.text_md,
                            t.text,
                        )),
                )
                .child(text_label(
                    s_str::window_layout_section_hint(loc),
                    t.text_sm,
                    t.text_faint,
                )),
        )
        .child(wb_segmented_row(
            model,
            "set-window-frame",
            (s_str::window_frame_label(loc), ""),
            &s_str::window_frame_options(loc),
            settings.window_frame,
            t,
            |this, val| this.app.workbench_mut().set_window_frame(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-dock-style",
            (s_str::dock_style_label(loc), ""),
            &s_str::dock_style_options(loc),
            settings.dock_style,
            t,
            |this, val| this.app.workbench_mut().set_dock_style(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-timeline-visibility",
            s_str::timeline_visibility_copy(loc),
            &s_str::timeline_visibility_options(loc),
            settings.timeline_visibility,
            t,
            |this, val| this.app.workbench_mut().set_timeline_visibility(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-timeline-curve",
            s_str::timeline_curve_copy(loc),
            &s_str::timeline_style_options(loc),
            settings.timeline_curve,
            t,
            |this, next| this.app.workbench_mut().set_timeline_curve(next),
        ))
        .child(wb_segmented_row(
            model,
            "set-always-on-top-mode",
            s_str::always_on_top_copy(loc),
            &s_str::always_on_top_options(loc),
            settings.always_on_top_mode,
            t,
            |this, val| this.app.workbench_mut().set_always_on_top_mode(val),
        ))
        .child(wb_toggle_row(
            model,
            "set-dock-precision-controls",
            s_str::dock_precision_controls_copy(loc),
            settings.dock_precision_controls,
            None,
            t,
            |this, next| this.app.workbench_mut().set_dock_precision_controls(next),
        ))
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
        s_str::ui_size_detail(loc, f32::from(t.text_md), f32::from(t.icon_md)),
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

// The viewport can cap a manual width without changing the user's preference.
fn sidebar_width_for_edit(settings: &Settings, live: f32) -> f32 {
    if settings.directory_width_auto {
        live
    } else {
        settings.directory_width
    }
}

fn render_layout_overlays_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let width = sidebar_width_for_edit(s, model.read(cx).effective_sidebar_width());
    let width_display = if s.directory_width_auto {
        format!("{} ({width:.0} px)", s_str::sidebar_width_auto_label(loc))
    } else {
        format!("{width:.0} px")
    };
    let (side_t, side_h) = s_str::sidebar_side_copy(loc);
    vstack(14.)
        .w_full()
        .child(wb_segmented_row(
            model,
            "set-fit-window-to-video",
            s_str::fit_window_to_video_copy(loc),
            &s_str::fit_window_to_video_options(loc),
            s.fit_window_to_video,
            t,
            |this, val| this.app.workbench_mut().set_fit_window_to_video(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-open-window-size",
            s_str::open_window_size_copy(loc),
            &s_str::open_window_size_options(loc),
            s.open_window_size,
            t,
            |this, val| this.app.workbench_mut().set_open_window_size(val),
        ))
        .child(wb_toggle_row(
            model,
            "set-music-fit-window",
            s_str::music_fit_window_copy(loc),
            s.music_fit_window,
            None,
            t,
            |this, next| this.app.workbench_mut().set_music_fit_window(next),
        ))
        .child(setting_row(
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
        ))
        .child(wb_toggle_row(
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
        ))
        .child(wb_stepper_row(
            model,
            "set-dir-width",
            s_str::sidebar_width_copy(loc),
            width_display,
            (width, MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH),
            !s.directory_width_auto,
            loc,
            t,
            cx,
            |this, dir| {
                let cur = sidebar_width_for_edit(this.settings(), this.effective_sidebar_width());
                this.app
                    .workbench_mut()
                    .step_directory_width_from(cur, dir as f32 * 20.)
            },
            |this| this.app.workbench_mut().reset_directory_width_auto(),
        ))
        .child(wb_segmented_row(
            model,
            "set-sidebar-row-density",
            s_str::sidebar_row_density_copy(loc),
            &s_str::sidebar_row_density_options(loc),
            s.sidebar_row_density,
            t,
            |this, val| this.app.workbench_mut().set_sidebar_row_density(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-fullscreen-clock",
            s_str::fullscreen_clock_copy(loc),
            &s_str::fullscreen_clock_options(loc),
            s.fullscreen_clock,
            t,
            |this, val| this.app.workbench_mut().set_fullscreen_clock(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-osd-anchor",
            s_str::osd_anchor_copy(loc),
            &s_str::osd_anchor_options(loc),
            s.osd_anchor,
            t,
            |this, val| this.app.workbench_mut().set_osd_anchor(val),
        ))
        .child(wb_segmented_row(
            model,
            "set-hide-ms",
            s_str::fullscreen_hide_copy(loc),
            &[("1.5s", 1500), ("2s", 2000), ("3s", 3000), ("5s", 5000)],
            s.fullscreen_hide_ms,
            t,
            |this, val| this.app.workbench_mut().set_fullscreen_hide_ms(val),
        ))
        .into_any_element()
}

fn custom_fonts_section(
    model: &Entity<WindowShell>,
    s: &Settings,
    window: &Window,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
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
    let labeled_font_field = |label: &'static str,
                              id: &'static str,
                              key: &'static str,
                              seed: String,
                              placeholder: &'static str| {
        vstack(SPACE_XS)
            .flex_1()
            .min_w(px(SECTION_HEADING_MIN_W))
            .child(text_label(label, t.text_xs, t.text_dim))
            .child(font_text_field(
                model,
                id,
                key,
                seed,
                placeholder,
                enter_apply.clone(),
                window,
                cx,
            ))
    };

    vstack(8.)
        .w_full()
        .child(font_section_header(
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
        ))
        .child(
            hstack(8.)
                .w_full()
                .flex_wrap()
                .child(labeled_font_field(
                    s_str::ui_font_label(loc),
                    "settings-ui-font",
                    settings_keys::UI_FONT,
                    ui_seed,
                    s_str::ui_font_placeholder(loc),
                ))
                .child(labeled_font_field(
                    s_str::mono_font_label(loc),
                    "settings-mono-font",
                    settings_keys::MONO_FONT,
                    mono_seed,
                    s_str::mono_font_placeholder(loc),
                )),
        )
        .into_any_element()
}

pub(super) fn settings_appearance(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let s = m.settings();
    let view = m.overlays.appearance_view;
    let page = match view {
        AppearanceView::ThemeFonts => {
            let has_plugin_theme = m.app.active_plugin_theme().is_some();
            let plugin_themes = m.plugins().selectable_plugin_themes();
            vstack(14.)
                .w_full()
                .child(ui_size_row(model, s.ui_size, loc, t))
                .child(theme_section(
                    model,
                    &s.theme_id,
                    plugin_themes,
                    has_plugin_theme,
                    loc,
                    t,
                    cx,
                ))
                .child(window_layout_section(model, s, loc, t))
                .child(custom_fonts_section(model, s, window, loc, t, cx))
                .into_any_element()
        }
        AppearanceView::LayoutOverlays => render_layout_overlays_page(model, s, loc, t, cx),
        AppearanceView::Presets => super::presets::render_presets_page(model, t, cx),
    };

    vstack(14.)
        .w_full()
        .child(super::render_sub_view_tabs(
            model,
            super::SubViewTabStrip {
                id_prefix: "appearance-view",
                views: &VIEWS,
                current: view,
                view_ix: |v| v as usize,
                on_select: WindowShell::show_appearance_view,
            },
            |v| s_str::appearance_view_label(loc, v),
            |_| None,
            t,
            cx,
        ))
        .child(page)
}

#[cfg(test)]
mod tests {
    use super::{
        BUILTIN_THEMES, Settings, is_active_theme, plugin_theme_chip_id, sidebar_width_for_edit,
    };

    #[test]
    fn sidebar_steps_edit_the_preference_even_when_the_window_caps_it() {
        let mut wb = iris_app::WorkbenchController::new(Settings::default(), Default::default());
        let cap = iris_app::max_sidebar_width(1000., false);
        assert_eq!(cap, 330.);
        wb.set_directory_width(500.);
        let width = sidebar_width_for_edit(wb.settings(), cap);
        assert_eq!(width, 500.);
        wb.step_directory_width_from(width, 20.);
        assert_eq!(sidebar_width_for_edit(wb.settings(), cap), 520.);

        wb.reset_directory_width_auto();
        let narrow = iris_app::max_sidebar_width(240., true);
        assert_eq!(sidebar_width_for_edit(wb.settings(), narrow), 180.);
        wb.step_directory_width_from(narrow, 20.);
        assert!(!wb.settings().directory_width_auto);
        assert_eq!(sidebar_width_for_edit(wb.settings(), narrow), 216.);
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
