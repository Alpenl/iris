//! Titlebar & chrome [`HostControlId`] renderers (`Brand`, `Breadcrumb`, `MediaMeta`,
//! `UpdateBadge`, `PresetSwitcher`, `AlwaysOnTop`, `SidebarToggle`, `CommandPalette`,
//! `Settings`, `Fullscreen`).

use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, canvas, div,
    prelude::FluentBuilder, px,
};
use iris_api::{ControlDisplayStyle, HostControlId};
use iris_app::UpdaterState;
use iris_core::locale::UiLocale;
use iris_core::settings::Side;

use super::super::super::WindowShell;
use super::super::super::actions::{
    OpenCommandPalette, OpenSettings, ToggleAlwaysOnTop, ToggleDirectory, ToggleFullscreen,
};
use super::super::super::kit::{icon, icon_button, tip};
use super::super::super::state::PopoverKind;
use super::super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{FONT_MONO, ThemeTokens};

pub(super) fn render_titlebar_control(
    model: &Entity<WindowShell>,
    id: HostControlId,
    style: ControlDisplayStyle,
    modal_open: bool,
    key: &str,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let el: AnyElement = match id {
        HostControlId::Brand => div()
            .flex_none()
            .font_weight(FontWeight::BOLD)
            .text_size(t.text_lg)
            .child("IRIS")
            .into_any_element(),
        HostControlId::Breadcrumb => render_breadcrumb(m, t).into_any_element(),
        HostControlId::MediaMeta => {
            let info = m
                .effective_show_titlebar_meta()
                .then(|| m.playback().media_info())
                .flatten()?;
            div()
                .flex_shrink()
                .min_w(px(0.))
                .max_w(px(180.))
                .truncate()
                .font_family(FONT_MONO)
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(info)
                .into_any_element()
        }
        HostControlId::UpdateBadge => {
            render_update_pill(model, m.app.updater_state(), modal_open, loc, t)?
        }
        HostControlId::PresetSwitcher => {
            render_preset_pill(model, m, style, modal_open, t).into_any_element()
        }
        HostControlId::AlwaysOnTop => render_pin_button(model, m, modal_open, t).into_any_element(),
        HostControlId::SidebarToggle => {
            let dir_open = m.sidebar_is_visible();
            let left = m.settings().directory_side == Side::Left;
            icon_button(
                SharedString::from(format!("dir:{key}:{}", usize::from(dir_open))),
                if left {
                    Icon::PanelLeft
                } else {
                    Icon::PanelRight
                },
                dir_open,
                t,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                if dir_open {
                    loc.pick("收起侧栏", "Hide Sidebar")
                } else {
                    loc.pick("展开侧栏", "Show Sidebar")
                },
                m.key_hint("toggle_directory"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_directory(&ToggleDirectory, w, cx);
            }))
            .into_any_element()
        }
        HostControlId::CommandPalette => {
            let open = m.overlays.palette_open;
            icon_button(
                SharedString::from(format!("pal:{key}:{}", usize::from(open))),
                Icon::Command,
                open,
                t,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                loc.pick(
                    "命令面板（内核与插件命令）",
                    "Command Palette (Core & Plugin)",
                ),
                m.key_hint("open_palette"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_command_palette(&OpenCommandPalette, w, cx);
            }))
            .into_any_element()
        }
        HostControlId::Settings => {
            let open = m.overlays.settings_open;
            icon_button(
                SharedString::from(format!("set:{key}:{}", usize::from(open))),
                Icon::Settings,
                open,
                t,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(tip(
                loc.pick("设置", "Settings"),
                m.key_hint("open_settings"),
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.open_settings(&OpenSettings, w, cx);
            }))
            .into_any_element()
        }
        HostControlId::Fullscreen => {
            let fs = m.chrome.fullscreen;
            icon_button(
                SharedString::from(format!("fs:{key}:{}", usize::from(fs))),
                if fs {
                    Icon::FullscreenExit
                } else {
                    Icon::Fullscreen
                },
                false,
                t,
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .tooltip(if fs {
                tip(loc.pick("退出全屏", "Exit Fullscreen"), Some("Esc".into()))
            } else {
                tip(
                    loc.pick("全屏", "Fullscreen"),
                    m.key_hint("toggle_fullscreen"),
                )
            })
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_fullscreen(&ToggleFullscreen, w, cx);
            }))
            .into_any_element()
        }
        _ => return None,
    };
    Some(el)
}

