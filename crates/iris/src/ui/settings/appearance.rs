//! Appearance & general settings tab: curated themes, `ResetAppearance` guardrail,
//! sidebar/dock/compact/pin layout toggles, dock button visibility, and data cleanup.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, rgb,
};
use iris_core::logging;
use iris_core::settings::{
    DEFAULT_DIRECTORY_WIDTH, DEFAULT_UI_FONT_SCALE, ProxyMode, Side, path as settings_path,
    redact_proxy_url,
};

use super::super::WindowShell;
use super::super::actions::ToggleAlwaysOnTop;
use super::super::kit::form::{checkbox, chip_button, segmented, setting_row, stepper, toggle};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, bordered_button, button, hbetween, hstack, icon,
    section_label, vstack,
};
use super::super::state::BuiltinDialog;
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
    let proxy_mode = s.proxy_mode;
    let custom_proxy_disp = redact_proxy_url(&s.proxy_url);
    let sys_proxy_disp = m.app.detected_system_proxy_summary();
    let proxy_mode_desc = match proxy_mode {
        ProxyMode::System => match &sys_proxy_disp {
            Some(ep) => format!("当前已识别系统代理：{ep}（本机与已授权私网源自动直连）"),
            None => {
                "未检测到系统代理；若处于纯网卡 TUN Fake-IP 环境，插件已知公网域名自动走 DoH".into()
            }
        },
        ProxyMode::Custom => {
            if custom_proxy_disp.is_empty() {
                "尚未填写手动代理地址，请点击下方「配置代理…」设置".into()
            } else {
                format!(
                    "当前走手动代理隧道：{custom_proxy_disp}（支持 HTTP CONNECT 与 SOCKS5h 远程解析）"
                )
            }
        }
        ProxyMode::Direct => "强制忽略系统代理，所有公网与私网连接直接发起".into(),
    };
    let custom_proxy_desc = if custom_proxy_disp.is_empty() {
        "未配置（支持 http://127.0.0.1:7890 或 socks5://127.0.0.1:7890）".to_owned()
    } else {
        format!("当前配置：{custom_proxy_disp}")
    };
    let fake_ip_doh = s.fake_ip_doh_fallback;
    let doh_resolvers_text = s.doh_resolvers.join(", ");
    let doh_preset = m.app.doh_resolver_preset();
    let confirm_recent = m.is_confirming("clear-recent");
    let confirm_progress = m.is_confirming("clear-progress");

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
        .child(setting_row(
            "网络代理模式",
            proxy_mode_desc,
            segmented(
                "set-proxy-mode",
                &[
                    ("跟随系统", ProxyMode::System),
                    ("手动代理", ProxyMode::Custom),
                    ("直连", ProxyMode::Direct),
                ],
                proxy_mode,
                t,
                model,
                |this, next_mode, _, cx| {
                    let wb = this.app.set_proxy_mode(next_mode);
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                },
            ),
            t,
        ))
        .child(setting_row(
            "手动代理服务器",
            custom_proxy_desc,
            button(
                "set-proxy-url-btn",
                "配置代理…",
                ButtonVariant::Secondary,
                ButtonSize::Md,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_builtin_dialog(BuiltinDialog::SetProxyUrl, w, cx);
            })),
            t,
        ))
        .child(setting_row(
            "Fake-IP 代理下对自定义域名启用公共 DoH",
            "插件已声明的已知公网域名在纯 TUN Fake-IP 下已自动启用 DoH；开启此项后对未声明的自定义域名也启用公共 DoH",
            toggle(
                "set-fake-ip-doh",
                fake_ip_doh,
                t,
                model_listener(model, |this, _, _, cx| {
                    let (_, wb) = this.app.toggle_fake_ip_doh_fallback();
                    let regions = this.apply_workbench_changes(wb, None, cx);
                    this.notify_regions(regions, cx);
                }),
            ),
            t,
        ))
        .child(setting_row(
            "公共 DoH 解析器列表",
            format!("当前端点：{doh_resolvers_text}（也可在 settings.conf 自定义 doh_resolvers）"),
            segmented(
                "set-doh-resolvers",
                if doh_preset == 3 {
                    &[
                        ("国内优先", 0u8),
                        ("阿里+腾讯", 1u8),
                        ("国际公共", 2u8),
                        ("自定义", 3u8),
                    ][..]
                } else {
                    &[
                        ("国内优先", 0u8),
                        ("阿里+腾讯", 1u8),
                        ("国际公共", 2u8),
                    ][..]
                },
                doh_preset,
                t,
                model,
                |this, preset, _, cx| {
                    if let Some(wb) = this.app.set_doh_resolver_preset(preset) {
                        let regions = this.apply_workbench_changes(wb, None, cx);
                        this.notify_regions(regions, cx);
                    }
                },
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
        .child(data_sec)
}
