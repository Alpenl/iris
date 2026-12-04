//! Command Palette (`⌘P` / `Ctrl+P` / `⌘⇧P`): aggregates core commands,
//! `ResetAppearance`, workspace presets, themes, dynamic `source_providers()` &
//! `media_sources()`, pinned bookmarks, and plugin commands using `kit::text_field`.

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::v2::Capability;
use iris_app::UpdaterState;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::keymap;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;
use iris_core::preset::PresetCaptureScope;

use super::WindowShell;
use super::kit::badge_pill;
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::state::{BuiltinDialog, SettingsTab};
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{BUILTIN_THEMES, FONT_MONO, ThemeTokens};

#[derive(Clone, Debug)]
enum PaletteTarget {
    Action(String),
    Host(&'static str),
    ResetAppearance,
    Preset(String),
    SavePreset,
    Theme(String),
    OpenUrl,
    BrowsePluginSource {
        plugin_id: String,
        source_id: String,
    },
    Bookmark(PinnedBookmark),
    RecentMedia {
        uri: MediaUri,
        title: Option<String>,
    },
    PinLocation,
    Chapter(usize),
    SeekSeconds(f64),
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
    keywords: String,
    target: PaletteTarget,
}

impl PaletteEntry {
    fn new(title: impl Into<String>, badge: impl Into<String>, target: PaletteTarget) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            badge: badge.into(),
            shortcut: None,
            keywords: String::new(),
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

    fn kw(mut self, keywords: impl Into<String>) -> Self {
        self.keywords = keywords.into();
        self
    }
}

fn palette_selected_index(palette_index: usize, entry_count: usize) -> Option<usize> {
    (entry_count > 0).then(|| palette_index.min(entry_count - 1))
}

fn palette_matches_query(entry: &PaletteEntry, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {} {}",
        entry.title.to_lowercase(),
        entry.badge.to_lowercase(),
        entry.subtitle.as_deref().unwrap_or("").to_lowercase(),
        entry.keywords.to_lowercase(),
        entry.shortcut.as_deref().unwrap_or("").to_lowercase(),
    );
    tokens.iter().all(|tok| hay.contains(tok))
}

impl WindowShell {
    fn live_key(&self, id: &str) -> Option<String> {
        self.key_hint(id).map(|s| s.to_string())
    }

