//! Command Palette (`⌘P` / `Ctrl+P` / `⌘⇧P`): aggregates core commands,
//! `ResetAppearance`, themes, dynamic `source_providers()` &
//! `browsable_media_sources()`, pinned bookmarks, recent media, and plugin commands using `kit::text_field`.

use std::cell::OnceCell;
use std::hash::{Hash, Hasher};

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_app::UpdaterState;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::SidebarMode;
use iris_core::keymap;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::format_time;

use super::WindowShell;
use super::actions::{MenuPluginCommand, ShortcutTrigger, shortcut_trigger};
use super::kit::list_row::with_kb_focus_ring;
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{badge_pill, ellipsis_text, hstack, stable_ui_hash};
use super::nav::ListCursor;
use super::state::{ActiveOverlayLayer, BuiltinDialog, MenuSelection, SettingsTab};
use super::strings::actions::{action_category_label, action_search_keywords, action_title};
use super::strings::chrome;
use super::strings::presets as p_str;
use super::views::model_listener;
use crate::assets::Icon;
use crate::platform::IS_MACOS;
use crate::theme::{BUILTIN_THEMES, ThemeFonts, ThemeTokens, builtin_theme_id};

const EMPTY_QUERY_RECENT_CAP: usize = 4;

fn format_zh_prefix_label(prefix: &str, label: &str, suffix: &str) -> String {
    let trimmed = label.trim();
    let needs_space = trimmed
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric());
    if needs_space {
        format!("{prefix} {trimmed}{suffix}")
    } else {
        format!("{prefix}{trimmed}{suffix}")
    }
}

#[derive(Clone, Debug)]
enum PaletteTarget {
    Action(String),
    Host(&'static str),
    Theme(String),
    UiSize(iris_core::settings::UiSize),
    SidebarMode(SidebarMode),
    ActivatePreset(String),
    SavePreset,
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
    OpenNotes(bool),
    OpenPanel(String, String),
    Plugin(MenuPluginCommand),
    AddSource(MenuPluginCommand),
}

impl Hash for PaletteTarget {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Action(id) | Self::Theme(id) | Self::ActivatePreset(id) => id.hash(state),
            Self::Host(id) => id.hash(state),
            Self::UiSize(size) => std::mem::discriminant(size).hash(state),
            Self::SidebarMode(mode) => std::mem::discriminant(mode).hash(state),
            Self::SavePreset | Self::PinLocation => {}
            Self::BrowsePluginSource {
                plugin_id,
                source_id,
            } => (plugin_id, source_id).hash(state),
            Self::Bookmark(bookmark) => bookmark.hash(state),
            Self::RecentMedia { uri, title } => (uri, title).hash(state),
            Self::Chapter(index) => index.hash(state),
            Self::SeekSeconds(seconds) => seconds.to_bits().hash(state),
            Self::OpenNotes(media) => media.hash(state),
            Self::OpenPanel(plugin, panel) => (plugin, panel).hash(state),
            Self::Plugin(command) | Self::AddSource(command) => command.hash(state),
        }
    }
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

#[inline]
fn palette_entry_element_id(entry: &PaletteEntry) -> SharedString {
    SharedString::from(format!("pal-row:{:016x}", stable_ui_hash(&entry.target)))
}

fn palette_selected_index(
    selection: &OnceCell<MenuSelection>,
    entries: &[PaletteEntry],
    generation: u64,
) -> Option<usize> {
    // Remember even the initial highlighted result. Rebuilding the list before
    // Enter must not silently pick a different command after a plugin unload.
    let first = entries.first()?;
    let selection = selection.get_or_init(|| MenuSelection {
        id: palette_entry_element_id(first),
        generation: Some(generation),
    });
    if selection.generation != Some(generation) {
        return None;
    }
    entries
        .iter()
        .position(|entry| palette_entry_element_id(entry) == selection.id)
}

fn palette_matches_query(entry: &PaletteEntry, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let fields = [
        entry.title.as_str(),
        entry.badge.as_str(),
        entry.subtitle.as_deref().unwrap_or(""),
        entry.keywords.as_str(),
        entry.shortcut.as_deref().unwrap_or(""),
    ];
    super::fields_match_query_tokens(tokens, &fields)
}

fn sidebar_mode_entry(loc: UiLocale, current: SidebarMode) -> PaletteEntry {
    let next = current.cycled();
    PaletteEntry::new(
        loc.pick("切换侧栏视图", "Cycle Sidebar View"),
        loc.pick("工作区", "Workspace"),
        PaletteTarget::SidebarMode(next),
    )
    .sub(format!(
        "{} → {}",
        chrome::sidebar_mode_label(loc, current),
        chrome::sidebar_mode_label(loc, next)
    ))
    .kw("sidebar mode browse playlist files library sources queue 浏览 播放列表 文件 媒体库 队列 cl meitiku sjy")
}

#[derive(Clone, Copy, Debug, Default)]
struct PaletteCapabilities {
    scope: u8,
    transforms: bool,
    screenshot: bool,
    video_resize: bool,
    target_displays: usize,
}

impl PaletteCapabilities {
    fn supports(self, action: &keymap::ActionEntry) -> bool {
        if self.scope & action.scope_mask() == 0
            || shortcut_trigger(action.id) == ShortcutTrigger::Hold
        {
            return false;
        }
        match action.id {
            "open_palette" => false,
            "rotate_cw" | "rotate_ccw" | "toggle_hflip" | "toggle_vflip" => self.transforms,
            "take_screenshot" => self.screenshot,
            "fullscreen_display_1" => self.target_displays >= 1,
            "fullscreen_display_2" => self.target_displays >= 2,
            "video_window_fit"
            | "video_window_half"
            | "video_window_actual"
            | "video_window_one_half"
            | "video_window_double" => self.video_resize,
            _ => true,
        }
    }
}

