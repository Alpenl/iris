//! Settings -> Plugins -> `Installed` list and Safe Mode plugin management view.

use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Role, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_app::PluginThemeStatus;
use iris_core::locale::UiLocale;
use iris_plugin_host::{SafeModePluginRecord, UpdateCommitState};

use super::super::super::WindowShell;
use super::super::super::kit::form::{chip_button, toggle};
use super::super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, ellipsis_text, hbetween, hstack, section_label,
    stable_element_id, surface_card, text_label, vstack,
};
use super::super::super::state::{PluginInstallTarget, PluginsView};
use super::super::super::strings::settings::workspace as s_ws;
use super::super::super::views::model_listener;
use super::{
    ACCENT_DOT, EMPTY_PAD_Y, GAP_CHIP, MIN_BANNER_W, MIN_COL_LG, PAD_CARD, PAD_CARD_INSET,
    PAD_COMPACT, PAD_ROW_Y, PAD_TIGHT, PluginFacts, a11y_action_button, danger_pill, kind_tile,
    plugin_enabled_listener, render_plugins_dir_row,
};
use crate::theme::{SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};

// ── Safe Mode Plugin Management ───────────────────────────────────────────────

pub(super) fn render_safe_mode_plugins(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let reason_badge = m
        .app
        .launch_mode()
        .safe_mode_reason()
        .map(|reason| s_ws::safe_mode_reason_badge(loc, reason));
    let relaunch_label = s_ws::safe_mode_relaunch_normal_btn(loc);
    let banner = surface_card(10., t)
        .p(px(SPACE_MD))
        .border_color(t.accent)
        .child(
            hbetween(10.)
                .w_full()
                .flex_wrap()
                .gap_y(px(SPACE_SM))
                .child(
                    vstack(4.)
                        .flex_1()
                        .min_w(px(MIN_BANNER_W))
                        .child(
                            hstack(6.)
                                .flex_wrap()
                                .child(div().size(px(ACCENT_DOT)).flex_none().bg(t.accent))
                                .child(
                                    div()
                                        .text_size(t.text_md)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(s_ws::safe_mode_banner_title(loc)),
                                )
                                .when_some(reason_badge, |d, badge| {
                                    d.child(badge_pill(badge, true, t, cx))
                                }),
                        )
                        .child(text_label(
                            s_ws::safe_mode_banner_desc(loc),
                            t.text_sm,
                            t.text_dim,
                        )),
                )
                .child(
                    a11y_action_button(
                        "safe-mode-relaunch-normal",
                        relaunch_label,
                        relaunch_label,
                        ButtonVariant::Primary,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.relaunch_normal_action(cx);
                    })),
                ),
        );

    let inv = m.plugins().safe_mode_inventory();
    let disabled_plugins = &m.settings().disabled_plugins;

    let corrupt_banner = inv.corrupt_error.as_deref().map(|err| {
        let mono_font = ThemeFonts::of(cx).mono;
        surface_card(6., t)
            .p(px(SPACE_MD))
            .border_color(t.danger)
            .child(
                div()
                    .text_size(t.text_md)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.danger)
                    .child(s_ws::safe_mode_corrupt_title(loc)),
            )
            .child(text_label(
                s_ws::safe_mode_corrupt_desc(loc),
                t.text_sm,
                t.text_dim,
            ))
            .child(
                div()
                    .w_full()
                    .px(px(SPACE_SM))
                    .py(px(PAD_COMPACT))
                    .rounded(t.radius_sm)
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(t.line)
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.danger)
                    .child(err.to_owned()),
            )
            .into_any_element()
    });

    // Fail-Closed: never show a fake empty list when directory inspection returned an error.
    let inventory_section: Option<AnyElement> = if inv.plugins.is_empty() {
        inv.corrupt_error.is_none().then(|| {
            surface_card(6., t)
                .py(px(SPACE_LG))
                .items_center()
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .text_center()
                        .child(s_ws::safe_mode_inventory_empty(loc)),
                )
                .into_any_element()
        })
    } else {
        let disabled_next_count = inv
            .plugins
            .iter()
            .filter(|rec| disabled_plugins.iter().any(|id| id == &rec.plugin_id))
            .count();
        Some(
            vstack(8.)
                .w_full()
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(SPACE_XS))
                        .child(section_label(s_ws::safe_mode_inventory_heading(loc), t))
                        .child(text_label(
                            s_ws::safe_mode_inventory_summary(
                                loc,
                                inv.plugins.len(),
                                disabled_next_count,
                            ),
                            t.text_xs,
                            t.text_faint,
                        )),
                )
                .child(
                    vstack(2.)
                        .w_full()
                        .p(px(PAD_CARD_INSET))
                        .rounded(t.radius_md)
                        .bg(t.card_bg)
                        .border_1()
                        .border_color(t.line)
                        .children(inv.plugins.iter().enumerate().map(|(index, rec)| {
                            let disabled_next =
                                disabled_plugins.iter().any(|id| id == &rec.plugin_id);
                            render_safe_mode_plugin_row(
                                model,
                                m,
                                SafeModeRowSpec {
                                    index,
                                    rec,
                                    disabled_next,
                                },
                                t,
                                cx,
                            )
                        })),
                )
                .into_any_element(),
        )
    };

    vstack(12.)
        .w_full()
        .child(banner)
        .when_some(corrupt_banner, |d, el| d.child(el))
        .when_some(inventory_section, |d, el| d.child(el))
        .when_some(render_plugins_dir_row(loc, t, cx), |d, row| d.child(row))
        .into_any_element()
}

