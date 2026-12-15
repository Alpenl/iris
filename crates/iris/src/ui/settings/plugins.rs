//! Settings -> Plugins: an `Installed` list whose rows open a per-plugin detail page
//! (status, contributions, updates, permissions, diagnostics, removal), `Discover`
//! (manual install + community directory) and `Permissions` (capability audit).

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathPromptOptions, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::{Capability, Manifest};
use iris_app::{PluginThemeStatus, RegistryKind, WorkbenchExitReason};
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;
use iris_plugin_host::{
    GithubSourceRecord, Installed, PluginInfo, PluginStatus, RuntimeState, SafeModePluginRecord,
    UpdateCommitState, plugins_dir,
};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, setting_row, toggle};
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, ellipsis_text, hbetween, hstack, icon,
    section_label, surface_card, tab_strip_item, vstack,
};
use super::super::state::{
    AppearanceView, BrowsePage, BuiltinDialog, PluginsView, SettingsTab, settings_keys,
};
use super::super::strings::chrome::capability_label;
use super::super::strings::presets as p_str;
use super::super::strings::settings::workspace as s_ws;
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::platform::reveal_in_file_manager_label;
use crate::theme::{SPACE_SM, ThemeFonts, ThemeTokens};

const VIEWS: [PluginsView; 3] = [
    PluginsView::Installed,
    PluginsView::Discover,
    PluginsView::Permissions,
];

impl WindowShell {
    pub(in crate::ui) fn open_recent_plugin_settings(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_tab(Some(SettingsTab::Plugins), Some(window), cx);
        if self.app.is_safe_mode() {
            return;
        }
        if self
            .plugins()
            .list()
            .iter()
            .any(|info| info.id == plugin_id)
        {
            self.open_plugin_detail(plugin_id, window, cx);
        } else {
            self.show_plugins_view(PluginsView::Discover, window, cx);
        }
    }

    /// Switches the Plugins sub-page and leaves any open detail page. The first visit to
    /// `Discover` fetches the community directory, as the old "Browse" button did.
    pub(super) fn show_plugins_view(
        &mut self,
        view: PluginsView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.app.is_safe_mode() {
            self.overlays.plugins_view = PluginsView::Installed;
            self.overlays.plugin_detail = None;
            self.blur_modal_form_focus(window, cx);
            self.overlays.reset_settings_scroll();
            self.notify_ui(cx);
            return;
        }
        self.overlays.plugins_view = view;
        self.overlays.plugin_detail = None;
        self.blur_modal_form_focus(window, cx);
        self.overlays.reset_settings_scroll();
        let dir = self.plugins().plugin_directory();
        if view == PluginsView::Discover && dir.registry.is_none() && !dir.loading {
            let wid = self.window_id;
            super::super::window_manager::WindowManager::set_plugin_updater_target(wid, cx);
            let _ = self.app.refresh_plugin_directory();
            cx.defer(move |cx| {
                super::super::window_manager::WindowManager::broadcast_github_mirror(wid, cx);
            });
        }
        self.notify_ui(cx);
    }

    /// Opens the detail page of an installed plugin from any Plugins sub-page.
    pub(super) fn open_plugin_detail(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.plugins_view = PluginsView::Installed;
        self.overlays.plugin_detail = Some(plugin_id.to_owned());
        self.blur_modal_form_focus(window, cx);
        self.overlays.reset_settings_scroll();
        self.notify_ui(cx);
    }
}

pub(super) fn settings_plugins(
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    if m.app.is_safe_mode() {
        return render_safe_mode_plugins(model, m, loc, t, cx);
    }

    let view = m.overlays.plugins_view;
    let list = m.plugins().list();
    let detail = m
        .overlays
        .plugin_detail
        .as_deref()
        .and_then(|id| list.iter().find(|info| info.id == id));

    let page = match (view, detail) {
        (PluginsView::Installed, Some(info)) => render_plugin_detail(model, m, info, t, cx),
        (PluginsView::Installed, None) => render_installed(model, m, t, cx),
        (PluginsView::Discover, _) => render_discover(model, m, window, t, cx),
        (PluginsView::Permissions, _) => render_permissions_audit(model, m, loc, t, cx),
    };

    vstack(14.)
        .w_full()
        .child(render_view_tabs(model, view, list.len(), loc, t, cx))
        .child(page)
        .into_any_element()
}

fn render_view_tabs(
    model: &Entity<WindowShell>,
    current: PluginsView,
    installed: usize,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Div {
    super::sub_view_strip_container(t).children(VIEWS.into_iter().map(|view| {
        let label = s_ws::plugins_view_label(loc, view);
        let badge =
            (view == PluginsView::Installed).then(|| SharedString::from(installed.to_string()));
        tab_strip_item(
            ("plugins-view", view as usize),
            label,
            badge,
            view == current,
            t,
            cx,
        )
        .role(Role::Tab)
        .aria_label(label)
        .aria_selected(view == current)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.show_plugins_view(view, w, cx);
        }))
    }))
}

// ── Safe Mode Plugin Management ───────────────────────────────────────────────

