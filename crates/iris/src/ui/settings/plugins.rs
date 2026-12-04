//! Plugins management settings tab: install (GitHub/package/dev), rescan, reveal
//! folder, capability audit, community directory, diagnostics, enable/disable,
//! and read-only theme/source status badges linking to Appearance / Sources.

#[cfg(any(debug_assertions, feature = "devtools"))]
use gpui::PathPromptOptions;
use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::Capability;
use iris_app::PluginThemeStatus;
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;
use iris_plugin_host::{PluginInfo, PluginStatus, plugins_dir};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, toggle};
use super::super::kit::{badge_pill, bordered_button, hbetween, surface_card, vstack};
use super::super::state::{BuiltinDialog, SettingsTab};
use super::super::strings::settings::{self as s_str, workspace as s_ws};
use super::super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(super) fn settings_plugins(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let list = m.plugins().list();
    let active_sources: Vec<String> = m
        .plugins()
        .media_sources()
        .into_iter()
        .map(|(pid, _, _)| pid.to_string())
        .collect();
    let dir = plugins_dir();
    let dir_text = dir
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| s_str::unknown_value(loc).into());
    let gh_installing = m.plugins().is_github_installing().is_some();
    let gh_checking = m.plugins().is_checking_github_updates();
    let has_github_plugins = list.iter().any(|info| {
        info.installed
            .as_ref()
            .or_else(|| info.binding.as_ref().map(|b| &b.installed))
            .is_some_and(|ins| ins.github.is_some())
    });

    let cards: Vec<AnyElement> = list
        .iter()
        .enumerate()
        .map(|(i, info)| {
            let source_count = active_sources.iter().filter(|p| *p == &info.id).count();
            render_plugin_card(model, m, i, info.clone(), source_count, t, cx)
        })
        .collect();

    vstack(12.)
        .w_full()
        .child(
            vstack(8.)
                .w_full()
                .pb(px(10.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    vstack(2.)
                        .w_full()
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(s_ws::plugins_header_title(loc)),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w(px(0.))
                                .font_family(mono_font)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(dir_text),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            bordered_button(
                                "install-gh-plugin",
                                s_ws::install_github_btn(loc, gh_installing),
                                true,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, w, cx| {
                                    this.open_builtin_dialog(
                                        BuiltinDialog::InstallGithubPlugin,
                                        w,
                                        cx,
                                    );
                                },
                            )),
                        )
                        .child(
                            bordered_button(
                                "install-plugin",
                                s_ws::install_local_pkg_btn(loc),
                                false,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                |this, _, _, cx| {
                                    this.choose_plugin_package(cx);
                                },
                            )),
                        )
                        .when_some(dev_open_dir_button(model, loc, t), |d, btn| d.child(btn))
                        .when(has_github_plugins, |d| {
                            d.child(
                                bordered_button(
                                    "check-gh-plugins",
                                    s_ws::check_updates_btn(loc, gh_checking),
                                    false,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, _, cx| {
                                        this.trigger_github_plugin_update_check(None, cx);
                                    },
                                )),
                            )
                        })
                        .child(
                            bordered_button(
                                "reload-plugins",
                                s_ws::rescan_plugins_btn(loc),
                                false,
                                t,
                            )
                            .on_click(model_listener(model, |this, _, _, cx| {
                                this.reload_plugins(cx)
                            })),
                        )
                        .when_some(dir, |d, p| {
                            d.child(
                                bordered_button(
                                    "open-plugins-dir",
                                    s_ws::open_plugins_dir_btn(loc),
                                    false,
                                    t,
                                )
                                .on_click(move |_, _, cx| {
                                    let _ = std::fs::create_dir_all(&p);
                                    cx.reveal_path(&p);
                                }),
                            )
                        }),
                ),
        )
        .child(super::plugin_directory::render_capability_audit_card(
            model, m, loc, t, cx,
        ))
        .child(super::plugin_directory::render_plugin_directory_card(
            model, m, window, loc, t, cx,
        ))
        .children(cards)
}

