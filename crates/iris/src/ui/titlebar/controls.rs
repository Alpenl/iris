//! Titlebar toolbar buttons and status/action pills (app menu trigger, sidebar,
//! settings, frameless, safe mode, display fullscreen, custom workbenches, presets, updates).

use std::rc::Rc;

use gpui::{
    AccessibleAction, AnyElement, App, Context, ElementId, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, canvas, div, prelude::FluentBuilder, px,
};
use iris_app::{UpdaterState, WorkbenchExitReason};
use iris_core::locale::UiLocale;
use iris_core::safe_mode::SafeModeReason;
use iris_core::settings::{Side, WindowFrame};

use super::super::WindowShell;
use super::super::actions::{
    FullscreenDisplay1, FullscreenDisplay2, OpenSettings, ToggleWindowFrame,
};
use super::super::controls::anchor_wrap;
use super::super::kit::{Button, IconSize, ellipsis_text, icon, tip};
use super::super::popover::presets::render_preset_icon;
use super::super::state::{PopoverKind, SettingsTab};
use super::super::strings::{chrome, presets as p_str, settings::workspace as s_ws};
use super::super::views::model_listener;
use super::COMPACT_GAP;
use crate::assets::Icon;
use crate::platform;
use crate::theme::{SPACE_XS, ThemeTokens};

const PILL_PAD_X: f32 = 7.;
const PILL_GAP: f32 = 5.;
const MODIFIED_DOT_SIZE: f32 = 5.;

fn titlebar_pill_height(t: ThemeTokens) -> gpui::Pixels {
    px((f32::from(t.control_h_sm) - 2.).max(if platform::IS_MACOS { 22. } else { 20. }))
}

struct TitlebarActionPill<'a> {
    id: ElementId,
    glyph: Icon,
    label: SharedString,
    aria_label: SharedString,
    tooltip_text: SharedString,
    disabled_tip: &'a str,
    disabled: bool,
    highlight: bool,
    max_w: Option<f32>,
}

fn render_titlebar_action_pill(
    model: &Entity<WindowShell>,
    spec: TitlebarActionPill<'_>,
    t: ThemeTokens,
    on_trigger: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> AnyElement {
    let disabled = spec.disabled;
    let border_rest = if spec.highlight {
        t.accent
    } else {
        t.line_strong
    };
    let icon_color = if spec.highlight { t.accent } else { t.text_dim };
    let text_color = if spec.highlight { t.text } else { t.text_muted };
    let tip_text = if disabled {
        SharedString::from(spec.disabled_tip.to_owned())
    } else {
        spec.tooltip_text
    };
    let trigger = Rc::new(on_trigger);
    let trigger_click = Rc::clone(&trigger);
    let weak_a11y = model.downgrade();

    div()
        .id(spec.id)
        .role(Role::Button)
        .aria_label(spec.aria_label)
        .flex_none()
        .h(titlebar_pill_height(t))
        .when_some(spec.max_w, |d, max_w| d.max_w(px(max_w)))
        .px(px(PILL_PAD_X))
        .flex()
        .items_center()
        .gap(px(PILL_GAP))
        .rounded(t.radius_md)
        .border_1()
        .border_color(border_rest)
        .bg(t.panel)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .tooltip(tip(tip_text, None))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(t.hover).border_color(t.accent))
                .active(move |s| s.bg(t.selected))
                .on_click(model_listener(model, move |this, _, w, cx| {
                    trigger_click(this, w, cx);
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let trigger_a11y = Rc::clone(&trigger);
                    let _ = weak_a11y.update(cx, move |this, cx| {
                        trigger_a11y(this, window, cx);
                    });
                })
        })
        .when(disabled, |d| d.cursor_default().opacity(0.45))
        .child(icon(spec.glyph, IconSize::Sm, icon_color, t))
        .child(
            ellipsis_text(spec.label)
                .text_size(t.text_sm)
                .text_color(text_color),
        )
        .into_any_element()
}

fn title_button(
    id: &'static str,
    glyph: Icon,
    active: bool,
    m: &WindowShell,
    t: ThemeTokens,
    tooltip: impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static,
) -> Button {
    title_button_unless(None, id, glyph, active, m, t, tooltip)
}