fn palette_action_entry(
    loc: UiLocale,
    action: &keymap::ActionEntry,
    capabilities: PaletteCapabilities,
) -> Option<PaletteEntry> {
    let id = action.id;
    if !capabilities.supports(action) {
        return None;
    }
    Some(
        PaletteEntry::new(
            action_title(loc, id),
            action_category_label(loc, action.category),
            PaletteTarget::Action(id.into()),
        )
        .kw(format!("{id} {}", action_search_keywords(id))),
    )
}

impl WindowShell {
    fn palette_capabilities(&self, window: &Window, cx: &App) -> PaletteCapabilities {
        PaletteCapabilities {
            scope: self.shortcut_scope(),
            transforms: self.playback().can_rotate_or_flip()
                && !self.media_load_pending()
                && !self.gallery_open(),
            screenshot: self.can_take_screenshot(),
            video_resize: self.resizable_video_size(window).is_some(),
            target_displays: if crate::platform::IS_WINDOWS {
                cx.displays().len()
            } else {
                0
            },
        }
    }

    fn palette_target_available(&self, id: &str) -> bool {
        match id {
            "photo_prev" => self.can_step_photo(-1),
            "photo_next" => self.can_step_photo(1),
            "open_prev" => self.document_viewer.is_open() || self.app.can_step_media(-1),
            "open_next" => self.document_viewer.is_open() || self.app.can_step_media(1),
            "photo_advance" => {
                self.catalog_ui.slideshow.is_active()
                    || (self.photo_animated() && self.photo_ready())
                    || self.can_step_photo(1)
            }
            "toggle_favorite" => {
                self.app.current_favorite_target().is_some()
                    && self.playback_view().may_share_current_identity()
            }
            "photo_trash" => self.can_trash_photo(),
            "photo_gallery" => self.can_open_gallery() && !self.gallery_open(),
            "photo_compare" => self.photos.comparing() || self.can_compare_photos(),
            "photo_undo" => self
                .app
                .can_replay_photo_edit(iris_app::PhotoHistoryAction::Undo),
            "photo_redo" => self
                .app
                .can_replay_photo_edit(iris_app::PhotoHistoryAction::Redo),
            "toggle_filmstrip" => self.photo_filmstrip_available(),
            "toggle_slideshow" => self.catalog_ui.slideshow.is_active() || self.can_step_photo(1),
            "photo_reject" => self.photo_interactive() && self.app.can_cull_photos(),
            id if keymap::PHOTO_RATING_ACTIONS.contains(&id) => {
                self.photo_interactive() && self.app.can_access_photo_annotations()
            }
            "fit_image" | "zoom_in" | "zoom_out" | "toggle_image_size"
                if self.shortcut_scope() == keymap::SCOPE_IMAGE =>
            {
                self.photo_interactive()
            }
            _ => true,
        }
    }

    fn live_key(&self, id: &str) -> Option<String> {
        self.key_hint(id).map(|s| s.to_string())
    }

