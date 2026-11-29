//! Appearance & general settings tab: curated themes, `ResetAppearance` guardrail,
//! sidebar/dock/compact/pin layout toggles, dock button visibility, and data cleanup.

use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, rgb,
};
use iris_core::logging;
use iris_core::settings::{
    AutoUpdateMode, DEFAULT_DIRECTORY_WIDTH, DEFAULT_UI_FONT_SCALE, Side, path as settings_path,
};
use iris_core::updater::UpdaterState;

use super::super::WindowShell;
use super::super::actions::ToggleAlwaysOnTop;
use super::super::kit::form::{checkbox, chip_button, segmented, setting_row, stepper, toggle};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, bordered_button, button, hbetween, hstack, icon,
    section_label, vstack,
};
use super::super::views::{DirtyRegions, model_listener};
use crate::assets::Icon;
use crate::platform::REVEAL_IN_FILE_MANAGER_LABEL;
use crate::theme::{
    BUILTIN_THEMES, BuiltinThemeInfo, FONT_MONO, ThemeTokens, theme_preview_colors,
};

const DOCK_BUTTON_TOGGLES: &[(&str, &str)] = &[
    ("screenshot", "截图"),
    ("loop", "单曲循环"),
    ("aspect", "画面比例"),
    ("subtitles", "字幕"),
    ("audio", "音轨"),
    ("speed", "倍速"),
    ("info", "媒体统计"),
    ("favorite", "收藏"),
];

fn render_theme_card(
    card_ix: usize,
    th: &BuiltinThemeInfo,
    active: bool,
    t: ThemeTokens,
    model: &Entity<WindowShell>,
) -> AnyElement {
    let (bg_hex, acc_hex) = theme_preview_colors(th.id);
    let (tid, tname) = (th.id, th.name);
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
            let wb = this.app.set_theme_id(tid);
            let regions = this.apply_workbench_changes(wb, None, cx);
            this.notify_regions(regions, cx);
            this.show_toast(format!("已切换主题 · {tname}"), cx);
        }))
        .child(
            hbetween(6.)
                .child(
                    hstack(6.)
                        .child(swatch)
                        .child(div().text_size(t.text_md).text_color(t.text).child(th.name)),
                )
                .when(active, |d| d.child(icon(Icon::Check, 12., t.accent))),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .truncate()
                .child(th.description),
        )
        .into_any_element()
}