/// A title button that stays in place but does nothing while `unavailable` says why.
fn title_button_unless(
    unavailable: Option<&'static str>,
    id: &'static str,
    glyph: Icon,
    active: bool,
    m: &WindowShell,
    t: ThemeTokens,
    tooltip: impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static,
) -> Button {
    let modal = m.has_active_modal();
    // Invalidate the visible tooltip when a reason replaces the action hint.
    let disabled = modal || unavailable.is_some();
    let id = (id, usize::from(disabled));
    let button = if platform::IS_MACOS {
        Button::icon(id, glyph, t)
    } else {
        Button::compact_icon(id, glyph, t)
    };
    button
        .selected(active)
        .stop_mouse_down(MouseButton::Left)
        .stop_mouse_down(MouseButton::Right)
        .disabled_with_tip(
            disabled,
            unavailable.filter(|_| !modal).unwrap_or_else(|| {
                m.ui_locale()
                    .pick("请先关闭当前对话框", "Close the current dialog first")
            }),
            tooltip,
        )
}

pub(super) fn render_app_menu_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> impl IntoElement {
    let btn = title_button(
        "tb-app-menu",
        Icon::Menu,
        m.app_menu_visible(),
        m,
        t,
        tip(m.ui_locale().pick("应用菜单", "App Menu"), None),
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.has_active_modal() {
            this.toggle_app_menu(w, cx);
        }
    }));
    anchor_wrap(m.chrome.probes.anchor_titlebar_app_menu.clone(), btn)
}

pub(super) fn render_sidebar_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> impl IntoElement {
    // An expanded panel puts the media in a left column, and this button folds it.
    let page = m.page_open();
    let (open, label) = m.sidebar_toggle();
    let glyph = if page || m.settings().directory_side == Side::Left {
        Icon::PanelLeft
    } else {
        Icon::PanelRight
    };
    let id = if open { "tb-dir-hide" } else { "tb-dir-show" };
    let unavailable = (page && m.page_column_open().is_none()).then(|| {
        m.ui_locale().pick(
            "打开视频或音频后才有左栏",
            "The left column appears once media is open",
        )
    });
    let tooltip = m.act_tip(label, "toggle_directory");
    let btn = title_button_unless(unavailable, id, glyph, open, m, t, tooltip).on_click(
        model_listener(model, |this, _, w, cx| {
            this.toggle_directory_with_kb(false, w, cx);
        }),
    );
    anchor_wrap(m.chrome.probes.anchor_sidebar_toggle.clone(), btn)
}

pub(super) fn render_settings_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> impl IntoElement {
    let btn = title_button(
        "tb-settings",
        Icon::Settings,
        m.overlays.settings_open,
        m,
        t,
        m.act_tip(m.ui_locale().pick("设置", "Settings"), "open_settings"),
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.has_active_modal() {
            this.open_settings(&OpenSettings, w, cx);
        }
    }));
    anchor_wrap(m.chrome.probes.anchor_settings.clone(), btn)
}

pub(super) fn render_frameless_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> impl IntoElement {
    let active = m.settings().window_frame == WindowFrame::Frameless;
    let label = chrome::frame_toggle_label(m.ui_locale(), active);
    let btn = title_button(
        if active {
            "win-framed"
        } else {
            "win-frameless"
        },
        Icon::Frameless,
        active,
        m,
        t,
        m.act_tip(label, "toggle_window_frame"),
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.has_active_modal() {
            this.toggle_window_frame_action(&ToggleWindowFrame, w, cx);
        }
    }));
    anchor_wrap(m.chrome.probes.anchor_frame_toggle.clone(), btn)
}