    /// Fixed host entries plus every bindable core action from `keymap::actions()`.
    fn builtin_palette_entries(&self) -> Vec<PaletteEntry> {
        use super::strings::actions::{
            action_category_label, action_search_keywords, action_title,
        };
        use super::strings::chrome;
        use PaletteTarget::Host;

        let loc = self.ui_locale();
        let reset_title = match loc {
            UiLocale::ZhHans => format!(
                "{}（清除无边框与插件主题覆盖）",
                chrome::reset_appearance_label(loc)
            ),
            UiLocale::En => format!(
                "{} (Clear frameless & plugin theme overrides)",
                chrome::reset_appearance_label(loc)
            ),
        };
        let update_sub = match loc {
            UiLocale::ZhHans => format!(
                "当前版本 v{} · 从 GitHub Releases 检查并准备最新正式版",
                env!("CARGO_PKG_VERSION")
            ),
            UiLocale::En => format!(
                "Current v{} · Check GitHub Releases for the latest release",
                env!("CARGO_PKG_VERSION")
            ),
        };
        let sb_cur =
            super::strings::presets::sidebar_mode_label(loc, self.catalog().sidebar_mode());
        let sb_sub = match loc {
            UiLocale::ZhHans => format!("当前侧栏视图：{sb_cur}"),
            UiLocale::En => format!("Current sidebar view: {sb_cur}"),
        };
        let mut entries = vec![
            PaletteEntry::new(
                chrome::open_stream_label(loc),
                loc.pick("网络", "Network"),
                PaletteTarget::OpenUrl,
            )
            .sub(loc.pick(
                "原生直连播放 HTTP / HTTPS 视频、HLS 或远程照片",
                "Play HTTP/HTTPS video, HLS streams, or remote photos directly",
            ))
            .keys(self.live_key("open_url"))
            .kw(format!("open_url {}", action_search_keywords("open_url"))),
            PaletteEntry::new(
                reset_title,
                loc.pick("安全", "Safety"),
                PaletteTarget::ResetAppearance,
            )
            .sub(loc.pick(
                "一键停用异常外观插件、恢复标题栏与默认石墨配色",
                "Disable theme plugins and restore the titlebar and default Graphite theme",
            ))
            .kw("reset appearance theme restore huifu waiguan"),
            PaletteEntry::new(
                loc.pick("检查客户端更新", "Check for App Updates"),
                loc.pick("更新", "Update"),
                Host("check_updates"),
            )
            .sub(update_sub)
            .kw("update release version gx gengxin"),
            PaletteEntry::new(
                loc.pick("从 GitHub 安装插件…", "Install Plugin from GitHub…"),
                loc.pick("插件", "Plugin"),
                Host("install_github_plugin"),
            )
            .sub(loc.pick(
                "输入 npm 风格简写（owner/repo、#tag）或 GitHub 链接安装社区插件",
                "Install a community plugin by owner/repo, #tag, or GitHub URL",
            ))
            .kw("install github plugin az chajian"),
            PaletteEntry::new(
                loc.pick("检查 GitHub 插件更新", "Check GitHub Plugin Updates"),
                loc.pick("插件", "Plugin"),
                Host("check_plugin_updates"),
            )
            .sub(loc.pick(
                "巡检全部从 GitHub 安装且未锁版本的插件是否有新版本",
                "Check all unpinned GitHub-installed plugins for updates",
            ))
            .kw("plugin update github gx chajian"),
            PaletteEntry::new(
                loc.pick(
                    "切换侧栏视图（目录 / 数据源 / 队列 / 插件）",
                    "Cycle Sidebar View (Files / Sources / Queue / Plugins)",
                ),
                loc.pick("工作区", "Workspace"),
                Host("toggle_sidebar_mode"),
            )
            .sub(sb_sub)
            .kw("sidebar mode files sources queue plugins cl"),
            PaletteEntry::new(
                loc.pick(
                    "预设：将当前状态保存为新预设…",
                    "Preset: Save Current State…",
                ),
                loc.pick("预设", "Preset"),
                PaletteTarget::SavePreset,
            )
            .sub(loc.pick(
                "保存当前窗口布局、主题、播放策略与插件组合",
                "Save current layout, theme, playback policy, and plugins",
            ))
            .kw("save preset bc yushe"),
            PaletteEntry::new(
                loc.pick(
                    "书签：固定当前目录到常驻书签",
                    "Bookmark: Pin Current Folder",
                ),
                loc.pick("书签", "Bookmark"),
                PaletteTarget::PinLocation,
            )
            .kw("pin bookmark sq shuqian"),
            PaletteEntry::new(
                loc.pick("管理快捷键方案与按键录制…", "Manage Shortcuts & Keymap…"),
                loc.pick("设置", "Settings"),
                Host("shortcuts"),
            )
            .kw("shortcuts keymap kjj kuaijiejian"),
            PaletteEntry::new(
                loc.pick("管理插件…", "Manage Plugins…"),
                loc.pick("插件", "Plugin"),
                Host("plugins"),
            )
            .kw("plugins manage cj chajian"),
        ];

        for (id, badge, sub) in [
            (
                "import_playlist",
                loc.pick("队列", "Queue"),
                loc.pick(
                    "安全解析本地 .m3u / .m3u8 文件并加入播放队列",
                    "Safely parse local .m3u/.m3u8 files into the play queue",
                ),
            ),
            (
                "export_playlist",
                loc.pick("队列", "Queue"),
                loc.pick(
                    "将当前播放队列导出为通用 .m3u8 播放列表",
                    "Export the current play queue as a standard .m3u8 playlist",
                ),
            ),
            (
                "copy_markers_markdown",
                loc.pick("标记", "Marker"),
                loc.pick(
                    "将当前媒体的时间标记与章节格式化为 Markdown 并复制",
                    "Copy current media time markers and chapters as Markdown",
                ),
            ),
            (
                "copy_markers_ffmetadata",
                loc.pick("标记", "Marker"),
                loc.pick(
                    "将当前媒体的时间标记与章节导出为 FFmpeg FFmetadata 并复制",
                    "Copy current media time markers and chapters as FFmetadata",
                ),
            ),
        ] {
            entries.push(
                PaletteEntry::new(
                    action_title(loc, id),
                    badge,
                    PaletteTarget::Action(id.into()),
                )
                .sub(sub)
                .kw(format!("{id} {}", action_search_keywords(id))),
            );
        }

        for action in keymap::actions() {
            if matches!(action.id, "open_url" | "open_palette") {
                continue;
            }
            entries.push(
                PaletteEntry::new(
                    action_title(loc, action.id),
                    action_category_label(loc, action.category),
                    PaletteTarget::Action(action.id.to_string()),
                )
                .keys(self.live_key(action.id))
                .kw(format!(
                    "{} {}",
                    action.id,
                    action_search_keywords(action.id)
                )),
            );
        }

        entries
    }

