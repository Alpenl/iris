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
use iris_core::settings::{
    MAX_DIRECTORY_WIDTH, MIN_DIRECTORY_WIDTH, Settings, TimelineVisibility, UiSize,
};

use super::super::WindowShell;
use super::super::kit::form::{
    StepAvailability, chip_button, segmented, setting_row, stepper_for, toggle,
};
use super::super::kit::text_field::{
    FormEnterCallback, TextFieldKind, TextFieldSpec, render_text_field,
};
use super::super::kit::{badge_pill, ellipsis_text, hbetween, hstack, icon, vstack};
use super::super::state::{AppearanceView, settings_keys};
use super::super::strings::chrome::reset_appearance_label;
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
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
const FONT_FIELD_H: f32 = 28.;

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
        self.blur_modal_form_focus(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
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

use super::wb_listener as workbench_listener;

fn section_heading(title: &'static str, hint: &'static str, t: ThemeTokens) -> Div {
    vstack(2.)
        .flex_1()
        .min_w(px(SECTION_HEADING_MIN_W))
        .child(div().text_size(t.text_md).text_color(t.text).child(title))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(hint),
        )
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
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_str::enabled_plugin_themes_label(loc)),
                    )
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
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(s_str::window_layout_section_title(loc)),
                        ),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint)
                        .child(s_str::window_layout_section_hint(loc)),
                ),
        )
        .child(setting_row(
            s_str::window_frame_label(loc),
            "",
            segmented(
                "set-window-frame",
                &s_str::window_frame_options(loc),
                settings.window_frame,
                t,
                model,
                |this, val, w, cx| this.set_window_frame_pref(val, Some(w), cx),
            ),
            t,
        ))
        .child(setting_row(
            s_str::dock_style_label(loc),
            "",
            segmented(
                "set-dock-style",
                &s_str::dock_style_options(loc),
                settings.dock_style,
                t,
                model,
                |this, val, w, cx| this.set_dock_style_pref(val, Some(w), cx),
            ),
            t,
        ))
        .child(setting_row(
            s_str::timeline_visibility_label(loc),
            s_str::timeline_visibility_hint(loc),
            segmented(
                "set-timeline-visibility",
                &s_str::timeline_visibility_options(loc),
                settings.timeline_visibility,
                t,
                model,
                |this, val, w, cx| this.set_timeline_visibility_pref(val, Some(w), cx),
            ),
            t,
        ))
        .child(setting_row(
            s_str::timeline_curve_label(loc),
            s_str::timeline_curve_hint(loc),
            toggle(
                "set-timeline-curve",
                settings.timeline_curve,
                t,
                (settings.timeline_visibility == TimelineVisibility::Never)
                    .then(|| s_str::timeline_curve_hidden_reason(loc).into()),
                model_listener(model, |this, next: &bool, w, cx| {
                    this.set_timeline_curve_pref(*next, Some(w), cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            s_str::always_on_top_label(loc),
            s_str::always_on_top_hint(loc),
            segmented(
                "set-always-on-top-mode",
                &s_str::always_on_top_options(loc),
                settings.always_on_top_mode,
                t,
                model,
                |this, val, w, cx| this.set_always_on_top_mode_pref(val, Some(w), cx),
            ),
            t,
        ))
        .child(setting_row(
            s_str::dock_precision_controls_label(loc),
            s_str::dock_precision_controls_hint(loc),
            toggle(
                "set-dock-precision-controls",
                settings.dock_precision_controls,
                t,
                None,
                model_listener(model, |this, next: &bool, w, cx| {
                    this.set_dock_precision_controls_pref(*next, Some(w), cx);
                }),
            ),
            t,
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

fn render_layout_overlays_page(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let eff_w = model.read(cx).effective_sidebar_width();
    let width_display = if s.directory_width_auto {
        format!("{} ({eff_w:.0} px)", s_str::sidebar_width_auto_label(loc))
    } else {
        format!("{:.0} px", s.directory_width)
    };
    vstack(14.)
        .w_full()
        .child(setting_row(
            s_str::fit_window_to_video_title(loc),
            s_str::fit_window_to_video_hint(loc),
            segmented(
                "set-fit-window-to-video",
                &s_str::fit_window_to_video_options(loc),
                s.fit_window_to_video,
                t,
                model,
                |this, val, w, cx| this.set_fit_window_to_video_pref(val, Some(w), cx),
            ),
            t,
        ))
        .child(setting_row(
            s_str::open_window_size_title(loc),
            s_str::open_window_size_hint(loc),
            segmented(
                "set-open-window-size",
                &s_str::open_window_size_options(loc),
                s.open_window_size,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.set_open_window_size(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            s_str::music_fit_window_title(loc),
            s_str::music_fit_window_hint(loc),
            toggle(
                "set-music-fit-window",
                s.music_fit_window,
                t,
                None,
                model_listener(model, |this, next: &bool, w, cx| {
                    this.set_music_fit_window_pref(*next, Some(w), cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            s_str::sidebar_side_title(loc),
            s_str::sidebar_side_hint(loc),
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
        .child(setting_row(
            s_str::windowed_edge_hover_sidebar_title(loc),
            s_str::windowed_edge_hover_sidebar_hint(loc),
            toggle(
                "set-windowed-edge-hover-sidebar",
                s.windowed_edge_hover_sidebar,
                t,
                None,
                model_listener(model, |this, next: &bool, w, cx| {
                    let wb = this
                        .app
                        .workbench_mut()
                        .set_windowed_edge_hover_sidebar(*next);
                    this.apply_workbench_changes(wb, Some(w), cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            s_str::sidebar_width_title(loc),
            s_str::sidebar_width_hint(loc),
            stepper_for(
                "set-dir-width",
                width_display,
                StepAvailability::between(eff_w, MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH),
                !s.directory_width_auto,
                loc,
                t,
                cx,
                workbench_listener(model, |this| {
                    let cur = this.effective_sidebar_width();
                    this.app
                        .workbench_mut()
                        .step_directory_width_from(cur, -20.)
                }),
                workbench_listener(model, |this| {
                    let cur = this.effective_sidebar_width();
                    this.app.workbench_mut().step_directory_width_from(cur, 20.)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().reset_directory_width_auto()
                }),
            ),
            t,
        ))
        .child(setting_row(
            s_str::sidebar_row_density_title(loc),
            s_str::sidebar_row_density_hint(loc),
            segmented(
                "set-sidebar-row-density",
                &s_str::sidebar_row_density_options(loc),
                s.sidebar_row_density,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_sidebar_row_density(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            s_str::fullscreen_clock_title(loc),
            s_str::fullscreen_clock_hint(loc),
            segmented(
                "set-fullscreen-clock",
                &s_str::fullscreen_clock_options(loc),
                s.fullscreen_clock,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_fullscreen_clock(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            s_str::osd_anchor_title(loc),
            s_str::osd_anchor_hint(loc),
            segmented(
                "set-osd-anchor",
                &s_str::osd_anchor_options(loc),
                s.osd_anchor,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_osd_anchor(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            s_str::fullscreen_hide_title(loc),
            s_str::fullscreen_hide_hint(loc),
            segmented(
                "set-hide-ms",
                &[("1.5s", 1500), ("2s", 2000), ("3s", 3000), ("5s", 5000)],
                s.fullscreen_hide_ms,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_fullscreen_hide_ms(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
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
    // Highlight Apply only while either font field holds an unapplied edit.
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
    vstack(8.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(THEME_ROW_GAP))
                .child(section_heading(
                    s_str::custom_fonts_title(loc),
                    s_str::custom_fonts_hint(loc),
                    t,
                ))
                .child(
                    hstack(6.)
                        .flex_shrink_0()
                        .max_w_full()
                        .flex_wrap()
                        .child(
                            chip_button(
                                "apply-fonts-btn",
                                s_str::apply_fonts_btn(loc),
                                fonts_dirty,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, _, cx| {
                                    apply_custom_font_fields(this, cx);
                                },
                            )),
                        )
                        .when(has_custom, |d| {
                            d.child(
                                chip_button("reset-fonts-btn", s_str::reset_default(loc), false, t)
                                    .on_click(model_listener(model, |this, _, _, cx| {
                                        this.set_form_value(settings_keys::UI_FONT, "");
                                        this.set_form_value(settings_keys::MONO_FONT, "");
                                        let mut wb = this.app.workbench_mut().set_ui_font("");
                                        wb.merge(this.app.workbench_mut().set_mono_font(""));
                                        this.apply_workbench_changes(wb, None, cx);
                                        let cur = this.ui_locale();
                                        this.show_toast(s_str::fonts_reset_toast(cur), cx);
                                    })),
                            )
                        }),
                ),
        )
        .child(
            hstack(8.)
                .w_full()
                .flex_wrap()
                .child(
                    vstack(SPACE_XS)
                        .flex_1()
                        .min_w(px(SECTION_HEADING_MIN_W))
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(s_str::ui_font_label(loc)),
                        )
                        .child(render_text_field(
                            model,
                            TextFieldSpec {
                                id: "settings-ui-font".into(),
                                kind: TextFieldKind::Form {
                                    key: settings_keys::UI_FONT.into(),
                                    seed: Some(ui_seed),
                                    secret: false,
                                    on_enter: Some(enter_apply.clone()),
                                },
                                placeholder: s_str::ui_font_placeholder(loc).into(),
                                height: px(FONT_FIELD_H),
                                leading_icon: None,
                                borderless: false,
                            },
                            Some(window),
                            cx,
                        )),
                )
                .child(
                    vstack(SPACE_XS)
                        .flex_1()
                        .min_w(px(SECTION_HEADING_MIN_W))
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(s_str::mono_font_label(loc)),
                        )
                        .child(render_text_field(
                            model,
                            TextFieldSpec {
                                id: "settings-mono-font".into(),
                                kind: TextFieldKind::Form {
                                    key: settings_keys::MONO_FONT.into(),
                                    seed: Some(mono_seed),
                                    secret: false,
                                    on_enter: Some(enter_apply),
                                },
                                placeholder: s_str::mono_font_placeholder(loc).into(),
                                height: px(FONT_FIELD_H),
                                leading_icon: None,
                                borderless: false,
                            },
                            Some(window),
                            cx,
                        )),
                ),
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
            let plugin_themes = m.app.selectable_plugin_themes();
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
    use super::{BUILTIN_THEMES, is_active_theme, plugin_theme_chip_id};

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
