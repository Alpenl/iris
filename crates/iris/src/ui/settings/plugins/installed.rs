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
    surface_card, vstack,
};
use super::super::super::state::PluginsView;
use super::super::super::strings::settings::workspace as s_ws;
use super::super::super::views::model_listener;
use super::{
    ACCENT_DOT, EMPTY_PAD_Y, GAP_CHIP, MIN_BANNER_W, MIN_COL_LG, PAD_CARD, PAD_CARD_INSET,
    PAD_COMPACT, PAD_ROW_Y, PAD_TIGHT, PluginFacts, a11y_action_button, danger_pill, kind_tile,
    plugin_enabled_listener, render_plugins_dir_row, render_source_summary_chips,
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
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(s_ws::safe_mode_banner_desc(loc)),
                        ),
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
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(s_ws::safe_mode_corrupt_desc(loc)),
            )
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
                        .child(div().text_size(t.text_xs).text_color(t.text_faint).child(
                            s_ws::safe_mode_inventory_summary(
                                loc,
                                inv.plugins.len(),
                                disabled_next_count,
                            ),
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
    let mono_font = ThemeFonts::of(cx).mono;
    let display_name = rec.name.as_deref().unwrap_or(&rec.plugin_id).to_owned();
    let damaged = rec.record_error.is_some();
    let can_uninstall = !rec.bundled && !damaged;
    let confirming_uninstall =
        can_uninstall && m.is_confirming_parts(&["safe-uninstall:", &rec.plugin_id]);

    let status_pill = if disabled_next {
        badge_pill(s_ws::safe_mode_disabled_next_badge(loc), true, t, cx)
    } else {
        badge_pill(s_ws::safe_mode_skipped_badge(loc), false, t, cx)
    };

    let disable_el: AnyElement = if disabled_next {
        div()
            .px(px(SPACE_SM))
            .h(t.control_h_sm)
            .flex_none()
            .flex()
            .items_center()
            .rounded(t.radius_sm)
            .border_1()
            .border_color(t.line)
            .bg(t.window_bg)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(s_ws::safe_mode_already_disabled_btn(loc))
            .into_any_element()
    } else {
        let pid_disable = rec.plugin_id.clone();
        let name_disable = display_name.clone();
        let btn_label = s_ws::safe_mode_disable_btn(loc);
        let aria = format!("{btn_label} {display_name}");
        a11y_action_button(
            ("safe-mode-disable", i),
            btn_label,
            aria,
            ButtonVariant::Secondary,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            match this
                .app
                .workbench_mut()
                .safe_mode_disable_plugin(&pid_disable)
            {
                Ok(()) => {
                    super::super::super::window_manager::WindowManager::defer_workbench_sync(
                        this, cx,
                    );
                    let cur = this.ui_locale();
                    this.show_toast(s_ws::safe_mode_disabled_toast(cur, &name_disable), cx);
                }
                Err(err) => this.show_error_toast(err, cx),
            }
            this.notify_ui(cx);
        }))
        .into_any_element()
    };

    let uninstall_el: Option<AnyElement> = can_uninstall.then(|| {
        let pid_uninstall = rec.plugin_id.clone();
        let name_uninstall = display_name.clone();
        let btn_label = if confirming_uninstall {
            s_ws::safe_mode_uninstall_confirm_btn(loc)
        } else {
            s_ws::safe_mode_uninstall_btn(loc)
        };
        let aria = format!("{btn_label} {display_name}");
        a11y_action_button(
            ("safe-mode-uninstall", i),
            btn_label,
            aria,
            ButtonVariant::Danger,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let key = format!("safe-uninstall:{pid_uninstall}");
            if !this.confirm_destructive(key, cx) {
                return;
            }
            match this.app.safe_mode_uninstall_plugin(&pid_uninstall, false) {
                Ok(()) => {
                    let cur = this.ui_locale();
                    this.show_toast(s_ws::safe_mode_uninstalled_toast(cur, &name_uninstall), cx);
                }
                Err(err) => this.show_error_toast(err, cx),
            }
            this.notify_ui(cx);
        }))
        .into_any_element()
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
                    hstack(6.)
                        .w_full()
                        .child(
                            ellipsis_text(display_name)
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if damaged { t.danger } else { t.text }),
                        )
                        .when_some(rec.version.as_deref(), |d, ver| {
                            d.child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font.clone())
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(format!("v{ver}")),
                            )
                        }),
                )
                .child(
                    ellipsis_text(rec.plugin_id.clone())
                        .w_full()
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint),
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
                    d.child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_ws::safe_mode_official_readonly_note(loc)),
                    )
                }),
        )
        .child(
            hstack(6.)
                .flex_none()
                .child(disable_el)
                .when_some(uninstall_el, |row, el| row.child(el)),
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
                    chip_button("plugins-rescan", s_ws::rescan_plugins_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.reload_plugins(cx)
                        })),
                ),
        );

    let body = if facts.is_empty() {
        render_installed_empty(model, loc, t)
    } else {
        vstack(2.)
            .w_full()
            .p(px(PAD_CARD_INSET))
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(
                facts
                    .iter()
                    .enumerate()
                    .map(|(i, f)| render_plugin_row(model, m, i, f, t, cx)),
            )
            .into_any_element()
    };

    vstack(10.)
        .w_full()
        .child(toolbar)
        .child(body)
        .when_some(render_plugins_dir_row(loc, t, cx), |d, row| d.child(row))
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
        .child(
            div()
                .text_size(t.text_md)
                .text_color(t.text)
                .child(s_ws::plugins_empty_title(loc)),
        )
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
                s_ws::browse_directory_btn(loc),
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
    i: usize,
    f: &PluginFacts<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let enabled = f.info.enabled;
    let pid_open = f.info.id.clone();
    let attention = f.needs_attention();
    let row_aria = format!("{} · {}", f.name, f.runtime_detail);
    let badge = plugin_row_badge(m, f, loc, t, cx);
    let summary_preview = (!f.source_summary_names.is_empty())
        .then(|| render_source_summary_chips(&f.source_summary_names, 3, loc, t, cx));

    div()
        .id(("plugin-row", i))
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
                    hstack(6.)
                        .w_full()
                        .child(
                            ellipsis_text(f.name.clone())
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if enabled { t.text } else { t.text_muted }),
                        )
                        .when(!f.version().is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(format!("v{}", f.version())),
                            )
                        }),
                )
                .child(
                    hstack(0.)
                        .w_full()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(div().flex_none().child(format!(
                            "{} · {} · ",
                            f.kind_label(loc),
                            f.origin_label(loc)
                        )))
                        .child(
                            ellipsis_text(f.runtime_detail.clone())
                                .flex_1()
                                .when(attention, |d| d.text_color(t.danger)),
                        ),
                )
                .children(super::dependency_warnings(m, f.info, t))
                .when_some(summary_preview, |d, chips| d.child(chips)),
        )
        .when_some(badge, |d, el| d.child(el))
        .child(toggle(
            ("plugin-row-toggle", i),
            enabled,
            t,
            None,
            plugin_enabled_listener(model, f.info.id.clone()),
        ))
        .child(
            div()
                .flex_none()
                .text_size(t.text_lg)
                .text_color(t.text_faint)
                .child("›"),
        )
        .into_any_element()
}