struct SafeModeRowSpec<'a> {
    index: usize,
    rec: &'a SafeModePluginRecord,
    disabled_next: bool,
}

fn render_safe_mode_plugin_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    spec: SafeModeRowSpec<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let SafeModeRowSpec {
        index: i,
        rec,
        disabled_next,
    } = spec;
    let loc = m.ui_locale();
    let display_name = rec.name.as_deref().unwrap_or(&rec.plugin_id).to_owned();
    let damaged = rec.record_error.is_some();
    let target = (&rec.plugin_id, &rec.installation_id);

    let status_pill = if disabled_next {
        badge_pill(s_ws::safe_mode_disabled_next_badge(loc), true, t, cx)
    } else {
        badge_pill(s_ws::safe_mode_skipped_badge(loc), false, t, cx)
    };

    // Recovery can durably disable a package, but never activate one in safe mode.
    let pid_disable = rec.plugin_id.clone();
    let name_disable = display_name.clone();
    let disable_el = toggle(
        stable_element_id("safe-mode-disable", target),
        !disabled_next,
        t,
        disabled_next.then(|| s_ws::safe_mode_already_disabled_btn(loc).into()),
        model_listener(model, move |this, &next, _, cx| {
            if next {
                return;
            }
            match this
                .app
                .workbench_mut()
                .safe_mode_disable_plugin(&pid_disable)
            {
                Ok(()) => {
                    super::super::super::window_manager::WindowManager::sync_workbench(this, cx);
                    let cur = this.ui_locale();
                    this.show_toast(s_ws::safe_mode_disabled_toast(cur, &name_disable), cx);
                }
                Err(err) => this.show_error_toast(err, cx),
            }
            this.notify_ui(cx);
        }),
    );

    let uninstall_el = rec
        .installation_id
        .as_ref()
        .filter(|_| !rec.bundled && !damaged)
        .map(|installation| {
            let pid_uninstall = rec.plugin_id.clone();
            let installation = installation.clone();
            let key = format!("safe-uninstall:{pid_uninstall}:{installation}");
            let name_uninstall = display_name.clone();
            let btn_label = if m.is_confirming(&key) {
                s_ws::safe_mode_uninstall_confirm_btn(loc)
            } else {
                s_ws::safe_mode_uninstall_btn(loc)
            };
            let aria = format!("{btn_label} {display_name}");
            a11y_action_button(
                stable_element_id("safe-mode-uninstall", target),
                btn_label,
                aria,
                ButtonVariant::Danger,
                t,
            )
            .on_click(model_listener(model, move |this, _, _, cx| {
                if !this.confirm_destructive(key.clone(), cx) {
                    return;
                }
                match this
                    .app
                    .safe_mode_uninstall_plugin(&pid_uninstall, &installation, false)
                {
                    Ok(()) => {
                        let cur = this.ui_locale();
                        this.show_toast(
                            s_ws::safe_mode_uninstalled_toast(cur, &name_uninstall),
                            cx,
                        );
                    }
                    Err(err) => this.show_error_toast(err, cx),
                }
                this.notify_ui(cx);
            }))
        });

    hbetween(10.)
        .w_full()
        .flex_wrap()
        .gap_y(px(SPACE_SM))
        .px(px(SPACE_SM))
        .py(px(SPACE_SM))
        .when(i > 0, |d| d.border_t_1().border_color(t.line))
        .child(
            vstack(3.)
                .flex_1()
                .min_w(px(MIN_COL_LG))
                .child(
                    hstack(6.).w_full().child(
                        ellipsis_text(display_name)
                            .text_size(t.text_md)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if damaged { t.danger } else { t.text }),
                    ),
                )
                .child(
                    div()
                        .pt(px(PAD_TIGHT))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(GAP_CHIP))
                        .child(status_pill)
                        .when(rec.bundled, |d| {
                            d.child(badge_pill(
                                s_ws::plugin_origin_label(loc, true, false, false),
                                false,
                                t,
                                cx,
                            ))
                        })
                        .when(rec.fault_suspended, |d| {
                            d.child(danger_pill(s_ws::plugin_fault_suspended_badge(loc), t, cx))
                        })
                        .when(
                            rec.commit_state
                                .is_some_and(|state| state != UpdateCommitState::Confirmed),
                            |d| {
                                d.child(badge_pill(
                                    s_ws::safe_mode_pending_first_use_badge(loc),
                                    false,
                                    t,
                                    cx,
                                ))
                            },
                        )
                        .when_some(rec.record_error, |d, code| {
                            d.child(danger_pill(
                                s_ws::safe_mode_record_corrupt_badge(
                                    loc,
                                    iris_app::error_code_label(loc, code),
                                ),
                                t,
                                cx,
                            ))
                        }),
                )
                .when(rec.bundled, |d| {
                    d.child(text_label(
                        s_ws::safe_mode_official_readonly_note(loc),
                        t.text_xs,
                        t.text_faint,
                    ))
                }),
        )
        .child(
            hstack(6.)
                .flex_none()
                .child(text_label(
                    loc.pick("下次启动时启用", "Enable on next launch"),
                    t.text_xs,
                    t.text_dim,
                ))
                .child(disable_el)
                .when_some(uninstall_el, |row, el| {
                    row.child(super::super::MoreActions {
                        id: format!("safe-more-{}", rec.plugin_id).into(),
                        loc,
                        t,
                        actions: el,
                    })
                }),
        )
        .into_any_element()
}