fn render_plugin_card(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    i: usize,
    info: PluginInfo,
    source_count: usize,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let pid = info.id.clone();
    let pid_toggle = pid.clone();
    let pid_diag = pid.clone();
    let is_official = pid.to_ascii_lowercase().starts_with("iris.");
    let enabled = info.enabled;
    let diag_open = m.is_plugin_diagnostics_open(&pid);
    let manifest = info
        .binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref());
    let installed_rec = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed));
    let github_row = installed_rec
        .and_then(|ins| ins.github.as_deref())
        .map(|gh| {
            super::plugin_github::render_plugin_github_row(
                model,
                i,
                &pid,
                gh,
                m.plugins().github_card_state(&pid),
                loc,
                t,
                cx,
            )
        });
    let theme_status = m.app.plugin_theme_status(&pid);
    let has_theme_spec = theme_status != PluginThemeStatus::None;
    let has_sources = manifest.is_some_and(|m| m.source_provider.is_some()) || source_count > 0;
    let source_tag = s_ws::plugin_source_tag(
        loc,
        is_official,
        manifest.is_some_and(|m| m.entry.is_none()),
    );
    let (status_text, status_error) = match &info.status {
        PluginStatus::Dormant => (s_ws::plugin_status_dormant(loc).to_owned(), false),
        PluginStatus::Loading => (s_ws::plugin_status_loading(loc).to_owned(), false),
        PluginStatus::Ready => (s_ws::plugin_status_ready(loc).to_owned(), false),
        PluginStatus::Stopping => (s_ws::plugin_status_stopping(loc).to_owned(), false),
        PluginStatus::Disabled => (s_ws::plugin_status_disabled(loc).to_owned(), false),
        PluginStatus::Failed(error) => (
            s_ws::plugin_status_failed(loc, iris_app::error_code_label_for(loc, *error)),
            true,
        ),
    };
    let status_for_diag = status_text.clone();
    let name = manifest.map_or_else(|| pid.clone(), |m| m.name.clone());
    let name_for_del = name.clone();
    let version = manifest.map_or_else(String::new, |m| m.version.clone());
    let description = manifest.map_or_else(String::new, |m| m.description.clone());
    let perm_pills = installed_rec
        .into_iter()
        .flat_map(|ins| ins.grants.iter().copied())
        .map(|perm| {
            let hi = matches!(
                perm,
                Capability::UiTheme | Capability::MediaSource | Capability::Secrets
            );
            badge_pill(
                super::super::strings::chrome::capability_label(loc, perm),
                hi,
                t,
                cx,
            )
        });

    let theme_indicator: Option<AnyElement> = match theme_status {
        PluginThemeStatus::None => None,
        PluginThemeStatus::Granted { active: true, .. } => {
            Some(badge_pill(s_ws::plugin_theme_active_badge(loc), true, t, cx).into_any_element())
        }
        PluginThemeStatus::Granted {
            enabled: true,
            active: false,
        } => Some(
            chip_button(
                ("plugin-open-appearance", i),
                s_ws::plugin_open_appearance_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                this.switch_settings_tab(SettingsTab::Appearance, false, cx);
            }))
            .into_any_element(),
        ),
        PluginThemeStatus::Granted { enabled: false, .. } => None,
        PluginThemeStatus::PermissionDenied => Some(
            div()
                .flex_none()
                .px(px(6.))
                .py(px(1.))
                .rounded(t.radius_sm)
                .bg(t.panel)
                .border_1()
                .border_color(t.danger)
                .text_size(t.text_xs)
                .text_color(t.danger)
                .whitespace_nowrap()
                .child(s_ws::plugin_theme_denied_badge(loc))
                .into_any_element(),
        ),
    };

    surface_card(6., t)
        .id(("plugin-card", i))
        .child(
            hbetween(10.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(name),
                        )
                        .child(
                            div()
                                .font_family(mono_font)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .whitespace_nowrap()
                                .child(format!("v{version}")),
                        )
                        .child(badge_pill(source_tag, false, t, cx))
                        .when(has_theme_spec, |d| {
                            d.child(badge_pill(s_ws::plugin_theme_badge(loc), true, t, cx))
                        })
                        .when(source_count > 0, |d| {
                            d.child(badge_pill(
                                s_ws::plugin_sources_count_badge(loc, source_count),
                                false,
                                t,
                                cx,
                            ))
                        })
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(if status_error { t.danger } else { t.text_faint })
                                .child(status_text),
                        ),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .max_w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .when_some(theme_indicator, |d, el| d.child(el))
                        .when(has_sources && enabled, |d| {
                            d.child(
                                chip_button(
                                    ("plugin-open-sources", i),
                                    s_ws::plugin_open_sources_btn(loc),
                                    false,
                                    t,
                                )
                                .on_click(model_listener(
                                    model,
                                    |this, _, w, cx| {
                                        this.overlays.settings_open = false;
                                        this.set_sidebar_mode(SidebarMode::Sources, cx);
                                        this.focus.focus(w);
                                        this.notify_ui(cx);
                                    },
                                )),
                            )
                        })
                        .when_some(
                            if !is_official && !matches!(info.status, PluginStatus::Stopping) {
                                dev_reload_chip(model, m, i, &pid, t)
                            } else {
                                None
                            },
                            |d, btn| d.child(btn),
                        )
                        .child(
                            chip_button(
                                ("plugin-diag", i),
                                s_ws::plugin_diag_btn(loc, diag_open),
                                diag_open || status_error,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                move |this, _, _, cx| {
                                    this.toggle_plugin_diagnostics(&pid_diag, cx);
                                },
                            )),
                        )
                        .when(
                            !is_official && !matches!(info.status, PluginStatus::Stopping),
                            |d| {
                                let pid_del = pid.clone();
                                d.child(
                                    chip_button(
                                        ("plugin-del", i),
                                        s_str::delete_label(loc),
                                        false,
                                        t,
                                    )
                                    .on_click(model_listener(
                                        model,
                                        move |this, _, w, cx| {
                                            this.open_builtin_dialog(
                                                BuiltinDialog::ConfirmUninstallPlugin {
                                                    plugin_id: pid_del.clone(),
                                                    plugin_name: name_for_del.clone(),
                                                    keep_data: true,
                                                },
                                                w,
                                                cx,
                                            );
                                        },
                                    )),
                                )
                            },
                        )
                        .child(toggle(
                            ("plugin-toggle", i),
                            enabled,
                            t,
                            model_listener(model, move |this, _, _, cx| {
                                this.toggle_plugin_enabled(&pid_toggle, !enabled, cx);
                            }),
                        )),
                ),
        )
        .when(!description.is_empty(), |d| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(description),
            )
        })
        .when_some(github_row, |d, row| d.child(row))
        .child(div().flex().flex_wrap().gap(px(4.)).children(perm_pills))
        .when(diag_open, |d| {
            d.child(super::plugin_diagnostics::render_plugin_diagnostics_panel(
                model,
                m,
                i,
                &pid,
                &status_for_diag,
                status_error,
                t,
                cx,
            ))
        })
        .into_any_element()
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn dev_open_dir_button(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
) -> Option<AnyElement> {
    Some(
        bordered_button(
            "open-dev-plugin-dir",
            s_ws::dev_plugin_dir_btn(loc),
            false,
            t,
        )
        .on_click(model_listener(model, |this, _, _, cx| {
            if this.has_host_consent() {
                return;
            }
            let prompt = s_ws::dev_plugin_dir_prompt(this.ui_locale());
            let request = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(prompt.into()),
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(Some(paths))) = request.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |this, cx| {
                        let (_, out) = this.app.debug_dev_review_path(path);
                        this.apply_plugin_outcome(out, None, cx);
                    });
                }
            })
            .detach();
        }))
        .into_any_element(),
    )
}

#[cfg(not(any(debug_assertions, feature = "devtools")))]
fn dev_open_dir_button(
    _model: &Entity<WindowShell>,
    _loc: UiLocale,
    _t: ThemeTokens,
) -> Option<AnyElement> {
    None
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn dev_reload_chip(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    i: usize,
    pid: &str,
    t: ThemeTokens,
) -> Option<AnyElement> {
    m.app.debug_dev_source_path(pid)?;
    let pid_dev = pid.to_owned();
    let loc = m.ui_locale();
    Some(
        chip_button(
            ("plugin-dev-reload", i),
            s_ws::dev_plugin_reload_btn(loc),
            true,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let (_, out) = this.app.debug_dev_reload_plugin(&pid_dev, None);
            this.apply_plugin_outcome(out, None, cx);
        }))
        .into_any_element(),
    )
}

#[cfg(not(any(debug_assertions, feature = "devtools")))]
fn dev_reload_chip(
    _model: &Entity<WindowShell>,
    _m: &WindowShell,
    _i: usize,
    _pid: &str,
    _t: ThemeTokens,
) -> Option<AnyElement> {
    None
}