fn render_safe_mode_plugins(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let reason_badge = m
        .app
        .launch_mode()
        .safe_mode_reason()
        .map(|reason| s_ws::safe_mode_reason_badge(loc, reason));
    let relaunch_label = s_ws::safe_mode_relaunch_normal_btn(loc);
    let banner = surface_card(10., t)
        .p(px(12.))
        .border_color(t.accent)
        .child(
            hbetween(10.)
                .w_full()
                .flex_wrap()
                .gap_y(px(8.))
                .child(
                    vstack(4.)
                        .flex_1()
                        .min_w(px(200.))
                        .child(
                            hstack(6.)
                                .flex_wrap()
                                .child(div().size(px(6.)).flex_none().bg(t.accent))
                                .child(
                                    div()
                                        .text_size(t.text_md)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child(s_ws::safe_mode_banner_title(loc)),
                                )
                                .when_some(reason_badge, |d, badge| {
                                    d.child(badge_pill(badge, true, t, cx))
                                }),
                        )
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(s_ws::safe_mode_banner_desc(loc)),
                        ),
                )
                .child(
                    a11y_action_button(
                        "safe-mode-relaunch-normal",
                        relaunch_label,
                        relaunch_label,
                        ButtonVariant::Primary,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.relaunch_normal_action(cx);
                    })),
                ),
        );

    let inv = m.app.safe_mode_inventory();
    let disabled_plugins = &m.settings().disabled_plugins;

    let corrupt_banner = inv.corrupt_error.as_deref().map(|err| {
        let mono_font = ThemeFonts::of(cx).mono;
        surface_card(6., t)
            .p(px(12.))
            .border_color(t.danger)
            .child(
                div()
                    .text_size(t.text_md)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.danger)
                    .child(s_ws::safe_mode_corrupt_title(loc)),
            )
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(s_ws::safe_mode_corrupt_desc(loc)),
            )
            .child(
                div()
                    .w_full()
                    .px(px(8.))
                    .py(px(6.))
                    .rounded(t.radius_sm)
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(t.line)
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.danger)
                    .child(err.to_owned()),
            )
            .into_any_element()
    });

    // Fail-Closed: never show a fake empty list when directory inspection returned an error.
    let inventory_section: Option<AnyElement> = if inv.plugins.is_empty() {
        inv.corrupt_error.is_none().then(|| {
            surface_card(6., t)
                .py(px(16.))
                .items_center()
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .text_center()
                        .child(s_ws::safe_mode_inventory_empty(loc)),
                )
                .into_any_element()
        })
    } else {
        let disabled_next_count = inv
            .plugins
            .iter()
            .filter(|rec| disabled_plugins.iter().any(|id| id == &rec.plugin_id))
            .count();
        Some(
            vstack(8.)
                .w_full()
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .gap_y(px(4.))
                        .child(section_label(s_ws::safe_mode_inventory_heading(loc), t))
                        .child(div().text_size(t.text_xs).text_color(t.text_faint).child(
                            s_ws::safe_mode_inventory_summary(
                                loc,
                                inv.plugins.len(),
                                disabled_next_count,
                            ),
                        )),
                )
                .child(
                    vstack(2.)
                        .w_full()
                        .p(px(3.))
                        .rounded(t.radius_md)
                        .bg(t.card_bg)
                        .border_1()
                        .border_color(t.line)
                        .children(inv.plugins.iter().enumerate().map(|(i, rec)| {
                            let disabled_next =
                                disabled_plugins.iter().any(|id| id == &rec.plugin_id);
                            render_safe_mode_plugin_row(model, m, i, rec, disabled_next, loc, t, cx)
                        })),
                )
                .into_any_element(),
        )
    };

    vstack(12.)
        .w_full()
        .child(banner)
        .when_some(corrupt_banner, |d, el| d.child(el))
        .when_some(inventory_section, |d, el| d.child(el))
        .when_some(render_plugins_dir_row(loc, t, cx), |d, row| d.child(row))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_safe_mode_plugin_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    i: usize,
    rec: &SafeModePluginRecord,
    disabled_next: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let mono_font = ThemeFonts::of(cx).mono;
    let display_name = rec.name.as_deref().unwrap_or(&rec.plugin_id).to_owned();
    let damaged = rec.record_error.is_some();
    let confirming_uninstall =
        !rec.bundled && m.is_confirming_parts(&["safe-uninstall:", &rec.plugin_id]);

    let status_pill = if disabled_next {
        badge_pill(s_ws::safe_mode_disabled_next_badge(loc), true, t, cx)
    } else {
        badge_pill(s_ws::safe_mode_skipped_badge(loc), false, t, cx)
    };

    let disable_el: AnyElement = if disabled_next {
        div()
            .px(px(SPACE_SM))
            .h(t.control_h_sm)
            .flex_none()
            .flex()
            .items_center()
            .rounded(t.radius_sm)
            .border_1()
            .border_color(t.line)
            .bg(t.window_bg)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(s_ws::safe_mode_already_disabled_btn(loc))
            .into_any_element()
    } else {
        let pid_disable = rec.plugin_id.clone();
        let name_disable = display_name.clone();
        let btn_label = s_ws::safe_mode_disable_btn(loc);
        let aria = format!("{btn_label} {display_name}");
        a11y_action_button(
            ("safe-mode-disable", i),
            btn_label,
            aria,
            ButtonVariant::Secondary,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            match this.app.safe_mode_disable_plugin(&pid_disable) {
                Ok(()) => {
                    super::super::window_manager::WindowManager::defer_workbench_sync(this, cx);
                    let cur = this.ui_locale();
                    this.show_toast(s_ws::safe_mode_disabled_toast(cur, &name_disable), cx);
                }
                Err(err) => this.show_error_toast(err, cx),
            }
            this.notify_ui(cx);
        }))
        .into_any_element()
    };

    let uninstall_el: Option<AnyElement> = (!rec.bundled).then(|| {
        let pid_uninstall = rec.plugin_id.clone();
        let name_uninstall = display_name.clone();
        let btn_label = if confirming_uninstall {
            s_ws::safe_mode_uninstall_confirm_btn(loc)
        } else {
            s_ws::safe_mode_uninstall_btn(loc)
        };
        let aria = format!("{btn_label} {display_name}");
        a11y_action_button(
            ("safe-mode-uninstall", i),
            btn_label,
            aria,
            ButtonVariant::Danger,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let key = format!("safe-uninstall:{pid_uninstall}");
            if !this.confirm_destructive(key, cx) {
                return;
            }
            match this.app.safe_mode_uninstall_plugin(&pid_uninstall, false) {
                Ok(()) => {
                    let cur = this.ui_locale();
                    this.show_toast(s_ws::safe_mode_uninstalled_toast(cur, &name_uninstall), cx);
                }
                Err(err) => this.show_error_toast(err, cx),
            }
            this.notify_ui(cx);
        }))
        .into_any_element()
    });

    hbetween(10.)
        .w_full()
        .flex_wrap()
        .gap_y(px(8.))
        .px(px(8.))
        .py(px(8.))
        .when(i > 0, |d| d.border_t_1().border_color(t.line))
        .child(
            vstack(3.)
                .flex_1()
                .min_w(px(180.))
                .child(
                    hstack(6.)
                        .w_full()
                        .child(
                            ellipsis_text(display_name)
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if damaged { t.danger } else { t.text }),
                        )
                        .when_some(rec.version.as_deref(), |d, ver| {
                            d.child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font.clone())
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(format!("v{ver}")),
                            )
                        }),
                )
                .child(
                    ellipsis_text(rec.plugin_id.clone())
                        .w_full()
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint),
                )
                .child(
                    div()
                        .pt(px(2.))
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(5.))
                        .child(status_pill)
                        .when(rec.bundled, |d| {
                            d.child(badge_pill(
                                s_ws::plugin_origin_label(loc, true, false, false),
                                false,
                                t,
                                cx,
                            ))
                        })
                        .when(rec.fault_suspended, |d| {
                            d.child(danger_pill(s_ws::plugin_fault_suspended_badge(loc), t, cx))
                        })
                        .when(
                            rec.commit_state == Some(UpdateCommitState::PendingFirstUse),
                            |d| {
                                d.child(badge_pill(
                                    s_ws::safe_mode_pending_first_use_badge(loc),
                                    false,
                                    t,
                                    cx,
                                ))
                            },
                        )
                        .when_some(rec.record_error, |d, code| {
                            d.child(danger_pill(
                                s_ws::safe_mode_record_corrupt_badge(
                                    loc,
                                    iris_app::error_code_label(loc, code),
                                ),
                                t,
                                cx,
                            ))
                        }),
                )
                .when(rec.bundled, |d| {
                    d.child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_ws::safe_mode_official_readonly_note(loc)),
                    )
                }),
        )
        .child(
            hstack(6.)
                .flex_none()
                .child(disable_el)
                .when_some(uninstall_el, |row, el| row.child(el)),
        )
        .into_any_element()
}

/// Facts about one installed plugin shared by its list row and its detail page.
struct PluginFacts<'a> {
    info: &'a PluginInfo,
    manifest: Option<&'a Manifest>,
    installed: Option<&'a Installed>,
    name: String,
    official: bool,
    dev: bool,
    theme: PluginThemeStatus,
    source_count: usize,
    source_summary_names: Vec<String>,
    has_workbench: bool,
    workbench_aux_count: usize,
    runtime_badge: &'static str,
    runtime_detail: String,
    failed: bool,
    fault_suspended: bool,
    security_blocked: bool,
    fault_init_failures: u32,
    api_compat: iris_api::ApiCompatibility,
}

