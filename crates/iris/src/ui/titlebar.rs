//! Windowed and frameless-overlay title bar: platform window buttons, drag area,
//! media info, workspace preset pill with `· 已微调` baseline badge, and pin toggle.

use gpui::{
    AnyElement, App, Div, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Stateful, StatefulInteractiveElement, Styled, canvas, div,
    prelude::FluentBuilder, px,
};
use iris_app::UpdaterState;

use super::WindowShell;
use super::actions::ToggleAlwaysOnTop;
use super::kit::{icon, tip};
use super::state::PopoverKind;
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform;
use crate::theme::{FONT_MONO, ThemeTokens};

pub(super) fn render_titlebar(
    model: &Entity<WindowShell>,
    overlay_mode: bool,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let modal_open = m.has_active_modal();
    let drag_area = drag_area(model, m, modal_open, t);

    let bar = div()
        .h(t.titlebar_h)
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .bg(if overlay_mode { t.overlay } else { t.window_bg })
        .border_b_1()
        .border_color(t.line)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    if platform::IS_MACOS {
        bar.child(mac_buttons(model, t)).child(drag_area)
    } else {
        bar.child(drag_area).child(win_buttons(model, t))
    }
}

/// Draggable middle of the bar: brand, folder / file breadcrumb, media meta and pills.
fn drag_area(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let meta_info = m
        .effective_show_titlebar_meta()
        .then(|| m.playback().media_info())
        .flatten();
    let update_pill = render_update_pill(model, m.app.updater_state(), modal_open, t);

    div()
        .id("drag")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center()
        .gap(px(10.))
        .pl(px(if platform::IS_MACOS { 12. } else { 14. }))
        .pr(px(10.))
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, ev: &MouseDownEvent, window, _| {
                if ev.click_count >= 2 {
                    this.active_mut().pending_win_drag_origin = None;
                    platform::titlebar_double_click(window);
                } else if platform::IS_MACOS {
                    platform::begin_window_drag(window);
                } else {
                    this.active_mut().pending_win_drag_origin = Some(ev.position);
                }
            }),
        )
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::BOLD)
                .text_size(t.text_lg)
                .child("IRIS"),
        )
        .child(div().flex_none().w(px(1.)).h(px(14.)).bg(t.line))
        .child(media_breadcrumb(m, t))
        .when_some(meta_info, |d, info| {
            d.child(
                div()
                    .flex_shrink()
                    .min_w(px(0.))
                    .max_w(px(180.))
                    .truncate()
                    .font_family(FONT_MONO)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(info),
            )
        })
        .when_some(update_pill, |d, pill| d.child(pill))
        .child(preset_pill(model, m, modal_open, t))
        .child(pin_button(model, m, modal_open, t))
}

/// `folder / file` breadcrumb; the folder is accent-coloured for remote sources.
fn media_breadcrumb(m: &WindowShell, t: ThemeTokens) -> impl IntoElement {
    let session = m.playback_view();
    let file = session
        .current()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| session.current_title().map(str::to_string));
    let remote_badge = !m.catalog().active_source().is_local();
    let folder = m
        .catalog()
        .titlebar_folder_label(session.current_uri().is_some());
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(6.))
        .font_family(FONT_MONO)
        .text_size(t.text_sm)
        .child(
            div()
                .flex_shrink()
                .min_w(px(0.))
                .max_w(px(140.))
                .truncate()
                .text_color(if remote_badge { t.accent } else { t.text_dim })
                .child(folder),
        )
        .when_some(file, |d, file| {
            d.child(div().flex_none().text_color(t.text_faint).child("/"))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_color(t.text)
                        .child(file),
                )
        })
}

