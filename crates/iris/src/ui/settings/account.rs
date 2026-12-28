//! Account, telemetry preferences and manual report upload. Provider secrets are never part of a view.
use gpui::{AnyElement, App, ClipboardItem, Entity, IntoElement, ParentElement, Styled, div};
use iris_app::account::{Account, AccountError, Action, Provider};
use iris_app::telemetry::{TelemetryPolicy, UploadStatus};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::copy::CopyButton;
use super::super::kit::form::{chip_button, setting_row, toggle};
use super::super::kit::{hstack, text_label, vstack};
use super::super::strings::settings::account as copy;
use super::super::views::model_listener;
use super::super::window_manager::WindowManager;
use super::{Rows, Setting};
use crate::theme::ThemeTokens;

#[cfg(any(debug_assertions, feature = "devtools"))]
fn probe(m: &WindowShell, index: usize) -> impl IntoElement + use<> {
    let slot = m.chrome.probes.account_controls[index].clone();
    gpui::canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
        .absolute()
        .inset_0()
        .size_full()
}

fn account_panel(
    model: &Entity<WindowShell>,
    account: &Account,
    t: ThemeTokens,
    loc: UiLocale,
    cx: &App,
) -> AnyElement {
    let mut panel = vstack(10.).w_full();
    let button = |id: &'static str, label: &'static str, action| {
        chip_button(id, label, false, t)
            .on_click(move |_, _, cx| WindowManager::account_action(action, cx))
    };
    if let Some(error) = account.error() {
        panel = panel.child(text_label(
            copy::error_label(loc, error),
            t.text_sm,
            t.danger,
        ));
    }
    if let Some(pending) = account.pending() {
        if pending == Action::Discover
            && let Some(login) = account.profile().and_then(|p| p.github.as_ref())
        {
            panel = panel.child(div().text_color(t.text).child(format!("GitHub · @{login}")));
        }
        let message = match pending {
            Action::Restore => copy::checking(loc),
            Action::Logout => copy::signing_out(loc),
            Action::Discover => copy::discovering(loc),
            _ if account.cancellable() => copy::complete_in_browser(loc),
            _ => copy::verifying(loc),
        };
        let mut actions = hstack(6.);
        if account.cancellable() {
            actions = actions.child(
                chip_button("cancel-account", copy::cancel(loc), false, t).on_click(|_, _, cx| {
                    if let Some(account) = WindowManager::account(cx) {
                        account.cancel();
                    }
                }),
            );
        }
        return panel
            .child(setting_row(message, "", actions, t))
            .into_any_element();
    }
    let mut actions = hstack(6.).flex_wrap();
    let logout = || {
        let logout = chip_button("logout", copy::sign_out(loc), false, t);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let logout = logout.relative().child(probe(model.read(cx), 2));
        logout.on_click(|_, _, cx| WindowManager::account_action(Action::Logout, cx))
    };
    if account.unchecked() {
        actions = actions.child(button("restore-session", copy::retry(loc), Action::Restore));
        if account.error() == Some(AccountError::Unavailable) {
            actions = actions.child(logout());
        }
        return panel.child(actions).into_any_element();
    }
    let Some(profile) = account.profile() else {
        return panel
            .child(setting_row(
                copy::sign_in(loc),
                copy::sign_in_hint(loc),
                actions
                    .child(button(
                        "login-google",
                        copy::google_login(loc),
                        Action::Login(Provider::Google),
                    ))
                    .child(button(
                        "login-github",
                        copy::github_login(loc),
                        Action::Login(Provider::Github),
                    )),
                t,
            ))
            .into_any_element();
    };
    let mut identities = Vec::new();
    if let Some(name) = &profile.google {
        identities.push(format!("Google · {name}"));
    } else {
        actions = actions.child(button(
            "link-google",
            copy::google_link(loc),
            Action::Link(Provider::Google),
        ));
    }
    if let Some(login) = &profile.github {
        identities.push(format!("GitHub · @{login}"));
    } else {
        actions = actions.child(button(
            "link-github",
            copy::github_link(loc),
            Action::Link(Provider::Github),
        ));
    }
    let hint = if identities.len() == 1 {
        copy::link_hint(loc)
    } else {
        copy::linked(loc)
    };
    panel = panel.child(setting_row(
        identities.join("  ·  "),
        hint,
        actions.child(logout()),
        t,
    ));
    if profile.github.is_none() {
        return panel.into_any_element();
    }
    let url = profile.repository_settings_url();
    let mut controls = hstack(6.).flex_wrap().child(
        chip_button("select-repos", copy::select_repositories(loc), false, t)
            .on_click(move |_, _, cx| cx.open_url(&url)),
    );
    if account.github_authorized() {
        controls = controls.child(button("list-private", copy::refresh(loc), Action::Discover));
    } else {
        controls = controls.child(button(
            "authorize-github",
            copy::authorize(loc),
            Action::AuthorizeGithub,
        ));
    }
    panel = panel.child(setting_row(
        copy::private_plugins(loc),
        copy::private_plugins_hint(loc),
        controls,
        t,
    ));
    if let Some(plugins) = account.plugins() {
        if plugins.is_empty() {
            panel = panel.child(text_label(copy::no_packages(loc), t.text_sm, t.text_muted));
        }
        let busy = model.read(cx).plugins().is_github_installing().is_some();
        for plugin in plugins.iter().cloned() {
            let title = format!("{}/{} · {}", plugin.owner(), plugin.repo(), plugin.tag());
            panel = panel.child(setting_row(
                title,
                plugin.filename().to_owned(),
                chip_button(
                    format!(
                        "private-install:{}/{}:{}",
                        plugin.owner(),
                        plugin.repo(),
                        plugin.tag()
                    ),
                    copy::install(loc),
                    false,
                    t,
                )
                .busy_with_tip(busy, copy::downloading(loc))
                .on_click(model_listener(model, move |this, _, window, cx| {
                    let Some(account) = WindowManager::account(cx) else {
                        return;
                    };
                    if this.plugins().is_github_installing().is_some() {
                        return;
                    }
                    match account.install(&mut this.app, &plugin) {
                        Ok(out) => {
                            let wid = this.window_id;
                            this.apply_plugin_outcome(out, Some(window), cx);
                            cx.defer(move |cx| WindowManager::broadcast_github_mirror(wid, cx));
                        }
                        Err(error) => this.show_error_toast(error, cx),
                    }
                })),
                t,
            ));
        }
    }
    panel.into_any_element()
}