impl<'a> PluginFacts<'a> {
    fn new(m: &WindowShell, info: &'a PluginInfo) -> Self {
        let loc = m.ui_locale();
        let manifest = info
            .binding
            .as_ref()
            .map(|b| b.manifest.as_ref())
            .or(info.manifest.as_deref());
        let installed = info
            .installed
            .as_ref()
            .or_else(|| info.binding.as_ref().map(|b| &b.installed));
        let fault_suspended = matches!(info.status, PluginStatus::FaultSuspended)
            || matches!(info.runtime_state, RuntimeState::FaultSuspended { .. });
        let security_blocked = matches!(info.runtime_state, RuntimeState::SecurityBlocked { .. });
        let fault_init_failures = match info.runtime_state {
            RuntimeState::FaultSuspended {
                consecutive_init_failures,
                ..
            } => consecutive_init_failures,
            _ => 0,
        };
        let (runtime_detail, failed) = match &info.status {
            PluginStatus::Stopping => (s_ws::plugin_status_stopping(loc).to_owned(), false),
            PluginStatus::FaultSuspended => (
                s_ws::plugin_runtime_state_detail(loc, &info.runtime_state),
                false,
            ),
            PluginStatus::Failed(error) => {
                if security_blocked {
                    (
                        s_ws::plugin_runtime_state_detail(loc, &info.runtime_state),
                        true,
                    )
                } else {
                    (
                        s_ws::plugin_status_failed(loc, iris_app::error_code_label(loc, *error)),
                        true,
                    )
                }
            }
            PluginStatus::Dormant
            | PluginStatus::Loading
            | PluginStatus::Ready
            | PluginStatus::Disabled => (
                s_ws::plugin_runtime_state_detail(loc, &info.runtime_state),
                security_blocked,
            ),
        };
        let runtime_badge = s_ws::plugin_runtime_state_badge(loc, &info.runtime_state);
        let api_compat = manifest.map_or(iris_api::ApiCompatibility::Compatible, |mf| {
            mf.check_api_compatibility(iris_api::PLUGIN_API_VERSION)
        });
        let has_workbench = info
            .workbench
            .as_ref()
            .is_some_and(|bundle| bundle.main_view.is_some())
            && manifest.is_some_and(|mf| mf.workbench.is_some());
        let workbench_aux_count = manifest
            .and_then(|mf| mf.workbench.as_ref())
            .map_or(0, |wb| wb.auxiliary.len());
        let mut source_summary_names = Vec::new();
        for entries in info.source_summaries.values() {
            for entry in entries {
                let trimmed = entry.display_name.trim();
                if !trimmed.is_empty() && !source_summary_names.iter().any(|s| s == trimmed) {
                    source_summary_names.push(trimmed.to_owned());
                }
            }
        }
        Self {
            info,
            manifest,
            installed,
            name: manifest.map_or_else(|| info.id.clone(), |mf| mf.name.clone()),
            official: info.id.to_ascii_lowercase().starts_with("iris."),
            dev: is_dev_plugin(m, &info.id),
            theme: m.app.plugin_theme_status(&info.id),
            source_count: m
                .plugins()
                .media_sources()
                .into_iter()
                .filter(|(pid, _, _)| *pid == info.id)
                .count(),
            source_summary_names,
            has_workbench,
            workbench_aux_count,
            runtime_badge,
            runtime_detail,
            failed,
            fault_suspended,
            security_blocked,
            fault_init_failures,
            api_compat,
        }
    }

    fn needs_attention(&self) -> bool {
        self.failed || self.fault_suspended || self.security_blocked
    }

    fn is_active_workbench(&self, m: &WindowShell) -> bool {
        m.app
            .active_custom_workbench()
            .is_some_and(|wb| wb.plugin_id == self.info.id)
    }

    fn version(&self) -> &str {
        self.manifest.map_or("", |mf| mf.version.as_str())
    }

    fn api_version(&self) -> Option<&str> {
        self.manifest
            .and_then(|mf| mf.api_version.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn has_theme(&self) -> bool {
        self.theme != PluginThemeStatus::None
    }

    fn provides_sources(&self) -> bool {
        self.source_count > 0
            || !self.source_summary_names.is_empty()
            || self.manifest.is_some_and(|mf| mf.source_provider.is_some())
    }

    fn github(&self) -> Option<&'a GithubSourceRecord> {
        self.installed.and_then(|ins| ins.github.as_deref())
    }

    fn removable(&self) -> bool {
        !self.official && !matches!(self.info.status, PluginStatus::Stopping)
    }

    fn kind_icon(&self) -> Icon {
        if self.has_workbench || self.has_theme() {
            Icon::Layers
        } else if self.provides_sources() {
            Icon::Globe
        } else {
            Icon::Puzzle
        }
    }

    fn kind_label(&self, loc: UiLocale) -> String {
        let mut parts: Vec<&'static str> = Vec::new();
        if self.has_workbench {
            parts.push(s_ws::plugin_workbench_kind_label(loc));
        }
        if self.has_theme() {
            parts.push(s_ws::plugin_dir_kind_label(loc, RegistryKind::Theme));
        }
        if self.provides_sources() {
            parts.push(s_ws::plugin_dir_kind_label(loc, RegistryKind::Source));
        }
        if parts.is_empty() {
            s_ws::plugin_dir_kind_label(loc, RegistryKind::Tool).to_owned()
        } else {
            parts.join(" · ")
        }
    }

    fn origin_label(&self, loc: UiLocale) -> &'static str {
        s_ws::plugin_origin_label(loc, self.official, self.dev, self.github().is_some())
    }
}

// ── Installed list ────────────────────────────────────────────────────────────

fn render_installed(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let facts: Vec<PluginFacts<'_>> = m
        .plugins()
        .list()
        .iter()
        .map(|info| PluginFacts::new(m, info))
        .collect();
    let enabled = facts.iter().filter(|f| f.info.enabled).count();
    let failed = facts.iter().filter(|f| f.needs_attention()).count();
    let has_github = facts.iter().any(|f| f.github().is_some());
    let checking = m.plugins().is_checking_github_updates();

    let toolbar = hbetween(8.)
        .w_full()
        .child(
            ellipsis_text(s_ws::plugins_summary(loc, facts.len(), enabled, failed))
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text_dim),
        )
        .child(
            hstack(6.)
                .flex_none()
                .when(has_github, |d| {
                    d.child(
                        chip_button(
                            "plugins-check-updates",
                            s_ws::check_updates_btn(loc, checking),
                            false,
                            t,
                        )
                        .busy_with_tip(checking, s_ws::check_updates_btn(loc, true))
                        .on_click(model_listener(
                            model,
                            |this, _, _, cx| {
                                if !this.plugins().is_checking_github_updates() {
                                    this.trigger_github_plugin_update_check(None, cx);
                                }
                            },
                        )),
                    )
                })
                .child(
                    chip_button("plugins-rescan", s_ws::rescan_plugins_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.reload_plugins(cx)
                        })),
                ),
        );

    let body = if facts.is_empty() {
        render_installed_empty(model, loc, t)
    } else {
        vstack(2.)
            .w_full()
            .p(px(3.))
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(
                facts
                    .iter()
                    .enumerate()
                    .map(|(i, f)| render_plugin_row(model, m, i, f, t, cx)),
            )
            .into_any_element()
    };

    vstack(10.)
        .w_full()
        .child(toolbar)
        .child(body)
        .when_some(render_plugins_dir_row(loc, t, cx), |d, row| d.child(row))
        .into_any_element()
}

fn render_installed_empty(
    model: &Entity<WindowShell>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    surface_card(8., t)
        .items_center()
        .py(px(22.))
        .child(
            div()
                .text_size(t.text_md)
                .text_color(t.text)
                .child(s_ws::plugins_empty_title(loc)),
        )
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .text_center()
                .child(s_ws::plugins_empty_hint(loc)),
        )
        .child(
            Button::text(
                "plugins-empty-browse",
                s_ws::browse_directory_btn(loc),
                ButtonVariant::Primary,
                ButtonSize::Sm,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.show_plugins_view(PluginsView::Discover, w, cx);
            })),
        )
        .into_any_element()
}

