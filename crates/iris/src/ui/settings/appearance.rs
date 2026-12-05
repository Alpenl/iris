//! Appearance settings tab: built-in & granted plugin themes, `ResetAppearance`,
//! 4-choice `ChromeStylePreference` with theme suggestion hint, font scale/custom
//! fonts, sidebar side/width/visibility, OSD anchor, auto-hide delay, and window pin.

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb,
};
use iris_app::{PluginThemeOption, WorkbenchDomainChanges};
use iris_core::locale::UiLocale;
use iris_core::settings::{
    ChromeStylePreference, DEFAULT_DIRECTORY_WIDTH, DEFAULT_UI_FONT_SCALE, ResolvedChromeStyle,
    Settings,
};

use super::super::WindowShell;
use super::super::actions::ToggleAlwaysOnTop;
use super::super::kit::form::{chip_button, segmented, setting_row, stepper_for, toggle};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{badge_pill, hbetween, hstack, icon, vstack};
use super::super::strings::chrome::reset_appearance_label;
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{BUILTIN_THEMES, BuiltinThemeInfo, ThemeTokens, theme_preview_colors};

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
        .w(px(18.))
        .h(px(12.))
        .flex_none()
        .border_1()
        .border_color(t.line_strong)
        .bg(rgb(bg_hex))
        .flex()
        .items_center()
        .justify_end()
        .p(px(2.))
        .child(div().size(px(5.)).bg(rgb(acc_hex)));

    div()
        .id(("theme-card", card_ix))
        .flex_1()
        .min_w(px(0.))
        .p(px(9.))
        .flex()
        .flex_col()
        .gap(px(4.))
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
            hbetween(6.)
                .w_full()
                .child(
                    hstack(6.).flex_1().min_w(px(0.)).child(swatch).child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(th.display_name(loc)),
                    ),
                )
                .when(active, |d| d.child(icon(Icon::Check, 12., t.accent))),
        )
        .child(
            hstack(0.).w_full().child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .line_clamp(1)
                    .text_ellipsis()
                    .child(th.display_description(loc)),
            ),
        )
        .into_any_element()
}

fn workbench_listener<E: 'static>(
    model: &Entity<WindowShell>,
    change: impl Fn(&mut WindowShell) -> WorkbenchDomainChanges + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, _, cx| {
        let wb = change(this);
        this.apply_workbench_changes(wb, None, cx);
    })
}

fn section_heading(title: &'static str, hint: &'static str, t: ThemeTokens) -> Div {
    vstack(2.)
        .flex_1()
        .min_w(px(180.))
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
        .pb(px(12.))
        .border_b_1()
        .border_color(t.line)
}

fn is_active_theme(theme_id: &str, th: &BuiltinThemeInfo) -> bool {
    if theme_id.starts_with("plugin:") {
        return false;
    }
    theme_id.eq_ignore_ascii_case(th.id)
        || (th.id == "graphite"
            && !BUILTIN_THEMES
                .iter()
                .any(|x| x.id != "graphite" && theme_id.eq_ignore_ascii_case(x.id)))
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
        div().w_full().flex().gap(px(6.)).children(cards)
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
            .on_click(model_listener(model, |this, _, w, cx| {
                this.reset_appearance(w, cx);
            })),
        );
    let active_plugin_id = theme_id.strip_prefix("plugin:");
    bordered_section(t)
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .child(section_heading(
                    s_str::theme_section_title(loc),
                    s_str::theme_section_hint(loc),
                    t,
                ))
                .child(actions),
        )
        .child(vstack(6.).w_full().children(theme_rows))
        .when(!plugin_themes.is_empty(), |d| {
            let chips = plugin_themes.into_iter().enumerate().map(|(pi, opt)| {
                let active =
                    active_plugin_id.is_some_and(|cur| cur.eq_ignore_ascii_case(&opt.plugin_id));
                let target_id = opt.theme_id;
                let toast_name = opt.display_name.clone();
                chip_button(("plugin-theme-chip", pi), opt.display_name, active, t).on_click(
                    model_listener(model, move |this, _, w, cx| {
                        if this.select_theme_id(&target_id, Some(w), cx) {
                            let cur = this.ui_locale();
                            this.show_toast(
                                s_str::plugin_theme_switched_toast(cur, &toast_name),
                                cx,
                            );
                        }
                    }),
                )
            });
            d.child(
                vstack(4.)
                    .w_full()
                    .pt(px(4.))
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_str::enabled_plugin_themes_label(loc)),
                    )
                    .child(div().flex().flex_wrap().gap(px(6.)).children(chips)),
            )
        })
        .into_any_element()
}

fn chrome_style_section(
    model: &Entity<WindowShell>,
    pref: ChromeStylePreference,
    active_theme_name: Option<String>,
    suggested_style: Option<ResolvedChromeStyle>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let auto_hint = (pref == ChromeStylePreference::Auto).then(|| {
        match (active_theme_name.as_deref(), suggested_style) {
            (Some(name), Some(style)) => s_str::chrome_style_auto_suggested_hint(loc, name, style),
            _ => s_str::chrome_style_auto_default_hint(loc).to_owned(),
        }
    });

    bordered_section(t)
        .child(
            vstack(2.)
                .child(
                    hstack(6.).child(icon(Icon::Layers, 14., t.accent)).child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(s_str::chrome_style_section_title(loc)),
                    ),
                )
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint)
                        .child(s_str::chrome_style_section_hint(loc)),
                ),
        )
        .child(segmented(
            "set-chrome-style",
            &s_str::chrome_style_pref_options(loc),
            pref,
            t,
            model,
            |this, val, w, cx| {
                this.set_chrome_style_pref(val, Some(w), cx);
            },
        ))
        .when_some(auto_hint, |d, hint| {
            d.child(
                div()
                    .text_size(t.text_xs)
                    .text_color(if suggested_style.is_some() {
                        t.accent
                    } else {
                        t.text_faint
                    })
                    .child(hint),
            )
        })
        .into_any_element()
}

