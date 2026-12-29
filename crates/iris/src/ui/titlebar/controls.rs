//! Titlebar buttons: app menu, sidebar, settings and frameless icons, plus text
//! actions for safe mode, a plugin workbench, the active preset and updates.

use std::rc::Rc;

use gpui::{
    AccessibleAction, AnyElement, App, Context, ElementId, Entity, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, StyleRefinement,
    Styled, Window, canvas, div, prelude::FluentBuilder, px,
};
use iris_app::{UpdaterState, WorkbenchExitReason};
use iris_core::locale::UiLocale;
use iris_core::safe_mode::SafeModeReason;
use iris_core::settings::{Side, WindowFrame};

use super::super::WindowShell;
use super::super::controls::anchor_wrap;
use super::super::kit::{Button, ellipsis_text, tip};
use super::super::state::{PopoverKind, SettingsTab};
use super::super::strings::{chrome, presets as p_str, settings::workspace as s_ws};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::platform;
use crate::theme::ThemeTokens;

const TEXT_PAD_X: f32 = 8.;
const FRAMED_PAD_X: f32 = 10.;

/// Text action in the title bar. A frame marks the one action worth taking now.
struct TitleAction {
    id: ElementId,
    label: SharedString,
    tooltip_text: SharedString,
    disabled_tip: Option<&'static str>,
    framed: bool,
    max_w: Option<f32>,
}

fn render_title_action(
    model: &Entity<WindowShell>,
    spec: TitleAction,
    t: ThemeTokens,
    on_trigger: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> AnyElement {
    let enabled = spec.disabled_tip.is_none();
    let framed = spec.framed;
    let tip_text = spec.disabled_tip.map_or(spec.tooltip_text, Into::into);
    let trigger = Rc::new(on_trigger);
    let trigger_click = Rc::clone(&trigger);
    let weak_a11y = model.downgrade();

    div()
        .id(spec.id)
        .role(Role::Button)
        .aria_label(spec.label.clone())
        .flex_shrink_1()
        .min_w_0()
        .h(t.control_h_sm)
        .when_some(spec.max_w, |d, max_w| d.max_w(px(max_w)))
        .px(px(if framed { FRAMED_PAD_X } else { TEXT_PAD_X }))
        .flex()
        .items_center()
        .rounded(t.radius_md)
        .when(framed, |d| d.border_1().border_color(t.line_strong))
        .text_color(if framed { t.text } else { t.text_muted })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .tooltip(tip(tip_text, None))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(move |s| s.bg(t.hover).text_color(t.text))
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
        .when(!enabled, |d| d.cursor_default().opacity(0.45))
        .child(ellipsis_text(spec.label).text_size(t.text_sm))
        .into_any_element()
}

fn modal_tip(m: &WindowShell) -> Option<&'static str> {
    m.has_active_modal()
        .then(|| m.ui_locale().pick("先关闭对话框", "Close the dialog first"))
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
            modal_tip(m).or(unavailable).unwrap_or_default(),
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
        tip(m.ui_locale().pick("菜单", "Menu"), None),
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
    let unavailable = (page && m.page_sidebar_open().is_none())
        .then(|| m.ui_locale().pick("先打开一个视频", "Open a video first"));
    let tooltip = m.act_tip(
        if page {
            label
        } else {
            m.ui_locale().pick("侧栏", "Sidebar")
        },
        "toggle_directory",
    );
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
            this.open_settings(w, cx);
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
            this.toggle_window_frame_action(w, cx);
        }
    }));
    anchor_wrap(m.chrome.probes.anchor_frame_toggle.clone(), btn)
}