/// Workspace preset pill with the `· 已微调` badge; also anchors the presets popover.
fn preset_pill(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let preset_open = m.overlays.popover == Some(PopoverKind::Presets);
    let non_default =
        !m.settings().active_preset.is_empty() && m.settings().active_preset != "default";
    let preset_modified = m.is_preset_modified();
    let preset_hi = preset_open || non_default;
    let base_name =
        super::strings::presets::preset_name_by_id(m.presets(), &m.settings().active_preset);
    let preset_label = if preset_modified {
        format!("{base_name} · 已微调")
    } else {
        base_name.to_string()
    };
    let preset_slot = m.chrome.probes.anchor_presets.clone();
    let cycle_preset_hint = m.key_hint("cycle_preset");

    div()
        .relative()
        .flex_shrink()
        .min_w(px(0.))
        .max_w(px(164.))
        .child(
            div()
                .id((
                    "win-preset",
                    usize::from(preset_open) * 2 + usize::from(non_default),
                ))
                .group("win-preset")
                .h(px((f32::from(t.control_h_sm) - 2.).max(22.)))
                .px(px(7.))
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(5.))
                .rounded(t.radius_md)
                .border_1()
                .border_color(if preset_open {
                    t.accent
                } else if non_default {
                    t.line_strong
                } else {
                    t.line
                })
                .when(preset_open, |d| d.bg(t.selected))
                .when(!preset_open, |d| {
                    d.bg(t.panel).when(!modal_open, |d| {
                        d.hover(|s| s.bg(t.hover).border_color(t.line_strong))
                    })
                })
                .tooltip(tip(
                    "工作区预设 · 点击切换或保存当前布局",
                    cycle_preset_hint,
                ))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .when(!modal_open, |d| {
                    d.cursor_pointer()
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.toggle_popover(PopoverKind::Presets, cx);
                        }))
                })
                .child(
                    icon(
                        Icon::Layers,
                        12.,
                        if preset_hi { t.accent } else { t.text_dim },
                    )
                    .group_hover("win-preset", move |s| {
                        s.text_color(if preset_hi { t.accent } else { t.text })
                    }),
                )
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(t.text_sm)
                        .text_color(if preset_hi { t.text } else { t.text_muted })
                        .group_hover("win-preset", move |s| s.text_color(t.text))
                        .child(preset_label),
                ),
        )
        .child(
            canvas(move |b, _, _| preset_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
}

fn pin_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let pinned = m.settings().always_on_top;
    let pin_hint = m.key_hint("toggle_always_on_top");
    div()
        .id(("win-pin", usize::from(pinned)))
        .group("win-pin")
        .size(px(22.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_md)
        .border_1()
        .border_color(if pinned { t.accent } else { t.line })
        .when(pinned, |d| d.bg(t.selected))
        .when(!pinned && !modal_open, |d| {
            d.hover(|s| s.bg(t.hover).border_color(t.line_strong))
        })
        .tooltip(tip(
            if pinned {
                "取消窗口置顶"
            } else {
                "窗口置顶"
            },
            pin_hint,
        ))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(!modal_open, |d| {
            d.cursor_pointer()
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
                }))
        })
        .child(
            icon(Icon::Pin, 12., if pinned { t.accent } else { t.text_dim })
                .group_hover("win-pin", move |s| {
                    s.text_color(if pinned { t.accent } else { t.text })
                }),
        )
}

/// One 22px window-control button (close / minimize / maximize / fullscreen).
fn win_btn(
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    danger_hover: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .group(id)
        .size(px(22.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_md)
        .border_1()
        .border_color(t.line)
        .cursor_pointer()
        .tooltip(tip(label, None))
        .when(danger_hover, |d| {
            d.hover(|s| s.bg(t.danger).border_color(t.danger))
        })
        .when(!danger_hover, |d| {
            d.hover(|s| s.bg(t.hover).border_color(t.line_strong))
        })
        .child(icon(glyph, 11., t.text_dim).group_hover(id, move |s| s.text_color(t.text)))
}

fn close_btn(model: &Entity<WindowShell>, t: ThemeTokens) -> impl IntoElement {
    win_btn("win-close", Icon::Close, "关闭", true, t).on_click(model_listener(
        model,
        |this, _, window, _| {
            this.shutdown();
            window.remove_window();
        },
    ))
}

fn minimize_btn(t: ThemeTokens) -> impl IntoElement {
    win_btn("win-min", Icon::Minimize, "最小化", false, t)
        .on_click(|_, window, _| window.minimize_window())
}

/// macOS traffic-light order: close, minimize, fullscreen.
fn mac_buttons(model: &Entity<WindowShell>, t: ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .pl(px(10.))
        .child(close_btn(model, t))
        .child(minimize_btn(t))
        .child(
            win_btn("win-full", Icon::Maximize, "全屏", false, t)
                .on_click(|_, window, _| window.toggle_fullscreen()),
        )
}

/// Windows / Linux order: minimize, maximize, close.
fn win_buttons(model: &Entity<WindowShell>, t: ThemeTokens) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .pr(px(10.))
        .child(minimize_btn(t))
        .child(
            win_btn("win-max", Icon::Maximize, "最大化 / 还原", false, t)
                .on_click(|_, window, _| platform::toggle_maximize(window)),
        )
        .child(close_btn(model, t))
}