fn plugin_enabled_listener(
    model: &Entity<WindowShell>,
    plugin_id: String,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, &next, _, cx| {
        if this
            .plugins()
            .list()
            .iter()
            .any(|info| info.id == plugin_id && info.enabled != next)
        {
            this.toggle_plugin_enabled(&plugin_id, next, cx);
        }
    })
}

fn render_plugin_row(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    i: usize,
    f: &PluginFacts<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let enabled = f.info.enabled;
    let pid_open = f.info.id.clone();
    let has_update = m.plugins().github_card_state(&f.info.id).is_some();
    let is_active_wb = f.is_active_workbench(m);
    let attention = f.needs_attention();
    let row_aria = format!("{} · {}", f.name, f.runtime_detail);

    // One attention badge at most; the detail page carries the full story.
    let badge: Option<AnyElement> = if f.fault_suspended {
        Some(danger_pill(s_ws::plugin_fault_suspended_badge(loc), t, cx).into_any_element())
    } else if f.security_blocked {
        Some(danger_pill(s_ws::plugin_security_blocked_badge(loc), t, cx).into_any_element())
    } else if f.failed {
        Some(danger_pill(s_ws::plugin_failed_badge(loc), t, cx).into_any_element())
    } else if !f.api_compat.is_compatible() {
        Some(danger_pill(s_ws::plugin_api_incompat_badge(loc), t, cx).into_any_element())
    } else if f.info.runtime_auto_paused {
        Some(badge_pill(s_ws::plugin_auto_paused_badge(loc), true, t, cx).into_any_element())
    } else if is_active_wb {
        Some(badge_pill(s_ws::plugin_workbench_active_badge(loc), true, t, cx).into_any_element())
    } else if has_update {
        Some(badge_pill(s_ws::plugin_update_badge(loc), true, t, cx).into_any_element())
    } else if matches!(f.theme, PluginThemeStatus::Granted { active: true, .. }) {
        Some(badge_pill(s_ws::plugin_theme_active_badge(loc), true, t, cx).into_any_element())
    } else {
        None
    };

    let summary_preview = (!f.source_summary_names.is_empty())
        .then(|| render_source_summary_chips(&f.source_summary_names, 3, loc, t, cx));

    div()
        .id(("plugin-row", i))
        .role(Role::Button)
        .aria_label(row_aria)
        .w_full()
        .px(px(8.))
        .py(px(7.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.open_plugin_detail(&pid_open, w, cx);
        }))
        .child(kind_tile(f.kind_icon(), false, enabled, attention, t))
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(0.))
                .child(
                    hstack(6.)
                        .w_full()
                        .child(
                            ellipsis_text(f.name.clone())
                                .text_size(t.text_md)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if enabled { t.text } else { t.text_muted }),
                        )
                        .when(!f.version().is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .font_family(mono_font)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint)
                                    .child(format!("v{}", f.version())),
                            )
                        }),
                )
                .child(
                    hstack(0.)
                        .w_full()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(div().flex_none().child(format!(
                            "{} · {} · ",
                            f.kind_label(loc),
                            f.origin_label(loc)
                        )))
                        .child(
                            ellipsis_text(f.runtime_detail.clone())
                                .flex_1()
                                .when(attention, |d| d.text_color(t.danger)),
                        ),
                )
                .when_some(summary_preview, |d, chips| d.child(chips)),
        )
        .when_some(badge, |d, el| d.child(el))
        .child(toggle(
            ("plugin-row-toggle", i),
            enabled,
            t,
            None,
            plugin_enabled_listener(model, f.info.id.clone()),
        ))
        .child(
            div()
                .flex_none()
                .text_size(t.text_lg)
                .text_color(t.text_faint)
                .child("›"),
        )
        .into_any_element()
}

fn render_plugins_dir_row(loc: UiLocale, t: ThemeTokens, cx: &App) -> Option<AnyElement> {
    let dir = plugins_dir()?;
    let shown = dir.display().to_string();
    Some(
        hstack(6.)
            .w_full()
            .px(px(2.))
            .child(
                div()
                    .flex_none()
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(s_ws::plugins_dir_label(loc)),
            )
            .child(
                ellipsis_text(shown)
                    .flex_1()
                    .font_family(ThemeFonts::of(cx).mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint),
            )
            .child(
                chip_button(
                    "plugins-reveal-dir",
                    reveal_in_file_manager_label(loc),
                    false,
                    t,
                )
                .flex_none()
                .on_click(move |_, _, cx| {
                    let _ = std::fs::create_dir_all(&dir);
                    cx.reveal_path(&dir);
                }),
            )
            .into_any_element(),
    )
}

// ── Plugin detail ─────────────────────────────────────────────────────────────

fn render_plugin_detail(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    info: &PluginInfo,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let f = PluginFacts::new(m, info);
    let pid = info.id.as_str();
    let diag_open = m.is_plugin_diagnostics_open(pid);

    let back_label = s_ws::plugin_back_btn(loc);
    let back = div()
        .id("plugin-detail-back")
        .role(Role::Button)
        .aria_label(back_label)
        .flex_none()
        .h(t.control_h_sm)
        .px(px(6.))
        .ml(px(-6.))
        .flex()
        .items_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .hover(|s| s.bg(t.hover).text_color(t.text))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, |this, _, w, cx| {
            this.show_plugins_view(PluginsView::Installed, w, cx);
        }))
        .child(back_label);

    let updates = f.github().map(|gh| {
        detail_section(
            s_ws::plugin_updates_title(loc),
            super::plugin_github::render_plugin_github_row(
                model,
                pid,
                gh,
                m.plugins().github_card_state(pid),
                m.plugins().is_checking_github_updates(),
                loc,
                t,
                cx,
            ),
            t,
        )
    });

    let api_incompat_msg = iris_plugin_host::format_api_incompatibility(&f.api_compat, loc);

    vstack(14.)
        .w_full()
        .child(div().flex().child(back))
        .child(render_detail_header(model, m, &f, t, cx))
        .when(f.fault_suspended, |d| {
            d.child(render_fault_suspended_banner(model, &f, diag_open, loc, t))
        })
        .when(
            !f.fault_suspended && (f.failed || f.security_blocked),
            |d| d.child(render_failure_banner(model, &f, diag_open, loc, t)),
        )
        .when(f.info.runtime_auto_paused && !f.fault_suspended, |d| {
            d.child(render_auto_paused_banner(loc, t))
        })
        .when_some(api_incompat_msg, |d, msg| {
            d.child(render_api_incompat_banner(&msg, t))
        })
        .when_some(render_contributions(model, m, &f, loc, t, cx), |d, el| {
            d.child(el)
        })
        .when_some(updates, |d, el| d.child(el))
        .child(render_permissions(&f, loc, t, cx))
        .child(render_diagnostics_section(
            model, m, pid, diag_open, loc, t, cx,
        ))
        .child(render_removal(model, &f, loc, t))
        .into_any_element()
}

