//! Settings -> Plugins -> per-plugin detail page (header, status banners,
//! contributions, GitHub updates, granted capabilities, diagnostics, removal).

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};
use iris_api::v2::Capability;
use iris_app::{PluginThemeStatus, WorkbenchExitReason};
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;
use iris_plugin_host::{PluginInfo, PluginStatus, RuntimeState};

use super::super::super::WindowShell;
use super::super::super::kit::form::{chip_button, toggle};
use super::super::super::kit::{
    ButtonVariant, badge_pill, ellipsis_text, hbetween, hstack, section_label, surface_card, vstack,
};
use super::super::super::state::{
    AppearanceView, BrowsePage, BuiltinDialog, PluginsView, SettingsTab, settings_keys,
};
use super::super::super::strings::chrome::capability_label;
use super::super::super::strings::presets as p_str;
use super::super::super::strings::settings::workspace as s_ws;
use super::super::super::views::model_listener;
use super::super::plugin_diagnostics::render_plugin_diagnostics_panel;
use super::super::plugin_github::{PluginGithubRow, render_plugin_github_row};
use super::{
    ACCENT_DOT, MIN_COL_MD, PAD_CARD, PAD_CARD_INSET, PAD_COMPACT, PAD_PANEL_Y, PAD_TIGHT,
    PluginFacts, a11y_action_button, danger_pill, detail_section, dev_reload_chip, kind_tile,
    plugin_enabled_listener, render_source_summary_chips,
};
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

/// Contributions that change the workspace must use its native window,
/// including when a plugin opens a form or enters a custom workbench.
fn player_listener(
    model: &Entity<WindowShell>,
    f: impl Fn(&mut WindowShell, &gpui::ClickEvent, &mut gpui::Window, &mut gpui::Context<WindowShell>)
    + 'static,
) -> impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static {
    let model = model.downgrade();
    move |event, settings, cx| {
        let Some(model) = model.upgrade() else { return };
        let handle = model.read(cx).window_handle;
        let _ = handle.update(cx, |_, window, cx| {
            model.update(cx, |m, cx| {
                f(m, event, window, cx);
                if !m.overlays.settings_open {
                    settings.remove_window();
                }
                m.notify_ui(cx);
            });
        });
    }
}

pub(super) fn render_plugin_detail(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    info: &PluginInfo,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let f = PluginFacts::new(m, info);
    let pid = info.id.as_str();
    let diag_open = m.is_plugin_diagnostics_open(pid);

    let back_label = s_ws::plugin_back_btn(loc);
    let back = div()
        .id("plugin-detail-back")
        .role(Role::Button)
        .aria_label(back_label)
        .flex_none()
        .h(t.control_h_sm)
        .px(px(PAD_COMPACT))
        .ml(px(-PAD_COMPACT))
        .flex()
        .items_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .hover(|s| s.bg(t.hover).text_color(t.text))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, |this, _, w, cx| {
            this.show_plugins_view(PluginsView::Installed, w, cx);
        }))
        .child(back_label);

    let updates = f.github().map(|gh| {
        detail_section(
            s_ws::plugin_updates_title(loc),
            render_plugin_github_row(
                model,
                PluginGithubRow {
                    plugin_id: pid,
                    gh,
                    card_state: m.plugins().github_card_state(pid),
                    checking: m.plugins().is_checking_github_updates(),
                    loc,
                },
                t,
                cx,
            ),
            t,
        )
    });

    let api_incompat_msg = iris_plugin_host::format_api_incompatibility(&f.api_compat, loc);

    vstack(14.)
        .w_full()
        .child(div().flex().child(back))
        .child(render_detail_header(model, m, &f, t, cx))
        .children(super::dependency_warnings(m, info, t))
        .when_some(optional_features(model, m, &f, t), |d, el| d.child(el))
        .when(f.fault_suspended, |d| {
            d.child(render_fault_suspended_banner(model, &f, diag_open, loc, t))
        })
        .when(
            !f.fault_suspended && (f.failed || f.security_blocked),
            |d| d.child(render_failure_banner(model, &f, diag_open, loc, t)),
        )
        .when(f.info.runtime_auto_paused && !f.fault_suspended, |d| {
            d.child(render_auto_paused_banner(loc, t))
        })
        .when_some(api_incompat_msg, |d, msg| {
            d.child(render_api_incompat_banner(&msg, t))
        })
        .when_some(render_contributions(model, m, &f, loc, t, cx), |d, el| {
            d.child(el)
        })
        .when_some(updates, |d, el| d.child(el))
        .child(render_permissions(&f, loc, t, cx))
        .child(render_diagnostics_section(
            model, m, pid, diag_open, loc, t, cx,
        ))
        .child(render_removal(model, &f, loc, t))
        .into_any_element()
}