pub(super) fn render_fullscreen_display_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    compact: bool,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    if !platform::IS_WINDOWS || cx.displays().len() < 2 {
        return Vec::new();
    }
    let loc = m.ui_locale();
    let disabled_tip = loc.pick("请先关闭当前对话框", "Close the current dialog first");
    [
        ("tb-fullscreen-display-1", "fullscreen_display_1", "1", true),
        (
            "tb-fullscreen-display-2",
            "fullscreen_display_2",
            "2",
            false,
        ),
    ]
    .into_iter()
    .map(|(id, action_id, label, first)| {
        let (title, tip_text) = if first {
            (
                loc.pick("全屏 1", "Fullscreen 1"),
                loc.pick("在显示器 1 全屏", "Fullscreen on display 1"),
            )
        } else {
            (
                loc.pick("全屏 2", "Fullscreen 2"),
                loc.pick("在显示器 2 全屏", "Fullscreen on display 2"),
            )
        };
        render_titlebar_action_pill(
            model,
            TitlebarActionPill {
                id: id.into(),
                glyph: Icon::Fullscreen,
                label: if compact { label.into() } else { title.into() },
                aria_label: title.into(),
                tooltip_text: tip_text.into(),
                disabled_tip,
                disabled: m.has_active_modal(),
                highlight: false,
                max_w: None,
            },
            t,
            move |this, w, cx| {
                if action_id == "fullscreen_display_1" {
                    this.fullscreen_display_1(&FullscreenDisplay1, w, cx);
                } else {
                    this.fullscreen_display_2(&FullscreenDisplay2, w, cx);
                }
            },
        )
    })
    .collect()
}

pub(super) fn render_safe_mode_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if !m.app.is_safe_mode() {
        return Vec::new();
    }
    let loc = m.ui_locale();
    let badge_label = s_ws::safe_mode_pill_label(loc);
    let reason_tip = match m.app.launch_mode().safe_mode_reason() {
        Some(SafeModeReason::CliFlag) => loc.pick(
            "已通过 --safe-mode 进入安全模式，插件与第三方主题均已禁用",
            "Running in Safe Mode via --safe-mode; plugins and third-party themes are disabled",
        ),
        Some(SafeModeReason::ShiftKey) => loc.pick(
            "启动时按住 Shift 进入安全模式，插件与第三方主题均已禁用",
            "Running in Safe Mode (Shift held at launch); plugins and third-party themes are disabled",
        ),
        Some(SafeModeReason::CrashLoopPrompt) => loc.pick(
            "连续启动异常后进入安全模式，可管理插件后正常重新启动",
            "Entered Safe Mode after repeated startup failures; manage plugins and relaunch normally",
        ),
        None => loc.pick(
            "安全模式已启用，插件与第三方主题均已禁用",
            "Safe Mode is active; plugins and third-party themes are disabled",
        ),
    };
    let badge = div()
        .id("tb-safe-mode-badge")
        .role(Role::Status)
        .aria_label(badge_label)
        .flex_none()
        .h(titlebar_pill_height(t))
        .px(px(PILL_PAD_X))
        .flex()
        .items_center()
        .gap(px(SPACE_XS))
        .rounded(t.radius_md)
        .border_1()
        .border_color(t.danger)
        .bg(t.panel)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(tip(reason_tip, None))
        .child(icon(Icon::Info, IconSize::Sm, t.danger, t))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(t.text_sm)
                .text_color(t.danger)
                .whitespace_nowrap()
                .child(badge_label),
        )
        .into_any_element();

    let disabled_tip = loc.pick("请先关闭当前对话框", "Close the current dialog first");
    let manage_btn = render_titlebar_action_pill(
        model,
        TitlebarActionPill {
            id: ("tb-safe-manage-plugins", usize::from(modal_open)).into(),
            glyph: Icon::Puzzle,
            label: if compact {
                loc.pick("插件", "Plugins")
            } else {
                s_ws::safe_mode_manage_plugins_btn(loc)
            }
            .into(),
            aria_label: s_ws::safe_mode_manage_plugins_btn(loc).into(),
            tooltip_text: loc
                .pick(
                    "打开插件设置以禁用或卸载异常插件",
                    "Open Plugin Settings to disable or uninstall faulty plugins",
                )
                .into(),
            disabled_tip,
            disabled: modal_open,
            highlight: false,
            max_w: None,
        },
        t,
        |this, w, cx| {
            if !this.has_active_modal() {
                this.open_settings_tab(Some(SettingsTab::Plugins), Some(w), cx);
                this.wake_cursor(cx);
                this.notify_ui(cx);
            }
        },
    );

    let relaunch_btn = render_titlebar_action_pill(
        model,
        TitlebarActionPill {
            id: "tb-safe-relaunch-normal".into(),
            glyph: Icon::Refresh,
            label: if compact {
                loc.pick("正常重启", "Normal")
            } else {
                loc.pick("正常重新启动", "Relaunch Normally")
            }
            .into(),
            aria_label: loc.pick("正常重新启动", "Relaunch Normally").into(),
            tooltip_text: loc
                .pick(
                    "退出安全模式并以正常模式重新启动 Iris",
                    "Exit Safe Mode and relaunch Iris normally",
                )
                .into(),
            disabled_tip,
            disabled: false,
            highlight: true,
            max_w: None,
        },
        t,
        |this, _, cx| {
            this.relaunch_normal_action(cx);
        },
    );

    vec![badge, manage_btn, relaunch_btn]
}