    /// High-frequency daily actions plus bindable core actions, followed by low-frequency
    /// maintenance & emergency recovery entries (which still match immediately when searching).
    fn builtin_palette_entries(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Vec<PaletteEntry>, Vec<PaletteEntry>) {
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
        let capabilities = self.palette_capabilities(window, cx);
        let action_entry = |action: &keymap::ActionEntry| {
            palette_action_entry(loc, action, capabilities)
                .filter(|_| self.palette_target_available(action.id))
                .map(|entry| entry.keys(self.live_key(action.id)))
        };

        let mut primary = Vec::with_capacity(72);
        primary.extend(
            ["open_file", "open_folder"]
                .into_iter()
                .filter_map(keymap::find_action)
                .filter_map(action_entry),
        );
        let item = |title: &str, badge: &str, kw: &str, target: PaletteTarget| {
            PaletteEntry::new(title, badge, target).kw(kw)
        };
        let ws = loc.pick("工作区", "Workspace");
        primary.extend([
            item(
                chrome::open_stream_label(loc),
                loc.pick("网络", "Network"),
                &format!("open_url {}", action_search_keywords("open_url")),
                PaletteTarget::Action("open_url".into()),
            )
            .sub(loc.pick(
                "原生直连播放 HTTP / HTTPS 视频、HLS 或远程照片",
                "Play HTTP/HTTPS video, HLS streams, or remote photos directly",
            ))
            .keys(self.live_key("open_url")),
            item(
                loc.pick("打开文件目录面板", "Open Files Panel"),
                ws,
                "files directory browse 文件目录 浏览",
                PaletteTarget::SidebarMode(SidebarMode::Browse),
            ),
            item(
                loc.pick("打开播放列表面板", "Open Playlist Panel"),
                ws,
                "playlist queue 播放列表 队列",
                PaletteTarget::SidebarMode(SidebarMode::Playlist),
            ),
            item(
                loc.pick("打开笔记", "Open Notes"),
                ws,
                "notes markdown 随手记 视频学习",
                PaletteTarget::OpenNotes(false),
            ),
            item(
                loc.pick("打开当前媒体笔记", "Open Current Media Notes"),
                ws,
                "notes markdown 时间笔记 视频学习",
                PaletteTarget::OpenNotes(true),
            ),
            sidebar_mode_entry(loc, self.catalog().sidebar_mode()),
            item(
                loc.pick(
                    "书签：固定当前目录到常驻书签",
                    "Bookmark: Pin Current Folder",
                ),
                loc.pick("书签", "Bookmark"),
                "pin bookmark sq shuqian",
                PaletteTarget::PinLocation,
            ),
            item(
                p_str::palette_save_preset_title(loc),
                p_str::preset_shortcut_badge(loc),
                "preset save workspace mode ys yushe baocun",
                PaletteTarget::SavePreset,
            )
            .sub(p_str::palette_save_preset_sub(loc)),
        ]);

        primary.extend(
            keymap::actions()
                .iter()
                .filter(|a| !matches!(a.id, "open_file" | "open_folder" | "open_url"))
                .filter_map(action_entry),
        );

        let queue_badge = loc.pick("队列", "Queue");
        let marker_badge = loc.pick("标记", "Marker");
        for (id, badge, sub) in [
            (
                "import_playlist",
                queue_badge,
                loc.pick(
                    "安全解析本地 .m3u / .m3u8 文件并加入播放队列",
                    "Safely parse local .m3u/.m3u8 files into the play queue",
                ),
            ),
            (
                "export_playlist",
                queue_badge,
                loc.pick(
                    "将当前播放队列导出为通用 .m3u8 播放列表",
                    "Export the current play queue as a standard .m3u8 playlist",
                ),
            ),
            (
                "copy_markers_markdown",
                marker_badge,
                loc.pick(
                    "将当前媒体的时间标记与章节格式化为 Markdown 并复制",
                    "Copy current media time markers and chapters as Markdown",
                ),
            ),
            (
                "copy_markers_ffmetadata",
                marker_badge,
                loc.pick(
                    "将当前媒体的时间标记与章节导出为 FFmpeg FFmetadata 并复制",
                    "Copy current media time markers and chapters as FFmetadata",
                ),
            ),
        ] {
            primary.push(
                item(
                    action_title(loc, id),
                    badge,
                    &format!("{id} {}", action_search_keywords(id)),
                    PaletteTarget::Action(id.into()),
                )
                .sub(sub),
            );
        }

        let plugin_badge = loc.pick("插件", "Plugin");
        primary.extend([
            item(
                loc.pick("管理快捷键方案与按键录制…", "Manage Shortcuts & Keymap…"),
                loc.pick("设置", "Settings"),
                "shortcuts keymap kjj kuaijiejian",
                Host("shortcuts"),
            ),
            item(
                loc.pick("管理插件…", "Manage Plugins…"),
                plugin_badge,
                "plugins manage cj chajian",
                Host("plugins"),
            ),
        ]);

        #[cfg(feature = "devtools")]
        let devtools_entries = [item(
            loc.pick("开发工具：模拟场景与工作台诊断面板", "Devtools: Mock Scenario & Workbench Inspector"),
            loc.pick("开发工具", "Devtools"),
            "devtools mock scenario rtl inspector debug 模拟 场景 诊断",
            Host("toggle_devtools_mock_panel"),
        )
        .sub(loc.pick(
            "注入确定性播放/RTL/语言/视口/主题预览状态并检查隔离字体与布局诊断",
            "Inject deterministic playback/RTL/locale/viewport/theme mock states and inspect workbench diagnostics",
        ))];
        #[cfg(not(feature = "devtools"))]
        let devtools_entries: [PaletteEntry; 0] = [];

        let maintenance: Vec<PaletteEntry> = [
            item(
                loc.pick("检查客户端更新", "Check for App Updates"),
                loc.pick("更新", "Update"),
                "update release version gx gengxin",
                Host("check_updates"),
            )
            .sub(update_sub),
            item(
                loc.pick("从 GitHub 安装插件…", "Install Plugin from GitHub…"),
                plugin_badge,
                "install github plugin az chajian",
                Host("install_github_plugin"),
            )
            .sub(loc.pick(
                "输入 npm 风格简写（owner/repo、#tag）或 GitHub 链接安装社区插件",
                "Install a community plugin by owner/repo, #tag, or GitHub URL",
            )),
            item(
                loc.pick("检查 GitHub 插件更新", "Check GitHub Plugin Updates"),
                plugin_badge,
                "plugin update github gx chajian",
                Host("check_plugin_updates"),
            )
            .sub(loc.pick(
                "巡检全部从 GitHub 安装且未锁版本的插件是否有新版本",
                "Check all unpinned GitHub-installed plugins for updates",
            )),
            item(
                &reset_title,
                loc.pick("安全", "Safety"),
                "reset appearance theme restore huifu waiguan",
                PaletteTarget::Action("reset_appearance".into()),
            )
            .sub(loc.pick(
                "一键停用异常外观插件、恢复标题栏与默认石墨配色",
                "Disable theme plugins and restore the titlebar and default Graphite theme",
            )),
        ]
        .into_iter()
        .chain(devtools_entries)
        .collect();

        (primary, maintenance)
    }

