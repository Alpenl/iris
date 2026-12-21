//! In-window App Menu (`☰`) layout, keyboard navigation, and rendering for Windows.

use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;

use gpui::{
    AnyElement, App, Context, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_app::WorkbenchExitReason;
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::actions::{
    NewWindow, OpenCommandPalette, OpenFile, OpenFolder, OpenSettings, OpenStreamUrl,
    TogglePrivacyMode,
};
use super::super::kit::list_row::with_kb_focus_ring;
use super::super::kit::modal::{menu_divider, menu_panel, menu_row};
use super::super::nav::ListCursor;
use super::super::state::{AppMenuState, SettingsTab};
use super::super::strings::{actions::action_title, chrome, settings::workspace as s_ws};
use super::super::views::model_listener;
use super::COMPACT_GAP;
use crate::assets::Icon;
use crate::theme::ThemeTokens;

#[derive(Clone, Debug, PartialEq, Eq)]
enum AppMenuAction {
    NewWindow,
    OpenFile,
    OpenFolder,
    OpenUrl,
    ManagePlugins,
    RelaunchNormal,
    SelectWorkbench { plugin_id: String, name: String },
    ExitWorkbench,
    Palette,
    PrivacyMode,
    Shortcuts,
    ResetAppearance,
    Settings,
    Quit,
}

struct AppMenuRowSpec {
    id: ElementId,
    glyph: Icon,
    label: SharedString,
    shortcut: Option<SharedString>,
    active_accent: bool,
}

fn app_menu_layout(m: &WindowShell) -> Vec<Option<AppMenuAction>> {
    let mut items = vec![
        Some(AppMenuAction::NewWindow),
        None,
        Some(AppMenuAction::OpenFile),
        Some(AppMenuAction::OpenFolder),
        Some(AppMenuAction::OpenUrl),
    ];
    if m.app.is_safe_mode() {
        items.push(None);
        items.push(Some(AppMenuAction::ManagePlugins));
        items.push(Some(AppMenuAction::RelaunchNormal));
    } else {
        let workbenches = m.app.workbenches();
        let active_workbench = m.app.active_custom_workbench().is_some();
        if !workbenches.is_empty() || active_workbench {
            items.push(None);
            for (plugin_id, name, _) in workbenches {
                items.push(Some(AppMenuAction::SelectWorkbench {
                    plugin_id: plugin_id.to_owned(),
                    name: name.to_owned(),
                }));
            }
            if active_workbench {
                items.push(Some(AppMenuAction::ExitWorkbench));
            }
        }
    }
    items.extend([
        None,
        Some(AppMenuAction::Palette),
        Some(AppMenuAction::PrivacyMode),
        Some(AppMenuAction::Shortcuts),
        Some(AppMenuAction::ResetAppearance),
        None,
        Some(AppMenuAction::Settings),
        Some(AppMenuAction::Quit),
    ]);
    items
}

/// Stable identity for a menu action across dynamic layout rebuilds.
///
/// Workbench entries can be inserted or removed while the menu is open as
/// plugins finish loading. Keeping the selected action by row index would then
/// move the keyboard selection onto a different command.
fn app_menu_action_id(action: &AppMenuAction) -> String {
    match action {
        AppMenuAction::NewWindow => "new-window".into(),
        AppMenuAction::OpenFile => "open-file".into(),
        AppMenuAction::OpenFolder => "open-folder".into(),
        AppMenuAction::OpenUrl => "open-url".into(),
        AppMenuAction::ManagePlugins => "manage-plugins".into(),
        AppMenuAction::RelaunchNormal => "relaunch-normal".into(),
        AppMenuAction::SelectWorkbench { plugin_id, .. } => format!("workbench:{plugin_id}"),
        AppMenuAction::ExitWorkbench => "exit-workbench".into(),
        AppMenuAction::Palette => "palette".into(),
        AppMenuAction::PrivacyMode => "privacy-mode".into(),
        AppMenuAction::Shortcuts => "shortcuts".into(),
        AppMenuAction::ResetAppearance => "reset-appearance".into(),
        AppMenuAction::Settings => "settings".into(),
        AppMenuAction::Quit => "quit".into(),
    }
}

fn app_menu_workbench_element_id(plugin_id: &str) -> ElementId {
    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    ElementId::named_usize("app-menu-workbench", HASHER.hash_one(plugin_id) as usize)
}

fn app_menu_selected_index(layout: &[Option<AppMenuAction>], menu: &AppMenuState) -> Option<usize> {
    if let Some(action_id) = menu.action_id.as_deref() {
        // A removed action intentionally clears the keyboard selection instead
        // of falling back to the old index and executing a different command.
        return layout.iter().position(|entry| {
            entry
                .as_ref()
                .is_some_and(|action| app_menu_action_id(action) == action_id)
        });
    }
    menu.index
        .filter(|&index| layout.get(index).is_some_and(Option::is_some))
}

fn set_app_menu_selection(menu: &mut AppMenuState, layout: &[Option<AppMenuAction>], index: usize) {
    menu.index = Some(index);
    menu.action_id = layout
        .get(index)
        .and_then(Option::as_ref)
        .map(app_menu_action_id);
}

impl WindowShell {
    pub(in crate::ui) fn toggle_app_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.app_menu_visible() {
            self.overlays.open_app_menu();
        } else {
            self.overlays.close_menus();
            self.reconcile_dock_hover(window, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    fn execute_app_menu_action(
        &mut self,
        action: AppMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        self.reconcile_dock_hover(window, cx);
        match action {
            AppMenuAction::NewWindow => {
                self.new_window(&NewWindow, window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::OpenFile => {
                self.open_file(&OpenFile, window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::OpenFolder => {
                self.open_folder(&OpenFolder, window, cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::OpenUrl => {
                self.open_stream_url_action(&OpenStreamUrl, window, cx);
                self.notify_ui(cx);
            }
            AppMenuAction::ManagePlugins => {
                self.open_settings_tab(Some(SettingsTab::Plugins), Some(window), cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::RelaunchNormal => {
                self.relaunch_normal_action(cx);
            }
            AppMenuAction::SelectWorkbench { plugin_id, .. } => {
                self.open_custom_workbench_from_ui(&plugin_id, window, cx);
            }
            AppMenuAction::ExitWorkbench => {
                self.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, window, cx);
            }
            AppMenuAction::Palette => {
                self.open_command_palette(&OpenCommandPalette, window, cx);
            }
            AppMenuAction::PrivacyMode => {
                self.toggle_privacy_mode(&TogglePrivacyMode, window, cx);
            }
            AppMenuAction::Shortcuts => {
                self.open_settings_tab(Some(SettingsTab::Shortcuts), Some(window), cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            AppMenuAction::ResetAppearance => {
                self.reset_appearance(window, cx);
            }
            AppMenuAction::Settings => {
                self.open_settings(&OpenSettings, window, cx);
            }
            AppMenuAction::Quit => {
                cx.quit();
            }
        }
        self.reconcile_input_focus(window, cx);
    }

    pub(in crate::ui) fn handle_app_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.app_menu_visible() {
            return false;
        }
        let layout = app_menu_layout(self);
        let len = layout.len();
        let current_idx = self
            .overlays
            .app_menu
            .as_ref()
            .and_then(|menu| app_menu_selected_index(&layout, menu));
        match key {
            "escape" => {
                self.toggle_app_menu(window, cx);
                true
            }
            "up" | "down" => {
                let delta = if key == "down" { 1 } else { -1 };
                if let Some(idx) = ListCursor::skip_non_selectable(current_idx, delta, len, |i| {
                    layout[i].is_some()
                }) {
                    if let Some(menu) = self.overlays.app_menu.as_mut() {
                        set_app_menu_selection(menu, &layout, idx);
                    }
                    self.overlays.menu_scroll.scroll_to_item(idx);
                    self.notify_ui(cx);
                    return true;
                }
                false
            }
            "home" | "end" => {
                if let Some(idx) =
                    ListCursor::edge_selectable(key == "end", len, |i| layout[i].is_some())
                {
                    if let Some(menu) = self.overlays.app_menu.as_mut() {
                        set_app_menu_selection(menu, &layout, idx);
                    }
                    self.overlays.menu_scroll.scroll_to_item(idx);
                    self.notify_ui(cx);
                    return true;
                }
                false
            }
            "enter" | "space" => {
                let Some(idx) = current_idx else {
                    return key == "space";
                };
                if let Some(Some(action)) = layout.get(idx).cloned() {
                    self.execute_app_menu_action(action, window, cx);
                    return true;
                }
                false
            }
            _ => false,
        }
    }
}

fn app_menu_row_spec(
    action: &AppMenuAction,
    m: &WindowShell,
    active_wb_plugin: Option<&str>,
    loc: UiLocale,
) -> AppMenuRowSpec {
    match action {
        AppMenuAction::NewWindow => AppMenuRowSpec {
            id: "app-menu-new-window".into(),
            glyph: Icon::Plus,
            label: action_title(loc, "new_window").into(),
            shortcut: m.key_hint("new_window"),
            active_accent: false,
        },
        AppMenuAction::OpenFile => AppMenuRowSpec {
            id: "app-menu-open-file".into(),
            glyph: Icon::FolderOpen,
            label: action_title(loc, "open_file").into(),
            shortcut: m.key_hint("open_file"),
            active_accent: false,
        },
        AppMenuAction::OpenFolder => AppMenuRowSpec {
            id: "app-menu-open-folder".into(),
            glyph: Icon::Folder,
            label: action_title(loc, "open_folder").into(),
            shortcut: m.key_hint("open_folder"),
            active_accent: false,
        },
        AppMenuAction::OpenUrl => AppMenuRowSpec {
            id: "app-menu-open-url".into(),
            glyph: Icon::Globe,
            label: chrome::open_stream_label(loc).into(),
            shortcut: m.key_hint("open_url"),
            active_accent: false,
        },
        AppMenuAction::ManagePlugins => AppMenuRowSpec {
            id: "app-menu-manage-plugins".into(),
            glyph: Icon::Puzzle,
            label: s_ws::safe_mode_manage_plugins_btn(loc).into(),
            shortcut: None,
            active_accent: false,
        },
        AppMenuAction::RelaunchNormal => AppMenuRowSpec {
            id: "app-menu-relaunch-normal".into(),
            glyph: Icon::Refresh,
            label: s_ws::safe_mode_relaunch_normal_btn(loc).into(),
            shortcut: None,
            active_accent: true,
        },
        AppMenuAction::SelectWorkbench { plugin_id, name } => {
            let is_active = active_wb_plugin == Some(plugin_id.as_str());
            let label = match loc {
                UiLocale::ZhHans => format!("工作台：{name}"),
                UiLocale::En => format!("Workbench: {name}"),
            };
            AppMenuRowSpec {
                id: app_menu_workbench_element_id(plugin_id),
                glyph: if is_active { Icon::Check } else { Icon::Puzzle },
                label: label.into(),
                shortcut: None,
                active_accent: is_active,
            }
        }
        AppMenuAction::ExitWorkbench => AppMenuRowSpec {
            id: "app-menu-exit-workbench".into(),
            glyph: Icon::Close,
            label: loc.pick("退出工作台", "Exit Workbench").into(),
            shortcut: None,
            active_accent: true,
        },
        AppMenuAction::Palette => AppMenuRowSpec {
            id: "app-menu-palette".into(),
            glyph: Icon::Command,
            label: action_title(loc, "open_palette").into(),
            shortcut: m.key_hint("open_palette"),
            active_accent: false,
        },
        AppMenuAction::PrivacyMode => {
            let on = m.settings().privacy_mode;
            AppMenuRowSpec {
                id: "app-menu-privacy-mode".into(),
                glyph: if on { Icon::Check } else { Icon::Info },
                label: if on {
                    loc.pick("隐私模式（已开启）", "Privacy Mode (On)")
                } else {
                    loc.pick("隐私模式", "Privacy Mode")
                }
                .into(),
                shortcut: m.key_hint("toggle_privacy_mode"),
                active_accent: on,
            }
        }
        AppMenuAction::Shortcuts => AppMenuRowSpec {
            id: "app-menu-shortcuts".into(),
            glyph: Icon::Sliders,
            label: loc.pick("快捷键设置…", "Keyboard Shortcuts…").into(),
            shortcut: None,
            active_accent: false,
        },
        AppMenuAction::ResetAppearance => AppMenuRowSpec {
            id: "app-menu-reset-appearance".into(),
            glyph: Icon::Refresh,
            label: chrome::reset_appearance_label(loc).into(),
            shortcut: m.key_hint("reset_appearance"),
            active_accent: false,
        },
        AppMenuAction::Settings => AppMenuRowSpec {
            id: "app-menu-settings".into(),
            glyph: Icon::Settings,
            label: action_title(loc, "open_settings").into(),
            shortcut: m.key_hint("open_settings"),
            active_accent: false,
        },
        AppMenuAction::Quit => AppMenuRowSpec {
            id: "app-menu-quit".into(),
            glyph: Icon::Close,
            label: action_title(loc, "quit").into(),
            shortcut: m.key_hint("quit"),
            active_accent: false,
        },
    }
}

pub(in crate::ui) fn render_app_menu(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let vw = f32::from(vp.width);
    let menu_w = (264. * t.ui_scale).min((vw - 12.).max(180.));
    let top = f32::from(t.titlebar_h) + 2.;
    let max_h = (f32::from(vp.height) - top - 8.).clamp(96., 420.);
    let layout = app_menu_layout(m);
    let focused_idx = m
        .overlays
        .app_menu
        .as_ref()
        .and_then(|menu| app_menu_selected_index(&layout, menu));
    let active_wb_plugin = m
        .app
        .active_custom_workbench()
        .map(|wb| wb.plugin_id.as_str());

    let rows: Vec<AnyElement> = layout
        .into_iter()
        .enumerate()
        .map(|(idx, entry)| {
            let Some(action) = entry else {
                return menu_divider(t).into_any_element();
            };
            let spec = app_menu_row_spec(&action, m, active_wb_plugin, loc);
            with_kb_focus_ring(
                menu_row(
                    spec.id,
                    Some(spec.glyph),
                    spec.label,
                    spec.shortcut,
                    spec.active_accent,
                    t,
                    cx,
                ),
                focused_idx == Some(idx),
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_app_menu_action(action.clone(), w, cx);
            }))
            .into_any_element()
        })
        .collect();

    let close_menu = || {
        model_listener(model, |this, _, window, cx| {
            if this.app_menu_visible() {
                this.toggle_app_menu(window, cx);
            }
            cx.stop_propagation();
        })
    };

    div()
        .id("app-menu-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(MouseButton::Left, close_menu())
        .on_mouse_down(MouseButton::Right, close_menu())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(
            menu_panel("app-menu", menu_w, max_h, &m.overlays.menu_scroll, t)
                .left(px(COMPACT_GAP))
                .top(px(top))
                .children(rows),
        )
}

#[cfg(test)]
mod tests {
    use super::{AppMenuAction, AppMenuState, app_menu_action_id, app_menu_selected_index};

    #[test]
    fn app_menu_selection_tracks_action_when_workbench_rows_shift() {
        let selected = AppMenuAction::SelectWorkbench {
            plugin_id: "demo.workbench".into(),
            name: "Demo".into(),
        };
        let menu = AppMenuState {
            index: Some(2),
            action_id: Some(app_menu_action_id(&selected)),
        };
        let before = vec![Some(AppMenuAction::NewWindow), None, Some(selected.clone())];
        assert_eq!(app_menu_selected_index(&before, &menu), Some(2));

        let after_insert = vec![
            Some(AppMenuAction::NewWindow),
            Some(AppMenuAction::OpenFile),
            None,
            Some(selected.clone()),
        ];
        assert_eq!(app_menu_selected_index(&after_insert, &menu), Some(3));

        let after_remove = vec![Some(AppMenuAction::NewWindow), None];
        assert_eq!(app_menu_selected_index(&after_remove, &menu), None);
    }
}
