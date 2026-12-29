//! Version and update status on About, update policy on General.
use gpui::{AnyElement, Entity, IntoElement};
#[cfg(any(debug_assertions, feature = "devtools"))]
use gpui::{ParentElement, Styled};
use iris_app::UpdaterState;
use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;

use super::super::WindowShell;
use super::super::kit::form::{segmented, setting_row};
use super::super::kit::{Button, ButtonSize, ButtonVariant};
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use crate::platform::reveal_in_file_manager_label;
use crate::theme::ThemeTokens;

pub(super) fn render_update_section(
    model: &Entity<WindowShell>,
    auto_update_mode: AutoUpdateMode,
    state: &UpdaterState,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let cur_ver = env!("CARGO_PKG_VERSION");
    let title = format!("Iris {cur_ver}");
    let check = |label: &'static str| {
        Button::text(
            "upd-check-btn",
            label,
            ButtonVariant::Secondary,
            ButtonSize::Md,
            t,
        )
        .busy_with_tip(matches!(state, UpdaterState::Checking { .. }), label)
        .on_click(model_listener(model, |this, _, _, cx| {
            if matches!(
                this.app.updater_state(),
                UpdaterState::Idle | UpdaterState::UpToDate { .. }
            ) {
                this.trigger_manual_update_check(cx);
            }
        }))
    };
    let download = |label: &'static str, variant| {
        Button::text("upd-download-btn", label, variant, ButtonSize::Md, t)
            .busy_with_tip(matches!(state, UpdaterState::Downloading { .. }), label)
            .on_click(model_listener(model, |this, _, _, cx| {
                if let UpdaterState::Available { info, replacement } = this.app.updater_state()
                    && replacement.can_replace_in_place()
                    && info.asset.is_some()
                {
                    this.trigger_update_download(cx);
                }
            }))
    };
    let (desc, action_btn): (String, AnyElement) = match state {
        UpdaterState::Idle => (
            s_str::update_idle_desc(loc, auto_update_mode).into(),
            check(s_str::update_check_btn(loc)),
        ),
        UpdaterState::Checking { .. } => (
            s_str::update_checking_desc(loc).into(),
            check(s_str::update_checking_btn(loc)),
        ),
        UpdaterState::UpToDate { .. } => (
            s_str::update_up_to_date_desc(loc, cur_ver),
            check(s_str::update_recheck_btn(loc)),
        ),
        UpdaterState::Available { info, replacement } => {
            if replacement.can_replace_in_place() && info.asset.is_some() {
                (
                    s_str::update_available_download_desc(
                        loc,
                        &info.version,
                        info.delta.as_ref().map(|d| d.size),
                        info.delta
                            .as_ref()
                            .and_then(|d| d.full_size)
                            .or_else(|| info.asset.as_ref().and_then(|a| a.size)),
                    ),
                    download(s_str::update_download_btn(loc), ButtonVariant::Primary),
                )
            } else {
                let url = info.html_url.clone();
                let localized_reason = replacement
                    .fallback_reason()
                    .map(|r| iris_app::updater::format_fallback_reason(loc, r));
                (
                    s_str::update_available_fallback_desc(
                        loc,
                        &info.version,
                        localized_reason.as_deref(),
                    ),
                    Button::text(
                        "upd-open-rel-btn",
                        s_str::update_open_release_btn(loc),
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url)),
                )
            }
        }
        UpdaterState::Downloading {
            info,
            downloaded_bytes,
            total_bytes,
            is_delta,
        } => (
            s_str::update_downloading_desc(
                loc,
                &info.version,
                *downloaded_bytes,
                *total_bytes,
                *is_delta,
            ),
            download(s_str::update_downloading_btn(loc), ButtonVariant::Secondary),
        ),
        UpdaterState::ReadyToRestart {
            info,
            staged,
            replacement,
        } => {
            // The updater owns the single in-flight handoff. Revalidate both
            // the payload and the requested action before entering its draft guard.
            let expected = staged.clone();
            let restart = replacement.can_replace_in_place();
            let apply = model_listener(model, move |this, _: &gpui::ClickEvent, _, cx| {
                if let UpdaterState::ReadyToRestart {
                    staged,
                    replacement,
                    ..
                } = this.app.updater_state()
                    && *staged == expected
                    && replacement.can_replace_in_place() == restart
                {
                    this.apply_ready_update_and_restart(cx);
                }
            });
            if restart {
                (
                    s_str::update_ready_restart_desc(loc, &info.version, staged.used_delta),
                    Button::text(
                        "upd-restart-btn",
                        loc.pick("重启并更新", "Restart and update"),
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .tooltip(super::super::kit::tip(s_str::update_restart_btn(loc), None))
                    .on_click(apply),
                )
            } else {
                let localized_reason = replacement
                    .fallback_reason()
                    .map(|r| iris_app::updater::format_fallback_reason(loc, r));
                (
                    s_str::update_ready_fallback_desc(
                        loc,
                        &info.version,
                        localized_reason.as_deref(),
                    ),
                    Button::text(
                        "upd-reveal-staged-btn",
                        reveal_in_file_manager_label(loc),
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(apply),
                )
            }
        }
        UpdaterState::Error {
            kind,
            message,
            retry_info,
            ..
        } => {
            let has_retry = retry_info.is_some();
            (
                iris_app::updater::format_updater_error(loc, kind, message),
                Button::text(
                    "upd-retry-btn",
                    s_str::update_retry_btn(loc, has_retry),
                    ButtonVariant::Secondary,
                    ButtonSize::Md,
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    if has_retry {
                        this.trigger_update_download(cx);
                    } else {
                        this.trigger_manual_update_check(cx);
                    }
                })),
            )
        }
    };

    #[cfg(any(debug_assertions, feature = "devtools"))]
    let action_btn = gpui::div()
        .relative()
        .child(action_btn)
        .child(super::settings_probe(model, 3));
    setting_row(title, desc, action_btn, t).into_any_element()
}

pub(super) fn policy(
    model: &Entity<WindowShell>,
    auto_update_mode: AutoUpdateMode,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let policy = segmented(
        "set-auto-update",
        &s_str::auto_update_options(loc),
        auto_update_mode,
        t,
        model,
        |this, next_mode, _, cx| {
            if let Some(wb) = this.app.workbench_mut().set_auto_update_mode(next_mode) {
                this.apply_workbench_changes(wb, None, cx);
            }
        },
    );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let policy = policy.relative().child(super::settings_probe(model, 2));
    setting_row(s_str::auto_update_policy_title(loc), "", policy, t).into_any_element()
}