pub(super) fn render_safe_mode_controls(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    compact: bool,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if !m.app.is_safe_mode() {
        return Vec::new();
    }
    let loc = m.ui_locale();
    let reason_tip = match m.app.launch_mode().safe_mode_reason() {
        Some(SafeModeReason::CrashLoopPrompt) => loc.pick(
            "上次没能正常启动，插件已停用",
            "Iris could not start normally last time, so plugins are off",
        ),
        _ => loc.pick(
            "插件和第三方主题已停用",
            "Plugins and third-party themes are off",
        ),
    };
    let label = if compact {
        s_ws::safe_mode_label(loc)
    } else {
        s_ws::safe_mode_status(loc)
    };
    let status = div()
        .id("tb-safe-mode-badge")
        .role(Role::Status)
        .aria_label(label)
        .flex_none()
        .pr(px(TEXT_PAD_X))
        .text_size(t.text_sm)
        .text_color(t.danger)
        .whitespace_nowrap()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(tip(reason_tip, None))
        .child(label)
        .into_any_element();

    let manage = render_title_action(
        model,
        TitleAction {
            id: ("tb-safe-manage-plugins", usize::from(m.has_active_modal())).into(),
            label: s_ws::safe_mode_manage_plugins_btn(loc).into(),
            tooltip_text: loc
                .pick(
                    "停用或卸载有问题的插件",
                    "Turn off or uninstall a faulty plugin",
                )
                .into(),
            disabled_tip: modal_tip(m),
            framed: false,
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

    let relaunch = render_title_action(
        model,
        TitleAction {
            id: "tb-safe-relaunch-normal".into(),
            label: s_ws::relaunch_normally(loc).into(),
            tooltip_text: loc
                .pick("退出安全模式并重启", "Leave Safe Mode and restart")
                .into(),
            disabled_tip: None,
            framed: true,
            max_w: None,
        },
        t,
        |this, _, cx| this.relaunch_normal_action(cx),
    );

    vec![status, manage, relaunch]
}

/// The first plugin workbench, or the way out of the one in use. Others open from ⌘P.
pub(super) fn render_workbench_control(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    compact: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    if m.app.is_safe_mode() {
        return None;
    }
    let loc = m.ui_locale();
    let scale = t.ui_scale.max(1.0);
    if let Some(active) = m.app.active_custom_workbench() {
        let name = m.plugins().display_name(&active.plugin_id);
        let label = if compact {
            loc.pick("退出", "Exit").to_owned()
        } else {
            match loc {
                UiLocale::ZhHans => format!("退出{name}"),
                UiLocale::En => format!("Exit {name}"),
            }
        };
        return Some(render_title_action(
            model,
            TitleAction {
                id: "tb-exit-custom-workbench".into(),
                label: label.into(),
                tooltip_text: loc.pick("回到默认界面", "Back to the default view").into(),
                // Always reachable even if a plugin or floating modal stalls.
                disabled_tip: None,
                framed: true,
                max_w: Some(160. * scale),
            },
            t,
            |this, w, cx| {
                this.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, w, cx);
            },
        ));
    }
    let (plugin_id, name, _) = m.plugins().window().workbenches().into_iter().next()?;
    let installation = m.live_plugin_installation(plugin_id)?.to_owned();
    let pid = plugin_id.to_owned();
    Some(render_title_action(
        model,
        TitleAction {
            id: super::super::kit::stable_element_id(
                "tb-enter-custom-workbench",
                (&pid, &installation),
            ),
            label: name.to_owned().into(),
            tooltip_text: match loc {
                UiLocale::ZhHans => format!("打开{name}"),
                UiLocale::En => format!("Open {name}"),
            }
            .into(),
            disabled_tip: modal_tip(m),
            framed: false,
            max_w: Some(if compact { 92. } else { 136. } * scale),
        },
        t,
        move |this, w, cx| {
            if !this.has_active_modal()
                && this.live_plugin_installation(&pid) == Some(installation.as_str())
                && this
                    .plugins()
                    .window()
                    .workbenches()
                    .iter()
                    .any(|(id, _, _)| *id == pid)
            {
                this.open_custom_workbench_from_ui(&pid, w, cx);
            }
        },
    ))
}

/// Names a non-default preset. The default one needs no reminder.
pub(super) fn render_preset_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    compact: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let active_id = m.settings().active_preset.as_str();
    if active_id == "default" {
        return None;
    }
    let loc = m.ui_locale();
    let preset = m.app.find_preset(active_id)?;
    let label: SharedString = p_str::preset_display_name(loc, &preset).into();
    let slot = m.chrome.probes.popover_slot(PopoverKind::Presets);
    let scale = t.ui_scale.max(1.0);
    let modal = m.has_active_modal();
    let button = Button::surface(
        ("win-preset", usize::from(modal)),
        Some(StyleRefinement::default().bg(t.hover)),
        Some(StyleRefinement::default().bg(t.selected)),
        t,
    )
    .aria_label(label.clone())
    .selected(m.overlays.popover == Some(PopoverKind::Presets))
    .flex_shrink_1()
    .min_w_0()
    .max_w(px((if compact { 92. } else { 148. } * scale).round()))
    .h(t.control_h_sm)
    .px(px(FRAMED_PAD_X))
    .flex()
    .items_center()
    .rounded(t.radius_md)
    .border_1()
    .border_color(t.line_strong)
    .stop_mouse_down(MouseButton::Left)
    .stop_mouse_down(MouseButton::Right)
    .disabled_with_tip(
        modal,
        modal_tip(m).unwrap_or_default(),
        m.act_tip(p_str::popover_title(loc), "cycle_preset"),
    )
    .child(ellipsis_text(label).text_size(t.text_sm).text_color(t.text))
    .on_click(model_listener(model, |this, _, w, cx| {
        if !this.has_active_modal() {
            this.toggle_popover(PopoverKind::Presets, w, cx);
        }
    }));

    Some(
        div()
            .relative()
            .flex_shrink_1()
            .min_w_0()
            .child(button)
            .child(
                canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
                    .absolute()
                    .inset_0()
                    .size_full(),
            )
            .into_any_element(),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UpdateAction {
    Restart,
    Download,
    OpenSettings,
}

struct UpdateButtonSpec {
    id: &'static str,
    label: &'static str,
    tooltip_text: &'static str,
    framed: bool,
    action: UpdateAction,
}

/// Only states that wait for the user appear. Download progress stays in About.
fn update_button_spec(state: &UpdaterState, loc: UiLocale) -> Option<UpdateButtonSpec> {
    match state {
        UpdaterState::ReadyToRestart { replacement, .. } => {
            let in_place = replacement.can_replace_in_place();
            Some(UpdateButtonSpec {
                id: "win-upd-ready",
                label: if in_place {
                    loc.pick("重启更新", "Restart to Update")
                } else {
                    loc.pick("打开安装包", "Show Installer")
                },
                tooltip_text: if in_place {
                    loc.pick("重启并更新", "Restart and update")
                } else {
                    loc.pick("打开安装包", "Show the downloaded installer")
                },
                framed: true,
                action: UpdateAction::Restart,
            })
        }
        UpdaterState::Available { replacement, .. } => {
            let in_place = replacement.can_replace_in_place();
            Some(UpdateButtonSpec {
                id: "win-upd-avail",
                label: loc.pick("更新", "Update"),
                tooltip_text: if in_place {
                    loc.pick("下载新版本", "Download the new version")
                } else {
                    loc.pick("查看新版本", "See the new version")
                },
                framed: false,
                action: if in_place {
                    UpdateAction::Download
                } else {
                    UpdateAction::OpenSettings
                },
            })
        }
        _ => None,
    }
}

pub(super) fn render_update_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let spec = update_button_spec(m.app.updater_state(), m.ui_locale())?;
    let action = spec.action;
    Some(render_title_action(
        model,
        TitleAction {
            id: spec.id.into(),
            label: spec.label.into(),
            tooltip_text: spec.tooltip_text.into(),
            disabled_tip: modal_tip(m),
            framed: spec.framed,
            max_w: None,
        },
        t,
        move |this, _, cx| {
            if this.has_active_modal() {
                return;
            }
            this.overlays.close_app_menu();
            match action {
                UpdateAction::Restart => this.apply_ready_update_and_restart(cx),
                UpdateAction::Download => this.trigger_update_download(cx),
                UpdateAction::OpenSettings => this.open_update_settings(cx),
            }
        },
    ))
}
