//! Settings -> Plugins: an `Installed` list whose rows open a per-plugin detail page
//! (status, contributions, updates, permissions, diagnostics, removal), `Discover`
//! (manual install + community directory) and `Permissions` (capability audit).

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, PathPromptOptions, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::{Capability, Manifest};
use iris_app::{PluginThemeStatus, RegistryKind};
use iris_core::catalog::SidebarMode;
use iris_core::locale::UiLocale;
use iris_plugin_host::{GithubSourceRecord, Installed, PluginInfo, PluginStatus, plugins_dir};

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
use crate::theme::{ThemeFonts, ThemeTokens};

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
        (PluginsView::Permissions, _) => {
            super::plugin_directory::render_capability_audit(model, m, loc, t, cx)
        }
    };

    // Let the scroll pane determine the width. Otherwise Taffy's min-content
    // pass can reserve one line per permission even after the badges reflow.
    vstack(14.)
        .w_full()
        .min_w(px(0.))
        .child(render_view_tabs(model, view, list.len(), loc, t, cx))
        .child(page)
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
        let badge =
            (view == PluginsView::Installed).then(|| SharedString::from(installed.to_string()));
        tab_strip_item(
            ("plugins-view", view as usize),
            s_ws::plugins_view_label(loc, view),
            badge,
            view == current,
            t,
            cx,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.show_plugins_view(view, w, cx);
        }))
    }))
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
    status_text: String,
    failed: bool,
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
        let (status_text, failed) = match &info.status {
            PluginStatus::Dormant => (s_ws::plugin_status_dormant(loc).to_owned(), false),
            PluginStatus::Loading => (s_ws::plugin_status_loading(loc).to_owned(), false),
            PluginStatus::Ready => (s_ws::plugin_status_ready(loc).to_owned(), false),
            PluginStatus::Stopping => (s_ws::plugin_status_stopping(loc).to_owned(), false),
            PluginStatus::Disabled => (s_ws::plugin_status_disabled(loc).to_owned(), false),
            PluginStatus::Failed(error) => (
                s_ws::plugin_status_failed(loc, iris_app::error_code_label(loc, *error)),
                true,
            ),
        };
        let api_compat = manifest.map_or(iris_api::ApiCompatibility::Compatible, |mf| {
            mf.check_api_compatibility(iris_api::PLUGIN_API_VERSION)
        });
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
            status_text,
            failed,
            api_compat,
        }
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
        self.source_count > 0 || self.manifest.is_some_and(|mf| mf.source_provider.is_some())
    }

    fn github(&self) -> Option<&'a GithubSourceRecord> {
        self.installed.and_then(|ins| ins.github.as_deref())
    }

    fn removable(&self) -> bool {
        !self.official && !matches!(self.info.status, PluginStatus::Stopping)
    }

    fn kind_icon(&self) -> Icon {
        if self.has_theme() {
            Icon::Layers
        } else if self.provides_sources() {
            Icon::Globe
        } else {
            Icon::Puzzle
        }
    }

    fn kind_label(&self, loc: UiLocale) -> String {
        let theme = s_ws::plugin_dir_kind_label(loc, RegistryKind::Theme);
        let source = s_ws::plugin_dir_kind_label(loc, RegistryKind::Source);
        match (self.has_theme(), self.provides_sources()) {
            (true, true) => format!("{theme} · {source}"),
            (true, false) => theme.to_owned(),
            (false, true) => source.to_owned(),
            (false, false) => s_ws::plugin_dir_kind_label(loc, RegistryKind::Tool).to_owned(),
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
    let failed = facts.iter().filter(|f| f.failed).count();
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

    // One attention badge at most; the detail page carries the full story.
    let badge: Option<AnyElement> = if f.failed {
        Some(danger_pill(s_ws::plugin_failed_badge(loc), t, cx).into_any_element())
    } else if !f.api_compat.is_compatible() {
        Some(danger_pill(s_ws::plugin_api_incompat_badge(loc), t, cx).into_any_element())
    } else if has_update {
        Some(badge_pill(s_ws::plugin_update_badge(loc), true, t, cx).into_any_element())
    } else if matches!(f.theme, PluginThemeStatus::Granted { active: true, .. }) {
        Some(badge_pill(s_ws::plugin_theme_active_badge(loc), true, t, cx).into_any_element())
    } else {
        None
    };
    let status = if f.failed {
        s_ws::plugin_failed_badge(loc).to_owned()
    } else {
        f.status_text.clone()
    };

    div()
        .id(("plugin-row", i))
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
        .child(kind_tile(f.kind_icon(), false, enabled, f.failed, t))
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
                            ellipsis_text(status)
                                .flex_1()
                                .when(f.failed, |d| d.text_color(t.danger)),
                        ),
                ),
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

    let back = div()
        .id("plugin-detail-back")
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
        .child(s_ws::plugin_back_btn(loc));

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
        .when(f.failed, |d| {
            d.child(render_failure_banner(model, &f, diag_open, loc, t))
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
    // One truncating line: GPUI only ellipsizes reliably for a `flex_1` child of a
    // full-width row, so the id and author share a single text run.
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
    let runtime = s_ws::plugin_runtime_tag(loc, f.manifest.is_some_and(|mf| mf.entry.is_none()));
    let (marker, status, status_color) = if f.failed {
        (
            t.danger,
            s_ws::plugin_failed_badge(loc).to_owned(),
            t.danger,
        )
    } else if matches!(f.info.status, PluginStatus::Ready) {
        (t.accent, f.status_text.clone(), t.text_dim)
    } else {
        (t.text_faint, f.status_text.clone(), t.text_dim)
    };
    let dev_reload = if f.removable() {
        dev_reload_chip(model, m, &f.info.id, t)
    } else {
        None
    };
    let settings_btn = if enabled && matches!(f.info.status, PluginStatus::Ready) {
        f.manifest
            .and_then(|mf| mf.settings_command_id.clone())
            .map(|cmd_id| {
                let pid = f.info.id.clone();
                Button::text(
                    "plugin-detail-settings",
                    s_ws::plugin_settings_btn(loc),
                    ButtonVariant::Secondary,
                    ButtonSize::Sm,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.close_settings_panel();
                    this.invoke_plugin_command(&pid, &cmd_id, w, cx);
                    this.reconcile_input_focus(w, cx);
                    this.touch_dock_if_visible(cx);
                    this.notify_ui(cx);
                }))
            })
    } else {
        None
    };
    let has_actions_row = settings_btn.is_some() || dev_reload.is_some();

    surface_card(10., t)
        .p(px(12.))
        .child(
            hstack(12.)
                .w_full()
                .items_start()
                .child(kind_tile(f.kind_icon(), true, enabled, f.failed, t))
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
                            div()
                                .pt(px(3.))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    hstack(5.)
                                        .flex_none()
                                        .pr(px(2.))
                                        .child(div().size(px(6.)).flex_none().bg(marker))
                                        .child(
                                            div()
                                                .text_size(t.text_xs)
                                                .text_color(status_color)
                                                .child(status),
                                        ),
                                )
                                .child(badge_pill(f.kind_label(loc), false, t, cx))
                                .child(badge_pill(f.origin_label(loc), false, t, cx))
                                .child(badge_pill(runtime, false, t, cx))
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
        .when(has_actions_row, |d| {
            d.child(
                hstack(6.)
                    .when_some(settings_btn, |row, btn| row.child(btn))
                    .when_some(dev_reload, |row, chip| row.child(chip)),
            )
        })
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
                .child(f.status_text.clone()),
        )
        .when(!diag_open, |d| {
            d.child(
                chip_button(
                    "plugin-detail-view-diag",
                    s_ws::plugin_view_diag_btn(loc),
                    false,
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
        rows.push(contribution_row(
            s_ws::plugin_contrib_sources_title(loc),
            s_ws::plugin_sources_desc(loc, f.source_count),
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
                ),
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
                    Capability::UiTheme | Capability::MediaSource | Capability::Secrets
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
    vstack(6.)
        .w_full()
        .child(
            hbetween(8.)
                .w_full()
                .child(section_label(s_ws::diag_title(loc), t))
                .child(
                    chip_button(
                        "plugin-detail-diag-toggle",
                        if open {
                            s_ws::collapse_btn(loc)
                        } else {
                            s_ws::expand_btn(loc)
                        },
                        open,
                        t,
                    )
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
                Button::text(
                    "plugin-detail-remove",
                    s_ws::plugin_remove_btn(loc),
                    ButtonVariant::Danger,
                    ButtonSize::Sm,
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
