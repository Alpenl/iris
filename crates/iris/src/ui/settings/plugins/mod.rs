//! Settings -> Plugins: an `Installed` list whose rows open a per-plugin detail page
//! (status, contributions, updates, permissions, diagnostics, removal), `Discover`
//! (manual install + community directory) and `Permissions` (capability audit).

mod detail;
mod installed;
mod permissions;

use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, IntoElement, ParentElement,
    PathPromptOptions, SharedString, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::Manifest;
use iris_app::{PluginThemeStatus, RegistryKind};
use iris_core::locale::UiLocale;
use iris_plugin_host::{
    GithubSourceRecord, Installed, PluginInfo, PluginStatus, RuntimeState, plugins_dir,
};

use super::super::WindowShell;
use super::super::kit::form::chip_button;
use super::super::kit::{
    Button, ButtonSize, ButtonVariant, badge_pill, ellipsis_text, hstack, icon, section_label,
    surface_card, text_label, vstack,
};
use super::super::state::{
    BuiltinDialog, GeneralView, PluginInstallTarget, PluginsView, SettingsTab, SettingsTarget,
};
use super::super::strings::settings::{Setting, account, workspace as s_ws};
use super::super::views::model_listener;
use super::{Rows, subpage_link, wb_toggle_row};
use crate::assets::Icon;
use crate::platform::reveal_in_file_manager_label;
use crate::theme::{SPACE_XS, ThemeFonts, ThemeTokens};
use crate::ui::kit::IconSize;

pub(super) const PAD_TIGHT: f32 = 2.;
pub(super) const PAD_CARD_INSET: f32 = 3.;
pub(super) const GAP_CHIP: f32 = 5.;
pub(super) const PAD_COMPACT: f32 = 6.;
pub(super) const PAD_ROW_Y: f32 = 7.;
pub(super) const PAD_PANEL_Y: f32 = 9.;
pub(super) const PAD_CARD: f32 = 10.;
pub(super) const EMPTY_PAD_Y: f32 = 22.;
pub(super) const ACCENT_DOT: f32 = 6.;
pub(super) const MIN_COL_SM: f32 = 120.;
pub(super) const MIN_COL_MD: f32 = 160.;
pub(super) const MIN_COL_LG: f32 = 180.;
pub(super) const MIN_BANNER_W: f32 = 200.;

impl WindowShell {
    pub(in crate::ui) fn can_uninstall_plugin(
        &self,
        target: &PluginInstallTarget,
        name: &str,
    ) -> bool {
        target.current(self.plugins().list()).is_some_and(|info| {
            let facts = PluginFacts::new(self, info);
            facts.removable() && facts.name == name
        })
    }

    pub(in crate::ui) fn open_recent_plugin_settings(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_host_modal() {
            return;
        }
        self.open_settings_tab(Some(SettingsTab::Plugins), Some(window), cx);
        if self.app.is_safe_mode() {
            return;
        }
        if !self.open_plugin_detail(plugin_id, window, cx) {
            self.show_plugins_view(PluginsView::Discover, window, cx);
        }
    }

    pub(super) fn show_plugins_view(
        &mut self,
        view: PluginsView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dest = if self.app.is_safe_mode() {
            PluginsView::Installed
        } else {
            view
        };
        self.navigate_settings(SettingsTarget::Plugins(dest), false, Some(window), cx);
    }
    pub(super) fn refresh_directory_on_open(&mut self, cx: &mut Context<Self>) {
        let dir = self.plugins().plugin_directory();
        if !self.app.is_safe_mode() && !dir.loading {
            let wid = self.window_id;
            super::super::window_manager::WindowManager::set_plugin_updater_target(wid, cx);
            let _ = self.app.refresh_plugin_directory();
            cx.defer(move |cx| {
                super::super::window_manager::WindowManager::broadcast_github_mirror(wid, cx);
            });
        }
    }

    /// Opens the detail page of an installed plugin from any Plugins sub-page.
    pub(super) fn open_plugin_detail(
        &mut self,
        plugin_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.app.is_safe_mode()
            || !self
                .plugins()
                .list()
                .iter()
                .any(|info| info.id == plugin_id)
        {
            return false;
        }
        self.show_plugins_view(PluginsView::Installed, window, cx);
        self.overlays.plugin_detail = Some(plugin_id.to_owned());
        self.notify_ui(cx);
        true
    }
}

