//! Appearance & general settings tab: curated themes, `ResetAppearance` guardrail,
//! sidebar/dock/compact/pin layout toggles, dock button visibility, and data cleanup.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, ParentElement, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px, rgb,
};
use iris_app::WorkbenchDomainChanges;
use iris_core::logging;
use iris_core::settings::{
    DEFAULT_DIRECTORY_WIDTH, DEFAULT_UI_FONT_SCALE, Settings, Side, path as settings_path,
};

use super::super::WindowShell;
use super::super::actions::ToggleAlwaysOnTop;
use super::super::kit::form::{checkbox, chip_button, segmented, setting_row, stepper, toggle};
use super::super::kit::{
    ButtonSize, ButtonVariant, badge_pill, bordered_button, button, hbetween, hstack, icon,
    section_label, vstack,
};
use super::super::views::model_listener;
use super::file_associations::render_file_associations_section;
use super::updates::render_update_section;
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
            let wb = this.app.workbench_mut().set_theme_id(tid);
            this.apply_workbench_changes(wb, None, cx);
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

/// Click handler for the common "mutate workbench settings, then apply and
/// repaint" pattern used by most rows on this tab.
fn workbench_listener<E: 'static>(
    model: &Entity<WindowShell>,
    change: impl Fn(&mut WindowShell) -> WorkbenchDomainChanges + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, _, cx| {
        let wb = change(this);
        this.apply_workbench_changes(wb, None, cx);
    })
}

fn section_heading(title: &'static str, hint: &'static str, t: ThemeTokens) -> Div {
    vstack(2.)
        .child(div().text_size(t.text_md).text_color(t.text).child(title))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(hint),
        )
}

fn bordered_section(t: ThemeTokens) -> Div {
    vstack(8.).pb(px(12.)).border_b_1().border_color(t.line)
}

fn is_active_theme(theme_id: &str, plugin_theme_active: bool, th: &BuiltinThemeInfo) -> bool {
    // A plugin theme in effect owns the single theme slot; no built-in card is current. A selected
    // but disabled/missing plugin theme falls back to graphite, so highlight that as usual.
    if plugin_theme_active {
        return false;
    }
    theme_id.eq_ignore_ascii_case(th.id)
        || (th.id == "graphite"
            && !BUILTIN_THEMES
                .iter()
                .any(|x| x.id != "graphite" && theme_id.eq_ignore_ascii_case(x.id)))
}

fn theme_section(
    model: &Entity<WindowShell>,
    theme_id: &str,
    plugin_theme_active: bool,
    has_plugin_override: bool,
    t: ThemeTokens,
) -> AnyElement {
    let theme_rows = BUILTIN_THEMES.chunks(2).enumerate().map(|(ri, pair)| {
        let cards = pair.iter().enumerate().map(|(ci, th)| {
            let active = is_active_theme(theme_id, plugin_theme_active, th);
            render_theme_card(ri * 2 + ci, th, active, t, model)
        });
        div().flex().gap(px(6.)).children(cards)
    });
    let actions = hstack(6.)
        .when(has_plugin_override, |d| {
            d.child(badge_pill("插件外观覆盖中", true, t))
        })
        .child(
            chip_button("reset-appearance-btn", "恢复默认外观", false, t).on_click(model_listener(
                model,
                |this, _, w, cx| {
                    this.reset_appearance(w, cx);
                },
            )),
        );
    bordered_section(t)
        .child(
            hbetween(8.)
                .child(section_heading(
                    "色彩与面板主题",
                    "内置 4 套工作台色彩方案，实时无重启切换",
                    t,
                ))
                .child(actions),
        )
        .child(vstack(6.).children(theme_rows))
        .into_any_element()
}

/// `(title, hint, element id, current value, settings mutation)` for a plain toggle row.
type ToggleRow = (
    &'static str,
    &'static str,
    &'static str,
    bool,
    fn(&mut WindowShell) -> WorkbenchDomainChanges,
);