// ── Installed list ────────────────────────────────────────────────────────────

pub(super) fn render_installed(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let facts: Vec<PluginFacts<'_>> = m
        .plugins()
        .list()
        .iter()
        .map(|info| PluginFacts::new(m, info))
        .collect();
    if facts.is_empty() {
        return render_installed_empty(model, loc, t);
    }
    let enabled = facts.iter().filter(|f| f.info.enabled).count();
    let failed = facts.iter().filter(|f| f.needs_attention()).count();
    let has_github = facts.iter().any(|f| f.github().is_some());
    let checking = m.plugins().is_checking_github_updates();

    let toolbar = hbetween(8.)
        .w_full()
        .child(
            ellipsis_text(s_ws::plugins_summary(loc, facts.len(), enabled, failed))
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text_dim),
        )
        .child(
            hstack(6.)
                .flex_none()
                .when(has_github, |d| {
                    d.child(
                        chip_button(
                            "plugins-check-updates",
                            s_ws::check_updates_btn(loc, checking),
                            false,
                            t,
                        )
                        .busy_with_tip(checking, s_ws::check_updates_btn(loc, true))
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                if !this.plugins().is_checking_github_updates() {
                                    this.trigger_github_plugin_update_check(None, cx);
                                }
                            },
                        )),
                    )
                })
                .child(
                    Button::text(
                        "plugins-add",
                        loc.pick("添加插件", "Add Plugins"),
                        ButtonVariant::Primary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.show_plugins_view(PluginsView::Discover, w, cx)
                    })),
                ),
        );

    let body = vstack(2.)
        .w_full()
        .children(facts.iter().map(|f| render_plugin_row(model, m, f, t, cx)));
    vstack(10.)
        .w_full()
        .child(toolbar)
        .child(body)
        .into_any_element()
}

fn render_installed_empty(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    surface_card(8., t)
        .items_center()
        .py(px(EMPTY_PAD_Y))
        .child(text_label(
            s_ws::plugins_empty_title(loc),
            t.text_md,
            t.text,
        ))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .text_center()
                .child(s_ws::plugins_empty_hint(loc)),
        )
        .child(
            Button::text(
                "plugins-empty-browse",
                loc.pick("添加插件", "Add Plugins"),
                ButtonVariant::Primary,
                ButtonSize::Sm,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.show_plugins_view(PluginsView::Discover, w, cx);
            })),
        )
        .into_any_element()
}