pub(super) fn settings_plugins(
    rows: &mut Rows,
    model: &Entity<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) {
    let m = model.read(cx);
    let loc = m.ui_locale();
    if m.app.is_safe_mode() {
        rows.push(
            Setting::Installed,
            installed::render_safe_mode_plugins(model, m, loc, t, cx),
        );
        return;
    }
    let view = m.overlays.plugins_view;
    match view {
        PluginsView::Discover | PluginsView::Permissions => {
            rows.back(model, SettingsTarget::Plugins(view), loc, t);
            if view == PluginsView::Discover {
                rows.push(Setting::Discover, render_discover(model, m, window, t, cx));
            } else {
                rows.push(
                    Setting::Permissions,
                    permissions::render_permissions_audit(model, m, loc, t, cx),
                );
            }
        }
        PluginsView::Installed | PluginsView::Advanced => {
            if let Some(info) = m
                .overlays
                .plugin_detail
                .as_deref()
                .and_then(|pid| m.plugins().list().iter().find(|f| f.id == pid))
            {
                rows.plain(detail::render_plugin_detail(model, m, info, t, cx));
                return;
            }
            rows.push(
                Setting::Installed,
                installed::render_installed(model, m, t, cx),
            );
            let modified = m.settings().plugin_developer_mode
                != iris_core::settings::Settings::default().plugin_developer_mode;
            if !rows.disclosure(
                model,
                SettingsTarget::Plugins(PluginsView::Advanced),
                &[false, false, false, modified],
                t,
                cx,
            ) {
                return;
            }
            rows.push(
                Setting::Permissions,
                subpage_link(
                    model,
                    SettingsTarget::Plugins(PluginsView::Permissions),
                    loc,
                    t,
                ),
            );
            rows.push(
                Setting::PluginDir,
                render_plugins_dir_row(loc, t, cx).unwrap_or_else(|| {
                    text_label(
                        loc.pick("插件目录不可用", "Plugin folder unavailable"),
                        t.text_sm,
                        t.text_muted,
                    )
                    .into_any_element()
                }),
            );
            rows.push(
                Setting::Rescan,
                div().flex().child(
                    chip_button("plugins-rescan", s_ws::rescan_plugins_btn(loc), false, t)
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.reload_plugins(cx)
                        })),
                ),
            );
            let developer = surface_card(8., t)
                .child(wb_toggle_row(
                    model,
                    "plugin-developer-mode",
                    s_ws::developer_mode_copy(loc),
                    m.settings().plugin_developer_mode,
                    None,
                    t,
                    |this, next| this.app.workbench_mut().set_plugin_developer_mode(next),
                ))
                .when_some(dev_open_dir_button(model, m, loc, t), |d, btn| {
                    d.child(div().flex().child(btn))
                });

            rows.push(Setting::Developer, developer);
        }
    }
}

/// Facts about one installed plugin shared by its list row and its detail page.
pub(super) struct PluginFacts<'a> {
    pub(super) info: &'a PluginInfo,
    pub(super) manifest: Option<&'a Manifest>,
    pub(super) installed: Option<&'a Installed>,
    pub(super) name: String,
    pub(super) official: bool,
    pub(super) dev: bool,
    pub(super) theme: PluginThemeStatus,
    pub(super) source_count: usize,
    pub(super) source_summary_names: Vec<String>,
    pub(super) has_workbench: bool,
    pub(super) workbench_aux_count: usize,
    pub(super) runtime_badge: &'static str,
    pub(super) runtime_detail: String,
    pub(super) failed: bool,
    pub(super) fault_suspended: bool,
    pub(super) security_blocked: bool,
    pub(super) fault_init_failures: u32,
    pub(super) api_compat: iris_api::ApiCompatibility,
}