pub(super) fn render_workbench_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if m.app.is_safe_mode() {
        return Vec::new();
    }
    let loc = m.ui_locale();
    let disabled_tip = loc.pick("请先关闭当前对话框", "Close the current dialog first");

    if let Some(active) = m.app.active_custom_workbench() {
        let active_name = m.plugins().display_name(&active.plugin_id);
        let tip_text = match loc {
            UiLocale::ZhHans => format!("退出“{active_name}”自定义工作台并恢复默认界面"),
            UiLocale::En => format!("Exit '{active_name}' custom workbench and restore default UI"),
        };
        let exit_btn = render_titlebar_action_pill(
            model,
            TitlebarActionPill {
                id: "tb-exit-custom-workbench".into(),
                glyph: Icon::Close,
                label: if compact {
                    loc.pick("退出", "Exit")
                } else {
                    loc.pick("退出工作台", "Exit Workbench")
                }
                .into(),
                aria_label: loc.pick("退出工作台", "Exit Workbench").into(),
                tooltip_text: tip_text.into(),
                disabled_tip,
                // Always reachable even if a plugin or floating modal stalls.
                disabled: false,
                highlight: true,
                max_w: None,
            },
            t,
            |this, w, cx| {
                this.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, w, cx);
            },
        );
        return vec![exit_btn];
    }

    let max_visible = if compact { 1 } else { 2 };
    let max_pill_w = if compact {
        92. * t.ui_scale.max(1.0)
    } else {
        136. * t.ui_scale.max(1.0)
    };
    m.plugins()
        .window()
        .workbenches()
        .into_iter()
        .take(max_visible)
        .enumerate()
        .map(|(idx, (plugin_id, name, _))| {
            let pid = plugin_id.to_owned();
            let aria_label = match loc {
                UiLocale::ZhHans => format!("打开自定义工作台：{name}"),
                UiLocale::En => format!("Open custom workbench: {name}"),
            };
            let tip_text = match loc {
                UiLocale::ZhHans => format!("仅在当前窗口切换到“{name}”自定义工作台"),
                UiLocale::En => format!("Switch this window to '{name}' custom workbench"),
            };
            render_titlebar_action_pill(
                model,
                TitlebarActionPill {
                    id: ("tb-enter-custom-workbench", idx).into(),
                    glyph: Icon::Puzzle,
                    label: name.to_owned().into(),
                    aria_label: aria_label.into(),
                    tooltip_text: tip_text.into(),
                    disabled_tip,
                    disabled: modal_open,
                    highlight: false,
                    max_w: Some(max_pill_w),
                },
                t,
                move |this, w, cx| {
                    if !this.has_active_modal() {
                        this.open_custom_workbench_from_ui(&pid, w, cx);
                    }
                },
            )
        })
        .collect()
}