fn detail_header_actions(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    let enabled = f.info.enabled;
    let attention = f.needs_attention();
    let mut buttons: Vec<AnyElement> = Vec::new();

    if f.has_workbench {
        if f.is_active_workbench(m) {
            let label = s_ws::plugin_workbench_exit_btn(loc);
            buttons.push(
                a11y_action_button(
                    "plugin-detail-workbench-exit",
                    label,
                    label,
                    ButtonVariant::Secondary,
                    t,
                )
                .on_click(player_listener(model, |this, _, w, cx| {
                    this.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, w, cx);
                }))
                .into_any_element(),
            );
        } else if enabled && !attention {
            let pid_wb = f.info.id.clone();
            let label = s_ws::plugin_workbench_switch_btn(loc);
            let aria = format!("{label} · {}", f.name);
            buttons.push(
                a11y_action_button(
                    "plugin-detail-workbench-open",
                    label,
                    aria,
                    ButtonVariant::Primary,
                    t,
                )
                .on_click(player_listener(model, move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.open_custom_workbench_from_ui(&pid_wb, w, cx);
                }))
                .into_any_element(),
            );
        }
    }

    let component_provider = m.plugins().window().has_dynamic_components(&f.info.id);
    if enabled && !attention && component_provider {
        let pid = f.info.id.clone();
        let active = m.plugins().window().component_native(&pid);
        let label = if active {
            s_ws::component_stop(loc)
        } else {
            s_ws::component_start(loc)
        };
        buttons.push(
            a11y_action_button(
                "plugin-component-native",
                label,
                format!("{label} · {}", f.name),
                ButtonVariant::Secondary,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if let Err(code) = this.app.set_component_native(&pid, !active) {
                    this.show_error_toast(
                        iris_app::error_code_label(this.ui_locale(), code).to_owned(),
                        cx,
                    );
                }
                this.notify_ui(cx);
            }))
            .into_any_element(),
        );
    }

    // Toolbar/status-only guests have no static command to trigger first use.
    // A process-wide Ready guest may still be detached from this window.
    if enabled
        && !attention
        && matches!(f.info.status, PluginStatus::Dormant | PluginStatus::Ready)
        && f.manifest.is_some_and(|mf| mf.entry.is_some())
        && !component_provider
        && !m.plugins().is_ready(&f.info.id)
    {
        let pid = f.info.id.clone();
        let label = s_ws::plugin_start_btn(loc);
        buttons.push(
            a11y_action_button(
                "plugin-detail-start",
                label,
                format!("{label} · {}", f.name),
                ButtonVariant::Secondary,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if let Err(code) = this.app.activate_plugin(&pid) {
                    this.show_error_toast(
                        iris_app::error_code_label(this.ui_locale(), code).to_owned(),
                        cx,
                    );
                }
                this.notify_ui(cx);
            }))
            .into_any_element(),
        );
    }

    if enabled
        && matches!(
            f.info.status,
            PluginStatus::Ready | PluginStatus::Dormant | PluginStatus::Loading
        )
        && let Some(cmd_id) = f.manifest.and_then(|mf| mf.settings_command_id.clone())
    {
        let pid = f.info.id.clone();
        let label = s_ws::plugin_settings_btn(loc);
        buttons.push(
            a11y_action_button(
                "plugin-detail-settings",
                label,
                label,
                ButtonVariant::Secondary,
                t,
            )
            .on_click(player_listener(model, move |this, _, w, cx| {
                this.close_settings_panel();
                this.invoke_plugin_command(&pid, &cmd_id, w, cx);
                this.reconcile_input_focus(w, cx);
                this.touch_dock_if_visible(cx);
                this.notify_ui(cx);
            }))
            .into_any_element(),
        );
    }

    if f.removable()
        && let Some(chip) = dev_reload_chip(model, m, &f.info.id, t)
    {
        buttons.push(chip);
    }

    buttons
}