fn reveal_path_row(
    btn_id: &'static str,
    title: &'static str,
    display_path: String,
    target: Option<PathBuf>,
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
                bordered_button(btn_id, REVEAL_IN_FILE_MANAGER_LABEL, false, t).on_click(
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

pub(super) fn settings_appearance(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let s = m.settings();
    let (ovr_theme, ovr_chrome) = m.plugins().active_ui_overrides();
    let has_plugin_override = ovr_theme.is_some() || ovr_chrome.is_some();
    let cfg_path = settings_path();
    let log_file = logging::log_path();
    let events_file = logging::events_log_path();
    let cfg_text = cfg_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "未知".into());

    let theme_rows: Vec<AnyElement> = BUILTIN_THEMES
        .chunks(2)
        .enumerate()
        .map(|(ri, pair)| {
            let cards: Vec<AnyElement> = pair
                .iter()
                .enumerate()
                .map(|(ci, th)| {
                    let active = s.theme_id.eq_ignore_ascii_case(th.id)
                        || (th.id == "graphite"
                            && !BUILTIN_THEMES.iter().any(|x| {
                                x.id != "graphite" && s.theme_id.eq_ignore_ascii_case(x.id)
                            }));
                    render_theme_card(ri * 2 + ci, th, active, t, model)
                })
                .collect();
            div().flex().gap(px(6.)).children(cards).into_any_element()
        })
        .collect();

    let dock_checks: Vec<AnyElement> = DOCK_BUTTON_TOGGLES
        .iter()
        .enumerate()
        .map(|(bi, &(btn_id, label))| {
            let visible = !s
                .hidden_dock_buttons
                .iter()
                .any(|b| b.eq_ignore_ascii_case(btn_id));
            checkbox(
                ("dock-vis-btn", bi),
                visible,
                label,
                t,
                model_listener(model, move |this, _, _, cx| {
                    let wb = this.app.toggle_dock_button_visibility(btn_id);
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            )
            .into_any_element()
        })
        .collect();

    let (dir_side, dir_w, dir_open) = (s.directory_side, s.directory_width, s.directory_open);
    let (floating_dock, compact_controls, show_meta, rem_win, top) = (
        s.floating_dock,
        s.compact_controls,
        s.show_titlebar_meta,
        s.remember_window_size,
        s.always_on_top,
    );

    let ui_scale = s.ui_font_scale;
    let auto_update_mode = s.auto_update;
    let updater_state = m.app.updater_state().clone();
    let confirm_recent = m.is_confirming("clear-recent");
    let confirm_progress = m.is_confirming("clear-progress");

    let update_sec = render_update_section(model, auto_update_mode, &updater_state, t);

    let data_sec = vstack(10.)
        .child(section_label("应用数据与历史清理", t))
        .child(reveal_path_row(
            "reveal-cfg",
            "配置与数据目录",
            cfg_text,
            cfg_path,
            t,
        ))
        .when_some(log_file, |d, lp| {
            let disp = lp.display().to_string();
            d.child(reveal_path_row(
                "reveal-log",
                "运行日志（自动轮转）",
                disp,
                Some(lp),
                t,
            ))
        })
        .when_some(events_file, |d, ep| {
            let disp = ep.display().to_string();
            d.child(reveal_path_row(
                "reveal-events-log",
                "结构化诊断事件（JSONL）",
                disp,
                Some(ep),
                t,
            ))
        })
        .child(setting_row(
            "最近打开记录",
            "清除空窗口显示的最近打开文件与远程地址列表",
            button(
                "clear-recent-btn",
                if confirm_recent {
                    "再次点击确认"
                } else {
                    "清除最近"
                },
                if confirm_recent {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Secondary
                },
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                if this.confirm_destructive("clear-recent", cx) {
                    this.app.clear_recent();
                    this.notify_regions(
                        DirtyRegions {
                            settings: true,
                            viewport: true,
                            ..DirtyRegions::NONE
                        },
                        cx,
                    );
                    this.show_toast("已清除最近打开记录", cx);
                }
            })),
            t,
        ))
        .child(setting_row(
            "播放进度历史",
            "清除所有本地与远程媒体的续播时间点，收藏列表不受影响",
            button(
                "clear-progress",
                if confirm_progress {
                    "再次点击确认"
                } else {
                    "清除进度"
                },
                if confirm_progress {
                    ButtonVariant::Danger
                } else {
                    ButtonVariant::Secondary
                },
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, _, cx| {
                if this.confirm_destructive("clear-progress", cx) {
                    let n = this.app.clear_progress();
                    let msg = if n > 0 {
                        format!("已清除 {n} 条播放进度")
                    } else {
                        "没有可清除的播放进度".into()
                    };
                    this.notify_regions(
                        DirtyRegions {
                            sidebar: true,
                            settings: true,
                            ..DirtyRegions::NONE
                        },
                        cx,
                    );
                    this.show_toast(msg, cx);
                }
            })),
            t,
        ));

    vstack(14.)
        .child(
            vstack(8.)
                .pb(px(12.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    hbetween(8.)
                        .child(
                            vstack(2.)
                                .child(
                                    div()
                                        .text_size(t.text_md)
                                        .text_color(t.text)
                                        .child("色彩与面板主题"),
                                )
                                .child(
                                    div()
                                        .text_size(t.text_sm)
                                        .text_color(t.text_faint)
                                        .child("内置 4 套工作台色彩方案，实时无重启切换"),
                                ),
                        )
                        .child(
                            hstack(6.)
                                .when(has_plugin_override, |d| {
                                    d.child(badge_pill("插件外观覆盖中", true, t))
                                })
                                .child(
                                    chip_button("reset-appearance-btn", "恢复默认外观", false, t)
                                        .on_click(model_listener(model, |this, _, w, cx| {
                                            this.reset_appearance(w, cx);
                                        })),
                                ),
                        ),
                )
                .child(vstack(6.).children(theme_rows)),
        )
        .child(setting_row(
            "界面字体缩放",
            "全局缩放界面字号与控件行高（85%–135%），实时生效且不随预设覆盖",
            stepper(
                "set-ui-font-scale",
                format!("{:.0}%", ui_scale * 100.),
                (ui_scale - DEFAULT_UI_FONT_SCALE).abs() > 0.01,
                t,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.step_ui_font_scale(-0.05);
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.step_ui_font_scale(0.05);
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.reset_ui_font_scale();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "侧栏停靠位置",
            "全屏时将鼠标移到这一侧的屏幕边缘可展开侧栏，移回画面可收起",
            segmented(
                "set-dir-side",
                &[("左侧", Side::Left), ("右侧", Side::Right)],
                dir_side,
                t,
                model,
                |this, val, _, cx| this.set_directory_side(val, cx),
            ),
            t,
        ))
        .child(setting_row(
            "侧栏面板宽度",
            "也可直接拖拽侧栏边缘调节",
            stepper(
                "set-dir-width",
                format!("{dir_w:.0} px"),
                (dir_w - DEFAULT_DIRECTORY_WIDTH).abs() > 1.,
                t,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.step_directory_width(-20.);
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.step_directory_width(20.);
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.reset_directory_width();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "显示停靠侧栏",
            "在窗口内停靠显示目录、数据源、队列与插件面板",
            toggle(
                "set-dir-open",
                dir_open,
                t,
                model_listener(model, |this, _, w, cx| {
                    let (dir_open, wb) = this.app.toggle_docked_directory();
                    this.sync_view_timer(cx);
                    this.reconcile_input_focus(w, cx);
                    if dir_open {
                        this.scroll_directory_to_current();
                    }
                    let regions = this.apply_workbench_changes(wb, Some(w), cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "窗口悬浮控制栏",
            "窗口模式下也将底部播放控制栏悬浮在画面上方",
            toggle(
                "set-floating-dock",
                floating_dock,
                t,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.toggle_floating_dock();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "紧凑控制栏模式",
            "收紧底栏按钮间距与尺寸，为迷你小窗留出更多画面空间",
            toggle(
                "set-compact-controls",
                compact_controls,
                t,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.toggle_compact_controls();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "标题栏显示编码元信息",
            "在顶部标题栏右侧展示分辨率、硬解状态或色彩空间",
            toggle(
                "set-titlebar-meta",
                show_meta,
                t,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.toggle_show_titlebar_meta();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "记住窗口尺寸",
            "退出时保存当前窗口宽高，下次启动自动恢复",
            toggle(
                "set-win-size",
                rem_win,
                t,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.toggle_remember_window_size();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "窗口置顶",
            "使播放器窗口悬浮在其他应用上方",
            toggle(
                "set-top",
                top,
                t,
                model_listener(model, |this, _, w, cx| {
                    this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                }),
            ),
            t,
        ))
        .child(
            vstack(8.)
                .pb(px(12.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    vstack(2.)
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child("底栏常驻按钮显隐"),
                        )
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_faint)
                                .child("勾选要在底部控制栏常驻显示的功能按钮"),
                        ),
                )
                .child(div().flex().flex_wrap().gap(px(12.)).children(dock_checks)),
        )
        .child(update_sec)
        .child(data_sec)
}

fn render_update_section(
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
