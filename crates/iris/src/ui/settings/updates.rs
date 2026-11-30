//! "软件版本与自动更新" section of the appearance tab: one status row driven by
//! [`UpdaterState`] plus the auto-update policy selector.

use std::time::Instant;

use gpui::{
    AnyElement, Entity, IntoElement, ParentElement, StatefulInteractiveElement, Styled, px,
};
use iris_core::settings::AutoUpdateMode;
use iris_core::updater::UpdaterState;

use super::super::WindowShell;
use super::super::kit::form::{segmented, setting_row};
use super::super::kit::{ButtonSize, ButtonVariant, button, section_label, vstack};
use super::super::views::model_listener;
use crate::platform::REVEAL_IN_FILE_MANAGER_LABEL;
use crate::theme::ThemeTokens;

pub(super) fn render_update_section(
    model: &Entity<WindowShell>,
    auto_update_mode: AutoUpdateMode,
    state: &UpdaterState,
    t: ThemeTokens,
) -> AnyElement {
    let cur_ver = env!("CARGO_PKG_VERSION");
    let title = format!("客户端版本 · v{cur_ver}");
    let (desc, action_btn): (String, AnyElement) = match state {
        UpdaterState::Idle => (
            match auto_update_mode {
                AutoUpdateMode::AutoDownload => {
                    "启动后自动检查 GitHub Releases 正式版，并在后台静默下载与 SHA-256 校验".into()
                }
                AutoUpdateMode::NotifyOnly => "启动后自动检查新版本并提示，需手动确认后下载".into(),
                AutoUpdateMode::Off => "已关闭自动检查，可随时点击右侧按钮手动检查更新".into(),
            },
            button(
                "upd-check-btn",
                "检查更新",
                ButtonVariant::Secondary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                this.trigger_manual_update_check(cx);
            }))
            .into_any_element(),
        ),
        UpdaterState::Checking { .. } => (
            "正在连接更新源检查最新稳定版本…".into(),
            button(
                "upd-checking-btn",
                "检查中…",
                ButtonVariant::Secondary,
                ButtonSize::Md,
                t,
            )
            .into_any_element(),
        ),
        UpdaterState::UpToDate { .. } => (
            format!("当前已是最新正式版本（v{cur_ver}）"),
            button(
                "upd-recheck-btn",
                "重新检查",
                ButtonVariant::Secondary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                this.trigger_manual_update_check(cx);
            }))
            .into_any_element(),
        ),
        UpdaterState::Available {
            info,
            can_replace_in_place,
            fallback_reason,
        } => {
            if *can_replace_in_place && info.asset.is_some() {
                (
                    format!(
                        "发现新版本 v{}，点击右侧按钮后台下载并校验更新包",
                        info.version
                    ),
                    button(
                        "upd-download-btn",
                        "下载并准备更新",
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.trigger_update_download(cx);
                    }))
                    .into_any_element(),
                )
            } else {
                let url = info.html_url.clone();
                let why = fallback_reason
                    .as_deref()
                    .unwrap_or("请前往发布页面下载对应安装包");
                (
                    format!("发现新版本 v{}（{why}）", info.version),
                    button(
                        "upd-open-rel-btn",
                        "前往发布页",
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .into_any_element(),
                )
            }
        }
        UpdaterState::Downloading {
            info,
            downloaded_bytes,
            total_bytes,
        } => {
            let dl_mib = *downloaded_bytes as f64 / (1024.0 * 1024.0);
            let progress = if let Some(tot) = total_bytes.filter(|&tot| tot > 0) {
                let tot_mib = tot as f64 / (1024.0 * 1024.0);
                let pct = (downloaded_bytes.saturating_mul(100) / tot).min(100);
                format!(
                    "正在后台下载 v{}（{dl_mib:.1} / {tot_mib:.1} MiB · {pct}%），不打断当前播放…",
                    info.version
                )
            } else {
                format!("正在后台下载 v{}（已接收 {dl_mib:.1} MiB）…", info.version)
            };
            (
                progress,
                button(
                    "upd-downloading-btn",
                    "下载中…",
                    ButtonVariant::Secondary,
                    ButtonSize::Md,
                    t,
                )
                .into_any_element(),
            )
        }
        UpdaterState::ReadyToRestart {
            info,
            can_replace_in_place,
            fallback_reason,
            ..
        } => {
            if *can_replace_in_place {
                (
                    format!(
                        "新版本 v{} 已通过 SHA-256 校验并解压就绪，重启即可自动完成替换",
                        info.version
                    ),
                    button(
                        "upd-restart-btn",
                        "立即重启更新",
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.apply_ready_update_and_restart(cx);
                    }))
                    .into_any_element(),
                )
            } else {
                let why = fallback_reason
                    .as_deref()
                    .unwrap_or("当前目录只读，请定位已校验更新包手动替换");
                (
                    format!("新版本 v{} 已校验完成（{why}）", info.version),
                    button(
                        "upd-reveal-staged-btn",
                        REVEAL_IN_FILE_MANAGER_LABEL,
                        ButtonVariant::Primary,
                        ButtonSize::Md,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.apply_ready_update_and_restart(cx);
                    }))
                    .into_any_element(),
                )
            }
        }
        UpdaterState::Error {
            message,
            retry_info,
            ..
        } => {
            let has_retry = retry_info.is_some();
            (
                message.clone(),
                button(
                    "upd-retry-btn",
                    if has_retry {
                        "重试下载"
                    } else {
                        "重试检查"
                    },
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
                }))
                .into_any_element(),
            )
        }
    };

    vstack(10.)
        .pb(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(section_label("软件版本与自动更新", t))
        .child(setting_row(title, desc, action_btn, t))
        .child(setting_row(
            "自动检查与更新策略",
            "后台静默校验更新包并支持原地覆盖替换（macOS 自动清理隔离属性免输 xattr）",
            segmented(
                "set-auto-update",
                &[
                    ("自动下载", AutoUpdateMode::AutoDownload),
                    ("仅提醒", AutoUpdateMode::NotifyOnly),
                    ("关闭", AutoUpdateMode::Off),
                ],
                auto_update_mode,
                t,
                model,
                |this, next_mode, _, cx| {
                    if let Some(wb) = this.app.set_auto_update_mode(next_mode, Instant::now()) {
                        let regions = this.apply_workbench_changes(wb, None, cx);
                        this.notify_regions(regions, cx);
                    }
                },
            ),
            t,
        ))
        .into_any_element()
}