    /// Entries derived from live state: plugin sources, presets, themes, bookmarks
    /// and plugin commands, appended after the built-ins.
    fn dynamic_palette_entries(&self, entries: &mut Vec<PaletteEntry>) {
        let loc = self.ui_locale();
        let active_tag = loc.pick(" [当前]", " [Active]");
        let pb = self.playback_view();
        for (ix, ch) in pb.state().chapters.iter().enumerate() {
            let ts = format_time(ch.time);
            let ch_name = if ch.title.trim().is_empty() {
                match loc {
                    UiLocale::ZhHans => format!("第 {} 章", ix + 1),
                    UiLocale::En => format!("Chapter {}", ix + 1),
                }
            } else {
                ch.title.clone()
            };
            let title = match loc {
                UiLocale::ZhHans => format!("章节：{ch_name} ({ts})"),
                UiLocale::En => format!("Chapter: {ch_name} ({ts})"),
            };
            entries.push(
                PaletteEntry::new(
                    title,
                    loc.pick("章节", "Chapter"),
                    PaletteTarget::Chapter(ix),
                )
                .sub(ts)
                .kw(format!("chapter zhangjie ch {}", ix + 1)),
            );
        }
        if let Some(cur_uri) = pb.current_media_uri()
            && let Some(ann) = self.catalog().store().annotations(&cur_uri)
        {
            let mut markers: Vec<_> = ann.markers.values().collect();
            markers.sort_by(|a, b| {
                a.position_ms
                    .cmp(&b.position_ms)
                    .then_with(|| a.id.cmp(&b.id))
            });
            for marker in markers {
                let secs = marker.position_ms as f64 / 1000.0;
                let ts = format_time(secs);
                let label = if marker.label.trim().is_empty() {
                    marker.id.as_str()
                } else {
                    marker.label.as_str()
                };
                let title = match loc {
                    UiLocale::ZhHans => format!("标记：{label} ({ts})"),
                    UiLocale::En => format!("Marker: {label} ({ts})"),
                };
                entries.push(
                    PaletteEntry::new(
                        title,
                        loc.pick("标记", "Marker"),
                        PaletteTarget::SeekSeconds(secs),
                    )
                    .sub(ts)
                    .kw("marker bookmark time biaoji mk"),
                );
            }
        }
        for (pid, spec) in self.plugins().source_providers() {
            let title = match loc {
                UiLocale::ZhHans => format!("数据源：添加{}…", spec.label),
                UiLocale::En => format!("Source: Add {}…", spec.label),
            };
            entries.push(
                PaletteEntry::new(
                    title,
                    loc.pick("数据源", "Source"),
                    PaletteTarget::Plugin {
                        plugin_id: pid,
                        command_id: spec.add_command_id,
                    },
                )
                .kw("source provider add sjy"),
            );
        }

        for preset in self.presets().list() {
            let cur = if self.settings().active_preset == preset.id {
                active_tag
            } else {
                ""
            };
            let pname = super::strings::presets::preset_name(loc, preset);
            let desc = super::strings::presets::preset_description(loc, preset);
            let title = match loc {
                UiLocale::ZhHans => format!("预设：切换到 {pname}{cur}"),
                UiLocale::En => format!("Preset: Switch to {pname}{cur}"),
            };
            let mut entry = PaletteEntry::new(
                title,
                loc.pick("预设", "Preset"),
                PaletteTarget::Preset(preset.id.clone()),
            )
            .keys(self.live_key(&format!("preset:{}", preset.id)))
            .kw(format!("preset {} ys yushe", preset.id));
            entry.subtitle = (!desc.is_empty()).then(|| desc.to_string());
            entries.push(entry);
        }

        for th in BUILTIN_THEMES {
            let cur = if self.settings().theme_id.eq_ignore_ascii_case(th.id) {
                active_tag
            } else {
                ""
            };
            let tname = th.display_name(loc);
            let title = match loc {
                UiLocale::ZhHans => format!("主题：切换到 {tname}{cur}"),
                UiLocale::En => format!("Theme: Switch to {tname}{cur}"),
            };
            entries.push(
                PaletteEntry::new(
                    title,
                    loc.pick("主题", "Theme"),
                    PaletteTarget::Theme(th.id.to_string()),
                )
                .sub(th.display_description(loc))
                .kw(format!("theme {} zt zhuti", th.id)),
            );
        }

        for info in self.plugins().list() {
            if !info.enabled {
                continue;
            }
            let manifest = info
                .binding
                .as_ref()
                .map(|b| b.manifest.as_ref())
                .or(info.manifest.as_deref());
            let grants_theme = info
                .installed
                .as_ref()
                .or_else(|| info.binding.as_ref().map(|b| &b.installed))
                .is_some_and(|ins| ins.grants.contains(&Capability::UiTheme));
            if !(manifest.is_some_and(|m| m.theme.is_some() || m.chrome.is_some()) || grants_theme)
            {
                continue;
            }
            let target_id = format!("plugin:{}", info.id);
            let cur = if self.settings().theme_id.eq_ignore_ascii_case(&target_id) {
                active_tag
            } else {
                ""
            };
            let name = manifest.map_or_else(|| info.id.clone(), |m| m.name.clone());
            let title = match loc {
                UiLocale::ZhHans => format!("插件主题：切换到 {name}{cur}"),
                UiLocale::En => format!("Plugin Theme: Switch to {name}{cur}"),
            };
            let sub = match loc {
                UiLocale::ZhHans => format!("由插件 {} 提供的界面外观", info.id),
                UiLocale::En => format!("Appearance provided by plugin {}", info.id),
            };
            entries.push(
                PaletteEntry::new(
                    title,
                    loc.pick("主题", "Theme"),
                    PaletteTarget::Theme(target_id),
                )
                .sub(sub)
                .kw(format!("plugin theme {} zt zhuti", info.id)),
            );
        }

        for (pid, pname, src) in self.plugins().media_sources() {
            let title = match loc {
                UiLocale::ZhHans => format!("数据源：浏览 {} · {}", pname, src.name),
                UiLocale::En => format!("Source: Browse {} · {}", pname, src.name),
            };
            let mut entry = PaletteEntry::new(
                title,
                pname,
                PaletteTarget::BrowsePluginSource {
                    plugin_id: pid.to_string(),
                    source_id: src.id.clone(),
                },
            )
            .kw(format!("source {pid} {} sjy", src.id));
            entry.subtitle = src.subtitle.clone();
            entries.push(entry);
        }

        for bm in self.catalog().bookmarks() {
            let title = match loc {
                UiLocale::ZhHans => format!("书签：打开 {}", bm.name),
                UiLocale::En => format!("Bookmark: Open {}", bm.name),
            };
            entries.push(
                PaletteEntry::new(
                    title,
                    loc.pick("书签", "Bookmark"),
                    PaletteTarget::Bookmark(bm.clone()),
                )
                .sub(bm.uri.to_uri_string())
                .kw("bookmark sq shuqian"),
            );
        }

        let store = self.catalog().store();
        for uri in store.recent() {
            let sub = match uri {
                MediaUri::Local(p) => p.display().to_string(),
                other => other.to_uri_string(),
            };
            let name = store.recent_display_name(uri);
            let title = match loc {
                UiLocale::ZhHans => format!("最近：{name}"),
                UiLocale::En => format!("Recent: {name}"),
            };
            entries.push(
                PaletteEntry::new(
                    title,
                    loc.pick("最近", "Recent"),
                    PaletteTarget::RecentMedia {
                        uri: uri.clone(),
                        title: store.recent_title(uri).map(str::to_owned),
                    },
                )
                .sub(sub)
                .kw("recent history zj zuijin lishi"),
            );
        }

        for (pid, pname, cmd) in self.plugins().commands() {
            let bound = self.live_key(&format!("plugin:{pid}:{}", cmd.id));
            let hint_note = if bound.is_none() {
                cmd.shortcut_hint.as_deref().and_then(|s| {
                    let disp = keymap::format_keystroke_display(s, IS_MACOS);
                    (!disp.is_empty()).then(|| match loc {
                        UiLocale::ZhHans => format!("未绑定（建议 {disp}）"),
                        UiLocale::En => format!("Unbound (suggested {disp})"),
                    })
                })
            } else {
                None
            };
            let subtitle = match (cmd.subtitle.as_deref(), hint_note.as_deref()) {
                (Some(sub), Some(note)) => Some(format!("{sub} · {note}")),
                (Some(sub), None) => Some(sub.to_string()),
                (None, Some(note)) => Some(note.to_string()),
                (None, None) => None,
            };
            let mut entry = PaletteEntry::new(
                cmd.title.clone(),
                pname,
                PaletteTarget::Plugin {
                    plugin_id: pid.to_string(),
                    command_id: cmd.id.clone(),
                },
            )
            .keys(bound)
            .kw(format!("plugin {pid} {}", cmd.id));
            entry.subtitle = subtitle;
            entries.push(entry);
        }
    }

