//! Command Palette (`⌘P` / `Ctrl+P` / `⌘⇧P`): aggregates core commands,
//! `ResetAppearance`, workspace presets, themes, dynamic `source_providers()` &
//! `media_sources()`, pinned bookmarks, and plugin commands using `kit::text_field`.

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::UpdaterState;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::keymap;
use iris_core::preset::PresetCaptureScope;

use super::WindowShell;
use super::actions::{ClearAbLoop, CycleAbLoop};
use super::actions::{
    CycleAspect, CyclePreset, OpenFile, RefreshDirectory, RotateCw, TakeScreenshot,
    ToggleDirectory, ToggleInfo, ToggleLoop, ToggleMute, TogglePause, ToggleSearch,
};
use super::kit::badge_pill;
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::state::{BuiltinDialog, SettingsTab};
use super::views::{DirtyRegions, model_listener};
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{BUILTIN_THEMES, FONT_MONO, ThemeTokens};

#[derive(Clone, Debug)]
enum PaletteTarget {
    Host(&'static str),
    ResetAppearance,
    Preset(String),
    SavePreset,
    Theme(&'static str),
    OpenUrl,
    BrowsePluginSource {
        plugin_id: String,
        source_id: String,
    },
    Bookmark(PinnedBookmark),
    PinLocation,
    Plugin {
        plugin_id: String,
        command_id: String,
    },
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    title: String,
    subtitle: Option<String>,
    badge: String,
    shortcut: Option<String>,
    target: PaletteTarget,
}

impl PaletteEntry {
    fn new(title: impl Into<String>, badge: impl Into<String>, target: PaletteTarget) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            badge: badge.into(),
            shortcut: None,
            target,
        }
    }

    fn sub(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    fn keys(mut self, shortcut: Option<String>) -> Self {
        self.shortcut = shortcut;
        self
    }
}

fn palette_selected_index(palette_index: usize, entry_count: usize) -> Option<usize> {
    (entry_count > 0).then(|| palette_index.min(entry_count - 1))
}

impl WindowShell {
    fn live_key(&self, id: &str) -> Option<String> {
        self.key_hint(id).map(|s| s.to_string())
    }

    /// A keymap action routed to a host target, titled and badged like its shortcut row.
    fn action_entry(&self, id: &str, badge: &str, target: &'static str) -> PaletteEntry {
        use super::strings::actions::action_title;
        PaletteEntry::new(action_title(id), badge, PaletteTarget::Host(target))
            .keys(self.live_key(id))
    }

    /// Fixed host entries, in display order.
    fn builtin_palette_entries(&self) -> Vec<PaletteEntry> {
        use super::strings::chrome;
        use PaletteTarget::Host;
        vec![
            self.action_entry("open_file", "内核", "open"),
            PaletteEntry::new(chrome::OPEN_STREAM_LABEL, "网络", PaletteTarget::OpenUrl)
                .sub("原生直连播放 HTTP / HTTPS 视频、HLS 或远程照片")
                .keys(self.live_key("open_url")),
            PaletteEntry::new(
                format!(
                    "{}（清除无边框与插件主题覆盖）",
                    chrome::RESET_APPEARANCE_LABEL
                ),
                "安全",
                PaletteTarget::ResetAppearance,
            )
            .sub("一键停用异常外观插件、恢复标题栏与默认石墨配色"),
            PaletteEntry::new("检查客户端更新", "更新", Host("check_updates")).sub(format!(
                "当前版本 v{} · 从 GitHub Releases 检查并准备最新正式版",
                env!("CARGO_PKG_VERSION")
            )),
            PaletteEntry::new("从 GitHub 安装插件…", "插件", Host("install_github_plugin"))
                .sub("输入 npm 风格简写（owner/repo、#tag）或 GitHub 链接安装社区插件"),
            PaletteEntry::new("检查 GitHub 插件更新", "插件", Host("check_plugin_updates"))
                .sub("巡检全部从 GitHub 安装且未锁版本的插件是否有新版本"),
            self.action_entry("toggle_pause", "内核", "toggle_pause"),
            self.action_entry("toggle_mute", "内核", "toggle_mute"),
            self.action_entry("toggle_loop", "内核", "toggle_loop"),
            self.action_entry("cycle_ab_loop", "内核", "cycle_ab_loop"),
            self.action_entry("clear_ab_loop", "内核", "clear_ab_loop"),
            self.action_entry("cycle_aspect", "内核", "cycle_aspect"),
            self.action_entry("rotate_cw", "内核", "rotate_cw"),
            self.action_entry("take_screenshot", "内核", "screenshot"),
            PaletteEntry::new(chrome::MEDIA_INFO_LABEL, "内核", Host("info"))
                .keys(self.live_key("toggle_info")),
            PaletteEntry::new(
                "切换侧栏视图（目录 / 数据源 / 队列 / 插件）",
                "工作区",
                Host("toggle_sidebar_mode"),
            )
            .sub(format!(
                "当前侧栏视图：{}",
                super::strings::presets::sidebar_mode_label(self.catalog().sidebar_mode())
            )),
            self.action_entry("toggle_directory", "工作区", "toggle_directory"),
            self.action_entry("toggle_search", "内核", "search"),
            self.action_entry("refresh_directory", "内核", "refresh"),
            self.action_entry("cycle_preset", "预设", "cycle_preset"),
            PaletteEntry::new(
                "预设：将当前状态保存为新预设…",
                "预设",
                PaletteTarget::SavePreset,
            )
            .sub("保存当前窗口布局、主题、播放策略与插件组合"),
            PaletteEntry::new(
                "书签：固定当前目录到常驻书签",
                "书签",
                PaletteTarget::PinLocation,
            ),
            self.action_entry("open_settings", "内核", "settings"),
            PaletteEntry::new("管理快捷键方案与按键录制…", "设置", Host("shortcuts")),
            PaletteEntry::new("管理插件…", "插件", Host("plugins")),
        ]
    }

