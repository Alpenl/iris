//! Software version & auto-update section of the About settings tab:
//! one status row driven by [`UpdaterState`] plus the auto-update policy selector.

use std::time::Instant;

use gpui::{AnyElement, Entity, IntoElement, ParentElement, Styled};
use iris_app::UpdaterState;
use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;

use super::super::WindowShell;
use super::super::kit::form::{segmented, setting_row};
use super::super::kit::{Button, ButtonSize, ButtonVariant, section_label, vstack};
use super::super::strings::settings as s_str;
use super::super::views::model_listener;
use crate::platform::{IS_MACOS, reveal_in_file_manager_label};
use crate::theme::ThemeTokens;

pub(super) fn render_update_section(
    model: &Entity<WindowShell>,
    auto_update_mode: AutoUpdateMode,
    state: &UpdaterState,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let cur_ver = env!("CARGO_PKG_VERSION");
    let title = s_str::client_version_title(loc, cur_ver);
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
                if let UpdaterState::Available {
                    can_replace_in_place: true,
                    info,
                    ..
                } = this.app.updater_state()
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
        UpdaterState::Available {
            info,
            can_replace_in_place,
            fallback_reason,
        } => {
            if *can_replace_in_place && info.asset.is_some() {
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
                let localized_reason = fallback_reason
                    .as_ref()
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
            can_replace_in_place,
            fallback_reason,
        } => {
            if *can_replace_in_place {
                (
                    s_str::update_ready_restart_desc(loc, &info.version, staged.used_delta),
                    Button::text(
                        "upd-restart-btn",
                        s_str::update_restart_btn(loc),
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.apply_ready_update_and_restart(cx);
                    })),
                )
            } else {
                let localized_reason = fallback_reason
                    .as_ref()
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
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.apply_ready_update_and_restart(cx);
                    })),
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

    vstack(10.)
        .w_full()
        .child(section_label(s_str::update_section_label(loc), t))
        .child(setting_row(title, desc, action_btn, t))
        .child(setting_row(
            s_str::auto_update_policy_title(loc),
            s_str::auto_update_policy_hint(loc, IS_MACOS),
            segmented(
                "set-auto-update",
                &s_str::auto_update_options(loc),
                auto_update_mode,
                t,
                model,
                |this, next_mode, _, cx| {
                    let changed = this
                        .app
                        .set_auto_update_mode(next_mode, Instant::now());
                    let should_sync_updater = changed.is_some() || next_mode == AutoUpdateMode::Off;
                    if let Some(wb) = changed {
                        this.apply_workbench_changes(wb, None, cx);
                    }
                    if should_sync_updater {
                        cx.defer(move |cx| {
                            super::super::window_manager::WindowManager::on_auto_update_mode_changed(
                                next_mode, cx,
                            );
                        });
                    }
                },
            ),
            t,
        ))
        .into_any_element()
}