fn detail_media_trigger_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
) -> Option<Div> {
    let installed = f
        .info
        .installed
        .as_ref()
        .filter(|_| f.info.allows_media_trigger())?;
    let selected = m.plugins().window().media_trigger(f.info);
    let mut row = hstack(6.)
        .flex_wrap()
        .child(section_label(s_ws::media_trigger_label(loc), t));
    for (idx, (kind, label)) in s_ws::media_trigger_choices(loc).into_iter().enumerate() {
        let pid = f.info.id.clone();
        let installation = installed.installation_id.clone();
        let digest = installed.digest;
        row = row.child(
            chip_button(("media-trigger", idx), label, selected == kind, t).on_click(
                model_listener(model, move |this, _, _, cx| {
                    if let Err(code) =
                        this.plugins()
                            .window()
                            .set_media_trigger(&pid, &installation, digest, kind)
                    {
                        this.show_error_toast(
                            iris_app::error_code_label(this.ui_locale(), code).to_owned(),
                            cx,
                        );
                    }
                    this.notify_ui(cx);
                }),
            ),
        );
    }
    Some(row)
}

fn render_detail_header(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let enabled = f.info.enabled;
    let attention = f.needs_attention();
    let is_active_wb = f.is_active_workbench(m);
    let id_line = match f
        .manifest
        .map(|mf| mf.author.trim())
        .filter(|a| !a.is_empty())
    {
        Some(author) => format!("{} · {}", f.info.id, s_ws::plugin_author_label(loc, author)),
        None => f.info.id.clone(),
    };
    let description = f
        .manifest
        .map(|mf| mf.description.trim())
        .filter(|d| !d.is_empty());
    let runtime = s_ws::plugin_runtime_tag(
        loc,
        f.manifest.is_some_and(|mf| mf.entry.is_none()),
        f.has_workbench,
    );
    let is_running_or_applied = matches!(
        f.info.runtime_state,
        RuntimeState::Running { .. } | RuntimeState::DeclarativeApplied
    );
    let (marker, status_color) = if attention {
        (t.danger, t.danger)
    } else if is_running_or_applied {
        (t.accent, t.text_dim)
    } else {
        (t.text_faint, t.text_dim)
    };
    let runtime_state_pill: AnyElement = if attention {
        danger_pill(f.runtime_badge, t, cx).into_any_element()
    } else {
        badge_pill(f.runtime_badge, is_running_or_applied, t, cx).into_any_element()
    };
    let actions = detail_header_actions(model, m, f, loc, t);
    let trigger_controls = detail_media_trigger_row(model, m, f, loc, t);

    surface_card(10., t)
        .p(px(SPACE_MD))
        .child(
            hstack(12.)
                .w_full()
                .items_start()
                .child(kind_tile(f.kind_icon(), true, enabled, attention, t))
                .child(
                    vstack(3.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            hstack(8.)
                                .w_full()
                                .child(
                                    ellipsis_text(f.name.clone())
                                        .text_size(t.text_lg)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text),
                                )
                                .when(!f.version().is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .font_family(mono_font.clone())
                                            .text_size(t.text_xs)
                                            .text_color(t.text_faint)
                                            .child(format!("v{}", f.version())),
                                    )
                                })
                                .when_some(f.api_version(), |d, api_ver| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .font_family(mono_font.clone())
                                            .text_size(t.text_xs)
                                            .text_color(t.text_faint)
                                            .child(format!("API v{api_ver}")),
                                    )
                                }),
                        )
                        .child(
                            hstack(0.).w_full().child(
                                ellipsis_text(id_line)
                                    .flex_1()
                                    .font_family(mono_font)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint),
                            ),
                        )
                        .child(
                            hstack(5.)
                                .w_full()
                                .pt(px(PAD_TIGHT))
                                .child(div().size(px(ACCENT_DOT)).flex_none().bg(marker))
                                .child(
                                    ellipsis_text(f.runtime_detail.clone())
                                        .flex_1()
                                        .text_size(t.text_xs)
                                        .text_color(status_color),
                                ),
                        )
                        .child(
                            div()
                                .pt(px(PAD_CARD_INSET))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(PAD_COMPACT))
                                .child(runtime_state_pill)
                                .child(badge_pill(f.kind_label(loc), false, t, cx))
                                .child(badge_pill(f.origin_label(loc), false, t, cx))
                                .child(badge_pill(runtime, false, t, cx))
                                .when(is_active_wb, |d| {
                                    d.child(badge_pill(
                                        s_ws::plugin_workbench_active_badge(loc),
                                        true,
                                        t,
                                        cx,
                                    ))
                                })
                                .when(!f.api_compat.is_compatible(), |d| {
                                    d.child(danger_pill(
                                        s_ws::plugin_api_incompat_badge(loc),
                                        t,
                                        cx,
                                    ))
                                }),
                        ),
                )
                .child(toggle(
                    "plugin-detail-toggle",
                    enabled,
                    t,
                    None,
                    plugin_enabled_listener(model, f.info.id.clone()),
                )),
        )
        .when_some(description, |d, desc| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(desc.to_owned()),
            )
        })
        .when_some(trigger_controls, |d, row| d.child(row))
        .when(!actions.is_empty(), |d| {
            d.child(hstack(6.).flex_wrap().children(actions))
        })
        .into_any_element()
}