    /// Entries derived from live state: plugin sources, presets, themes, bookmarks
    /// and plugin commands, appended after the built-ins.
    fn dynamic_palette_entries(&self, entries: &mut Vec<PaletteEntry>) {
        for (pid, spec) in self.plugins().source_providers() {
            entries.push(PaletteEntry::new(
                format!("数据源：添加{}…", spec.label),
                "数据源",
                PaletteTarget::Plugin {
                    plugin_id: pid,
                    command_id: spec.add_command_id,
                },
            ));
        }

        for preset in self.presets().list() {
            let cur = if self.settings().active_preset == preset.id {
                " [当前]"
            } else {
                ""
            };
            let desc = super::strings::presets::preset_description(preset);
            let mut entry = PaletteEntry::new(
                format!(
                    "预设：切换到 {}{cur}",
                    super::strings::presets::preset_name(preset)
                ),
                "预设",
                PaletteTarget::Preset(preset.id.clone()),
            )
            .keys(self.live_key(&format!("preset:{}", preset.id)));
            entry.subtitle = (!desc.is_empty()).then(|| desc.to_string());
            entries.push(entry);
        }

        for th in BUILTIN_THEMES {
            let cur = if self.settings().theme_id.eq_ignore_ascii_case(th.id) {
                " [当前]"
            } else {
                ""
            };
            entries.push(
                PaletteEntry::new(
                    format!("主题：切换到 {}{cur}", th.name),
                    "主题",
                    PaletteTarget::Theme(th.id),
                )
                .sub(th.description),
            );
        }

        for (pid, pname, src) in self.plugins().media_sources() {
            let mut entry = PaletteEntry::new(
                format!("数据源：浏览 {} · {}", pname, src.name),
                pname,
                PaletteTarget::BrowsePluginSource {
                    plugin_id: pid.to_string(),
                    source_id: src.id.clone(),
                },
            );
            entry.subtitle = src.subtitle.clone();
            entries.push(entry);
        }

        for bm in self.catalog().bookmarks() {
            entries.push(
                PaletteEntry::new(
                    format!("书签：打开 {}", bm.name),
                    "书签",
                    PaletteTarget::Bookmark(bm.clone()),
                )
                .sub(bm.uri.to_uri_string()),
            );
        }

        for (pid, pname, cmd) in self.plugins().commands() {
            let shortcut = self
                .live_key(&format!("plugin:{pid}:{}", cmd.id))
                .or_else(|| {
                    cmd.shortcut_hint
                        .as_deref()
                        .map(|s| keymap::format_keystroke_display(s, IS_MACOS))
                });
            let mut entry = PaletteEntry::new(
                cmd.title.clone(),
                pname,
                PaletteTarget::Plugin {
                    plugin_id: pid.to_string(),
                    command_id: cmd.id.clone(),
                },
            )
            .keys(shortcut);
            entry.subtitle = cmd.subtitle.clone();
            entries.push(entry);
        }
    }

    fn palette_entries(&self) -> Vec<PaletteEntry> {
        let mut entries = self.builtin_palette_entries();

        if let UpdaterState::ReadyToRestart {
            info,
            can_replace_in_place: true,
            ..
        } = self.app.updater_state()
        {
            entries.insert(
                0,
                PaletteEntry::new(
                    format!("立即重启并更新至 Iris v{}", info.version),
                    "更新",
                    PaletteTarget::Host("apply_update"),
                )
                .sub("新版本已完成 SHA-256 校验，立即原地替换并重新启动"),
            );
        }

        self.dynamic_palette_entries(&mut entries);

        let q = self.text_inputs.palette_input.text().trim().to_lowercase();
        if !q.is_empty() {
            entries.retain(|e| {
                e.title.to_lowercase().contains(&q)
                    || e.badge.to_lowercase().contains(&q)
                    || e.subtitle
                        .as_ref()
                        .is_some_and(|s| s.to_lowercase().contains(&q))
            });
        }
        entries
    }