fn layout_rows(model: &Entity<WindowShell>, s: &Settings, t: ThemeTokens) -> Vec<AnyElement> {
    let ui_scale = s.ui_font_scale;
    let dir_w = s.directory_width;
    let simple_toggles: [ToggleRow; 4] = [
        (
            "窗口悬浮控制栏",
            "窗口模式下也将底部播放控制栏悬浮在画面上方",
            "set-floating-dock",
            s.floating_dock,
            |this| this.app.workbench_mut().toggle_floating_dock(),
        ),
        (
            "紧凑控制栏模式",
            "收紧底栏按钮间距与尺寸，为迷你小窗留出更多画面空间",
            "set-compact-controls",
            s.compact_controls,
            |this| this.app.workbench_mut().toggle_compact_controls(),
        ),
        (
            "标题栏显示编码元信息",
            "在顶部标题栏右侧展示分辨率、硬解状态或色彩空间",
            "set-titlebar-meta",
            s.show_titlebar_meta,
            |this| this.app.workbench_mut().toggle_show_titlebar_meta(),
        ),
        (
            "记住窗口尺寸",
            "退出时保存当前窗口宽高，下次启动自动恢复",
            "set-win-size",
            s.remember_window_size,
            |this| this.app.workbench_mut().toggle_remember_window_size(),
        ),
    ];

    let mut rows = vec![
        setting_row(
            "界面字体缩放",
            "全局缩放界面字号与控件行高（85%–135%），实时生效且不随预设覆盖",
            stepper(
                "set-ui-font-scale",
                format!("{:.0}%", ui_scale * 100.),
                (ui_scale - DEFAULT_UI_FONT_SCALE).abs() > 0.01,
                t,
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_ui_font_scale(-0.05)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_ui_font_scale(0.05)
                }),
                workbench_listener(model, |this| this.app.workbench_mut().reset_ui_font_scale()),
            ),
            t,
        ),
        setting_row(
            "侧栏停靠位置",
            "全屏时将鼠标移到这一侧的屏幕边缘可展开侧栏，移回画面可收起",
            segmented(
                "set-dir-side",
                &[("左侧", Side::Left), ("右侧", Side::Right)],
                s.directory_side,
                t,
                model,
                |this, val, _, cx| this.set_directory_side(val, cx),
            ),
            t,
        ),
        setting_row(
            "侧栏面板宽度",
            "也可直接拖拽侧栏边缘调节",
            stepper(
                "set-dir-width",
                format!("{dir_w:.0} px"),
                (dir_w - DEFAULT_DIRECTORY_WIDTH).abs() > 1.,
                t,
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_directory_width(-20.)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().step_directory_width(20.)
                }),
                workbench_listener(model, |this| {
                    this.app.workbench_mut().reset_directory_width()
                }),
            ),
            t,
        ),
        setting_row(
            "显示停靠侧栏",
            "在窗口内停靠显示目录、数据源、队列与插件面板",
            toggle(
                "set-dir-open",
                s.directory_open,
                t,
                model_listener(model, |this, _, w, cx| {
                    let (dir_open, wb) = this.app.workbench_mut().toggle_docked_directory();
                    this.sync_view_timer(cx);
                    this.reconcile_input_focus(w, cx);
                    if dir_open {
                        this.scroll_directory_to_current();
                    }
                    this.apply_workbench_changes(wb, Some(w), cx);
                }),
            ),
            t,
        ),
    ];
    rows.extend(
        simple_toggles
            .into_iter()
            .map(|(title, hint, id, on, change)| {
                setting_row(
                    title,
                    hint,
                    toggle(id, on, t, workbench_listener(model, change)),
                    t,
                )
            }),
    );
    rows.push(setting_row(
        "窗口置顶",
        "使播放器窗口悬浮在其他应用上方",
        toggle(
            "set-top",
            s.always_on_top,
            t,
            model_listener(model, |this, _, w, cx| {
                this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
            }),
        ),
        t,
    ));
    rows.into_iter()
        .map(IntoElement::into_any_element)
        .collect()
}

fn dock_buttons_section(
    model: &Entity<WindowShell>,
    hidden: &[String],
    t: ThemeTokens,
) -> AnyElement {
    let dock_checks = DOCK_BUTTON_TOGGLES
        .iter()
        .enumerate()
        .map(|(bi, &(btn_id, label))| {
            let visible = !hidden.iter().any(|b| b.eq_ignore_ascii_case(btn_id));
            checkbox(
                ("dock-vis-btn", bi),
                visible,
                label,
                t,
                workbench_listener(model, move |this| {
                    this.app
                        .workbench_mut()
                        .toggle_dock_button_visibility(btn_id)
                }),
            )
        });
    bordered_section(t)
        .child(section_heading(
            "底栏常驻按钮显隐",
            "勾选要在底部控制栏常驻显示的功能按钮",
            t,
        ))
        .child(div().flex().flex_wrap().gap(px(12.)).children(dock_checks))
        .into_any_element()
}