fn appearance_rows(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let ui_scale = s.ui_font_scale;
    let dir_w = s.directory_width;
    let (win_t, win_h) = s_str::window_startup_copy(loc);

    vec![
        setting_row(
            s_str::ui_scale_title(loc),
            s_str::ui_scale_hint(loc),
            stepper_for(
                "set-ui-font-scale",
                format!("{:.0}%", ui_scale * 100.),
                (ui_scale - DEFAULT_UI_FONT_SCALE).abs() > 0.01,
                loc,
                t,
                cx,
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_ui_font_scale(-0.05)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_ui_font_scale(0.05)
                }),
                workbench_listener(model, |this| this.app.workbench_mut().reset_ui_font_scale()),
            ),
            t,
        ),
        setting_row(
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
        ),
        setting_row(
            s_str::sidebar_width_title(loc),
            s_str::sidebar_width_hint(loc),
            stepper_for(
                "set-dir-width",
                format!("{dir_w:.0} px"),
                (dir_w - DEFAULT_DIRECTORY_WIDTH).abs() > 1.,
                loc,
                t,
                cx,
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_directory_width(-20.)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_directory_width(20.)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().reset_directory_width()
                }),
            ),
            t,
        ),
        setting_row(
            s_str::show_sidebar_title(loc),
            s_str::show_sidebar_hint(loc),
            toggle(
                "set-dir-open",
                s.directory_open,
                t,
                model_listener(model, |this, _, w, cx| {
                    let (dir_open, wb) = this.app.workbench_mut().toggle_docked_directory();
                    this.sync_view_timer(cx);
                    this.reconcile_input_focus(w, cx);
                    if dir_open {
                        this.scroll_directory_to_current();
                    }
                    this.apply_workbench_changes(wb, Some(w), cx);
                }),
            ),
            t,
        ),
        setting_row(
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
        ),
        setting_row(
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
        ),
        setting_row(
            win_t,
            win_h,
            segmented(
                "set-win-startup",
                &s_str::window_startup_options(loc),
                s.remember_window_size,
                t,
                model,
                |this, val, _, cx| {
                    let wb = this.app.workbench_mut().set_remember_window_size(val);
                    this.apply_workbench_changes(wb, None, cx);
                },
            ),
            t,
        ),
        setting_row(
            s_str::always_on_top_title(loc),
            s_str::always_on_top_hint(loc),
            toggle(
                "set-top",
                s.always_on_top,
                t,
                model_listener(model, |this, _, w, cx| {
                    this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                }),
            ),
            t,
        ),
    ]
    .into_iter()
    .map(IntoElement::into_any_element)
    .collect()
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
    bordered_section(t)
        .child(
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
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
                            chip_button("apply-fonts-btn", s_str::apply_fonts_btn(loc), true, t)
                                .on_click(model_listener(model, |this, _, _, cx| {
                                    let ui_f = this.form_value("settings:ui-font").to_string();
                                    let mono_f = this.form_value("settings:mono-font").to_string();
                                    let mut wb = this.app.workbench_mut().set_ui_font(&ui_f);
                                    wb.merge(this.app.workbench_mut().set_mono_font(&mono_f));
                                    this.apply_workbench_changes(wb, None, cx);
                                    let cur = this.ui_locale();
                                    this.show_toast(s_str::fonts_applied_toast(cur), cx);
                                })),
                        )
                        .when(has_custom, |d| {
                            d.child(
                                chip_button("reset-fonts-btn", s_str::reset_default(loc), false, t)
                                    .on_click(model_listener(model, |this, _, _, cx| {
                                        this.set_form_value("settings:ui-font", "");
                                        this.set_form_value("settings:mono-font", "");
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
                    vstack(4.)
                        .flex_1()
                        .min_w(px(180.))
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
                                    key: "settings:ui-font".into(),
                                    seed: Some(ui_seed),
                                    secret: false,
                                    on_enter: None,
                                },
                                placeholder: s_str::ui_font_placeholder(loc).into(),
                                height: px(28.),
                                leading_icon: None,
                                borderless: false,
                            },
                            Some(window),
                            cx,
                        )),
                )
                .child(
                    vstack(4.)
                        .flex_1()
                        .min_w(px(180.))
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
                                    key: "settings:mono-font".into(),
                                    seed: Some(mono_seed),
                                    secret: false,
                                    on_enter: None,
                                },
                                placeholder: s_str::mono_font_placeholder(loc).into(),
                                height: px(28.),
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
    let has_plugin_theme = m.app.active_plugin_theme().is_some();
    let plugin_themes = m.app.selectable_plugin_themes();
    let active_theme_name = m.app.active_plugin_theme_name();
    let suggested_style = m.app.theme_preferred_chrome_style();

    vstack(14.)
        .w_full()
        .child(theme_section(
            model,
            &s.theme_id,
            plugin_themes,
            has_plugin_theme,
            loc,
            t,
            cx,
        ))
        .child(chrome_style_section(
            model,
            s.chrome_style,
            active_theme_name,
            suggested_style,
            loc,
            t,
        ))
        .children(appearance_rows(model, s, loc, t, cx))
        .child(custom_fonts_section(model, s, window, loc, t, cx))
}
