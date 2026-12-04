//! Docked and fullscreen-floating workbench sidebar: header (`t.titlebar_h`),
//! 4-mode switcher (`Files`, `Sources`, `Queue`, `Plugins`), and drag-resize handle.

mod catalog_sync;
mod files;
mod queue;
mod sources;

use gpui::{
    Context, CursorStyle, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::SidebarTabId;
use iris_core::library::{SortBy, SortOrder};
use iris_core::locale::UiLocale;
use iris_core::preset::SidebarMode;
use iris_core::settings::Side;

use super::actions::OpenFile;
use super::kit::{ButtonSize, ButtonVariant, button, icon_button, tab_strip, tab_strip_item, tip};
use super::state::{BuiltinDialog, SettingsTab};
use super::views::model_listener;
use super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

pub(in crate::ui) fn render_sidebar(
    model: &Entity<WindowShell>,
    floating: bool,
    window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let mode = m.catalog().sidebar_mode();
    let vw = f32::from(window.viewport_size().width);
    let max_w = if floating {
        (vw - 48.).max(180.)
    } else {
        (vw - 220.).max(180.)
    };
    let width = m.settings().directory_width.min(max_w);
    let side = m.settings().directory_side;
    let queue_len = m.catalog().queue().len();

    let sort_by_label = match m.catalog().sort_by() {
        SortBy::Name => loc.pick("名称", "Name"),
        SortBy::Modified => loc.pick("修改时间", "Modified"),
        SortBy::Size => loc.pick("文件大小", "Size"),
    };
    let sort_order_label = match m.catalog().sort_order() {
        SortOrder::Asc => loc.pick("升序", "Asc"),
        SortOrder::Desc => loc.pick("降序", "Desc"),
    };
    let sort_tip = match loc {
        UiLocale::ZhHans => format!("排序：按{sort_by_label} · {sort_order_label}（点击切换）"),
        UiLocale::En => format!("Sort: {sort_by_label} · {sort_order_label} (click to cycle)"),
    };
    let confirm_clear_queue = m.is_confirming("clear-queue");
    let search_open = m.text_inputs.search_open;
    let title = m.catalog().sidebar_header_title();
    let hint_search = m.key_hint("toggle_search");
    let hint_refresh = m.key_hint("refresh_directory");
    let hint_open = m.key_hint("open_file");
    let hint_url = m.key_hint("open_url");

    let header_actions = match mode {
        SidebarMode::Files => div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                icon_button("sb-search", Icon::Search, search_open, t)
                    .tooltip(tip(
                        super::strings::actions::action_title(loc, "toggle_search"),
                        hint_search,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.toggle_search(&super::actions::ToggleSearch, w, cx);
                    })),
            )
            .child(
                icon_button("sb-sort", Icon::Sort, false, t)
                    .tooltip(tip(sort_tip, None))
                    .on_click(model_listener(model, |this, _, _, cx| this.cycle_sort(cx))),
            )
            .child(
                icon_button("sb-pin", Icon::Pin, false, t)
                    .tooltip(tip(
                        loc.pick("固定当前目录为书签", "Pin Current Folder as Bookmark"),
                        None,
                    ))
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.pin_current_location(cx);
                    })),
            )
            .child(
                icon_button("sb-refresh", Icon::Refresh, false, t)
                    .tooltip(tip(
                        super::strings::actions::action_title(loc, "refresh_directory"),
                        hint_refresh,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.refresh_directory(&super::actions::RefreshDirectory, w, cx);
                    })),
            )
            .child(
                icon_button("sb-open", Icon::FolderOpen, false, t)
                    .tooltip(tip(
                        super::strings::actions::action_title(loc, "open_file"),
                        hint_open,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.open_file(&OpenFile, w, cx);
                    })),
            ),
        SidebarMode::Sources => div().flex().items_center().gap(px(2.)).child(
            icon_button("sb-open-url", Icon::Link, false, t)
                .tooltip(tip(
                    super::strings::chrome::open_stream_label(loc),
                    hint_url,
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.open_builtin_dialog(BuiltinDialog::OpenUrl, w, cx);
                })),
        ),
        SidebarMode::Queue => div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                icon_button("sb-q-add", Icon::Plus, false, t)
                    .tooltip(tip(
                        loc.pick("追加本地媒体到队列…", "Append Local Media to Queue…"),
                        None,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.prompt_append_queue(w, cx);
                    })),
            )
            .when(queue_len > 0, |d| {
                if confirm_clear_queue {
                    d.child(
                        button(
                            "sb-q-clear",
                            loc.pick("确认清空", "Confirm Clear"),
                            ButtonVariant::Danger,
                            ButtonSize::Xs,
                            t,
                        )
                        .tooltip(tip(
                            loc.pick(
                                "再次点击确认清空播放队列",
                                "Click again to clear play queue",
                            ),
                            None,
                        ))
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                if this.confirm_destructive("clear-queue", cx) {
                                    let loc = this.ui_locale();
                                    this.app.clear_queue();
                                    this.notify_ui(cx);
                                    this.show_toast(
                                        loc.pick("已清空播放队列", "Play queue cleared"),
                                        cx,
                                    );
                                }
                            },
                        )),
                    )
                } else {
                    d.child(
                        icon_button("sb-q-clear", Icon::Close, false, t)
                            .tooltip(tip(loc.pick("清空播放队列", "Clear Play Queue"), None))
                            .on_click(model_listener(model, |this, _, _, cx| {
                                if this.confirm_destructive("clear-queue", cx) {
                                    let loc = this.ui_locale();
                                    this.app.clear_queue();
                                    this.notify_ui(cx);
                                    this.show_toast(
                                        loc.pick("已清空播放队列", "Play queue cleared"),
                                        cx,
                                    );
                                }
                            })),
                    )
                }
            }),
        SidebarMode::Plugins => div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(
                icon_button("sb-pl-reload", Icon::Refresh, false, t)
                    .tooltip(tip(loc.pick("重新扫描插件", "Reload Plugins"), None))
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.reload_plugins(cx);
                    })),
            )
            .child(
                icon_button("sb-pl-settings", Icon::Settings, false, t)
                    .tooltip(tip(loc.pick("插件管理设置", "Plugin Settings"), None))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.overlays.open_settings(Some(SettingsTab::Plugins));
                        this.reconcile_input_focus(w, cx);
                        this.notify_ui(cx);
                    })),
            ),
    };

    let modes: Vec<SidebarMode> = m
        .app
        .effective_sidebar_tabs()
        .into_iter()
        .map(|tab| match tab {
            SidebarTabId::Files => SidebarMode::Files,
            SidebarTabId::Sources => SidebarMode::Sources,
            SidebarTabId::Queue => SidebarMode::Queue,
            SidebarTabId::Plugins => SidebarMode::Plugins,
        })
        .collect();

    let body = match mode {
        SidebarMode::Files => files::render_sidebar_files(model, window, cx).into_any_element(),
        SidebarMode::Sources => sources::render_sidebar_sources(model, cx).into_any_element(),
        SidebarMode::Queue => queue::render_sidebar_queue(model, cx).into_any_element(),
        SidebarMode::Plugins => {
            super::plugin_ui::render_plugin_sidebar(model, window, cx).into_any_element()
        }
    };

    div()
        .id("sidebar")
        .relative()
        .w(px(width))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .bg(if floating { t.overlay } else { t.sidebar_bg })
        .when(side == Side::Left, |d| d.border_r_1().border_color(t.line))
        .when(side == Side::Right, |d| d.border_l_1().border_color(t.line))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .h(t.titlebar_h)
                .flex_none()
                .pl(px(10.))
                .pr(px(6.))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(title),
                )
                .child(header_actions),
        )
        .child(
            tab_strip(t).children(modes.into_iter().enumerate().map(|(i, target_mode)| {
                let active = target_mode == mode;
                let badge = (target_mode == SidebarMode::Queue && queue_len > 0)
                    .then(|| queue_len.to_string().into());
                tab_strip_item(
                    ("sb-mode", i),
                    super::strings::presets::sidebar_mode_label(loc, target_mode),
                    badge,
                    active,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.app.set_sidebar_mode(target_mode);
                    this.sync_view_timer(cx);
                    this.reconcile_input_focus(w, cx);
                    this.notify_ui(cx);
                }))
            })),
        )
        .child(body)
        .when(!floating, |d| {
            let handle = div()
                .id("sidebar-resize-handle")
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(5.))
                .cursor(CursorStyle::ResizeLeftRight)
                .on_mouse_down(
                    MouseButton::Left,
                    model_listener(model, move |this, ev: &MouseDownEvent, _, cx| {
                        this.chrome.resizing_dir = Some((f32::from(ev.position.x), width));
                        cx.stop_propagation();
                        this.notify_ui(cx);
                    }),
                );
            d.child(if side == Side::Left {
                handle.right_0()
            } else {
                handle.left_0()
            })
        })
}