fn render_breadcrumb(m: &WindowShell, t: ThemeTokens) -> impl IntoElement {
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
        .flex_shrink()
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

fn render_preset_pill(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    style: ControlDisplayStyle,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
    let preset_open = m.overlays.popover == Some(PopoverKind::Presets);
    let non_default =
        !m.settings().active_preset.is_empty() && m.settings().active_preset != "default";
    let preset_modified = m.is_preset_modified();
    let preset_hi = preset_open || non_default;
    let base_name = super::super::super::strings::presets::preset_name_by_id(
        loc,
        m.presets(),
        &m.settings().active_preset,
    );
    let preset_label = if preset_modified {
        let tag = loc.pick("已微调", "Modified");
        format!("{base_name} · {tag}")
    } else {
        base_name.to_string()
    };
    let show_label = style != ControlDisplayStyle::IconOnly;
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
                .px(px(if show_label { 7. } else { 5. }))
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
                    loc.pick(
                        "工作区预设 · 点击切换或保存当前布局",
                        "Workspace Preset · Click to switch or save layout",
                    ),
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
                .when(show_label, |d| {
                    d.child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .text_size(t.text_sm)
                            .text_color(if preset_hi { t.text } else { t.text_muted })
                            .group_hover("win-preset", move |s| s.text_color(t.text))
                            .child(preset_label),
                    )
                }),
        )
        .child(
            canvas(move |b, _, _| preset_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
}

fn render_pin_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    modal_open: bool,
    t: ThemeTokens,
) -> impl IntoElement {
    let loc = m.ui_locale();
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
                loc.pick("取消窗口置顶", "Disable Always on Top")
            } else {
                loc.pick("窗口置顶", "Always on Top")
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

fn render_update_pill(
    model: &Entity<WindowShell>,
    state: &UpdaterState,
    modal_open: bool,
    loc: UiLocale,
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
                let lbl = match loc {
                    UiLocale::ZhHans => format!("v{} 就绪 · 重启更新", info.version),
                    UiLocale::En => format!("v{} Ready · Restart", info.version),
                };
                (
                    "win-upd-ready",
                    Icon::ArrowUp,
                    lbl,
                    loc.pick(
                        "新版本已完成 SHA-256 校验，点击立即替换并重启 Iris",
                        "SHA-256 verified — click to replace and restart Iris",
                    ),
                    true,
                    PillAction::Restart,
                )
            } else {
                let lbl = match loc {
                    UiLocale::ZhHans => format!("新版本 v{}", info.version),
                    UiLocale::En => format!("Update v{}", info.version),
                };
                (
                    "win-upd-staged",
                    Icon::ArrowUp,
                    lbl,
                    loc.pick(
                        "新版本已下载完成，点击定位更新包",
                        "Update downloaded — click to reveal package",
                    ),
                    true,
                    PillAction::Restart,
                )
            }
        }
        UpdaterState::Available {
            info,
            can_replace_in_place,
            ..
        } => {
            let lbl = match loc {
                UiLocale::ZhHans => format!("新版本 v{}", info.version),
                UiLocale::En => format!("Update v{}", info.version),
            };
            (
                "win-upd-avail",
                Icon::ArrowUp,
                lbl,
                if *can_replace_in_place {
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
                true,
                if *can_replace_in_place {
                    PillAction::Download
                } else {
                    PillAction::OpenSettings
                },
            )
        }
        UpdaterState::Downloading {
            info,
            downloaded_bytes,
            total_bytes,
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
            (
                "win-upd-dl",
                Icon::Refresh,
                label,
                loc.pick(
                    "正在后台下载并校验更新包，点击查看进度",
                    "Downloading and verifying update — click for details",
                ),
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