pub(super) fn render_preset_pill(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let active_id = m.settings().active_preset.as_str();
    let active_preset = m.app.find_preset(active_id);
    let label = active_preset
        .as_ref()
        .map(|p| p_str::preset_display_name(loc, p))
        .unwrap_or_else(|| p_str::default_preset_name(loc).to_owned());
    let modified = m.app.workbench().is_preset_modified();
    let open = m.overlays.popover == Some(PopoverKind::Presets);
    let non_default = active_id != "default";
    let icon_color = if open || non_default {
        t.accent
    } else {
        t.text_dim
    };
    let icon_el = active_preset.as_ref().map_or_else(
        || icon(Icon::Layers, IconSize::Sm, icon_color, t).into_any_element(),
        |p| render_preset_icon(&p.origin, IconSize::Sm, icon_color, t),
    );
    let tooltip_text = p_str::pill_tooltip(loc, &label, modified);
    let cycle_hint = m.key_hint("cycle_preset");
    let slot = m.chrome.probes.popover_slot(PopoverKind::Presets);
    let scale = t.ui_scale.max(1.0);
    let pill = Button::surface(
        "win-preset-pill",
        Some(
            StyleRefinement::default()
                .bg(t.hover)
                .border_color(t.accent),
        ),
        Some(StyleRefinement::default().bg(t.selected)),
        t,
    )
    .selected(open)
    .flex_shrink_1()
    .min_w_0()
    .max_w(px(if compact {
        (52. * scale).round()
    } else {
        (148. * scale).round()
    }))
    .h(titlebar_pill_height(t))
    .px(px(if compact { COMPACT_GAP } else { PILL_PAD_X }))
    .flex()
    .items_center()
    .gap(px(PILL_GAP))
    .rounded(t.radius_md)
    .border_1()
    .border_color(if open {
        t.accent
    } else if non_default || modified {
        t.line_strong
    } else {
        t.line
    })
    .bg(t.panel)
    .stop_mouse_down(MouseButton::Left)
    .stop_mouse_down(MouseButton::Right)
    .disabled_with_tip(
        modal_open,
        loc.pick("请先关闭当前对话框", "Close the current dialog first"),
        tip(tooltip_text, cycle_hint),
    )
    .child(icon_el)
    .when(!compact, |d| {
        d.child(
            ellipsis_text(label)
                .text_size(t.text_sm)
                .text_color(if open || non_default {
                    t.text
                } else {
                    t.text_muted
                }),
        )
    })
    .when(modified, |d| {
        d.child(
            div()
                .size(px(MODIFIED_DOT_SIZE))
                .flex_none()
                .rounded_full()
                .bg(t.accent),
        )
    })
    .child(
        div()
            .flex_none()
            .text_size(t.text_xs)
            .text_color(if open { t.accent } else { t.text_faint })
            .child("▾"),
    )
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.has_active_modal() {
            this.toggle_popover(PopoverKind::Presets, w, cx);
        }
    }));

    div()
        .relative()
        .flex_shrink_1()
        .min_w_0()
        .child(pill)
        .child(
            canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .into_any_element()
}

#[derive(Clone, Copy)]
enum UpdatePillAction {
    Restart,
    Download,
    OpenSettings,
}

struct UpdatePillSpec {
    id: &'static str,
    glyph: Icon,
    label: String,
    tooltip_text: &'static str,
    highlight: bool,
    action: UpdatePillAction,
}

