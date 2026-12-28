//! Native panel contents. The shared panel deck owns placement, tabs and resize.
mod catalog_sync;
mod files;
pub(in crate::ui) mod menu;
mod options;
use menu::undo_bar;
pub(in crate::ui) use options::confirm as confirm_files_action;
pub(in crate::ui) use options::{
    FileConfirmation, files_confirmation, files_controls, files_options,
};
pub(in crate::ui) mod playlist;
mod queue;
pub(in crate::ui) use queue::drop_zone as queue_drop_zone;
mod sources;
pub(in crate::ui) use sources::format_add_provider_label;

pub(in crate::ui) use playlist::{PlaylistNavKey, initial_playlist_focus};

use gpui::{
    App, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::ActiveSource;
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;

use super::WindowShell;
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{Button, hstack, tip};
use super::state::BrowsePage;
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{SPACE_XS, ThemeTokens};

const FILES_BAR_PAD_X: f32 = 6.;
fn playback_ratio(m: &WindowShell) -> Option<f32> {
    let view = m.playback_view();
    let state = view.state();
    (state.duration.is_finite() && state.duration > 0. && state.time_pos.is_finite())
        .then(|| (state.time_pos / state.duration).clamp(0., 1.) as f32)
}

fn search_row(
    model: &Entity<WindowShell>,
    window: &Window,
    placeholder: &'static str,
    close_label: &'static str,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    hstack(SPACE_XS)
        .w_full()
        .child(div().flex_1().min_w_0().child(render_text_field(
            model,
            TextFieldSpec {
                id: "sidebar-search-input".into(),
                kind: TextFieldKind::Search,
                placeholder: placeholder.into(),
                height: t.control_h_sm,
                leading_icon: Some(Icon::Search),
                borderless: false,
            },
            Some(window),
            cx,
        )))
        .child(
            Button::compact_icon("sb-search-close", Icon::Close, t)
                .tooltip(tip(close_label, Some("Esc".into())))
                .stop_mouse_down(MouseButton::Left)
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.toggle_search(w, cx)
                })),
        )
}

fn files_action_bar(
    model: &Entity<WindowShell>,
    window: &Window,
    hide_dividers: bool,
    compact_header: bool,
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let metrics = sidebar_chrome_metrics(compact_header);

    let bar_h = f32::from(t.control_h_sm) + metrics.files_bar_extra_h;
    if m.text_inputs.search_open {
        let placeholder = if m.catalog().supports_remote_search() {
            loc.pick("筛选（Enter 远程搜索）…", "Filter (Enter remote)…")
        } else {
            loc.pick("筛选当前列表…", "Filter list…")
        };
        return Some(
            search_row(
                model,
                window,
                placeholder,
                loc.pick("退出筛选", "Close Filter"),
                t,
                cx,
            )
            .min_h(px(bar_h))
            .flex_none()
            .px(px(FILES_BAR_PAD_X))
            .py(px(metrics.files_bar_pad_y))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line)),
        );
    }

    Some(
        options::location_bar(model, t, cx)
            .min_h(px(bar_h))
            .w_full()
            .flex_none()
            .px(px(FILES_BAR_PAD_X))
            .py(px(metrics.files_bar_pad_y))
            .when(!hide_dividers, |d| d.border_b_1().border_color(t.line)),
    )
}

pub(in crate::ui) fn home_crumb(model: &Entity<WindowShell>, loc: UiLocale, t: ThemeTokens) -> Div {
    hstack(0.).flex_none().child(
        Button::compact_icon("sb-crumb-home", Icon::ArrowUp, t)
            .tooltip(tip(loc.pick("返回首页", "Back to Home"), None))
            .on_click(model_listener(model, |s, _, w, cx| {
                s.cancel_inline_plugin_form(Some(w), cx);
                s.show_browse_page(BrowsePage::Home, cx);
            })),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct SidebarChromeMetrics {
    pub(in crate::ui) files_bar_pad_y: f32,
    pub(in crate::ui) files_bar_extra_h: f32,
    pub(in crate::ui) home_row_h: f32,
}

/// Computes responsive sidebar chrome heights/margins for normal vs compact (`vp_h < 480`) windows.
pub(in crate::ui) fn sidebar_chrome_metrics(compact_header: bool) -> SidebarChromeMetrics {
    if compact_header {
        SidebarChromeMetrics {
            files_bar_pad_y: 1.,
            files_bar_extra_h: 2.,
            home_row_h: 28.,
        }
    } else {
        SidebarChromeMetrics {
            files_bar_pad_y: 3.,
            files_bar_extra_h: 8.,
            home_row_h: 32.,
        }
    }
}

impl WindowShell {
    pub(in crate::ui) fn dismiss_sidebar_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .panels
            .files_confirm
            .as_ref()
            .is_some_and(|r| r.owner == window.window_handle().window_id())
        {
            if key == "escape" {
                self.panels.files_confirm = None;
                self.notify_ui(cx);
            }
            return true;
        }
        if key != "escape" {
            return false;
        }
        let open = self.panels.menu.take().is_some();
        let segment = self.catalog_ui.playlist_segment_menu.take().is_some();
        if segment && self.text_inputs.active_form_key() == Some(super::state::PLAYLIST_EPISODE) {
            self.clear_form_key_here(window, cx);
            self.focus.focus(window, cx);
        }
        if open || segment {
            self.notify_ui(cx);
        }
        open || segment
    }

    /// The 浏览 page's view after the exclusive-preset (刷剧模式) lock: the owning
    /// plugin's location, or its panel when it has no sources. No 首页 there.
    pub(in crate::ui) fn effective_browse_page(&self) -> BrowsePage {
        let Some(pid) = self.app.exclusive_sidebar_plugin() else {
            if self.catalog_ui.browse_page_gen != self.catalog().dir_generation() {
                return BrowsePage::Location;
            }
            if self.catalog_ui.browse_page == BrowsePage::InlineForm
                && self.catalog_ui.inline_form.is_none()
            {
                return BrowsePage::Home;
            }
            return self.catalog_ui.browse_page.clone();
        };
        let on_own_location = matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.plugin_id == pid
        );
        match &self.catalog_ui.browse_page {
            BrowsePage::PluginPanel(p) if p == pid => BrowsePage::PluginPanel(p.clone()),
            _ if on_own_location => BrowsePage::Location,
            _ if self.plugin_has_sources(pid) => BrowsePage::Location,
            _ => BrowsePage::PluginPanel(pid.to_owned()),
        }
    }

    pub(in crate::ui) fn plugin_has_sources(&self, plugin_id: &str) -> bool {
        self.plugins()
            .browsable_media_sources()
            .iter()
            .any(|s| s.plugin_id == plugin_id)
    }

    /// Plugin whose sidebar panel is on screen, if any.
    pub(in crate::ui) fn visible_plugin_panel(&self) -> Option<String> {
        if !self.native_panel_visible(SidebarMode::Browse) {
            return None;
        }
        match self.effective_browse_page() {
            BrowsePage::PluginPanel(pid) => Some(pid),
            _ => None,
        }
    }

    /// Opens a 浏览 view (and the sidebar page that holds it).
    pub(in crate::ui) fn show_browse_page(&mut self, page: BrowsePage, cx: &mut Context<Self>) {
        self.catalog_ui.browse_page = page;
        self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        self.catalog_ui.source_tab_dropdown_open = false;
        self.plugin_ui.active_slider_drag = None;
        self.app.catalog_mut().set_sidebar_mode(SidebarMode::Browse);
        self.focus_native_panel(SidebarMode::Browse, cx);
        self.sync_exclusive_sidebar_location(cx);
        self.sync_view_timer(cx);
        self.notify_ui(cx);
    }
}