    fn palette_entries(&self) -> Vec<PaletteEntry> {
        let mut entries = self.builtin_palette_entries();

        let loc = self.ui_locale();
        if let UpdaterState::ReadyToRestart {
            info,
            can_replace_in_place: true,
            ..
        } = self.app.updater_state()
        {
            let title = match loc {
                UiLocale::ZhHans => format!("立即重启并更新至 Iris v{}", info.version),
                UiLocale::En => format!("Restart and Update to Iris v{}", info.version),
            };
            entries.insert(
                0,
                PaletteEntry::new(
                    title,
                    loc.pick("更新", "Update"),
                    PaletteTarget::Host("apply_update"),
                )
                .sub(loc.pick(
                    "新版本已完成 SHA-256 校验，立即原地替换并重新启动",
                    "SHA-256 verified — replace in place and relaunch now",
                ))
                .kw("update restart gx"),
            );
        }

        self.dynamic_palette_entries(&mut entries);

        let tokens: Vec<String> = self
            .text_inputs
            .palette_input
            .text()
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|s| !s.is_empty())
            .collect();
        if !tokens.is_empty() {
            entries.retain(|e| palette_matches_query(e, &tokens));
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
        self.notify_ui(cx);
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
        self.notify_ui(cx);

        match target {
            PaletteTarget::Action(action_id) => {
                self.dispatch_action_id(&action_id, window, cx);
            }
            PaletteTarget::Host(id) => match id {
                "toggle_sidebar_mode" => {
                    let next = self.app.cycle_sidebar_mode();
                    self.set_sidebar_mode(next, cx);
                }
                "shortcuts" => {
                    self.overlays.open_settings(Some(SettingsTab::Shortcuts));
                    self.notify_ui(cx);
                }
                "plugins" => {
                    self.overlays.open_settings(Some(SettingsTab::Plugins));
                    self.notify_ui(cx);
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
                let wb = self.app.workbench_mut().set_theme_id(&id);
                self.apply_workbench_changes(wb, Some(window), cx);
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
            PaletteTarget::RecentMedia { uri, title } => self.open_media_uri(&uri, title, cx),
            PaletteTarget::PinLocation => self.pin_current_location(cx),
            PaletteTarget::Chapter(ix) => {
                let out = self.app.playback_mut().select_chapter(ix);
                self.apply_playback_action(out, cx);
            }
            PaletteTarget::SeekSeconds(secs) => {
                let out = self.app.playback_mut().seek_absolute(secs);
                self.apply_playback_action(out, cx);
            }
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
    let loc = m.ui_locale();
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
                this.notify_ui(cx);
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
                                placeholder: loc
                                    .pick(
                                        "输入命令、工作区预设、数据源或插件动作…",
                                        "Type a command, preset, source, or plugin action…",
                                    )
                                    .into(),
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
                                    .child(loc.pick("没有匹配的命令", "No matching commands")),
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