fn render_detail_header(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let enabled = f.info.enabled;
    let attention = f.needs_attention();
    let is_active_wb = f.is_active_workbench(m);
    let id_line = match f
        .manifest
        .map(|mf| mf.author.trim())
        .filter(|a| !a.is_empty())
    {
        Some(author) => format!("{} · {}", f.info.id, s_ws::plugin_author_label(loc, author)),
        None => f.info.id.clone(),
    };
    let description = f
        .manifest
        .map(|mf| mf.description.trim())
        .filter(|d| !d.is_empty());
    let runtime = s_ws::plugin_runtime_tag(
        loc,
        f.manifest.is_some_and(|mf| mf.entry.is_none()),
        f.has_workbench,
    );
    let is_running_or_applied = matches!(
        f.info.runtime_state,
        RuntimeState::Running { .. } | RuntimeState::DeclarativeApplied
    );
    let (marker, status_color) = if attention {
        (t.danger, t.danger)
    } else if is_running_or_applied {
        (t.accent, t.text_dim)
    } else {
        (t.text_faint, t.text_dim)
    };
    let runtime_state_pill: AnyElement = if attention {
        danger_pill(f.runtime_badge, t, cx).into_any_element()
    } else {
        badge_pill(f.runtime_badge, is_running_or_applied, t, cx).into_any_element()
    };

    let workbench_btn: Option<AnyElement> = if f.has_workbench {
        if is_active_wb {
            let label = s_ws::plugin_workbench_exit_btn(loc);
            Some(
                a11y_action_button(
                    "plugin-detail-workbench-exit",
                    label,
                    label,
                    ButtonVariant::Secondary,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, w, cx);
                }))
                .into_any_element(),
            )
        } else if enabled && !attention {
            let pid_wb = f.info.id.clone();
            let label = s_ws::plugin_workbench_switch_btn(loc);
            let aria = format!("{label} · {}", f.name);
            Some(
                a11y_action_button(
                    "plugin-detail-workbench-open",
                    label,
                    aria,
                    ButtonVariant::Primary,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.open_custom_workbench_from_ui(&pid_wb, w, cx);
                }))
                .into_any_element(),
            )
        } else {
            None
        }
    } else {
        None
    };

    let dev_reload = if f.removable() {
        dev_reload_chip(model, m, &f.info.id, t)
    } else {
        None
    };
    // Toolbar/status-only guests have no static command to trigger first use.
    // A process-wide Ready guest may still be detached from this window.
    let start_btn = (enabled
        && !attention
        && matches!(f.info.status, PluginStatus::Dormant | PluginStatus::Ready)
        && f.manifest.is_some_and(|mf| mf.entry.is_some())
        && !m.plugins().is_ready(&f.info.id))
    .then(|| {
        let pid = f.info.id.clone();
        let label = s_ws::plugin_start_btn(loc);
        a11y_action_button(
            "plugin-detail-start",
            label,
            format!("{label} · {}", f.name),
            ButtonVariant::Secondary,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            if let Err(code) = this.app.activate_plugin(&pid) {
                this.show_error_toast(
                    iris_app::error_code_label(this.ui_locale(), code).to_owned(),
                    cx,
                );
            }
            this.notify_ui(cx);
        }))
        .into_any_element()
    });
    let settings_btn = if enabled
        && matches!(
            f.info.status,
            PluginStatus::Ready | PluginStatus::Dormant | PluginStatus::Loading
        ) {
        f.manifest
            .and_then(|mf| mf.settings_command_id.clone())
            .map(|cmd_id| {
                let pid = f.info.id.clone();
                let label = s_ws::plugin_settings_btn(loc);
                a11y_action_button(
                    "plugin-detail-settings",
                    label,
                    label,
                    ButtonVariant::Secondary,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.invoke_plugin_command(&pid, &cmd_id, w, cx);
                    this.reconcile_input_focus(w, cx);
                    this.touch_dock_if_visible(cx);
                    this.notify_ui(cx);
                }))
                .into_any_element()
            })
    } else {
        None
    };
    let trigger_controls = f
        .info
        .installed
        .as_ref()
        .filter(|_| f.info.allows_media_trigger())
        .map(|installed| {
            let selected = m.plugins().window().media_trigger(f.info);
            let mut row = hstack(6.)
                .flex_wrap()
                .child(section_label(s_ws::media_trigger_label(loc), t));
            for (idx, (kind, label)) in s_ws::media_trigger_choices(loc).into_iter().enumerate() {
                let pid = f.info.id.clone();
                let installation = installed.installation_id.clone();
                let digest = installed.digest;
                row = row.child(
                    chip_button(("media-trigger", idx), label, selected == kind, t).on_click(
                        model_listener(model, move |this, _, _, cx| {
                            if let Err(code) = this.plugins().window().set_media_trigger(
                                &pid,
                                &installation,
                                digest,
                                kind,
                            ) {
                                this.show_error_toast(
                                    iris_app::error_code_label(this.ui_locale(), code).to_owned(),
                                    cx,
                                );
                            }
                            this.notify_ui(cx);
                        }),
                    ),
                );
            }
            row
        });
    let has_actions_row = start_btn.is_some()
        || workbench_btn.is_some()
        || settings_btn.is_some()
        || dev_reload.is_some();

    surface_card(10., t)
        .p(px(12.))
        .child(
            hstack(12.)
                .w_full()
                .items_start()
                .child(kind_tile(f.kind_icon(), true, enabled, attention, t))
                .child(
                    vstack(3.)
                        .flex_1()
                        .min_w(px(0.))
                        .child(
                            hstack(8.)
                                .w_full()
                                .child(
                                    ellipsis_text(f.name.clone())
                                        .text_size(t.text_lg)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text),
                                )
                                .when(!f.version().is_empty(), |d| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .font_family(mono_font.clone())
                                            .text_size(t.text_xs)
                                            .text_color(t.text_faint)
                                            .child(format!("v{}", f.version())),
                                    )
                                })
                                .when_some(f.api_version(), |d, api_ver| {
                                    d.child(
                                        div()
                                            .flex_none()
                                            .font_family(mono_font.clone())
                                            .text_size(t.text_xs)
                                            .text_color(t.text_faint)
                                            .child(format!("API v{api_ver}")),
                                    )
                                }),
                        )
                        .child(
                            hstack(0.).w_full().child(
                                ellipsis_text(id_line)
                                    .flex_1()
                                    .font_family(mono_font)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint),
                            ),
                        )
                        .child(
                            hstack(5.)
                                .w_full()
                                .pt(px(2.))
                                .child(div().size(px(6.)).flex_none().bg(marker))
                                .child(
                                    ellipsis_text(f.runtime_detail.clone())
                                        .flex_1()
                                        .text_size(t.text_xs)
                                        .text_color(status_color),
                                ),
                        )
                        .child(
                            div()
                                .pt(px(3.))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(runtime_state_pill)
                                .child(badge_pill(f.kind_label(loc), false, t, cx))
                                .child(badge_pill(f.origin_label(loc), false, t, cx))
                                .child(badge_pill(runtime, false, t, cx))
                                .when(is_active_wb, |d| {
                                    d.child(badge_pill(
                                        s_ws::plugin_workbench_active_badge(loc),
                                        true,
                                        t,
                                        cx,
                                    ))
                                })
                                .when(!f.api_compat.is_compatible(), |d| {
                                    d.child(danger_pill(
                                        s_ws::plugin_api_incompat_badge(loc),
                                        t,
                                        cx,
                                    ))
                                }),
                        ),
                )
                .child(toggle(
                    "plugin-detail-toggle",
                    enabled,
                    t,
                    None,
                    plugin_enabled_listener(model, f.info.id.clone()),
                )),
        )
        .when_some(description, |d, desc| {
            d.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(desc.to_owned()),
            )
        })
        .when_some(trigger_controls, |d, row| d.child(row))
        .when(has_actions_row, |d| {
            d.child(
                hstack(6.)
                    .flex_wrap()
                    .when_some(workbench_btn, |row, btn| row.child(btn))
                    .when_some(start_btn, |row, btn| row.child(btn))
                    .when_some(settings_btn, |row, btn| row.child(btn))
                    .when_some(dev_reload, |row, chip| row.child(chip)),
            )
        })
        .into_any_element()
}