fn render_fault_suspended_banner(
    model: &Entity<WindowShell>,
    f: &PluginFacts<'_>,
    diag_open: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let pid_retry = f.info.id.clone();
    let name_retry = f.name.clone();
    let pid_diag = f.info.id.clone();
    let retry_label = s_ws::plugin_retry_version_btn(loc);
    let retry_aria = format!("{retry_label} · {}", f.name);
    let diag_label = s_ws::plugin_view_diag_btn(loc);

    surface_card(8., t)
        .p(px(PAD_CARD))
        .border_color(t.danger)
        .child(
            vstack(3.)
                .w_full()
                .child(
                    div()
                        .text_size(t.text_sm)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.danger)
                        .child(s_ws::plugin_fault_suspended_title(
                            loc,
                            f.version(),
                            f.fault_init_failures,
                        )),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(s_ws::plugin_fault_suspended_desc(loc, f.version())),
                ),
        )
        .child(
            hstack(6.)
                .flex_wrap()
                .child(
                    a11y_action_button(
                        "plugin-detail-retry-suspended",
                        retry_label,
                        retry_aria,
                        ButtonVariant::Primary,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        let cur = this.ui_locale();
                        match this.app.retry_suspended_plugin(&pid_retry) {
                            Ok(()) => {
                                this.show_toast(
                                    s_ws::plugin_retry_started_toast(cur, &name_retry),
                                    cx,
                                );
                            }
                            Err(code) => {
                                this.show_error_toast(iris_app::error_code_label(cur, code), cx);
                            }
                        }
                        this.notify_ui(cx);
                    })),
                )
                .when(!diag_open, |row| {
                    row.child(
                        a11y_action_button(
                            "plugin-detail-fault-diag",
                            diag_label,
                            diag_label,
                            ButtonVariant::Chip,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, _, cx| {
                                this.toggle_plugin_diagnostics(&pid_diag, cx);
                            },
                        )),
                    )
                }),
        )
        .into_any_element()
}

fn render_auto_paused_banner(loc: UiLocale, t: ThemeTokens) -> AnyElement {
    surface_card(4., t)
        .p(px(PAD_CARD))
        .border_color(t.accent)
        .child(
            div()
                .text_size(t.text_sm)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.accent)
                .child(s_ws::plugin_auto_paused_title(loc)),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(s_ws::plugin_auto_paused_desc(loc)),
        )
        .into_any_element()
}

fn render_failure_banner(
    model: &Entity<WindowShell>,
    f: &PluginFacts<'_>,
    diag_open: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let pid = f.info.id.clone();
    let diag_label = s_ws::plugin_view_diag_btn(loc);
    hbetween(10.)
        .w_full()
        .px(px(PAD_CARD))
        .py(px(SPACE_SM))
        .rounded(t.radius_md)
        .bg(t.panel)
        .border_1()
        .border_color(t.danger)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(t.text_sm)
                .text_color(t.danger)
                .child(f.runtime_detail.clone()),
        )
        .when(!diag_open, |d| {
            d.child(
                a11y_action_button(
                    "plugin-detail-view-diag",
                    diag_label,
                    diag_label,
                    ButtonVariant::Chip,
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.toggle_plugin_diagnostics(&pid, cx);
                })),
            )
        })
        .into_any_element()
}