fn render_update_pill(
    model: &Entity<WindowShell>,
    state: &UpdaterState,
    modal_open: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    #[derive(Clone, Copy)]
    enum PillAction {
        Restart,
        Download,
        OpenSettings,
    }

    let (id, glyph, label, tooltip_text, highlight, action) = match state {
        UpdaterState::ReadyToRestart {
            info,
            can_replace_in_place,
            ..
        } => {
            if *can_replace_in_place {
                (
                    "win-upd-ready",
                    Icon::ArrowUp,
                    format!("v{} 就绪 · 重启更新", info.version),
                    "新版本已完成 SHA-256 校验，点击立即替换并重启 Iris",
                    true,
                    PillAction::Restart,
                )
            } else {
                (
                    "win-upd-staged",
                    Icon::ArrowUp,
                    format!("新版本 v{}", info.version),
                    "新版本已下载完成，点击定位更新包",
                    true,
                    PillAction::Restart,
                )
            }
        }
        UpdaterState::Available {
            info,
            can_replace_in_place,
            ..
        } => (
            "win-upd-avail",
            Icon::ArrowUp,
            format!("新版本 v{}", info.version),
            if *can_replace_in_place {
                "发现新版本，点击后台下载并准备更新"
            } else {
                "发现新版本，点击打开更新设置"
            },
            true,
            if *can_replace_in_place {
                PillAction::Download
            } else {
                PillAction::OpenSettings
            },
        ),
        UpdaterState::Downloading {
            info,
            downloaded_bytes,
            total_bytes,
        } => {
            let label = if let Some(total) = total_bytes.filter(|&tot| tot > 0) {
                let pct = (downloaded_bytes.saturating_mul(100) / total).min(100);
                format!("更新 {pct}%")
            } else {
                format!("下载 v{}…", info.version)
            };
            (
                "win-upd-dl",
                Icon::Refresh,
                label,
                "正在后台下载并校验更新包，点击查看进度",
                false,
                PillAction::OpenSettings,
            )
        }
        _ => return None,
    };

    Some(
        div()
            .id(id)
            .group(id)
            .flex_shrink()
            .min_w(px(0.))
            .max_w(px(168.))
            .h(px((f32::from(t.control_h_sm) - 2.).max(22.)))
            .px(px(7.))
            .flex()
            .items_center()
            .gap(px(5.))
            .rounded(t.radius_md)
            .border_1()
            .border_color(if highlight { t.accent } else { t.line_strong })
            .bg(if highlight { t.selected } else { t.panel })
            .tooltip(tip(tooltip_text, None))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!modal_open, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(t.hover).border_color(t.accent))
                    .on_click(model_listener(model, move |this, _, _, cx| match action {
                        PillAction::Restart => this.apply_ready_update_and_restart(cx),
                        PillAction::Download => this.trigger_update_download(cx),
                        PillAction::OpenSettings => this.open_update_settings(cx),
                    }))
            })
            .child(icon(glyph, 11., t.accent))
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(t.text_sm)
                    .text_color(if highlight { t.text } else { t.text_muted })
                    .child(label),
            )
            .into_any_element(),
    )
}