/// One attention badge at most; the detail page carries the full story.
fn plugin_row_badge(
    m: &WindowShell,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    if f.fault_suspended {
        Some(danger_pill(s_ws::plugin_fault_suspended_badge(loc), t, cx).into_any_element())
    } else if f.security_blocked {
        Some(danger_pill(s_ws::plugin_security_blocked_badge(loc), t, cx).into_any_element())
    } else if f.failed {
        Some(danger_pill(s_ws::plugin_failed_badge(loc), t, cx).into_any_element())
    } else if !f.api_compat.is_compatible() {
        Some(danger_pill(s_ws::plugin_api_incompat_badge(loc), t, cx).into_any_element())
    } else if f.info.runtime_auto_paused {
        Some(badge_pill(s_ws::plugin_auto_paused_badge(loc), true, t, cx).into_any_element())
    } else if f.is_active_workbench(m) {
        Some(badge_pill(s_ws::plugin_workbench_active_badge(loc), true, t, cx).into_any_element())
    } else if m.plugins().github_card_state(&f.info.id).is_some() {
        Some(badge_pill(s_ws::plugin_update_badge(loc), true, t, cx).into_any_element())
    } else if matches!(f.theme, PluginThemeStatus::Granted { active: true, .. }) {
        Some(badge_pill(s_ws::plugin_theme_active_badge(loc), true, t, cx).into_any_element())
    } else {
        None
    }
}

fn render_plugin_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();

    let enabled = f.info.enabled;
    let target = PluginInstallTarget::capture(f.info);
    let pid_open = f.info.id.clone();
    let attention = f.needs_attention();
    let row_aria = format!("{} · {}", f.name, f.runtime_detail);
    let badge = plugin_row_badge(m, f, loc, t, cx);
    let summary = if attention {
        Some(f.runtime_detail.clone())
    } else {
        f.manifest
            .map(|mf| mf.description.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let details = f.info.id.clone();
    let remove = target.clone();
    let name = f.name.clone();
    let actions = hstack(6.)
        .flex_wrap()
        .child(
            chip_button("plugin-row-details", loc.pick("详情", "Details"), false, t)
                .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                    this.open_plugin_detail(&details, w, cx);
                })),
        )
        .when(f.removable(), |d| {
            d.child(
                Button::text(
                    "plugin-row-remove",
                    s_ws::plugin_remove_btn(loc),
                    ButtonVariant::Danger,
                    ButtonSize::Sm,
                    t,
                )
                .on_click_in_row(model_listener(model, move |this, _, w, cx| {
                    if remove.current(this.plugins().list()).is_some() {
                        this.open_builtin_dialog(
                            crate::ui::state::BuiltinDialog::ConfirmUninstallPlugin {
                                target: remove.clone(),
                                plugin_name: name.clone(),
                                keep_data: true,
                            },
                            w,
                            cx,
                        );
                    }
                })),
            )
        });
    div()
        .id(stable_element_id("plugin-row", &target))
        .role(Role::Button)
        .aria_label(row_aria)
        .w_full()
        .px(px(SPACE_SM))
        .py(px(PAD_ROW_Y))
        .flex()
        .items_center()
        .gap(px(PAD_CARD))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.open_plugin_detail(&pid_open, w, cx);
        }))
        .child(kind_tile(f.kind_icon(), false, enabled, attention, t))
        .child(
            vstack(2.)
                .flex_1()
                .min_w_0()
                .child(
                    hstack(6.).w_full().child(
                        ellipsis_text(f.name.clone())
                            .text_size(t.text_md)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if enabled { t.text } else { t.text_muted }),
                    ),
                )
                .when_some(summary, |d, v| {
                    d.child(
                        ellipsis_text(v)
                            .text_size(t.text_sm)
                            .text_color(if attention { t.danger } else { t.text_dim }),
                    )
                })
                .children(super::dependency_warnings(m, f.info, t)),
        )
        .when_some(badge, |d, el| d.child(el))
        .child(toggle(
            "plugin-row-toggle",
            enabled,
            t,
            None,
            plugin_enabled_listener(model, target),
        ))
        .child(super::super::MoreActions {
            id: format!("plugin-more-{}", f.info.id).into(),
            loc,
            t,
            actions: actions.into_any_element(),
        })
        .into_any_element()
}
