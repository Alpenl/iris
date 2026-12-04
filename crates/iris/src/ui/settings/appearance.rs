//! Appearance & general settings tab: curated themes, `ResetAppearance` guardrail,
//! sidebar/dock/compact/pin layout toggles, dock button visibility, and data cleanup.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb,
};
use iris_api::v2::Capability;
use iris_app::WorkbenchDomainChanges;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::logging;
use iris_core::settings::{
    DEFAULT_DIRECTORY_WIDTH, DEFAULT_UI_FONT_SCALE, Settings, path as settings_path,
};

use super::super::WindowShell;
use super::super::actions::ToggleAlwaysOnTop;
use super::super::kit::form::{chip_button, segmented, setting_row, stepper_for, toggle};
use super::super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, bordered_button, button, hbetween, hstack, icon,
    section_label, vstack,
};
use super::super::state::SettingsTab;
use super::super::strings::chrome::reset_appearance_label;
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use super::backup::render_backup_section;
use super::file_associations::render_file_associations_section;
use super::updates::render_update_section;
use crate::assets::Icon;
use crate::platform::reveal_in_file_manager_label;
use crate::theme::{
    BUILTIN_THEMES, BuiltinThemeInfo, FONT_MONO, ThemeTokens, theme_preview_colors,
};

fn language_section(
    model: &Entity<WindowShell>,
    locale_pref: AppLocale,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    setting_row(
        s_str::LANGUAGE_ROW_TITLE,
        s_str::language_row_desc(loc),
        segmented(
            "set-locale",
            &[
                (s_str::locale_system_label(loc), AppLocale::System),
                (UiLocale::ZhHans.native_name(), AppLocale::ZhHans),
                (UiLocale::En.native_name(), AppLocale::En),
            ],
            locale_pref,
            t,
            model,
            |this, val, w, cx| {
                if let Some(wb) = this.app.set_locale(val) {
                    this.apply_workbench_changes(wb, Some(w), cx);
                    let active = this.ui_locale();
                    this.show_toast(s_str::locale_switched_toast(active, val), cx);
                }
            },
        ),
        t,
    )
    .into_any_element()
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
        .w(px(18.))
        .h(px(12.))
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
        .on_click(model_listener(model, move |this, _, _, cx| {
            let wb = this.app.workbench_mut().set_theme_id(th_copy.id);
            this.apply_workbench_changes(wb, None, cx);
            let cur = this.ui_locale();
            this.show_toast(
                s_str::theme_switched_toast(cur, th_copy.display_name(cur)),
                cx,
            );
        }))
        .child(
            hbetween(6.)
                .child(
                    hstack(6.).child(swatch).child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(th.display_name(loc)),
                    ),
                )
                .when(active, |d| d.child(icon(Icon::Check, 12., t.accent))),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .truncate()
                .child(th.display_description(loc)),
        )
        .into_any_element()
}

fn reveal_path_row(
    btn_id: &'static str,
    title: &'static str,
    display_path: String,
    target: Option<PathBuf>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    hbetween(10.)
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(0.))
                .child(div().text_size(t.text_md).child(title))
                .child(
                    div()
                        .font_family(FONT_MONO)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .truncate()
                        .child(display_path),
                ),
        )
        .when_some(target, |d, p| {
            d.child(
                bordered_button(btn_id, reveal_in_file_manager_label(loc), false, t).on_click(
                    move |_, _, cx| {
                        if p.exists() {
                            cx.reveal_path(&p);
                        } else if let Some(parent) = p.parent() {
                            let _ = std::fs::create_dir_all(parent);
                            cx.reveal_path(parent);
                        }
                    },
                ),
            )
        })
        .into_any_element()
}

/// Click handler for the common "mutate workbench settings, then apply and
/// repaint" pattern used by most rows on this tab.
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
        .child(div().text_size(t.text_md).text_color(t.text).child(title))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(hint),
        )
}