pub(in crate::ui) fn render_panel(
    model: &Entity<WindowShell>,
    mode: SidebarMode,
    width: f32,
    height: f32,
    window: &Window,
    cx: &App,
) -> gpui::AnyElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let hide_dividers = m.hide_shell_dividers();
    let compact_header = iris_app::sidebar_compact_height_at(height);
    let scrollbar_right_inset = 5.;
    let browse_page = m.effective_browse_page();
    let mode_actions = match (mode, &browse_page) {
        (SidebarMode::Browse, BrowsePage::Location) => {
            files_action_bar(model, window, hide_dividers, compact_header, t, cx)
        }
        _ => None,
    };

    let body = match (mode, browse_page) {
        (SidebarMode::Playlist, _) => {
            playlist::render_playlist_page(model, scrollbar_right_inset, compact_header, cx)
                .into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::Home) => {
            sources::render_browse_home(model, compact_header, cx).into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::Location) => {
            files::render_sidebar_files(model, scrollbar_right_inset, width, cx).into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::PluginPanel(pid)) => {
            sources::render_plugin_panel_page(model, &pid, compact_header, window, cx)
                .into_any_element()
        }
        (SidebarMode::Browse, BrowsePage::InlineForm) => {
            super::plugin_ui::render_inline_plugin_form(model, window, cx).into_any_element()
        }
    };

    div()
        .id(match mode {
            SidebarMode::Browse => "files-panel",
            SidebarMode::Playlist => "playlist-panel",
        })
        .relative()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(t.sidebar_bg)
        .capture_any_mouse_down(model_listener(
            model,
            move |this, ev: &MouseDownEvent, w, cx| {
                if ev.button == MouseButton::Left && !this.has_blocking_overlay() {
                    this.app.catalog_mut().set_sidebar_mode(mode);
                    if mode == SidebarMode::Browse && this.catalog_ui.sidebar_kb_active {
                        this.catalog_ui.sidebar_kb_active = false;
                        this.notify_ui(cx);
                    }
                    if !this.text_inputs.is_any_focused(w) {
                        this.focus.focus(w, cx);
                    }
                }
            },
        ))
        // The field consumes its own presses. Other sidebar clicks never reach
        // the window's focus handler, so release text entry here.
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, window, cx| {
                this.leave_directory_search(window, cx);
                cx.stop_propagation();
            }),
        )
        .children(mode_actions)
        .child(body)
        .when(mode == SidebarMode::Browse, |d| {
            d.when_some(
                m.panels
                    .removed_bookmark
                    .as_ref()
                    .filter(|(epoch, _)| *epoch == m.app.privacy_epoch()),
                |d, (_, bookmark)| {
                    let bookmark = bookmark.clone();
                    d.child(undo_bar(
                        model,
                        "bookmark-undo",
                        m.ui_locale().pick("已移除书签", "Bookmark removed"),
                        t,
                        cx,
                        move |s, _, cx| s.undo_removed_bookmark(&bookmark, cx),
                    ))
                },
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[test]
    fn compact_sidebar_chrome_metrics_tighten_header_for_short_windows() {
        let normal = super::sidebar_chrome_metrics(false);
        let compact = super::sidebar_chrome_metrics(true);
        assert_eq!(normal.home_row_h, 32.);
        assert_eq!(compact.home_row_h, 28.);
        assert!(compact.files_bar_extra_h < normal.files_bar_extra_h);
    }
}