fn render_fault_suspended_banner(
    model: &Entity<WindowShell>,
    f: &PluginFacts<'_>,
    diag_open: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let pid_retry = f.info.id.clone();
    let name_retry = f.name.clone();
    let pid_diag = f.info.id.clone();
    let retry_label = s_ws::plugin_retry_version_btn(loc);
    let retry_aria = format!("{retry_label} · {}", f.name);
    let diag_label = s_ws::plugin_view_diag_btn(loc);

    surface_card(8., t)
        .p(px(10.))
        .border_color(t.danger)
        .child(
            vstack(3.)
                .w_full()
                .child(
                    div()
                        .text_size(t.text_sm)
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(t.danger)
                        .child(s_ws::plugin_fault_suspended_title(
                            loc,
                            f.version(),
                            f.fault_init_failures,
                        )),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(s_ws::plugin_fault_suspended_desc(loc, f.version())),
                ),
        )
        .child(
            hstack(6.)
                .flex_wrap()
                .child(
                    a11y_action_button(
                        "plugin-detail-retry-suspended",
                        retry_label,
                        retry_aria,
                        ButtonVariant::Primary,
                        t,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        let cur = this.ui_locale();
                        match this.app.retry_suspended_plugin(&pid_retry) {
                            Ok(()) => {
                                this.show_toast(
                                    s_ws::plugin_retry_started_toast(cur, &name_retry),
                                    cx,
                                );
                            }
                            Err(code) => {
                                this.show_error_toast(iris_app::error_code_label(cur, code), cx);
                            }
                        }
                        this.notify_ui(cx);
                    })),
                )
                .when(!diag_open, |row| {
                    row.child(
                        a11y_action_button(
                            "plugin-detail-fault-diag",
                            diag_label,
                            diag_label,
                            ButtonVariant::Chip,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, _, cx| {
                                this.toggle_plugin_diagnostics(&pid_diag, cx);
                            },
                        )),
                    )
                }),
        )
        .into_any_element()
}

fn render_auto_paused_banner(loc: UiLocale, t: ThemeTokens) -> AnyElement {
    surface_card(4., t)
        .p(px(10.))
        .border_color(t.accent)
        .child(
            div()
                .text_size(t.text_sm)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.accent)
                .child(s_ws::plugin_auto_paused_title(loc)),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(s_ws::plugin_auto_paused_desc(loc)),
        )
        .into_any_element()
}

fn render_failure_banner(
    model: &Entity<WindowShell>,
    f: &PluginFacts<'_>,
    diag_open: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let pid = f.info.id.clone();
    let diag_label = s_ws::plugin_view_diag_btn(loc);
    hbetween(10.)
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .rounded(t.radius_md)
        .bg(t.panel)
        .border_1()
        .border_color(t.danger)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(t.text_sm)
                .text_color(t.danger)
                .child(f.runtime_detail.clone()),
        )
        .when(!diag_open, |d| {
            d.child(
                a11y_action_button(
                    "plugin-detail-view-diag",
                    diag_label,
                    diag_label,
                    ButtonVariant::Chip,
                    t,
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.toggle_plugin_diagnostics(&pid, cx);
                })),
            )
        })
        .into_any_element()
}

fn render_api_incompat_banner(message: &str, t: ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .px(px(10.))
        .py(px(8.))
        .rounded(t.radius_md)
        .bg(t.panel)
        .border_1()
        .border_color(t.danger)
        .text_size(t.text_sm)
        .text_color(t.danger)
        .child(message.to_owned())
        .into_any_element()
}

fn render_contributions(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let enabled = f.info.enabled;
    let mut rows: Vec<AnyElement> = Vec::new();

    if f.has_workbench {
        let is_active_wb = f.is_active_workbench(m);
        let action: Option<AnyElement> = if is_active_wb {
            let label = s_ws::plugin_workbench_exit_btn(loc);
            Some(
                a11y_action_button(
                    "plugin-contrib-workbench-exit",
                    label,
                    label,
                    ButtonVariant::Chip,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.exit_custom_workbench_from_ui(WorkbenchExitReason::UserExit, w, cx);
                }))
                .into_any_element(),
            )
        } else if enabled && !f.needs_attention() {
            let pid_wb = f.info.id.clone();
            let label = s_ws::plugin_workbench_switch_btn(loc);
            Some(
                a11y_action_button(
                    "plugin-contrib-workbench-open",
                    label,
                    label,
                    ButtonVariant::Chip,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.open_custom_workbench_from_ui(&pid_wb, w, cx);
                }))
                .into_any_element(),
            )
        } else {
            None
        };
        rows.push(contribution_row(
            s_ws::plugin_workbench_kind_label(loc),
            s_ws::plugin_workbench_desc(loc, is_active_wb, f.workbench_aux_count, enabled),
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    let theme_row = match f.theme {
        PluginThemeStatus::None => None,
        PluginThemeStatus::Granted { active: true, .. } => Some((
            s_ws::plugin_theme_active_desc(loc),
            Some(badge_pill(s_ws::plugin_theme_active_badge(loc), true, t, cx).into_any_element()),
        )),
        PluginThemeStatus::Granted { enabled: true, .. } => Some((
            s_ws::plugin_theme_available_desc(loc),
            Some(
                chip_button(
                    "plugin-detail-appearance",
                    s_ws::plugin_open_appearance_btn(loc),
                    false,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.overlays.appearance_view = AppearanceView::ThemeFonts;
                    this.switch_settings_tab(SettingsTab::Appearance, false, Some(w), cx);
                })),
            ),
        )),
        PluginThemeStatus::Granted { enabled: false, .. } => {
            Some((s_ws::plugin_theme_disabled_desc(loc), None))
        }
        PluginThemeStatus::PermissionDenied => Some((s_ws::plugin_theme_denied_desc(loc), None)),
    };
    if let Some((desc, action)) = theme_row {
        rows.push(contribution_row(
            s_ws::plugin_contrib_theme_title(loc),
            desc,
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    if f.provides_sources() {
        let action = enabled.then(|| {
            chip_button(
                "plugin-detail-sources",
                s_ws::plugin_open_sources_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.close_settings_panel();
                this.catalog_ui.browse_page = BrowsePage::Home;
                this.catalog_ui.browse_page_gen = this.catalog().dir_generation();
                this.set_sidebar_mode(SidebarMode::Browse, cx);
                this.reconcile_input_focus(w, cx);
                this.touch_dock_if_visible(cx);
                this.notify_ui(cx);
            }))
        });
        let summaries_el = (!f.source_summary_names.is_empty())
            .then(|| render_source_summary_chips(&f.source_summary_names, 8, loc, t, cx));
        rows.push(contribution_row(
            s_ws::plugin_contrib_sources_title(loc),
            s_ws::plugin_sources_desc(loc, f.source_count, f.source_summary_names.len()),
            summaries_el,
            action,
            rows.is_empty(),
            t,
        ));
    }

    let active_preset = if enabled {
        m.plugins().preset_for_plugin(&f.info.id)
    } else {
        f.manifest.and_then(|mf| mf.preset.clone())
    };
    if let Some(preset) = active_preset {
        let canonical_id = iris_core::preset::plugin_preset_id(&f.info.id);
        let is_active = canonical_id == m.settings().active_preset;
        let action = enabled.then(|| {
            let target_id = if is_active {
                "default".to_owned()
            } else {
                canonical_id
            };
            let btn_label = if is_active {
                p_str::plugin_contrib_preset_exit_btn(loc)
            } else {
                p_str::plugin_contrib_preset_apply_btn(loc)
            };
            chip_button("plugin-detail-preset", btn_label, is_active, t).on_click(model_listener(
                model,
                move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.activate_preset(&target_id, Some(w), cx);
                    this.reconcile_input_focus(w, cx);
                    this.touch_dock_if_visible(cx);
                },
            ))
        });
        rows.push(contribution_row(
            p_str::plugin_contrib_presets_title(loc),
            p_str::plugin_contrib_presets_desc(loc, &preset.name, enabled),
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    let commands = f.manifest.map_or(0, |mf| mf.commands.len());
    if commands > 0 {
        let plugin_filter = f.name.clone();
        let action = enabled.then(|| {
            chip_button(
                "plugin-detail-shortcuts",
                s_ws::plugin_open_shortcuts_btn(loc),
                false,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.switch_settings_tab(SettingsTab::Shortcuts, false, Some(w), cx);
                this.set_form_value(settings_keys::SHORTCUT_FILTER, plugin_filter.clone());
                this.notify_ui(cx);
            }))
        });
        rows.push(contribution_row(
            s_ws::plugin_contrib_commands_title(loc),
            s_ws::plugin_commands_desc(loc, commands),
            None,
            action,
            rows.is_empty(),
            t,
        ));
    }

    if rows.is_empty() {
        return None;
    }
    Some(detail_section(
        s_ws::plugin_contrib_title(loc),
        div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(rows),
        t,
    ))
}