pub(super) fn render(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let mut page = vstack(12.).w_full();
    if let Some(account) = WindowManager::account(cx) {
        page = page.child(account_panel(model, account, t, loc, cx));
    } else {
        let message = if m.app.is_safe_mode() {
            copy::safe_mode(loc)
        } else {
            copy::unconfigured(loc)
        };
        page = page.child(text_label(message, t.text_sm, t.text_muted));
    }
    page.into_any_element()
}

pub(super) fn preferences(rows: &mut Rows, model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let settings = m.settings();
    let enabled = settings.telemetry_enabled;
    let activity = toggle(
        "telemetry",
        enabled,
        t,
        None,
        model_listener(model, |this, &next, _, cx| {
            let change = this.app.workbench_mut().set_telemetry_enabled(next);
            this.apply_workbench_changes(change, None, cx);
        }),
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let activity = activity.relative().child(probe(m, 0));
    let errors = toggle(
        "telemetry-errors",
        enabled && settings.telemetry_errors,
        t,
        (!enabled).then(|| copy::enable_first(loc).into()),
        model_listener(model, |this, &next, _, cx| {
            if this.settings().telemetry_enabled {
                let change = this.app.workbench_mut().set_telemetry_errors(next);
                this.apply_workbench_changes(change, None, cx);
            }
        }),
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let errors = errors.relative().child(probe(m, 1));
    rows.push(
        Setting::Telemetry,
        setting_row(
            copy::allow_telemetry(loc),
            copy::telemetry_hint(loc),
            activity,
            t,
        ),
    );
    rows.push(
        Setting::Errors,
        setting_row(copy::error_summaries(loc), copy::error_hint(loc), errors, t),
    );
    if enabled && settings.privacy_mode {
        rows.plain(text_label(copy::private_mode(loc), t.text_sm, t.text_muted));
    }
}

pub(super) fn report(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let mut page = vstack(8.).w_full();
    if m.app.telemetry_policy() == TelemetryPolicy::Diagnostics
        && let Some(sink) = WindowManager::telemetry(cx)
    {
        let status = sink.upload_status();
        let sending = matches!(status, UploadStatus::Sending);
        let send = chip_button("diagnostic-upload", copy::send_report(loc), false, t)
            .busy_with_tip(sending, copy::sending(loc));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let send = send.relative().child(probe(m, 3));
        let send = send.on_click(model_listener(model, move |this, _, _, cx| {
            if this.app.telemetry_policy() == TelemetryPolicy::Diagnostics
                && !WindowManager::upload_diagnostics(cx)
            {
                this.show_toast(copy::no_errors(loc), cx);
            }
        }));
        page = page.child(setting_row(
            copy::report_title(loc),
            copy::report_hint(loc),
            send,
            t,
        ));
        match status {
            UploadStatus::Sent(receipt) => {
                page = page.child(
                    hstack(8.)
                        .flex_wrap()
                        .child(text_label(
                            format!("{} · {receipt}", copy::sent(loc)),
                            t.text_sm,
                            t.text,
                        ))
                        .child(CopyButton::new(
                            "copy-diagnostic-id",
                            copy::copy_id(loc),
                            loc,
                            t,
                            model,
                            move |_, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(receipt.clone()));
                                true
                            },
                        )),
                );
            }
            UploadStatus::Failed => {
                page = page.child(text_label(copy::failed(loc), t.text_sm, t.danger));
            }
            UploadStatus::Idle | UploadStatus::Sending => {}
        }
    } else {
        let hint = if m.app.is_safe_mode() {
            copy::safe_mode(loc)
        } else if m.settings().privacy_mode {
            copy::private_mode(loc)
        } else if WindowManager::telemetry(cx).is_none() {
            copy::unconfigured(loc)
        } else {
            loc.pick(
                "请在常规中开启遥测和错误摘要",
                "Enable telemetry and error summaries in General",
            )
        };
        page = page.child(setting_row(copy::report_title(loc), hint, div(), t));
    }
    page.into_any_element()
}