fn render_api_incompat_banner(message: &str, t: ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .px(px(PAD_CARD))
        .py(px(SPACE_SM))
        .rounded(t.radius_md)
        .bg(t.panel)
        .border_1()
        .border_color(t.danger)
        .text_size(t.text_sm)
        .text_color(t.danger)
        .child(message.to_owned())
        .into_any_element()
}

fn render_contributions(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let enabled = f.info.enabled;
    let mut rows: Vec<AnyElement> = Vec::new();

    if f.has_workbench {
        let is_active_wb = f.is_active_workbench(m);
        let action: Option<AnyElement> = if is_active_wb {
            let label = s_ws::plugin_workbench_exit_btn(loc);
            Some(
                a11y_action_button(
                    "plugin-contrib-workbench-exit",
                    label,
                    label,
                    ButtonVariant::Chip,
                    t,
                )
                .on_click(player_listener(model, |this, _, w, cx| {
                    this.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, w, cx);
                }))
                .into_any_element(),
            )
        } else if enabled && !f.needs_attention() {
            let pid_wb = f.info.id.clone();
            let label = s_ws::plugin_workbench_switch_btn(loc);
            Some(
                a11y_action_button(
                    "plugin-contrib-workbench-open",
                    label,
                    label,
                    ButtonVariant::Chip,
                    t,
                )
                .on_click(player_listener(model, move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.open_custom_workbench_from_ui(&pid_wb, w, cx);
                }))
                .into_any_element(),
            )
        } else {
            None
        };
        rows.push(contribution_row(
            s_ws::plugin_workbench_kind_label(loc),
            s_ws::plugin_workbench_desc(loc, is_active_wb, f.workbench_aux_count, enabled),
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    let theme_row = match f.theme {
        PluginThemeStatus::None => None,
        PluginThemeStatus::Granted { active: true, .. } => Some((
            s_ws::plugin_theme_active_desc(loc),
            Some(badge_pill(s_ws::plugin_theme_active_badge(loc), true, t, cx).into_any_element()),
        )),
        PluginThemeStatus::Granted { enabled: true, .. } => Some((
            s_ws::plugin_theme_available_desc(loc),
            Some(
                chip_button(
                    "plugin-detail-appearance",
                    s_ws::plugin_open_appearance_btn(loc),
                    false,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.appearance_view = AppearanceView::ThemeFonts;
                    this.switch_settings_tab(SettingsTab::Appearance, false, Some(w), cx);
                })),
            ),
        )),
        PluginThemeStatus::Granted { enabled: false, .. } => {
            Some((s_ws::plugin_theme_disabled_desc(loc), None))
        }
        PluginThemeStatus::PermissionDenied => Some((s_ws::plugin_theme_denied_desc(loc), None)),
    };
    if let Some((desc, action)) = theme_row {
        rows.push(contribution_row(
            s_ws::plugin_contrib_theme_title(loc),
            desc,
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    if f.provides_sources() {
        let action = enabled.then(|| {
            chip_button(
                "plugin-detail-sources",
                s_ws::plugin_open_sources_btn(loc),
                false,
                t,
            )
            .on_click(player_listener(model, |this, _, w, cx| {
                this.close_settings_panel();
                this.catalog_ui.browse_page = BrowsePage::Home;
                this.catalog_ui.browse_page_gen = this.catalog().dir_generation();
                this.set_sidebar_mode(SidebarMode::Browse, cx);
                this.reconcile_input_focus(w, cx);
                this.touch_dock_if_visible(cx);
                this.notify_ui(cx);
            }))
        });
        let summaries_el = (!f.source_summary_names.is_empty())
            .then(|| render_source_summary_chips(&f.source_summary_names, 8, loc, t, cx));
        rows.push(contribution_row(
            s_ws::plugin_contrib_sources_title(loc),
            s_ws::plugin_sources_desc(loc, f.source_count, f.source_summary_names.len()),
            summaries_el,
            action,
            rows.is_empty(),
            t,
        ));
    }

    let active_preset = if enabled {
        m.plugins().preset_for_plugin(&f.info.id)
    } else {
        f.manifest.and_then(|mf| mf.preset.clone())
    };
    if let Some(preset) = active_preset {
        let canonical_id = iris_core::preset::plugin_preset_id(&f.info.id);
        let is_active = canonical_id == m.settings().active_preset;
        let action = enabled.then(|| {
            let target_id = if is_active {
                "default".to_owned()
            } else {
                canonical_id
            };
            let btn_label = if is_active {
                p_str::plugin_contrib_preset_exit_btn(loc)
            } else {
                p_str::plugin_contrib_preset_apply_btn(loc)
            };
            chip_button("plugin-detail-preset", btn_label, is_active, t).on_click(player_listener(
                model,
                move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.activate_preset(&target_id, Some(w), cx);
                    this.reconcile_input_focus(w, cx);
                    this.touch_dock_if_visible(cx);
                },
            ))
        });
        rows.push(contribution_row(
            p_str::plugin_contrib_presets_title(loc),
            p_str::plugin_contrib_presets_desc(loc, &preset.name, enabled),
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    let commands = f.manifest.map_or(0, |mf| mf.commands.len());
    if commands > 0 {
        let plugin_filter = f.name.clone();
        let action = enabled.then(|| {
            chip_button(
                "plugin-detail-shortcuts",
                s_ws::plugin_open_shortcuts_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.switch_settings_tab(SettingsTab::Shortcuts, false, Some(w), cx);
                this.set_form_value(settings_keys::SHORTCUT_FILTER, plugin_filter.clone());
                this.notify_ui(cx);
            }))
        });
        rows.push(contribution_row(
            s_ws::plugin_contrib_commands_title(loc),
            s_ws::plugin_commands_desc(loc, commands),
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    if rows.is_empty() {
        return None;
    }
    Some(detail_section(
        s_ws::plugin_contrib_title(loc),
        div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(rows),
        t,
    ))
}

fn contribution_row(
    title: &'static str,
    desc: impl Into<SharedString>,
    extra: Option<AnyElement>,
    action: Option<AnyElement>,
    first: bool,
    t: ThemeTokens,
) -> AnyElement {
    hbetween(10.)
        .w_full()
        .flex_wrap()
        .gap_y(px(PAD_COMPACT))
        .px(px(PAD_CARD))
        .py(px(SPACE_SM))
        .when(!first, |d| d.border_t_1().border_color(t.line))
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(MIN_COL_MD))
                .child(div().text_size(t.text_sm).text_color(t.text).child(title))
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(desc.into()),
                )
                .when_some(extra, |d, el| {
                    d.child(div().pt(px(PAD_CARD_INSET)).child(el))
                }),
        )
        .when_some(action, |d, el| d.child(el))
        .into_any_element()
}

fn render_permissions(f: &PluginFacts<'_>, loc: UiLocale, t: ThemeTokens, cx: &App) -> AnyElement {
    let grants: Vec<Capability> = f
        .installed
        .into_iter()
        .flat_map(|ins| ins.grants.iter().copied())
        .collect();
    let body = if grants.is_empty() {
        div()
            .text_size(t.text_sm)
            .text_color(t.text_faint)
            .child(s_ws::plugin_no_perms(loc))
            .into_any_element()
    } else {
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(SPACE_XS))
            .children(grants.into_iter().map(|cap| {
                let sensitive = matches!(
                    cap,
                    Capability::UiTheme
                        | Capability::MediaSource
                        | Capability::Secrets
                        | Capability::ReadMediaAudio
                        | Capability::ReadLocalFiles
                        | Capability::SubtitleTranslate
                );
                badge_pill(capability_label(loc, cap), sensitive, t, cx)
            }))
            .into_any_element()
    };
    detail_section(s_ws::plugin_perms_title(loc), body, t)
}

fn render_diagnostics_section(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    pid: &str,
    open: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let pid_toggle = pid.to_owned();
    let toggle_label = if open {
        s_ws::collapse_btn(loc)
    } else {
        s_ws::expand_btn(loc)
    };
    let toggle_aria = format!("{} · {toggle_label}", s_ws::diag_title(loc));
    vstack(6.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .child(section_label(s_ws::diag_title(loc), t))
                .child(
                    a11y_action_button(
                        "plugin-detail-diag-toggle",
                        toggle_label,
                        toggle_aria,
                        ButtonVariant::Chip,
                        t,
                    )
                    .aria_expanded(open)
                    .when(open, |d| {
                        d.bg(t.selected).border_color(t.accent).text_color(t.text)
                    })
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.toggle_plugin_diagnostics(&pid_toggle, cx);
                    })),
                ),
        )
        .when(open, |d| {
            d.child(render_plugin_diagnostics_panel(model, m, pid, t, cx))
        })
        .into_any_element()
}