fn contribution_row(
    title: &'static str,
    desc: impl Into<SharedString>,
    extra: Option<AnyElement>,
    action: Option<AnyElement>,
    first: bool,
    t: ThemeTokens,
) -> AnyElement {
    hbetween(10.)
        .w_full()
        .flex_wrap()
        .gap_y(px(6.))
        .px(px(10.))
        .py(px(8.))
        .when(!first, |d| d.border_t_1().border_color(t.line))
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(160.))
                .child(div().text_size(t.text_sm).text_color(t.text).child(title))
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(desc.into()),
                )
                .when_some(extra, |d, el| d.child(div().pt(px(3.)).child(el))),
        )
        .when_some(action, |d, el| d.child(el))
        .into_any_element()
}

fn render_permissions(f: &PluginFacts<'_>, loc: UiLocale, t: ThemeTokens, cx: &App) -> AnyElement {
    let grants: Vec<Capability> = f
        .installed
        .into_iter()
        .flat_map(|ins| ins.grants.iter().copied())
        .collect();
    let body = if grants.is_empty() {
        div()
            .text_size(t.text_sm)
            .text_color(t.text_faint)
            .child(s_ws::plugin_no_perms(loc))
            .into_any_element()
    } else {
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .children(grants.into_iter().map(|cap| {
                let sensitive = matches!(
                    cap,
                    Capability::UiTheme
                        | Capability::MediaSource
                        | Capability::Secrets
                        | Capability::SubtitleTranslate
                );
                badge_pill(capability_label(loc, cap), sensitive, t, cx)
            }))
            .into_any_element()
    };
    detail_section(s_ws::plugin_perms_title(loc), body, t)
}

fn render_diagnostics_section(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    pid: &str,
    open: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let pid_toggle = pid.to_owned();
    let toggle_label = if open {
        s_ws::collapse_btn(loc)
    } else {
        s_ws::expand_btn(loc)
    };
    let toggle_aria = format!("{} · {toggle_label}", s_ws::diag_title(loc));
    vstack(6.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .child(section_label(s_ws::diag_title(loc), t))
                .child(
                    a11y_action_button(
                        "plugin-detail-diag-toggle",
                        toggle_label,
                        toggle_aria,
                        ButtonVariant::Chip,
                        t,
                    )
                    .aria_expanded(open)
                    .when(open, |d| {
                        d.bg(t.selected).border_color(t.accent).text_color(t.text)
                    })
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.toggle_plugin_diagnostics(&pid_toggle, cx);
                    })),
                ),
        )
        .when(open, |d| {
            d.child(super::plugin_diagnostics::render_plugin_diagnostics_panel(
                model, m, pid, t, cx,
            ))
        })
        .into_any_element()
}

fn render_removal(
    model: &Entity<WindowShell>,
    f: &PluginFacts<'_>,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    if f.official {
        return div()
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(s_ws::plugin_official_note(loc))
            .into_any_element();
    }
    let pid = f.info.id.clone();
    let name = f.name.clone();
    let remove_label = s_ws::plugin_remove_btn(loc);
    let remove_aria = format!("{remove_label} · {}", f.name);
    hbetween(10.)
        .w_full()
        .px(px(10.))
        .py(px(9.))
        .rounded(t.radius_md)
        .border_1()
        .border_color(t.line)
        .child(
            vstack(2.)
                .flex_1()
                .min_w(px(0.))
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(s_ws::plugin_remove_title(loc)),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::plugin_remove_hint(loc)),
                ),
        )
        .when(f.removable(), |d| {
            d.child(
                a11y_action_button(
                    "plugin-detail-remove",
                    remove_label,
                    remove_aria,
                    ButtonVariant::Danger,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.open_builtin_dialog(
                        BuiltinDialog::ConfirmUninstallPlugin {
                            plugin_id: pid.clone(),
                            plugin_name: name.clone(),
                            keep_data: true,
                        },
                        w,
                        cx,
                    );
                })),
            )
        })
        .into_any_element()
}

// ── Permissions audit (core + API 0.0.3 ReadChapters / SubtitleTranslate) ────

fn render_permissions_audit(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    vstack(12.)
        .w_full()
        .child(super::plugin_directory::render_capability_audit(
            model, m, loc, t, cx,
        ))
        .child(render_extended_capability_audit(model, m, loc, t, cx))
        .into_any_element()
}

fn render_extended_capability_audit(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let groups = [
        (
            Capability::ReadChapters,
            s_ws::audit_read_chapters_label(loc),
        ),
        (
            Capability::SubtitleTranslate,
            s_ws::audit_subtitle_translate_label(loc),
        ),
    ];
    let plugins = m.plugins().list();

    let rows: Vec<AnyElement> = groups
        .into_iter()
        .enumerate()
        .map(|(gi, (cap, group_label))| {
            let matching: Vec<(String, String, bool, bool)> = plugins
                .iter()
                .filter(|info| plugin_has_audit_capability(info, cap))
                .map(|info| {
                    let manifest = info
                        .binding
                        .as_ref()
                        .map(|b| b.manifest.as_ref())
                        .or(info.manifest.as_deref());
                    let name = manifest.map_or_else(|| info.id.clone(), |mf| mf.name.clone());
                    let official = info.id.to_ascii_lowercase().starts_with("iris.");
                    (info.id.clone(), name, info.enabled, official)
                })
                .collect();
            let count = matching.len();
            let items: Vec<AnyElement> = if matching.is_empty() {
                vec![
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::audit_none_label(loc))
                        .into_any_element(),
                ]
            } else {
                matching
                    .into_iter()
                    .enumerate()
                    .map(|(ei, (pid, name, enabled, official))| {
                        let label = s_ws::audit_plugin_pill_label(loc, &name, enabled);
                        let aria = format!("{group_label} · {label}");
                        a11y_action_button(
                            ("audit-ext-plugin", gi * 1000 + ei),
                            label,
                            aria,
                            ButtonVariant::Chip,
                            t,
                        )
                        .when(enabled && !official, |d| {
                            d.bg(t.selected).border_color(t.accent).text_color(t.text)
                        })
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            this.open_plugin_detail(&pid, w, cx);
                        }))
                        .into_any_element()
                    })
                    .collect()
            };
            hbetween(8.)
                .w_full()
                .flex_wrap()
                .gap_y(px(6.))
                .px(px(10.))
                .py(px(8.))
                .when(gi > 0, |d| d.border_t_1().border_color(t.line))
                .child(
                    hstack(6.)
                        .flex_none()
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child(group_label),
                        )
                        .child(badge_pill(count.to_string(), count > 0, t, cx)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap(px(4.))
                        .children(items),
                )
                .into_any_element()
        })
        .collect();

    detail_section(
        s_ws::audit_extended_heading(loc),
        div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.line)
            .children(rows),
        t,
    )
}