fn bordered_section(t: ThemeTokens) -> Div {
    vstack(8.).pb(px(12.)).border_b_1().border_color(t.line)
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
    plugin_themes: Vec<(String, String)>,
    has_plugin_override: bool,
    loc: UiLocale,
    t: ThemeTokens,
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
        div().flex().gap(px(6.)).children(cards)
    });
    let actions = hstack(6.)
        .when(has_plugin_override, |d| {
            d.child(badge_pill(s_str::plugin_theme_override_badge(loc), true, t))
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
                .child(section_heading(
                    s_str::theme_section_title(loc),
                    s_str::theme_section_hint(loc),
                    t,
                ))
                .child(actions),
        )
        .child(vstack(6.).children(theme_rows))
        .when(!plugin_themes.is_empty(), |d| {
            let chips = plugin_themes
                .into_iter()
                .enumerate()
                .map(|(pi, (pid, pname))| {
                    let active = active_plugin_id.is_some_and(|cur| cur.eq_ignore_ascii_case(&pid));
                    let target_id = format!("plugin:{pid}");
                    let toast_name = pname.clone();
                    chip_button(("plugin-theme-chip", pi), pname, active, t).on_click(
                        model_listener(model, move |this, _, _, cx| {
                            let wb = this.app.workbench_mut().set_theme_id(&target_id);
                            this.apply_workbench_changes(wb, None, cx);
                            let cur = this.ui_locale();
                            this.show_toast(
                                s_str::plugin_theme_switched_toast(cur, &toast_name),
                                cx,
                            );
                        }),
                    )
                });
            d.child(
                vstack(4.)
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

/// `(title, hint, element id, current value, settings mutation)` for a plain toggle row.
type ToggleRow = (
    &'static str,
    &'static str,
    &'static str,
    bool,
    fn(&mut WindowShell) -> WorkbenchDomainChanges,
);

fn layout_rows(
    model: &Entity<WindowShell>,
    s: &Settings,
    loc: UiLocale,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    let ui_scale = s.ui_font_scale;
    let dir_w = s.directory_width;
    let (hide_t, hide_h) = s_str::hide_titlebar_copy(loc);
    let (float_t, float_h) = s_str::floating_dock_copy(loc);
    let (compact_t, compact_h) = s_str::compact_controls_copy(loc);
    let (meta_t, meta_h) = s_str::titlebar_meta_copy(loc);
    let (win_t, win_h) = s_str::remember_win_size_copy(loc);
    let simple_toggles: [ToggleRow; 5] = [
        (
            hide_t,
            hide_h,
            "set-hide-titlebar",
            s.hide_titlebar,
            |this| this.app.workbench_mut().toggle_hide_titlebar(),
        ),
        (
            float_t,
            float_h,
            "set-floating-dock",
            s.floating_dock,
            |this| this.app.workbench_mut().toggle_floating_dock(),
        ),
        (
            compact_t,
            compact_h,
            "set-compact-controls",
            s.compact_controls,
            |this| this.app.workbench_mut().toggle_compact_controls(),
        ),
        (
            meta_t,
            meta_h,
            "set-titlebar-meta",
            s.show_titlebar_meta,
            |this| this.app.workbench_mut().toggle_show_titlebar_meta(),
        ),
        (
            win_t,
            win_h,
            "set-win-size",
            s.remember_window_size,
            |this| this.app.workbench_mut().toggle_remember_window_size(),
        ),
    ];

    let mut rows = vec![
        setting_row(
            s_str::ui_scale_title(loc),
            s_str::ui_scale_hint(loc),
            stepper_for(
                "set-ui-font-scale",
                format!("{:.0}%", ui_scale * 100.),
                (ui_scale - DEFAULT_UI_FONT_SCALE).abs() > 0.01,
                loc,
                t,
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
    ];
    rows.extend(
        simple_toggles
            .into_iter()
            .map(|(title, hint, id, on, change)| {
                setting_row(
                    title,
                    hint,
                    toggle(id, on, t, workbench_listener(model, change)),
                    t,
                )
            }),
    );
    rows.push(setting_row(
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
    ));
    rows.push(setting_row(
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
    ));
    rows.push(setting_row(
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
    ));
    rows.into_iter()
        .map(IntoElement::into_any_element)
        .collect()
}

fn layout_shortcut_section(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    bordered_section(t)
        .child(
            hbetween(8.)
                .child(section_heading(
                    s_str::layout_shortcut_title(loc),
                    s_str::layout_shortcut_hint(loc),
                    t,
                ))
                .child(
                    chip_button(
                        "open-layout-editor-btn",
                        s_str::layout_shortcut_btn(loc),
                        true,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.overlays.settings_tab = SettingsTab::Layout;
                        this.notify_ui(cx);
                    })),
                ),
        )
        .into_any_element()
}

/// Two-click destructive button: the first click arms it, the second confirms.
fn confirm_button(
    id: &'static str,
    label: &'static str,
    confirming: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Stateful<Div> {
    let (text, variant) = if confirming {
        (s_str::confirm_again(loc), ButtonVariant::Danger)
    } else {
        (label, ButtonVariant::Secondary)
    };
    button(id, text, variant, ButtonSize::Md, t)
}

fn data_section(
    model: &Entity<WindowShell>,
    confirm_recent: bool,
    confirm_progress: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let cfg_path = settings_path();
    let cfg_text = cfg_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| s_str::unknown_value(loc).into());
    let log_files = [
        (
            "reveal-log",
            s_str::runtime_log_title(loc),
            logging::log_path(),
        ),
        (
            "reveal-events-log",
            s_str::events_log_title(loc),
            logging::events_log_path(),
        ),
    ];

    let clear_recent = confirm_button(
        "clear-recent-btn",
        s_str::clear_recent_btn(loc),
        confirm_recent,
        loc,
        t,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        if this.confirm_destructive("clear-recent", cx) {
            this.app.clear_recent();
            this.notify_ui(cx);
            let cur = this.ui_locale();
            this.show_toast(s_str::cleared_recent_toast(cur), cx);
        }
    }));
    let clear_progress = confirm_button(
        "clear-progress",
        s_str::clear_progress_btn(loc),
        confirm_progress,
        loc,
        t,
    )
    .on_click(model_listener(model, |this, _, _, cx| {
        if this.confirm_destructive("clear-progress", cx) {
            let n = this.app.clear_progress();
            let cur = this.ui_locale();
            this.notify_ui(cx);
            this.show_toast(s_str::cleared_progress_toast(cur, n), cx);
        }
    }));

    vstack(10.)
        .child(section_label(s_str::data_section_label(loc), t))
        .child(reveal_path_row(
            "reveal-cfg",
            s_str::config_dir_title(loc),
            cfg_text,
            cfg_path,
            loc,
            t,
        ))
        .children(log_files.into_iter().filter_map(|(id, title, path)| {
            path.map(|p| reveal_path_row(id, title, p.display().to_string(), Some(p), loc, t))
        }))
        .child(setting_row(
            s_str::recent_history_title(loc),
            s_str::recent_history_hint(loc),
            clear_recent,
            t,
        ))
        .child(setting_row(
            s_str::progress_history_title(loc),
            s_str::progress_history_hint(loc),
            clear_progress,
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
    bordered_section(t)
        .child(
            hbetween(8.)
                .child(section_heading(
                    s_str::custom_fonts_title(loc),
                    s_str::custom_fonts_hint(loc),
                    t,
                ))
                .child(
                    hstack(6.)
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
                .child(
                    vstack(4.)
                        .flex_1()
                        .min_w(px(0.))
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
                        .min_w(px(0.))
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
    let (ovr_theme, ovr_chrome) = m.plugins().active_ui_overrides();
    let has_plugin_override = ovr_theme.is_some() || ovr_chrome.is_some();
    let plugin_themes: Vec<(String, String)> = m
        .plugins()
        .list()
        .iter()
        .filter(|info| info.enabled)
        .filter_map(|info| {
            let manifest = info
                .binding
                .as_ref()
                .map(|b| b.manifest.as_ref())
                .or(info.manifest.as_deref());
            let grants_theme = info
                .installed
                .as_ref()
                .or_else(|| info.binding.as_ref().map(|b| &b.installed))
                .is_some_and(|ins| ins.grants.contains(&Capability::UiTheme));
            let provides =
                manifest.is_some_and(|m| m.theme.is_some() || m.chrome.is_some()) || grants_theme;
            provides.then(|| {
                let name = manifest.map_or_else(|| info.id.clone(), |m| m.name.clone());
                (info.id.clone(), name)
            })
        })
        .collect();

    vstack(14.)
        .child(language_section(model, s.locale, loc, t))
        .child(theme_section(
            model,
            &s.theme_id,
            plugin_themes,
            has_plugin_override,
            loc,
            t,
        ))
        .children(layout_rows(model, s, loc, t))
        .child(custom_fonts_section(model, s, window, loc, t, cx))
        .child(layout_shortcut_section(model, loc, t))
        .child(render_update_section(
            model,
            s.auto_update,
            m.app.updater_state(),
            loc,
            t,
        ))
        .child(render_file_associations_section(
            model,
            m.overlays.file_association_status.as_ref(),
            loc,
            t,
        ))
        .child(render_backup_section(
            model,
            m.form_value("settings:backup-bookmarks") == "1",
            loc,
            t,
        ))
        .child(data_section(
            model,
            m.is_confirming("clear-recent"),
            m.is_confirming("clear-progress"),
            loc,
            t,
        ))
}