fn render_removal(
    model: &Entity<WindowShell>,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    if f.official {
        return div()
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(s_ws::plugin_official_note(loc))
            .into_any_element();
    }
    let pid = f.info.id.clone();
    let name = f.name.clone();
    let remove_label = s_ws::plugin_remove_btn(loc);
    let remove_aria = format!("{remove_label} · {}", f.name);
    hbetween(10.)
        .w_full()
        .px(px(PAD_CARD))
        .py(px(PAD_PANEL_Y))
        .rounded(t.radius_md)
        .border_1()
        .border_color(t.line)
        .child(
            vstack(2.)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(s_ws::plugin_remove_title(loc)),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::plugin_remove_hint(loc)),
                ),
        )
        .when(f.removable(), |d| {
            d.child(
                a11y_action_button(
                    "plugin-detail-remove",
                    remove_label,
                    remove_aria,
                    ButtonVariant::Danger,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.open_builtin_dialog(
                        BuiltinDialog::ConfirmUninstallPlugin {
                            plugin_id: pid.clone(),
                            plugin_name: name.clone(),
                            keep_data: true,
                        },
                        w,
                        cx,
                    );
                })),
            )
        })
        .into_any_element()
}

fn optional_features(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let deps = &f.manifest?.dependencies;
    if deps.is_empty() {
        return None;
    }
    let loc = m.ui_locale();
    let mut rows = vstack(8.).w_full();
    for (idx, dep) in deps.iter().enumerate() {
        let target = m
            .plugins()
            .list()
            .iter()
            .find(|p| p.id.eq_ignore_ascii_case(&dep.id));
        let status = iris_app::dependency_status(dep, target);
        let mut description = s_ws::plugin_dependency_status(loc, status).to_owned();
        if let Some(info) = target {
            let facts = PluginFacts::new(m, info);
            description.push_str(" · ");
            description.push_str(facts.origin_label(loc));
        }
        let id = target.map(|p| p.id.clone());
        let direct = match status {
            iris_app::DependencyStatus::Missing if dep.github_spec.is_some() => {
                Some(s_ws::plugin_dir_install_btn(loc))
            }
            iris_app::DependencyStatus::Outdated { pinned: false } if dep.github_spec.is_some() => {
                Some(s_ws::dependency_update(loc))
            }
            iris_app::DependencyStatus::Disabled => Some(s_ws::dependency_enable(loc)),
            _ => None,
        };
        let dep = dep.clone();
        let action = if let Some(action) = direct {
            action
        } else if id.is_some() {
            s_ws::dependency_view(loc)
        } else {
            s_ws::plugins_view_label(loc, PluginsView::Discover)
        };
        rows = rows.child(
            hbetween(6.)
                .w_full()
                .flex_wrap()
                .child(
                    vstack(3.)
                        .flex_1()
                        .min_w(px(MIN_COL_MD))
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text)
                                .child(s_ws::plugin_dependency_label(loc, &dep)),
                        )
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(description),
                        ),
                )
                .child(
                    chip_button(("plugin-feature", idx), action, false, t).on_click(
                        model_listener(model, move |this, _, w, cx| {
                            if direct.is_some() {
                                this.process_dependency(dep.clone(), cx);
                            } else if let Some(id) = &id {
                                this.open_plugin_detail(id, w, cx);
                            } else {
                                this.show_plugins_view(PluginsView::Discover, w, cx);
                            }
                        }),
                    ),
                ),
        );
    }
    Some(detail_section(s_ws::dependency_title(loc), rows, t))
}