    pub(in crate::ui) fn move_palette_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.palette_entries().len();
        let Some(cur) = palette_selected_index(self.overlays.palette_index, len) else {
            return;
        };
        let next = (cur as isize + delta).rem_euclid(len as isize) as usize;
        self.overlays.palette_index = next;
        self.overlays.palette_scroll.scroll_to_item(next);
        self.notify_root(cx);
    }

    pub(in crate::ui) fn execute_palette_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.palette_entries();
        if let Some(entry) = palette_selected_index(self.overlays.palette_index, entries.len())
            .and_then(|ix| entries.get(ix))
            .cloned()
        {
            self.run_palette_target(entry.target, window, cx);
        }
    }

    fn run_palette_target(
        &mut self,
        target: PaletteTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.palette_open = false;
        self.text_inputs.palette_input.clear();
        self.focus.focus(window);
        self.notify_regions(
            DirtyRegions {
                root: true,
                dock: true,
                ..DirtyRegions::NONE
            },
            cx,
        );

        match target {
            PaletteTarget::Host(id) => match id {
                "open" => self.open_file(&OpenFile, window, cx),
                "toggle_pause" => self.toggle_pause(&TogglePause, window, cx),
                "toggle_mute" => self.toggle_mute(&ToggleMute, window, cx),
                "toggle_loop" => self.toggle_loop(&ToggleLoop, window, cx),
                "cycle_ab_loop" => self.cycle_ab_loop(&CycleAbLoop, window, cx),
                "clear_ab_loop" => self.clear_ab_loop(&ClearAbLoop, window, cx),
                "cycle_aspect" => self.cycle_aspect(&CycleAspect, window, cx),
                "rotate_cw" => self.rotate_cw(&RotateCw, window, cx),
                "screenshot" => self.take_screenshot(&TakeScreenshot, window, cx),
                "info" => self.toggle_info(&ToggleInfo, window, cx),
                "toggle_sidebar_mode" => {
                    let next = self.app.cycle_sidebar_mode();
                    self.set_sidebar_mode(next, cx);
                }
                "toggle_directory" => self.toggle_directory(&ToggleDirectory, window, cx),
                "search" => self.toggle_search(&ToggleSearch, window, cx),
                "refresh" => self.refresh_directory(&RefreshDirectory, window, cx),
                "cycle_preset" => self.cycle_preset_action(&CyclePreset, window, cx),
                "settings" => {
                    self.overlays.open_settings(None);
                    self.notify_regions(
                        DirtyRegions {
                            root: true,
                            settings: true,
                            dock: true,
                            ..DirtyRegions::NONE
                        },
                        cx,
                    );
                }
                "shortcuts" => {
                    self.overlays.open_settings(Some(SettingsTab::Shortcuts));
                    self.notify_regions(
                        DirtyRegions {
                            root: true,
                            settings: true,
                            dock: true,
                            ..DirtyRegions::NONE
                        },
                        cx,
                    );
                }
                "plugins" => {
                    self.overlays.open_settings(Some(SettingsTab::Plugins));
                    self.notify_regions(
                        DirtyRegions {
                            root: true,
                            settings: true,
                            dock: true,
                            ..DirtyRegions::NONE
                        },
                        cx,
                    );
                }
                "check_updates" => self.trigger_manual_update_check(cx),
                "apply_update" => self.apply_ready_update_and_restart(cx),
                "install_github_plugin" => {
                    self.open_builtin_dialog(BuiltinDialog::InstallGithubPlugin, window, cx);
                }
                "check_plugin_updates" => {
                    self.trigger_github_plugin_update_check(None, cx);
                }
                _ => {}
            },
            PaletteTarget::ResetAppearance => self.reset_appearance(window, cx),
            PaletteTarget::Preset(id) => self.activate_preset(&id, window, cx),
            PaletteTarget::SavePreset => self.open_builtin_dialog(
                BuiltinDialog::SavePreset {
                    scope: PresetCaptureScope::default(),
                },
                window,
                cx,
            ),
            PaletteTarget::Theme(id) => {
                let wb = self.app.set_theme_id(id);
                let regions = self.apply_workbench_changes(wb, Some(window), cx);
                self.notify_regions(regions, cx);
            }
            PaletteTarget::OpenUrl => {
                self.open_builtin_dialog(BuiltinDialog::OpenUrl, window, cx);
            }
            PaletteTarget::BrowsePluginSource {
                plugin_id,
                source_id,
            } => {
                self.browse_plugin_source(&plugin_id, &source_id, None, None, None, cx);
            }
            PaletteTarget::Bookmark(bm) => self.open_bookmark(&bm, cx),
            PaletteTarget::PinLocation => self.pin_current_location(cx),
            PaletteTarget::Plugin {
                plugin_id,
                command_id,
            } => {
                self.invoke_plugin_command(&plugin_id, &command_id, window, cx);
            }
        }
    }
}