/// Two-click destructive button: the first click arms it, the second confirms.
fn confirm_button(
    id: &'static str,
    label: &'static str,
    confirming: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let (text, variant) = if confirming {
        ("再次点击确认", ButtonVariant::Danger)
    } else {
        (label, ButtonVariant::Secondary)
    };
    button(id, text, variant, ButtonSize::Md, t)
}

fn data_section(
    model: &Entity<WindowShell>,
    confirm_recent: bool,
    confirm_progress: bool,
    t: ThemeTokens,
) -> AnyElement {
    let cfg_path = settings_path();
    let cfg_text = cfg_path
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "未知".into());
    let log_files = [
        ("reveal-log", "运行日志（自动轮转）", logging::log_path()),
        (
            "reveal-events-log",
            "结构化诊断事件（JSONL）",
            logging::events_log_path(),
        ),
    ];

    let clear_recent = confirm_button("clear-recent-btn", "清除最近", confirm_recent, t).on_click(
        model_listener(model, |this, _, _, cx| {
            if this.confirm_destructive("clear-recent", cx) {
                this.app.clear_recent();
                this.notify_ui(cx);
                this.show_toast("已清除最近打开记录", cx);
            }
        }),
    );
    let clear_progress = confirm_button("clear-progress", "清除进度", confirm_progress, t)
        .on_click(model_listener(model, |this, _, _, cx| {
            if this.confirm_destructive("clear-progress", cx) {
                let n = this.app.clear_progress();
                let msg = if n > 0 {
                    format!("已清除 {n} 条播放进度")
                } else {
                    "没有可清除的播放进度".into()
                };
                this.notify_ui(cx);
                this.show_toast(msg, cx);
            }
        }));

    vstack(10.)
        .child(section_label("应用数据与历史清理", t))
        .child(reveal_path_row(
            "reveal-cfg",
            "配置与数据目录",
            cfg_text,
            cfg_path,
            t,
        ))
        .children(log_files.into_iter().filter_map(|(id, title, path)| {
            path.map(|p| reveal_path_row(id, title, p.display().to_string(), Some(p), t))
        }))
        .child(setting_row(
            "最近打开记录",
            "清除空窗口显示的最近打开文件与远程地址列表",
            clear_recent,
            t,
        ))
        .child(setting_row(
            "播放进度历史",
            "清除所有本地与远程媒体的续播时间点，收藏列表不受影响",
            clear_progress,
            t,
        ))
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

    vstack(14.)
        .child(theme_section(
            model,
            &s.theme_id,
            ovr_theme.is_some(),
            has_plugin_override,
            t,
        ))
        .children(layout_rows(model, s, t))
        .child(dock_buttons_section(model, &s.hidden_dock_buttons, t))
        .child(render_update_section(
            model,
            s.auto_update,
            m.app.updater_state(),
            t,
        ))
        .child(render_file_associations_section(
            model,
            m.overlays.file_association_status.as_ref(),
            t,
        ))
        .child(data_section(
            model,
            m.is_confirming("clear-recent"),
            m.is_confirming("clear-progress"),
            t,
        ))
}

#[cfg(test)]
mod tests {
    use super::{BUILTIN_THEMES, is_active_theme};

    fn active(theme_id: &str, plugin_theme_active: bool) -> Vec<&'static str> {
        BUILTIN_THEMES
            .iter()
            .filter(|th| is_active_theme(theme_id, plugin_theme_active, th))
            .map(|th| th.id)
            .collect()
    }

    #[test]
    fn plugin_theme_in_effect_does_not_highlight_a_builtin_theme() {
        assert_eq!(active("oled", false), vec!["oled"]);
        assert_eq!(active("no-such-theme", false), vec!["graphite"]);
        assert!(active("plugin:acme.dynamic", true).is_empty());
    }

    #[test]
    fn inactive_plugin_theme_selection_highlights_graphite_fallback() {
        // Disabled, uninstalled or stale `plugin:<id>`: the host renders graphite.
        assert_eq!(active("plugin:acme.disabled", false), vec!["graphite"]);
    }
}