    /// Context-first live entries (recent media, bookmarks, connected sources, chapters,
    /// time markers) surfaced at the top on empty query, plus secondary dynamic entries
    /// (source providers, themes, plugin commands) appended after primary commands.
    fn dynamic_palette_entries(
        &self,
        top_context: &mut Vec<PaletteEntry>,
        secondary_dynamic: &mut Vec<PaletteEntry>,
        has_query: bool,
    ) {
        let loc = self.ui_locale();
        let active_tag = loc.pick(" [当前]", " [Active]");

        let recent_limit = if has_query {
            usize::MAX
        } else {
            EMPTY_QUERY_RECENT_CAP
        };
        for item in self.app.browse_home_recent_items(recent_limit) {
            let sub = match &item.uri {
                MediaUri::Local(p) => p.display().to_string(),
                other => other.to_uri_string(),
            };
            let title = match loc {
                UiLocale::ZhHans => format!("最近：{}", item.display_name),
                UiLocale::En => format!("Recent: {}", item.display_name),
            };
            top_context.push(
                PaletteEntry::new(
                    title,
                    loc.pick("最近", "Recent"),
                    PaletteTarget::RecentMedia {
                        uri: item.uri,
                        title: item.title,
                    },
                )
                .sub(sub)
                .kw("recent history zj zuijin lishi"),
            );
        }

        let bookmark_limit = if has_query { usize::MAX } else { 4 };
        for bm in self.catalog().bookmarks().iter().take(bookmark_limit) {
            let title = match loc {
                UiLocale::ZhHans => format!("书签：打开 {}", bm.name),
                UiLocale::En => format!("Bookmark: Open {}", bm.name),
            };
            let sub = match &bm.uri {
                MediaUri::Local(p) => p.display().to_string(),
                other => other.to_uri_string(),
            };
            top_context.push(
                PaletteEntry::new(
                    title,
                    loc.pick("书签", "Bookmark"),
                    PaletteTarget::Bookmark(bm.clone()),
                )
                .sub(sub)
                .kw("bookmark sq shuqian"),
            );
        }

        let source_limit = if has_query { usize::MAX } else { 4 };
        for src in self
            .plugins()
            .browsable_media_sources()
            .into_iter()
            .take(source_limit)
        {
            let title = match loc {
                UiLocale::ZhHans => format!("媒体库：浏览 {} · {}", src.plugin_name, src.name),
                UiLocale::En => format!("Library: Browse {} · {}", src.plugin_name, src.name),
            };
            let mut entry = PaletteEntry::new(
                title,
                src.plugin_name,
                PaletteTarget::BrowsePluginSource {
                    plugin_id: src.plugin_id.to_owned(),
                    source_id: src.id.to_owned(),
                },
            )
            .kw(format!(
                "library source {} {} meitiku sjy",
                src.plugin_id, src.id
            ));
            entry.subtitle = src.subtitle.map(str::to_owned);
            top_context.push(entry);
        }

        let pb = self.playback_view();
        let chapter_dest = if has_query {
            &mut *top_context
        } else {
            &mut *secondary_dynamic
        };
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
            chapter_dest.push(
                PaletteEntry::new(
                    title,
                    loc.pick("章节", "Chapter"),
                    PaletteTarget::Chapter(ix),
                )
                .sub(ts)
                .kw(format!("chapter zhangjie ch {}", ix + 1)),
            );
        }
        if let Some(cur_uri) = self.app.visible_annotation_uri()
            && let Some(ann) = self.catalog().store().annotations(&cur_uri)
        {
            let mut markers: Vec<_> = ann.markers.values().collect();
            markers.sort_by(|a, b| {
                a.position_ms
                    .cmp(&b.position_ms)
                    .then_with(|| a.id.cmp(&b.id))
            });
            let marker_dest = if has_query {
                &mut *top_context
            } else {
                &mut *secondary_dynamic
            };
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
                marker_dest.push(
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

        if !self.plugins().is_safe_mode() && self.app.active_custom_workbench().is_none() {
            for (pid, name, panel) in self.plugins().window().panel_specs() {
                secondary_dynamic.push(
                    PaletteEntry::new(
                        panel.title.clone(),
                        name,
                        PaletteTarget::OpenPanel(pid.into(), panel.id.clone()),
                    )
                    .kw(format!("panel 面板 {pid} {}", panel.id)),
                );
            }
        }
        for (pid, pname, cmd) in self.plugins().window().commands() {
            let Some((command, binding)) = self.menu_plugin_command(pid, &cmd.id) else {
                continue;
            };
            let bound = binding.map(|key| key.to_string());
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
            let mut entry =
                PaletteEntry::new(cmd.title.clone(), pname, PaletteTarget::Plugin(command))
                    .keys(bound)
                    .kw(format!("plugin {pid} {}", cmd.id));
            entry.subtitle = subtitle;
            secondary_dynamic.push(entry);
        }

        for (pid, spec) in self.plugins().window().source_providers() {
            let Some((command, binding)) = self.menu_plugin_command(&pid, &spec.add_command_id)
            else {
                continue;
            };
            let title = match loc {
                UiLocale::ZhHans => format_zh_prefix_label("媒体库：添加", &spec.label, "…"),
                UiLocale::En => format!("Library: Add {}…", spec.label),
            };
            secondary_dynamic.push(
                PaletteEntry::new(
                    title,
                    loc.pick("媒体库", "Library"),
                    PaletteTarget::AddSource(command),
                )
                .keys(binding.map(|key| key.to_string()))
                .kw("library source provider add meitiku sjy"),
            );
        }

        for preset in self.app.all_presets() {
            if !self.shortcut_target_available(&format!("preset:{}", preset.id)) {
                continue;
            }
            let active = self.settings().active_preset == preset.id;
            let name = p_str::preset_display_name(loc, &preset);
            let desc = p_str::preset_display_description(loc, &preset);
            let badge = p_str::preset_origin_badge(loc, &preset.origin);
            let bound = self.live_key(&format!("preset:{}", preset.id));
            let mut entry = PaletteEntry::new(
                p_str::palette_preset_title(loc, &name, active),
                badge,
                PaletteTarget::ActivatePreset(preset.id.clone()),
            )
            .keys(bound)
            .kw(format!(
                "preset workspace mode ys yushe moshi {}",
                preset.id
            ));
            if !desc.trim().is_empty() {
                entry = entry.sub(desc);
            }
            secondary_dynamic.push(entry);
        }

        for size in iris_core::settings::UiSize::ALL {
            let cur = if self.settings().ui_size == size {
                active_tag
            } else {
                ""
            };
            secondary_dynamic.push(PaletteEntry::new(
                format!("{}{cur}", p_str::ui_size_label(size, loc)),
                "",
                PaletteTarget::UiSize(size),
            ));
        }
        for th in BUILTIN_THEMES {
            let cur = if builtin_theme_id(&self.settings().theme_id) == Some(th.id) {
                active_tag
            } else {
                ""
            };
            let tname = th.display_name(loc);
            let title = match loc {
                UiLocale::ZhHans => format!("主题：切换到 {tname}{cur}"),
                UiLocale::En => format!("Theme: Switch to {tname}{cur}"),
            };
            secondary_dynamic.push(
                PaletteEntry::new(
                    title,
                    loc.pick("主题", "Theme"),
                    PaletteTarget::Theme(th.id.to_string()),
                )
                .sub(th.display_description(loc))
                .kw(format!("theme {} zt zhuti", th.id)),
            );
        }

        for opt in self.plugins().selectable_plugin_themes() {
            let cur = if self.settings().theme_id.eq_ignore_ascii_case(&opt.theme_id) {
                active_tag
            } else {
                ""
            };
            let title = match loc {
                UiLocale::ZhHans => format!("插件主题：切换到 {}{cur}", opt.display_name),
                UiLocale::En => format!("Plugin Theme: Switch to {}{cur}", opt.display_name),
            };
            let sub = match loc {
                UiLocale::ZhHans => format!("由插件 {} 提供的界面外观", opt.plugin_id),
                UiLocale::En => format!("Appearance provided by plugin {}", opt.plugin_id),
            };
            secondary_dynamic.push(
                PaletteEntry::new(
                    title,
                    loc.pick("主题", "Theme"),
                    PaletteTarget::Theme(opt.theme_id),
                )
                .sub(sub)
                .kw(format!("plugin theme {} zt zhuti", opt.plugin_id)),
            );
        }
    }

    fn palette_entries(&self, window: &Window, cx: &App) -> Vec<PaletteEntry> {
        let tokens: Vec<String> = self
            .text_inputs
            .palette_input
            .text()
            .split_whitespace()
            .map(str::to_lowercase)
            .filter(|s| !s.is_empty())
            .collect();
        let (primary_builtins, maintenance) = self.builtin_palette_entries(window, cx);
        let mut top_context = Vec::new();
        let mut secondary_dynamic = Vec::new();
        self.dynamic_palette_entries(&mut top_context, &mut secondary_dynamic, !tokens.is_empty());

        let mut entries = Vec::with_capacity(
            top_context.len()
                + primary_builtins.len()
                + secondary_dynamic.len()
                + maintenance.len()
                + 1,
        );
        let loc = self.ui_locale();
        if let UpdaterState::ReadyToRestart {
            info, replacement, ..
        } = self.app.updater_state()
            && replacement.can_replace_in_place()
        {
            let title = match loc {
                UiLocale::ZhHans => format!("立即重启并更新至 Iris v{}", info.version),
                UiLocale::En => format!("Restart and Update to Iris v{}", info.version),
            };
            entries.push(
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

        entries.extend(top_context);
        entries.extend(primary_builtins);
        entries.extend(secondary_dynamic);
        entries.extend(maintenance);

        if !tokens.is_empty() {
            entries.retain(|e| palette_matches_query(e, &tokens));
        }
        entries
    }

    pub(in crate::ui) fn move_palette_selection(
        &mut self,
        delta: isize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.palette_entries(window, cx);
        let generation = self.playback().load_generation();
        let cur = palette_selected_index(&self.overlays.palette_selection, &entries, generation);
        let Some(next) = ListCursor::move_by(cur, delta, entries.len()) else {
            return;
        };
        self.overlays.palette_selection = OnceCell::from(MenuSelection {
            id: palette_entry_element_id(&entries[next]),
            generation: Some(generation),
        });
        self.overlays.palette_scroll.scroll_to_item(next);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn execute_palette_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_palette_selection(self.overlays.palette_selection.clone(), window, cx);
    }

    fn run_palette_selection(
        &mut self,
        selection: OnceCell<MenuSelection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.top_overlay_layer() != Some(ActiveOverlayLayer::Palette) {
            return;
        }
        let mut entries = self.palette_entries(window, cx);
        let Some(index) =
            palette_selected_index(&selection, &entries, self.playback().load_generation())
        else {
            return;
        };
        let target = entries.swap_remove(index).target;
        self.overlays
            .close_palette_with_inputs(&mut self.text_inputs);
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);

        match target {
            PaletteTarget::Action(action_id) => {
                if keymap::find_action(&action_id).is_none_or(|action| {
                    self.palette_capabilities(window, cx).supports(action)
                        && self.palette_target_available(action.id)
                }) {
                    self.dispatch_action_id(&action_id, window, cx);
                }
            }
            PaletteTarget::SidebarMode(mode) => self.set_sidebar_mode(mode, cx),
            PaletteTarget::Host(id) => match id {
                "shortcuts" => {
                    self.open_settings_tab(Some(SettingsTab::Shortcuts), Some(window), cx);
                    self.notify_ui(cx);
                }
                "plugins" => {
                    self.open_settings_tab(Some(SettingsTab::Plugins), Some(window), cx);
                    self.notify_ui(cx);
                }
                "check_updates" => self.trigger_manual_update_check(cx),
                "apply_update" => self.apply_ready_update_and_restart(cx),
                "install_github_plugin" => {
                    if let Some(spec) = self.plugins().is_github_installing() {
                        let loc = self.ui_locale();
                        let msg = match loc {
                            UiLocale::ZhHans => format!("正在从 GitHub 安装插件：{spec}"),
                            UiLocale::En => {
                                format!("Already installing plugin from GitHub: {spec}")
                            }
                        };
                        self.show_toast(msg, cx);
                    } else {
                        self.open_builtin_dialog(BuiltinDialog::InstallGithubPlugin, window, cx);
                    }
                }
                "check_plugin_updates" => {
                    self.trigger_github_plugin_update_check(None, cx);
                }
                #[cfg(feature = "devtools")]
                "toggle_devtools_mock_panel" => {
                    self.toggle_devtools_mock_panel(cx);
                }
                _ => {}
            },
            PaletteTarget::UiSize(size) => {
                let changes = self.app.workbench_mut().set_ui_size(size);
                self.apply_workbench_changes(changes, Some(window), cx);
            }
            PaletteTarget::Theme(id) => {
                self.select_theme_id(&id, Some(window), cx);
            }
            PaletteTarget::ActivatePreset(id) => {
                self.activate_preset(&id, Some(window), cx);
            }
            PaletteTarget::SavePreset => {
                self.open_save_preset_dialog(window, cx);
            }
            PaletteTarget::BrowsePluginSource {
                plugin_id,
                source_id,
            } => {
                self.browse_plugin_source(&plugin_id, &source_id, None, None, None, cx);
            }
            PaletteTarget::Bookmark(bm) => self.open_bookmark(&bm, cx),
            PaletteTarget::RecentMedia { uri, title } => {
                let wid = self.window_id;
                cx.defer(move |cx| {
                    super::window_manager::WindowManager::route_open_media_uri_from_window(
                        wid,
                        iris_app::OpenOrigin::InAppExplicit,
                        uri,
                        title,
                        cx,
                    );
                });
            }
            PaletteTarget::PinLocation => self.pin_current_location(cx),
            PaletteTarget::Chapter(ix) => {
                let out = self.app.select_chapter(ix);
                self.apply_playback_action(out, cx);
            }
            PaletteTarget::SeekSeconds(secs) => {
                let out = self.app.seek_absolute(secs);
                self.apply_playback_action(out, cx);
            }
            PaletteTarget::OpenNotes(media) => self.open_notes(media, cx),
            PaletteTarget::OpenPanel(pid, panel) => self.open_panel(&pid, &panel, cx),
            PaletteTarget::Plugin(command) | PaletteTarget::AddSource(command) => {
                self.invoke_menu_plugin_command(command, window, cx);
            }
        }
        self.reconcile_input_focus(window, cx);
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
    let mono_font = ThemeFonts::of(cx).mono;
    let entries = m.palette_entries(window, cx);
    let generation = m.playback().load_generation();
    let active_ix = palette_selected_index(&m.overlays.palette_selection, &entries, generation);
    let scroll_handle = m.overlays.palette_scroll.clone();
    let viewport = window.viewport_size();
    let scrim_top = m.modal_scrim_top(t);
    let avail_h = (f32::from(viewport.height) - f32::from(scrim_top)).max(0.);
    let margin = 12.;
    let scale = t.ui_scale.max(1.0);
    let top = (avail_h * 0.08).clamp(margin, 56.);
    let width = (f32::from(viewport.width) - 2. * margin).clamp(0., (560. * scale).round());
    let height = (avail_h - top - margin).clamp(0., (440. * scale).round());

    div()
        .id("palette-backdrop")
        .absolute()
        .top(scrim_top)
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .justify_center()
        .pt(px(top))
        .bg(t.scrim)
        .occlude()
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, w, cx| {
                this.overlays
                    .close_palette_with_inputs(&mut this.text_inputs);
                this.reconcile_input_focus(w, cx);
                this.touch_dock_if_visible(cx);
                this.wake_cursor(cx);
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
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
                        .w_full()
                        .flex_none()
                        .min_h(px((f32::from(t.control_h_md) + 12.).max(40.)))
                        .px(px(6.))
                        .py(px(3.))
                        .flex()
                        .items_center()
                        .bg(t.window_bg)
                        .border_b_1()
                        .border_color(t.line)
                        .child(
                            div().flex_1().min_w(px(0.)).child(render_text_field(
                                model,
                                TextFieldSpec {
                                    id: "palette-search".into(),
                                    kind: TextFieldKind::Palette,
                                    placeholder: loc
                                        .pick(
                                            "输入命令、最近媒体、书签、主题或插件动作…",
                                            "Type a command, recent item, bookmark, theme, or plugin action…",
                                        )
                                        .into(),
                                    height: px((f32::from(t.control_h_md) + 6.).max(34.)),
                                    leading_icon: Some(Icon::Command),
                                    borderless: true,
                                },
                                Some(window),
                                cx,
                            )),
                        ),
                )
                .child(
                    div()
                        .id("palette-list")
                        .w_full()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll_handle)
                        .p(px(6.))
                        .pb(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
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
                            let row_id = palette_entry_element_id(&entry);
                            let selection = MenuSelection { id: row_id.clone(), generation: Some(generation) };
                            let row = with_kb_focus_ring(
                                div()
                                    .id(row_id)
                                    .w_full()
                                    .px(px(10.))
                                    .py(px(7.))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(10.))
                                    .rounded(t.radius_sm)
                                    .cursor_pointer()
                                    .when(!selected, |d| d.hover(|s| s.bg(t.hover))),
                                selected,
                                t,
                            );
                            row.when(selected, |d| d.bg(t.selected))
                                .on_click(model_listener(model, move |this, _, w, cx| {
                                    this.run_palette_selection(OnceCell::from(selection.clone()), w, cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .child(
                                            hstack(0.).w_full().child(
                                                ellipsis_text(entry.title)
                                                    .flex_1()
                                                    .text_size(t.text_md)
                                                    .text_color(t.text),
                                            ),
                                        )
                                        .when_some(entry.subtitle, |d, sub| {
                                            d.child(
                                                hstack(0.).w_full().child(
                                                    ellipsis_text(sub)
                                                        .flex_1()
                                                        .text_size(t.text_xs)
                                                        .text_color(t.text_dim),
                                                ),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            badge_pill(entry.badge, selected, t, cx)
                                                .when(selected, |d| d.bg(t.panel)),
                                        )
                                        .when_some(entry.shortcut, |d, key| {
                                            d.child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .font_family(mono_font.clone())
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
    use super::*;

    #[test]
    fn sidebar_entry_shows_the_selected_destination_and_keeps_legacy_aliases() {
        use SidebarMode::{Browse, Playlist};

        for (loc, current, target, transition) in [
            (UiLocale::ZhHans, Browse, Playlist, "浏览 → 播放列表"),
            (UiLocale::ZhHans, Playlist, Browse, "播放列表 → 浏览"),
            (UiLocale::En, Browse, Playlist, "Browse → Playlist"),
            (UiLocale::En, Playlist, Browse, "Playlist → Browse"),
        ] {
            let entry = sidebar_mode_entry(loc, current);
            assert_eq!(entry.title, loc.pick("切换侧栏视图", "Cycle Sidebar View"));
            assert_eq!(entry.subtitle.as_deref(), Some(transition));
            assert!(matches!(entry.target, PaletteTarget::SidebarMode(mode) if mode == target));
            for alias in ["files", "library", "queue", "媒体库", "队列"] {
                assert!(palette_matches_query(&entry, &[alias.into()]));
            }
            assert!(!palette_matches_query(&entry, &["plugins".into()]));
            assert!(!palette_matches_query(&entry, &["插件".into()]));
        }
    }

    #[test]
    fn palette_offers_transforms_only_for_visual_media_and_ui_size_for_all_media() {
        let audio = super::PaletteCapabilities {
            scope: keymap::SCOPE_AUDIO,
            ..Default::default()
        };
        let photo = super::PaletteCapabilities {
            scope: keymap::SCOPE_IMAGE,
            transforms: true,
            ..Default::default()
        };
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            for id in ["rotate_cw", "rotate_ccw", "toggle_hflip", "toggle_vflip"] {
                let action = keymap::find_action(id).unwrap();
                assert!(palette_action_entry(loc, action, audio).is_none());
                let entry = palette_action_entry(loc, action, photo).unwrap();
                assert!(matches!(entry.target, PaletteTarget::Action(target) if target == id));
            }
            for (id, zh, en) in [
                ("ui_size_up", "界面 放大", "ui zoom larger"),
                ("ui_size_down", "界面 缩小", "ui zoom smaller"),
                ("ui_size_reset", "界面 重置", "ui zoom default"),
            ] {
                let action = keymap::find_action(id).unwrap();
                let entry = palette_action_entry(loc, action, audio).unwrap();
                for query in [zh, en] {
                    let tokens = query
                        .split_whitespace()
                        .map(str::to_lowercase)
                        .collect::<Vec<_>>();
                    assert!(palette_matches_query(&entry, &tokens), "{id} {query}");
                }
                assert!(matches!(entry.target, PaletteTarget::Action(target) if target == id));
            }
        }
    }

    #[test]
    fn palette_rechecks_hold_only_commands_media_targets_and_displays() {
        for scope in [
            keymap::SCOPE_IDLE,
            keymap::SCOPE_DOCUMENT,
            keymap::SCOPE_AUDIO,
            keymap::SCOPE_VIDEO,
            keymap::SCOPE_IMAGE,
        ] {
            let capabilities = PaletteCapabilities {
                scope,
                ..Default::default()
            };
            for entry in keymap::actions() {
                let shown = palette_action_entry(UiLocale::En, entry, capabilities).is_some();
                if entry.scope_mask() & scope == 0
                    || matches!(
                        entry.id,
                        "photo_peek"
                            | "hold_speed_boost"
                            | "open_palette"
                            | "take_screenshot"
                            | "fullscreen_display_1"
                            | "fullscreen_display_2"
                            | "rotate_cw"
                            | "rotate_ccw"
                            | "toggle_hflip"
                            | "toggle_vflip"
                    )
                    || entry.id.starts_with("video_window_")
                {
                    assert!(!shown, "{} {scope}", entry.id);
                } else {
                    assert!(shown, "{} {scope}", entry.id);
                }
            }
            for displays in 0..=2 {
                let available = PaletteCapabilities {
                    video_resize: scope == keymap::SCOPE_VIDEO,
                    screenshot: matches!(scope, keymap::SCOPE_IMAGE | keymap::SCOPE_VIDEO),
                    target_displays: displays,
                    ..capabilities
                };
                let shows = |id| available.supports(keymap::find_action(id).unwrap());
                assert_eq!(shows("fullscreen_display_1"), displays >= 1);
                assert_eq!(shows("fullscreen_display_2"), displays >= 2);
                assert_eq!(
                    shows("take_screenshot"),
                    matches!(scope, keymap::SCOPE_IMAGE | keymap::SCOPE_VIDEO)
                );
                for action in keymap::actions()
                    .iter()
                    .filter(|a| a.id.starts_with("video_window_"))
                {
                    assert_eq!(shows(action.id), scope == keymap::SCOPE_VIDEO);
                }
                for id in [
                    "cycle_sub",
                    "sub_delay_back",
                    "sub_delay_forward",
                    "sub_delay_reset",
                    "load_subtitle",
                    "sub_seek_prev",
                    "sub_seek_next",
                ] {
                    assert_eq!(shows(id), scope == keymap::SCOPE_VIDEO);
                }
            }
        }
    }

    #[test]
    fn palette_cursor_tracks_the_command_and_rejects_changed_media_or_installations() {
        let command = |installation| {
            PaletteEntry::new(
                "Plugin",
                "Demo",
                PaletteTarget::Plugin(MenuPluginCommand::new("demo", "run", installation)),
            )
        };
        let open = PaletteEntry::new("Open", "Host", PaletteTarget::Action("open_file".into()));
        let old = command("first");
        let mut selected = OnceCell::new();
        assert_eq!(palette_selected_index(&selected, &[], 4), None);
        assert_eq!(
            palette_selected_index(&selected, std::slice::from_ref(&old), 4),
            Some(0)
        );
        assert_eq!(
            palette_selected_index(&selected, &[open.clone(), old.clone()], 4),
            Some(1)
        );
        assert_eq!(
            palette_selected_index(&selected, &[old.clone(), open.clone()], 4),
            Some(0)
        );
        assert_eq!(palette_selected_index(&selected, &[open], 4), None);
        assert_eq!(
            palette_selected_index(&selected, &[command("replacement")], 4),
            None
        );
        assert_eq!(palette_selected_index(&selected, &[old], 5), None);
        selected.take(); // Editing the search query highlights its first result.
        assert_eq!(
            palette_selected_index(&selected, &[command("replacement")], 5),
            Some(0)
        );
    }

    #[test]
    fn palette_row_ids_follow_targets_when_filtering_reorders_entries() {
        let first = PaletteEntry::new("Open", "Host", PaletteTarget::Action("open_file".into()));
        let second = PaletteEntry::new(
            "Close",
            "Host",
            PaletteTarget::Action("close_window".into()),
        );
        assert_ne!(
            palette_entry_element_id(&first),
            palette_entry_element_id(&second)
        );
        let relabeled = PaletteEntry::new("打开", "Host", first.target.clone());
        assert_eq!(
            palette_entry_element_id(&first),
            palette_entry_element_id(&relabeled)
        );
    }

    #[test]
    fn palette_ids_keep_private_targets_opaque_and_distinct() {
        let id = |target| {
            let row = palette_entry_element_id(&PaletteEntry::new("row", "badge", target));
            let key = row.strip_prefix("pal-row:").unwrap();
            assert_eq!(key.len(), 16);
            assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));
            row
        };
        let media = |token: &str| PaletteTarget::RecentMedia {
            uri: MediaUri::HttpUrl(format!("https://private.invalid/stream?token={token}")),
            title: Some("private title".into()),
        };
        assert_ne!(id(media("one")), id(media("two")));
        let command = MenuPluginCommand::new("private-plugin", "run", "installation");
        let plugin = id(PaletteTarget::Plugin(command.clone()));
        assert_ne!(plugin, id(PaletteTarget::AddSource(command)));
        assert_ne!(
            plugin,
            id(PaletteTarget::Plugin(MenuPluginCommand::new(
                "other-plugin",
                "run",
                "installation"
            )))
        );
        assert_ne!(
            id(PaletteTarget::SeekSeconds(0.0625)),
            id(PaletteTarget::SeekSeconds(0.125))
        );
    }

    #[test]
    fn zero_alloc_query_matcher_handles_ascii_cjk_unicode_and_multi_field_tokens() {
        use super::super::{contains_lowercased_needle, fields_match_query_tokens};

        assert!(contains_lowercased_needle("Volume Up", "volume"));
        assert!(contains_lowercased_needle("主题：Graphite", "graphite"));
        assert!(!contains_lowercased_needle("Graphite", "obsidian"));
        assert!(contains_lowercased_needle("切换快捷键设置", "快捷键"));
        assert!(!contains_lowercased_needle("ascii only", "中文"));
        assert!(contains_lowercased_needle("Café Studio", "café"));
        assert!(!contains_lowercased_needle("Café Studio", "thé"));
        // Unicode titlecase (`Lt`), dotted capital I (`İ`), and Kelvin sign (`K`) parity.
        assert!(contains_lowercased_needle("ǅep", "ǆep"));
        assert!(contains_lowercased_needle("ᾈδης", "ᾀδης"));
        assert!(contains_lowercased_needle("İstanbul", "i"));
        assert!(contains_lowercased_needle("İstanbul", "\u{0307}"));
        assert!(contains_lowercased_needle("İstanbul", "i\u{0307}stanbul"));
        assert!(contains_lowercased_needle("300K", "300k"));
        assert!(!contains_lowercased_needle("300K", "300m"));

        let tokens =
            |q: &str| -> Vec<String> { q.split_whitespace().map(str::to_lowercase).collect() };
        let fields = ["主题：切换到 Graphite", "Theme", "zhuti graphite", "⌘⇧T"];
        assert!(fields_match_query_tokens(
            &tokens("theme graphite"),
            &fields
        ));
        assert!(fields_match_query_tokens(&tokens("切换 ⌘⇧t"), &fields));
        assert!(!fields_match_query_tokens(
            &tokens("theme missing"),
            &fields
        ));
    }
}