pub(super) fn render_command_palette(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let entries = m.palette_entries();
    let active_ix = palette_selected_index(m.overlays.palette_index, entries.len());
    let scroll_handle = m.overlays.palette_scroll.clone();
    let viewport = window.viewport_size();
    let margin = 12.;
    let top = (f32::from(viewport.height) * 0.1).clamp(margin, 64.);
    let width = (f32::from(viewport.width) - 2. * margin).clamp(0., 540.);
    let height = (f32::from(viewport.height) - top - margin).clamp(0., 420.);

    div()
        .id("palette-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .justify_center()
        .pt(px(top))
        .bg(t.scrim)
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, w, cx| {
                this.overlays.palette_open = false;
                this.text_inputs.palette_input.clear();
                this.focus.focus(w);
                cx.stop_propagation();
                this.notify_regions(
                    DirtyRegions {
                        root: true,
                        dock: true,
                        ..DirtyRegions::NONE
                    },
                    cx,
                );
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id("palette-box")
                .w(px(width))
                .max_h(px(height))
                .flex()
                .flex_col()
                .rounded(t.radius_lg)
                .overflow_hidden()
                .bg(t.panel)
                .border_1()
                .border_color(t.line_strong)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex_none()
                        .min_h(px((f32::from(t.control_h_md) + 12.).max(40.)))
                        .px(px(6.))
                        .py(px(3.))
                        .flex()
                        .items_center()
                        .bg(t.window_bg)
                        .border_b_1()
                        .border_color(t.line)
                        .child(render_text_field(
                            model,
                            TextFieldSpec {
                                id: "palette-search".into(),
                                kind: TextFieldKind::Palette,
                                placeholder: "输入命令、工作区预设、数据源或插件动作…".into(),
                                height: px((f32::from(t.control_h_md) + 6.).max(34.)),
                                leading_icon: Some(Icon::Command),
                                borderless: true,
                            },
                            Some(window),
                            cx,
                        )),
                )
                .child(
                    div()
                        .id("palette-list")
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle)
                        .p(px(6.))
                        .flex()
                        .flex_col()
                        .when(entries.is_empty(), |d| {
                            d.child(
                                div()
                                    .p(px(14.))
                                    .text_size(t.text_md)
                                    .text_color(t.text_faint)
                                    .child("没有匹配的命令"),
                            )
                        })
                        .children(entries.into_iter().enumerate().map(|(ix, entry)| {
                            let selected = Some(ix) == active_ix;
                            let target = entry.target;
                            div()
                                .id(("pal-row", ix))
                                .px(px(10.))
                                .py(px(7.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .rounded(t.radius_sm)
                                .cursor_pointer()
                                .when(selected, |d| d.bg(t.selected))
                                .when(!selected, |d| d.hover(|s| s.bg(t.hover)))
                                .on_click(model_listener(model, move |this, _, w, cx| {
                                    this.run_palette_target(target.clone(), w, cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(t.text_md)
                                                .text_color(t.text)
                                                .child(entry.title),
                                        )
                                        .when_some(entry.subtitle, |d, sub| {
                                            d.child(
                                                div()
                                                    .truncate()
                                                    .text_size(t.text_xs)
                                                    .text_color(t.text_dim)
                                                    .child(sub),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(badge_pill(entry.badge, selected, t))
                                        .when_some(entry.shortcut, |d, key| {
                                            d.child(
                                                div()
                                                    .font_family(FONT_MONO)
                                                    .text_size(t.text_xs)
                                                    .text_color(t.text_dim)
                                                    .child(key),
                                            )
                                        }),
                                )
                        })),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::palette_selected_index;

    #[test]
    fn palette_executes_highlighted_clamped_entry_when_list_shrinks() {
        assert_eq!(palette_selected_index(0, 0), None);
        assert_eq!(palette_selected_index(5, 0), None);
        assert_eq!(palette_selected_index(1, 4), Some(1));
        assert_eq!(palette_selected_index(10, 3), Some(2));
        assert_eq!(palette_selected_index(3, 3), Some(2));
    }
}