fn update_pill_spec(state: &UpdaterState, loc: UiLocale) -> Option<UpdatePillSpec> {
    match state {
        UpdaterState::ReadyToRestart {
            info, replacement, ..
        } if replacement.can_replace_in_place() => Some(UpdatePillSpec {
            id: "win-upd-ready",
            glyph: Icon::ArrowUp,
            label: match loc {
                UiLocale::ZhHans => format!("v{} 就绪 · 重启更新", info.version),
                UiLocale::En => format!("v{} Ready · Restart", info.version),
            },
            tooltip_text: loc.pick(
                "新版本已完成 SHA-256 校验，点击立即替换并重启 Iris",
                "SHA-256 verified — click to replace and restart Iris",
            ),
            highlight: true,
            action: UpdatePillAction::Restart,
        }),
        UpdaterState::ReadyToRestart { info, .. } => Some(UpdatePillSpec {
            id: "win-upd-staged",
            glyph: Icon::ArrowUp,
            label: match loc {
                UiLocale::ZhHans => format!("新版本 v{}", info.version),
                UiLocale::En => format!("Update v{}", info.version),
            },
            tooltip_text: loc.pick(
                "新版本已下载完成，点击定位更新包",
                "Update downloaded — click to reveal package",
            ),
            highlight: true,
            action: UpdatePillAction::Restart,
        }),
        UpdaterState::Available { info, replacement } => {
            let can_replace_in_place = replacement.can_replace_in_place();
            Some(UpdatePillSpec {
                id: "win-upd-avail",
                glyph: Icon::ArrowUp,
                label: match loc {
                    UiLocale::ZhHans => format!("新版本 v{}", info.version),
                    UiLocale::En => format!("Update v{}", info.version),
                },
                tooltip_text: if can_replace_in_place {
                    loc.pick(
                        "发现新版本，点击后台下载并准备更新",
                        "Update available — click to download in background",
                    )
                } else {
                    loc.pick(
                        "发现新版本，点击打开更新设置",
                        "Update available — click to open Update Settings",
                    )
                },
                highlight: true,
                action: if can_replace_in_place {
                    UpdatePillAction::Download
                } else {
                    UpdatePillAction::OpenSettings
                },
            })
        }
        UpdaterState::Downloading {
            info,
            downloaded_bytes,
            total_bytes,
            is_delta,
        } => {
            let label = if let Some(total) = total_bytes.filter(|&tot| tot > 0) {
                let pct = (downloaded_bytes.saturating_mul(100) / total).min(100);
                match loc {
                    UiLocale::ZhHans => format!("更新 {pct}%"),
                    UiLocale::En => format!("Updating {pct}%"),
                }
            } else {
                match loc {
                    UiLocale::ZhHans => format!("下载 v{}…", info.version),
                    UiLocale::En => format!("Downloading v{}…", info.version),
                }
            };
            Some(UpdatePillSpec {
                id: "win-upd-dl",
                glyph: Icon::Refresh,
                label,
                tooltip_text: if *is_delta {
                    loc.pick(
                        "正在后台下载并校验增量更新包，点击查看进度",
                        "Downloading and verifying incremental update — click for details",
                    )
                } else {
                    loc.pick(
                        "正在后台下载并校验更新包，点击查看进度",
                        "Downloading and verifying update — click for details",
                    )
                },
                highlight: false,
                action: UpdatePillAction::OpenSettings,
            })
        }
        _ => None,
    }
}

pub(super) fn render_update_pill(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    compact: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let loc = m.ui_locale();
    let spec = update_pill_spec(m.app.updater_state(), loc)?;
    let action = spec.action;

    Some(
        Button::surface(
            spec.id,
            Some(
                StyleRefinement::default()
                    .bg(t.hover)
                    .border_color(t.accent),
            ),
            None,
            t,
        )
        .selected(spec.highlight)
        .flex_shrink_1()
        .min_w_0()
        .max_w(px(if compact { 40. } else { 168. }))
        .h(titlebar_pill_height(t))
        .px(px(PILL_PAD_X))
        .flex()
        .items_center()
        .gap(px(PILL_GAP))
        .rounded(t.radius_md)
        .border_1()
        .border_color(if spec.highlight {
            t.accent
        } else {
            t.line_strong
        })
        .bg(t.panel)
        .stop_mouse_down(MouseButton::Left)
        .disabled_with_tip(
            modal_open,
            loc.pick("请先关闭当前对话框", "Close the current dialog first"),
            tip(spec.tooltip_text, None),
        )
        .child(icon(spec.glyph, IconSize::Sm, t.accent, t))
        .when(!compact, |d| {
            d.child(
                ellipsis_text(spec.label)
                    .text_size(t.text_sm)
                    .text_color(if spec.highlight { t.text } else { t.text_muted }),
            )
        })
        .on_click(model_listener(model, move |this, _, _, cx| {
            if this.has_active_modal() {
                return;
            }
            this.overlays.close_app_menu();
            match action {
                UpdatePillAction::Restart => this.apply_ready_update_and_restart(cx),
                UpdatePillAction::Download => this.trigger_update_download(cx),
                UpdatePillAction::OpenSettings => this.open_update_settings(cx),
            }
        })),
    )
}
