//! In-window App Menu (`☰`) layout, keyboard navigation, and rendering for Windows.

use gpui::{
    AnyElement, App, Context, ElementId, Entity, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, px,
};
use iris_core::locale::UiLocale;

use super::super::WindowShell;
use super::super::kit::list_row::with_kb_focus_ring;
use super::super::kit::modal::{menu_backdrop, menu_divider, menu_panel, menu_row};
use super::super::kit::{IconSize, icon, stable_element_id};
use super::super::nav::MenuKey;
use super::super::state::{AppMenuState, SettingsTab};
use super::super::strings::{actions::action_title, chrome, settings::workspace as s_ws};
use super::super::views::model_listener;
use super::COMPACT_GAP;
use crate::assets::Icon;
use crate::theme::ThemeTokens;
use gpui::prelude::FluentBuilder;

#[derive(Clone, Debug, PartialEq, Eq)]
enum AppMenuAction {
    Dispatch(&'static str),
    ManagePlugins,
    SelectWorkbench {
        plugin_id: String,
        name: String,
        installation: String,
    },
}

struct AppMenuRowSpec {
    id: ElementId,
    glyph: Icon,
    label: SharedString,
    shortcut: Option<SharedString>,
    checked: bool,
}

const LEADING_MENU_ITEMS: &[Option<AppMenuAction>] = &[
    Some(AppMenuAction::Dispatch("new_window")),
    None,
    Some(AppMenuAction::Dispatch("open_file")),
    Some(AppMenuAction::Dispatch("open_folder")),
    Some(AppMenuAction::Dispatch("open_url")),
];

const TRAILING_MENU_ITEMS: &[Option<AppMenuAction>] = &[
    None,
    Some(AppMenuAction::Dispatch("toggle_always_on_top")),
    Some(AppMenuAction::Dispatch("toggle_window_frame")),
    Some(AppMenuAction::Dispatch("toggle_privacy_mode")),
    None,
    Some(AppMenuAction::Dispatch("open_palette")),
    Some(AppMenuAction::Dispatch("open_settings")),
    Some(AppMenuAction::Dispatch("quit")),
];

fn app_menu_layout(m: &WindowShell) -> Vec<Option<AppMenuAction>> {
    let mut items = LEADING_MENU_ITEMS.to_vec();
    if m.app.is_safe_mode() {
        items.extend([
            None,
            Some(AppMenuAction::ManagePlugins),
            Some(AppMenuAction::Dispatch("relaunch_normal_mode")),
        ]);
    } else {
        let workbenches = m.plugins().window().workbenches();
        let active_workbench = m.app.active_custom_workbench().is_some();
        if !workbenches.is_empty() || active_workbench {
            items.push(None);
            for (plugin_id, name, _) in workbenches {
                let Some(installation) = m.live_plugin_installation(plugin_id) else {
                    continue;
                };
                items.push(Some(AppMenuAction::SelectWorkbench {
                    installation: installation.to_owned(),
                    plugin_id: plugin_id.to_owned(),
                    name: name.to_owned(),
                }));
            }
            if active_workbench {
                items.push(Some(AppMenuAction::Dispatch("exit_custom_workbench")));
            }
        }
    }
    items.extend_from_slice(TRAILING_MENU_ITEMS);
    items
}

/// Stable identity for a menu action across dynamic layout rebuilds.
fn app_menu_action_id(action: &AppMenuAction) -> String {
    match action {
        AppMenuAction::Dispatch(id) => (*id).to_owned(),
        AppMenuAction::ManagePlugins => "manage-plugins".into(),
        AppMenuAction::SelectWorkbench {
            plugin_id,
            installation,
            ..
        } => format!("workbench:{plugin_id}:{installation}"),
    }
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
            if !self.can_open_host_modal() {
                return;
            }
            self.overlays
                .open_app_menu_with_inputs(&mut self.text_inputs);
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
        if !self.app_menu_visible()
            || !app_menu_layout(self)
                .iter()
                .flatten()
                .any(|live| live == &action)
        {
            return;
        }
        self.overlays.close_app_menu();
        self.reconcile_dock_hover(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
        match action {
            AppMenuAction::Dispatch(id) => {
                self.dispatch_action_id(id, window, cx);
            }
            AppMenuAction::ManagePlugins => {
                self.open_settings_tab(Some(SettingsTab::Plugins), Some(window), cx);
                self.notify_ui(cx);
            }
            AppMenuAction::SelectWorkbench { plugin_id, .. } => {
                self.open_custom_workbench_from_ui(&plugin_id, window, cx);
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
        if key == "escape" {
            self.toggle_app_menu(window, cx);
            return true;
        }
        let Some(command) = MenuKey::parse(key, true) else {
            return false;
        };
        let layout = app_menu_layout(self);
        let current_idx = self
            .overlays
            .app_menu
            .as_ref()
            .and_then(|menu| app_menu_selected_index(&layout, menu));
        let Some(idx) = command.target(current_idx, layout.len(), |i| layout[i].is_some()) else {
            return key == "space";
        };
        if command == MenuKey::Activate {
            let Some(action) = layout.into_iter().nth(idx).flatten() else {
                return false;
            };
            self.execute_app_menu_action(action, window, cx);
        } else {
            if let Some(menu) = self.overlays.app_menu.as_mut() {
                set_app_menu_selection(menu, &layout, idx);
            }
            self.overlays.menu_scroll.scroll_to_item(idx);
            self.notify_ui(cx);
        }
        true
    }
}

fn app_menu_row_spec(
    action: &AppMenuAction,
    m: &WindowShell,
    active_wb_plugin: Option<&str>,
    loc: UiLocale,
) -> AppMenuRowSpec {
    let row = |id: &'static str, glyph, label: &'static str, hint: Option<&str>, checked| {
        AppMenuRowSpec {
            id: id.into(),
            glyph,
            label: label.into(),
            shortcut: hint.and_then(|h| m.key_hint(h)),
            checked,
        }
    };
    match action {
        AppMenuAction::Dispatch("toggle_privacy_mode") => {
            let on = m.settings().privacy_mode;
            row(
                "app-menu-privacy-mode",
                Icon::Info,
                loc.pick("隐私模式", "Privacy Mode"),
                Some("toggle_privacy_mode"),
                on,
            )
        }
        AppMenuAction::Dispatch(id) => {
            let (elem_id, glyph, label, show_hint, accent) = match *id {
                "new_window" => (
                    "app-menu-new-window",
                    Icon::Plus,
                    action_title(loc, id),
                    true,
                    false,
                ),
                "open_file" => (
                    "app-menu-open-file",
                    Icon::FolderOpen,
                    action_title(loc, id),
                    true,
                    false,
                ),
                "open_folder" => (
                    "app-menu-open-folder",
                    Icon::Folder,
                    action_title(loc, id),
                    true,
                    false,
                ),
                "open_url" => (
                    "app-menu-open-url",
                    Icon::Globe,
                    chrome::open_stream_label(loc),
                    true,
                    false,
                ),
                "relaunch_normal_mode" => (
                    "app-menu-relaunch-normal",
                    Icon::Refresh,
                    s_ws::safe_mode_relaunch_normal_btn(loc),
                    false,
                    false,
                ),
                "exit_custom_workbench" => (
                    "app-menu-exit-workbench",
                    Icon::Close,
                    loc.pick("换回 Iris 界面", "Return to Iris"),
                    false,
                    false,
                ),
                "open_palette" => (
                    "app-menu-palette",
                    Icon::Command,
                    action_title(loc, id),
                    true,
                    false,
                ),
                "toggle_always_on_top" => (
                    "app-menu-pin",
                    Icon::Pin,
                    action_title(loc, id),
                    true,
                    m.settings().always_on_top_mode == iris_core::settings::AlwaysOnTopMode::Always,
                ),
                "toggle_window_frame" => (
                    "app-menu-frame",
                    Icon::Frameless,
                    action_title(loc, id),
                    true,
                    m.settings().window_frame == iris_core::settings::WindowFrame::Frameless,
                ),
                "open_settings" => (
                    "app-menu-settings",
                    Icon::Settings,
                    action_title(loc, id),
                    true,
                    false,
                ),
                "quit" => (
                    "app-menu-quit",
                    Icon::Close,
                    action_title(loc, "quit"),
                    true,
                    false,
                ),
                _ => unreachable!("unregistered application menu item"),
            };
            row(elem_id, glyph, label, show_hint.then_some(*id), accent)
        }
        AppMenuAction::ManagePlugins => row(
            "app-menu-manage-plugins",
            Icon::Puzzle,
            s_ws::safe_mode_manage_plugins_btn(loc),
            None,
            false,
        ),
        AppMenuAction::SelectWorkbench {
            plugin_id,
            name,
            installation,
        } => {
            let is_active = active_wb_plugin == Some(plugin_id.as_str());
            AppMenuRowSpec {
                id: stable_element_id("app-menu-workbench", (plugin_id, installation)),
                glyph: Icon::Puzzle,
                label: name.clone().into(),
                shortcut: None,
                checked: is_active,
            }
        }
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
                    false,
                    t,
                    cx,
                )
                .when(spec.checked, |row| {
                    row.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                }),
                focused_idx == Some(idx),
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_app_menu_action(action.clone(), w, cx);
            }))
            .into_any_element()
        })
        .collect();

    menu_backdrop("app-menu-backdrop", model, |this, window, cx| {
        if this.app_menu_visible() {
            this.toggle_app_menu(window, cx);
        }
    })
    .child(
        menu_panel("app-menu", menu_w, max_h, &m.overlays.menu_scroll, t)
            .left(px(COMPACT_GAP))
            .top(px(top))
            .children(rows),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{
        AppMenuAction, AppMenuState, LEADING_MENU_ITEMS, TRAILING_MENU_ITEMS, app_menu_action_id,
        app_menu_selected_index,
    };

    #[test]
    fn app_menu_static_slices_carry_distinct_non_empty_action_ids() {
        let mut seen = BTreeSet::new();
        for action in LEADING_MENU_ITEMS
            .iter()
            .chain(TRAILING_MENU_ITEMS)
            .flatten()
        {
            let id = app_menu_action_id(action);
            assert!(!id.is_empty());
            assert!(
                seen.insert(id.clone()),
                "duplicate app menu action id: {id}"
            );
        }
        for id in [
            "toggle_always_on_top",
            "toggle_window_frame",
            "toggle_privacy_mode",
            "open_palette",
        ] {
            assert!(seen.contains(id));
        }
        assert!(!seen.contains("reset_appearance"));
    }

    #[test]
    fn app_menu_selection_tracks_action_when_workbench_rows_shift() {
        let selected = AppMenuAction::SelectWorkbench {
            plugin_id: "demo.workbench".into(),
            name: "Demo".into(),
            installation: "original".into(),
        };
        let menu = AppMenuState {
            index: Some(2),
            action_id: Some(app_menu_action_id(&selected)),
        };
        let before = vec![
            Some(AppMenuAction::Dispatch("new_window")),
            None,
            Some(selected.clone()),
        ];
        assert_eq!(app_menu_selected_index(&before, &menu), Some(2));

        let after_insert = vec![
            Some(AppMenuAction::Dispatch("new_window")),
            Some(AppMenuAction::Dispatch("open_file")),
            None,
            Some(selected.clone()),
        ];
        assert_eq!(app_menu_selected_index(&after_insert, &menu), Some(3));

        let replaced = vec![Some(AppMenuAction::SelectWorkbench {
            plugin_id: "demo.workbench".into(),
            name: "Demo".into(),
            installation: "replacement".into(),
        })];
        assert_eq!(app_menu_selected_index(&replaced, &menu), None);

        let after_remove = vec![Some(AppMenuAction::Dispatch("new_window")), None];
        assert_eq!(app_menu_selected_index(&after_remove, &menu), None);
    }
}