fn plugin_has_audit_capability(info: &PluginInfo, cap: Capability) -> bool {
    if let Some(ins) = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed))
    {
        return ins.grants.contains(&cap);
    }
    info.binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref())
        .is_some_and(|mf| mf.permissions.contains(&cap))
}

// ── Discover ──────────────────────────────────────────────────────────────────

fn render_discover(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let installing = m.plugins().is_github_installing().is_some();
    let manual = surface_card(8., t)
        .child(
            vstack(2.)
                .child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .child(s_ws::manual_install_title(loc)),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(s_ws::manual_install_hint(loc)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .child(
                    Button::text(
                        "install-gh-plugin",
                        s_ws::install_github_btn(loc, installing),
                        ButtonVariant::Primary,
                        ButtonSize::Sm,
                        t,
                    )
                    .busy_with_tip(installing, s_ws::install_github_btn(loc, true))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        if this.plugins().is_github_installing().is_none() {
                            this.open_builtin_dialog(BuiltinDialog::InstallGithubPlugin, w, cx);
                        }
                    })),
                )
                .child(
                    Button::text(
                        "install-plugin",
                        s_ws::install_local_pkg_btn(loc),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.choose_plugin_package(cx);
                    })),
                ),
        );
    let (dev_title, dev_hint) = s_ws::developer_mode_copy(loc);
    let developer = surface_card(8., t)
        .child(setting_row(
            dev_title,
            dev_hint,
            toggle(
                "plugin-developer-mode",
                m.settings().plugin_developer_mode,
                t,
                None,
                model_listener(model, |this, _, _, cx| {
                    let wb = this.app.workbench_mut().toggle_plugin_developer_mode();
                    this.apply_workbench_changes(wb, None, cx);
                }),
            ),
            t,
        ))
        .when_some(dev_open_dir_button(model, m, loc, t), |d, btn| {
            d.child(div().flex().child(btn))
        });

    vstack(16.)
        .w_full()
        .child(super::plugin_directory::render_plugin_directory(
            model, m, window, loc, t, cx,
        ))
        .child(manual)
        .child(developer)
        .into_any_element()
}

// ── Shared pieces ─────────────────────────────────────────────────────────────

/// Direction C framed button carrying GPUI 0.3.0 AccessKit `Role::Button` + `aria_label`.
fn a11y_action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    aria_label: impl Into<SharedString>,
    variant: ButtonVariant,
    t: ThemeTokens,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria_label)
        .h(t.control_h_sm)
        .px(px(SPACE_SM))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(5.))
        .rounded(t.radius_sm)
        .text_size(t.text_sm)
        .whitespace_nowrap()
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label.into());
    match variant {
        ButtonVariant::Primary => base
            .border_1()
            .bg(t.accent)
            .border_color(t.accent)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.accent_text)
            .hover(|s| s.opacity(0.9))
            .active(|s| s.opacity(0.8)),
        ButtonVariant::Secondary | ButtonVariant::Chip => base
            .border_1()
            .bg(t.panel)
            .border_color(t.line_strong)
            .text_color(t.text_muted)
            .hover(|s| s.bg(t.hover).text_color(t.text))
            .active(|s| s.bg(t.selected)),
        ButtonVariant::Danger => base
            .border_1()
            .bg(t.window_bg)
            .border_color(t.danger)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.danger)
            .hover(|s| s.bg(t.danger).text_color(t.window_bg))
            .active(|s| s.opacity(0.8)),
    }
}

fn render_source_summary_chips(
    names: &[String],
    limit: usize,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let overflow = names.len().saturating_sub(limit);
    div()
        .w_full()
        .pt(px(2.))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.))
        .children(
            names
                .iter()
                .take(limit)
                .map(|name| badge_pill(name.clone(), false, t, cx)),
        )
        .when(overflow > 0, |d| {
            d.child(badge_pill(
                s_ws::plugin_sources_summary_more(loc, overflow),
                false,
                t,
                cx,
            ))
        })
        .into_any_element()
}

fn detail_section(title: &'static str, body: impl IntoElement, t: ThemeTokens) -> AnyElement {
    vstack(6.)
        .w_full()
        .child(section_label(title, t))
        .child(body)
        .into_any_element()
}

/// Square glyph tile marking a plugin's kind: accent while enabled, danger when failed.
fn kind_tile(glyph: Icon, large: bool, enabled: bool, failed: bool, t: ThemeTokens) -> Div {
    let size = if large { IconSize::Lg } else { IconSize::Md };
    let color = if failed {
        t.danger
    } else if enabled {
        t.accent
    } else {
        t.text_faint
    };
    div()
        .size(size.pixels(t) * 2.)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_sm)
        .bg(t.panel)
        .border_1()
        .border_color(if failed { t.danger } else { t.line })
        .child(icon(glyph, size, color, t))
}

pub(super) fn danger_pill(label: impl Into<SharedString>, t: ThemeTokens, cx: &App) -> Div {
    badge_pill(label, false, t, cx)
        .border_color(t.danger)
        .text_color(t.danger)
}

fn is_dev_plugin(m: &WindowShell, pid: &str) -> bool {
    m.app.plugin_dev_source_path(pid).is_some()
}

fn dev_open_dir_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    loc: UiLocale,
    t: ThemeTokens,
) -> Option<AnyElement> {
    if !m.app.plugin_developer_mode_enabled() {
        return None;
    }
    Some(
        Button::text(
            "open-dev-plugin-dir",
            s_ws::dev_plugin_dir_btn(loc),
            ButtonVariant::Secondary,
            ButtonSize::Sm,
            t,
        )
        .on_click(model_listener(model, |this, _, _, cx| {
            if this.has_host_consent() {
                return;
            }
            let prompt = s_ws::dev_plugin_dir_prompt(this.ui_locale());
            let request = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(prompt.into()),
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Ok(Some(paths))) = request.await
                    && let Some(path) = paths.into_iter().next()
                {
                    let _ = this.update(cx, |this, cx| {
                        let (_, out) = this.app.plugin_dev_review_path(path);
                        this.apply_plugin_outcome(out, None, cx);
                    });
                }
            })
            .detach();
        })),
    )
}

fn dev_reload_chip(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    pid: &str,
    t: ThemeTokens,
) -> Option<AnyElement> {
    m.app.plugin_dev_source_path(pid)?;
    let pid_dev = pid.to_owned();
    Some(
        chip_button(
            "plugin-dev-reload",
            s_ws::dev_plugin_reload_btn(m.ui_locale()),
            true,
            t,
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.plugin_ui.inline_svgs.evict_owner(&pid_dev);
            let (_, out) = this.app.plugin_dev_reload(&pid_dev, None);
            this.apply_plugin_outcome(out, Some(w), cx);
        })),
    )
}