impl<'a> PluginFacts<'a> {
    pub(super) fn new(m: &WindowShell, info: &'a PluginInfo) -> Self {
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
        let api_compat = info.api_compatibility();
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
                .window()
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

    pub(super) fn needs_attention(&self) -> bool {
        self.failed || self.fault_suspended || self.security_blocked
    }

    pub(super) fn is_active_workbench(&self, m: &WindowShell) -> bool {
        m.app
            .active_custom_workbench()
            .is_some_and(|wb| wb.plugin_id == self.info.id)
    }

    pub(super) fn version(&self) -> &str {
        self.manifest.map_or("", |mf| mf.version.as_str())
    }

    pub(super) fn api_version(&self) -> Option<&str> {
        self.manifest
            .and_then(|mf| mf.api_version.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub(super) fn has_theme(&self) -> bool {
        self.theme != PluginThemeStatus::None
    }

    pub(super) fn provides_sources(&self) -> bool {
        self.source_count > 0
            || !self.source_summary_names.is_empty()
            || self.manifest.is_some_and(|mf| mf.source_provider.is_some())
    }

    pub(super) fn github(&self) -> Option<&'a GithubSourceRecord> {
        self.installed.and_then(|ins| ins.github.as_deref())
    }

    pub(super) fn removable(&self) -> bool {
        !self.official && !matches!(self.info.status, PluginStatus::Stopping)
    }

    pub(super) fn kind_icon(&self) -> Icon {
        if self.has_workbench || self.has_theme() {
            Icon::Layers
        } else if self.provides_sources() {
            Icon::Globe
        } else {
            Icon::Puzzle
        }
    }

    pub(super) fn kind_label(&self, loc: UiLocale) -> String {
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

    pub(super) fn origin_label(&self, loc: UiLocale) -> &'static str {
        s_ws::plugin_origin_label(loc, self.official, self.dev, self.github().is_some())
    }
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
    let manual = div()
        .flex()
        .w_full()
        .justify_end()
        .flex_wrap()
        .items_center()
        .gap(px(PAD_COMPACT))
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
        );
    vstack(16.)
        .w_full()
        .child(manual)
        .child(super::plugin_directory::render_plugin_directory(
            model, m, window, loc, t, cx,
        ))
        .child(
            chip_button(
                "my-private-plugins",
                account::private_plugins(loc),
                false,
                t,
            )
            .on_click(model_listener(model, |this, _, w, cx| {
                this.navigate_settings(
                    SettingsTarget::General(GeneralView::Account),
                    false,
                    Some(w),
                    cx,
                );
            })),
        )
        .into_any_element()
}

// ── Shared pieces ─────────────────────────────────────────────────────────────

pub(super) fn plugin_enabled_listener(
    model: &Entity<WindowShell>,
    target: PluginInstallTarget,
) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, &next, _, cx| {
        if target
            .current(this.plugins().list())
            .is_some_and(|info| info.enabled != next)
        {
            this.toggle_plugin_enabled(&target.plugin_id, next, cx);
        }
    })
}

pub(super) fn render_plugins_dir_row(
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    let dir = plugins_dir()?;
    let shown = dir.display().to_string();
    Some(
        hstack(6.)
            .w_full()
            .px(px(PAD_TIGHT))
            .child(text_label(s_ws::plugins_dir_label(loc), t.text_xs, t.text_faint).flex_none())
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

/// Direction C framed button carrying GPUI 0.3.0 AccessKit `Role::Button` + `aria_label`.
pub(super) fn a11y_action_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    aria_label: impl Into<SharedString>,
    variant: ButtonVariant,
    t: ThemeTokens,
) -> Button {
    Button::text(id, label, variant, ButtonSize::Sm, t)
        .gap(px(GAP_CHIP))
        .aria_label(aria_label)
}

pub(super) fn render_source_summary_chips(
    names: &[String],
    limit: usize,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let overflow = names.len().saturating_sub(limit);
    div()
        .w_full()
        .pt(px(PAD_TIGHT))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(SPACE_XS))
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

pub(super) fn rows_card(rows: impl IntoIterator<Item = impl IntoElement>, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(t.radius_md)
        .bg(t.card_bg)
        .border_1()
        .border_color(t.line)
        .children(rows)
}

pub(super) fn detail_section(
    title: &'static str,
    body: impl IntoElement,
    t: ThemeTokens,
) -> AnyElement {
    vstack(6.)
        .w_full()
        .child(section_label(title, t))
        .child(body)
        .into_any_element()
}

/// Square glyph tile marking a plugin's kind: accent while enabled, danger when failed.
pub(super) fn kind_tile(
    glyph: Icon,
    large: bool,
    enabled: bool,
    failed: bool,
    t: ThemeTokens,
) -> Div {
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

pub(in super::super) fn danger_pill(
    label: impl Into<SharedString>,
    t: ThemeTokens,
    cx: &App,
) -> Div {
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

pub(super) fn dev_reload_chip(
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

/// Shared by the list toggle, details and final removal confirmation.
pub(in crate::ui) fn dependency_warnings(
    m: &WindowShell,
    target: &PluginInfo,
    t: ThemeTokens,
) -> Vec<Div> {
    let loc = m.ui_locale();
    let mut lines = Vec::new();
    for parent in m.plugins().list().iter().filter(|p| p.enabled) {
        let Some(manifest) = parent
            .binding
            .as_ref()
            .map(|b| b.manifest.as_ref())
            .or(parent.manifest.as_deref())
        else {
            continue;
        };
        for dep in &manifest.dependencies {
            if iris_app::dependency_status(dep, Some(target))
                == iris_app::DependencyStatus::Available
            {
                lines.push(text_label(
                    s_ws::plugin_feature_impact(
                        loc,
                        &manifest.name,
                        dep.display_feature(loc == UiLocale::En),
                    ),
                    t.text_sm,
                    t.text_dim,
                ));
            }
        }
    }
    lines
}
