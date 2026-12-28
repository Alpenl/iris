//! Command Palette (`⌘P` / `Ctrl+P` / `⌘⇧P`): aggregates core commands,
//! `ResetAppearance`, themes, dynamic `source_providers()` &
//! `browsable_media_sources()`, pinned bookmarks, recent media, and plugin commands using `kit::text_field`.

use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, Context, ElementId, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, list, prelude::FluentBuilder, px,
};
use iris_app::UpdaterState;
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::SidebarMode;
use iris_core::keymap;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::{Chapter, format_time};
use iris_core::store::Annotations;

use super::actions::{ContentIntent, MenuPluginCommand, ShortcutTrigger, shortcut_trigger};
use super::kit::list_row::{reveal_menu_row, sync_menu_rows, with_kb_focus_ring};
use super::kit::text_field::{TextFieldKind, TextFieldSpec, render_text_field};
use super::kit::{IconSize, ellipsis_text, icon, stable_element_id};
use super::nav::ListCursor;
use super::state::{ActiveOverlayLayer, BuiltinDialog, ChapterTarget, SettingsTab};
use super::strings::actions::{action_category_label, action_search_keywords, action_title};
use super::strings::chrome;
use super::strings::presets as p_str;
use super::views::model_listener;
use super::{SearchQuery, WindowShell};
use crate::assets::Icon;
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

#[derive(Clone, Debug, Hash)]
enum PaletteTarget {
    Action(&'static str),
    Control(&'static str, ElementId),
    Host(&'static str),
    Theme(String),
    UiSize(iris_core::settings::UiSize),
    SidebarMode(SidebarMode),
    ActivatePreset(String),
    SavePreset,
    BrowsePluginSource {
        plugin_id: String,
        installation: String,
        source_id: String,
    },
    Bookmark(PinnedBookmark),
    RecentMedia {
        uri: MediaUri,
        title: Option<String>,
    },
    PinLocation(u64),
    Workbench(String, String),
    ExportPhotos(u64),
    Chapter(ChapterTarget),
    Marker {
        id: String,
        position_ms: u64,
    },
    OpenNotes(bool),
    OpenPanel(String, String, String),
    Plugin(MenuPluginCommand),
}

#[derive(Clone, Debug)]
struct PaletteEntry {
    title: String,
    subtitle: Option<String>,
    active: bool,
    badge: String,
    shortcut: Option<String>,
    keywords: String,
    target: PaletteTarget,
}

impl PaletteEntry {
    // GPUI carries pointer-down state over a repaint by element ID. The
    // keyboard cursor and the pressed row must follow the very same target.
    fn element_id(&self, generation: u64) -> ElementId {
        stable_element_id("pal-row", (generation, &self.target))
    }

    fn matches(&self, query: &mut SearchQuery) -> bool {
        query.matches([
            self.title.as_str(),
            self.badge.as_str(),
            self.subtitle.as_deref().unwrap_or(""),
            self.keywords.as_str(),
            self.shortcut.as_deref().unwrap_or(""),
        ])
    }
    fn new(title: impl Into<String>, badge: impl Into<String>, target: PaletteTarget) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            active: false,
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

    fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    fn detail(&self) -> Option<&str> {
        match self.target {
            PaletteTarget::RecentMedia { .. }
            | PaletteTarget::Chapter(_)
            | PaletteTarget::Marker { .. } => self.subtitle.as_deref(),
            PaletteTarget::Theme(_) if !self.badge.is_empty() => Some(&self.badge),
            PaletteTarget::Bookmark(_)
            | PaletteTarget::BrowsePluginSource { .. }
            | PaletteTarget::OpenPanel(..)
            | PaletteTarget::Plugin(_) => Some(&self.badge),
            _ => None,
        }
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

fn palette_selected_index<'a>(
    selection: &OnceCell<(usize, ElementId)>,
    entries: impl IntoIterator<Item = &'a PaletteEntry, IntoIter: Clone>,
    generation: u64,
) -> Option<usize> {
    let mut entries = entries.into_iter();
    // The usual case includes keyboard wrap to the last of thousands of rows.
    // The old position is only a hint. Never dispatch it without verifying the
    // command and its generation in the current list.
    let first = entries.clone().next()?;
    let (hint, id) = selection.get_or_init(|| (0, first.element_id(generation)));
    let matches = |entry: &PaletteEntry| &entry.element_id(generation) == id;
    if entries.clone().nth(*hint).is_some_and(matches) {
        return Some(*hint);
    }
    entries.position(matches)
}

// Media rows are contiguous. Only these rows have immutable input snapshots.
// Built-ins, recents, permissions and plugin commands are evaluated live.
pub(super) struct PaletteMedia {
    chapters: Arc<[Chapter]>,
    generation: u64,
    annotations: Option<(MediaUri, u64)>,
    locale: UiLocale,
    entries: Rc<Vec<PaletteEntry>>,
    tokens: Vec<iris_app::CaseInsensitiveNeedle>,
    visible: Rc<[usize]>,
}

impl PaletteMedia {
    fn current<'a>(
        cache: &'a mut Option<Self>,
        chapters: &Arc<[Chapter]>,
        generation: u64,
        locale: UiLocale,
        markers: Option<(MediaUri, u64, &Annotations)>,
        mut query: SearchQuery,
    ) -> &'a Self {
        let (annotations, values) = match markers {
            Some((uri, revision, ann)) => (Some((uri, revision)), Some(ann)),
            None => (None, None),
        };
        if cache.as_ref().is_some_and(|prev| {
            prev.generation != generation
                || prev.locale != locale
                || prev.annotations != annotations
                || !Arc::ptr_eq(chapters, &prev.chapters)
        }) {
            cache.take();
        }
        let media = cache.get_or_insert_with(|| {
            let entries = Self::build(chapters, generation, locale, values);
            Self {
                chapters: chapters.clone(),
                generation,
                annotations,
                locale,
                visible: Rc::from([]),
                entries: Rc::new(entries),
                tokens: Vec::new(),
            }
        });
        if query.tokens != media.tokens {
            media.visible = if query.is_empty() {
                Rc::from([])
            } else {
                media
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(ix, row)| row.matches(&mut query).then_some(ix))
                    .collect()
            };
            media.tokens = query.tokens;
        }
        media
    }

    fn build(
        chapters: &[Chapter],
        generation: u64,
        loc: UiLocale,
        annotations: Option<&Annotations>,
    ) -> Vec<PaletteEntry> {
        let mut entries =
            Vec::with_capacity(chapters.len() + annotations.map_or(0, |ann| ann.markers.len()));
        let timed = |badge: &str, label: &str, seconds, target| {
            let ts = format_time(seconds);
            PaletteEntry::new(label, badge, target).sub(ts)
        };
        for (ix, ch) in chapters.iter().enumerate() {
            let fallback;
            let label = if ch.title.trim().is_empty() {
                fallback = chrome::chapter_title(loc, ix, &ch.title);
                &fallback
            } else {
                &ch.title
            };
            let target = PaletteTarget::Chapter(ChapterTarget::new(generation, ix, ch.time));
            entries.push(
                timed(loc.pick("章节", "Chapter"), label, ch.time, target)
                    .kw(format!("chapter zhangjie ch {}", ix + 1)),
            );
        }
        if let Some(ann) = annotations {
            let mut markers: Vec<_> = ann.markers.values().collect();
            // The store's BTreeMap iterates equal timestamps in marker ID order.
            markers.sort_by_key(|m| m.position_ms);
            for marker in markers {
                let label = if marker.label.trim().is_empty() {
                    &marker.id
                } else {
                    &marker.label
                };
                let target = PaletteTarget::Marker {
                    id: marker.id.clone(),
                    position_ms: marker.position_ms,
                };
                entries.push(
                    timed(
                        loc.pick("标记", "Marker"),
                        label,
                        marker.position_ms as f64 / 1000.,
                        target,
                    )
                    .kw("marker bookmark time biaoji mk"),
                );
            }
        }
        entries
    }
}

struct PaletteEntries {
    before: Vec<PaletteEntry>,
    media: Rc<Vec<PaletteEntry>>,
    visible: Rc<[usize]>,
    after: Vec<PaletteEntry>,
}

impl PaletteEntries {
    fn len(&self) -> usize {
        self.before.len() + self.visible.len() + self.after.len()
    }

    fn iter(&self) -> impl Iterator<Item = &PaletteEntry> + Clone {
        self.before
            .iter()
            .chain(self.visible.iter().map(|&ix| &self.media[ix]))
            .chain(&self.after)
    }
}

fn sidebar_mode_entry(loc: UiLocale, mode: SidebarMode) -> PaletteEntry {
    let (title, keywords) = match mode {
        SidebarMode::Browse => (
            loc.pick("打开文件面板", "Open Files Panel"),
            "directory browse files library 浏览 媒体库",
        ),
        SidebarMode::Playlist => (
            loc.pick("打开播放列表", "Open Playlist"),
            "playlist queue 队列",
        ),
    };
    PaletteEntry::new(
        title,
        chrome::sidebar_mode_label(loc, mode),
        PaletteTarget::SidebarMode(mode),
    )
    .kw(format!("切换侧栏视图 cycle sidebar view {keywords}"))
}

fn frequent_rank(entry: &PaletteEntry) -> usize {
    match entry.target {
        PaletteTarget::OpenNotes(true) => 2,
        PaletteTarget::Action(id) | PaletteTarget::Control(id, _) => match id {
            "open_file" => 0,
            "open_url" => 1,
            "take_screenshot" => 3,
            "toggle_window_frame" => 4,
            "open_settings" => 5,
            _ => usize::MAX,
        },
        _ => usize::MAX,
    }
}

fn section(entry: &PaletteEntry, loc: UiLocale) -> Option<&'static str> {
    match entry.target {
        PaletteTarget::Host("apply_update") => None,
        PaletteTarget::RecentMedia { .. }
        | PaletteTarget::Bookmark(_)
        | PaletteTarget::BrowsePluginSource { .. } => Some(loc.pick("最近", "Recent")),
        _ if frequent_rank(entry) != usize::MAX => Some(loc.pick("常用", "Frequent")),
        _ => Some(loc.pick("全部", "All")),
    }
}

fn recent_parent(uri: &MediaUri) -> Option<String> {
    let path = match uri {
        MediaUri::Local(path) => path.parent()?,
        MediaUri::Archive { archive, .. } => archive.as_path(),
        _ => return None,
    };
    Some(path.file_name()?.to_string_lossy().into_owned())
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
            PaletteTarget::Action(id),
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

    /// High-frequency daily actions plus bindable core actions, followed by low-frequency
    /// maintenance & emergency recovery entries (which still match immediately when searching).
    fn builtin_palette_entries(
        &self,
        window: &Window,
        cx: &App,
        hint: &impl Fn(&str) -> Option<String>,
    ) -> (Vec<PaletteEntry>, Vec<PaletteEntry>) {
        use PaletteTarget::Host;

        let loc = self.ui_locale();
        let capabilities = self.palette_capabilities(window, cx);
        let action_entry = |action: &keymap::ActionEntry| {
            if action.id == "open_folder" && cx.can_select_mixed_files_and_dirs() {
                return None;
            }
            let mut entry = palette_action_entry(loc, action, capabilities)?;
            if action.id == "cycle_preset" {
                entry.keywords.push_str(p_str::switch_preset_action(loc));
            }
            if action.id == "open_file" && cx.can_select_mixed_files_and_dirs() {
                entry.keywords.push_str(" 打开文件夹 open folder directory");
            }
            if let Some(intent) = ContentIntent::for_action(action.id) {
                let control = self.content_control(intent);
                if !control.enabled() {
                    return None;
                }
                if self.document_viewer.is_open() && matches!(intent, ContentIntent::StepMedia(_)) {
                    entry.title = control.step_label(loc).to_owned();
                }
                entry.target =
                    PaletteTarget::Control(action.id, control.element_id("palette-control"));
            } else if !self.palette_target_available(action.id) {
                return None;
            }
            Some(entry.keys(hint(action.id)))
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
                PaletteTarget::Action("open_url"),
            )
            .sub(loc.pick(
                "原生直连播放 HTTP / HTTPS 视频、HLS 或远程照片",
                "Play HTTP/HTTPS video, HLS streams, or remote photos directly",
            ))
            .keys(hint("open_url")),
            sidebar_mode_entry(loc, SidebarMode::Browse),
            sidebar_mode_entry(loc, SidebarMode::Playlist),
            item(
                loc.pick("打开通用笔记", "Open General Notes"),
                ws,
                "notes markdown 随手记 视频学习 打开笔记 Open Notes",
                PaletteTarget::OpenNotes(false),
            ),
            item(
                loc.pick(
                    "把当前状态存为工作区预设",
                    "Save Current Workspace as Preset",
                ),
                p_str::preset_shortcut_badge(loc),
                "preset save workspace mode ys yushe baocun",
                PaletteTarget::SavePreset,
            )
            .sub(format!(
                "{} {}",
                p_str::palette_save_preset_title(loc),
                p_str::palette_save_preset_sub(loc)
            )),
        ]);
        if self.playback_view().is_loaded()
            && !self.media_load_pending()
            && !self.settings().privacy_mode
            && self.playback_view().current_media_uri().is_some()
        {
            primary.push(item(
                loc.pick("打开本片笔记", "Open Media Notes"),
                ws,
                "notes markdown 时间笔记 视频学习 打开当前媒体笔记 Open Current Media Notes",
                PaletteTarget::OpenNotes(true),
            ));
        }
        let can_pin = match self.catalog().visible_source() {
            Some(iris_app::ActiveSource::Local) => self.catalog().local_dir().folder().is_some(),
            Some(iris_app::ActiveSource::Archive) => self.catalog().archive_dir().is_some(),
            Some(iris_app::ActiveSource::Plugin(_)) => true,
            None => false,
        };
        if can_pin {
            primary.push(item(
                loc.pick("把当前文件夹固定为书签", "Bookmark Current Folder"),
                loc.pick("书签", "Bookmark"),
                "pin bookmark sq shuqian 固定当前目录到常驻书签",
                PaletteTarget::PinLocation(self.catalog().dir_generation()),
            ));
        }
        if (self.gallery_open()
            || self.playback_view().kind() == Some(iris_core::library::Kind::Photo))
            && self.can_export_photos()
            && !self.photo_transfer.exporting()
        {
            primary.push(item(
                loc.pick("复制筛选结果到文件夹", "Copy Filtered Photos to Folder"),
                loc.pick("照片", "Photos"),
                "photo export copy 导出照片",
                PaletteTarget::ExportPhotos(self.catalog().dir_generation()),
            ));
        }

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
                    PaletteTarget::Action(id),
                )
                .sub(sub),
            );
        }

        let plugin_badge = loc.pick("插件", "Plugin");
        primary.extend([
            item(
                loc.pick("快捷键", "Keyboard Shortcuts"),
                loc.pick("设置", "Settings"),
                "shortcuts keymap kjj kuaijiejian 管理快捷键方案与按键录制",
                Host("shortcuts"),
            ),
            item(
                loc.pick("管理插件", "Manage Plugins"),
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
                loc.pick("检查更新", "Check for Updates"),
                loc.pick("更新", "Update"),
                "update release version gx gengxin 检查客户端更新",
                Host("check_updates"),
            ),
            item(
                loc.pick("从 GitHub 安装插件", "Install Plugin from GitHub"),
                plugin_badge,
                "install github plugin az chajian",
                Host("install_github_plugin"),
            )
            .sub(loc.pick(
                "输入 npm 风格简写（owner/repo、#tag）或 GitHub 链接安装社区插件",
                "Install a community plugin by owner/repo, #tag, or GitHub URL",
            )),
            item(
                loc.pick("检查插件更新", "Check for Plugin Updates"),
                plugin_badge,
                "plugin update github gx chajian 检查 GitHub 插件更新",
                Host("check_plugin_updates"),
            )
            .sub(loc.pick(
                "巡检全部从 GitHub 安装且未锁版本的插件是否有新版本",
                "Check all unpinned GitHub-installed plugins for updates",
            )),
            item(
                chrome::reset_appearance_label(loc),
                loc.pick("安全", "Safety"),
                "reset appearance theme restore huifu waiguan",
                PaletteTarget::Action("reset_appearance"),
            )
            .keys(hint("reset_appearance"))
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
        hint: &impl Fn(&str) -> Option<String>,
    ) {
        let loc = self.ui_locale();

        let recent_limit = if has_query {
            usize::MAX
        } else {
            EMPTY_QUERY_RECENT_CAP
        };
        for item in self.app.browse_home_recent_items(recent_limit) {
            let parent = recent_parent(&item.uri);
            let mut entry = PaletteEntry::new(
                item.display_name,
                loc.pick("最近", "Recent"),
                PaletteTarget::RecentMedia {
                    uri: item.uri,
                    title: item.title,
                },
            )
            .kw("recent history zj zuijin lishi");
            entry.subtitle = parent;
            top_context.push(entry);
        }

        let bookmark_limit = if has_query { usize::MAX } else { 4 };
        for bm in self.catalog().bookmarks().iter().take(bookmark_limit) {
            top_context.push(
                PaletteEntry::new(
                    bm.name.clone(),
                    loc.pick("书签", "Bookmark"),
                    PaletteTarget::Bookmark(bm.clone()),
                )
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
            let Some(installation) = self.live_plugin_installation(src.plugin_id) else {
                continue;
            };
            let mut entry = PaletteEntry::new(
                src.name.to_owned(),
                src.plugin_name,
                PaletteTarget::BrowsePluginSource {
                    plugin_id: src.plugin_id.to_owned(),
                    installation: installation.into(),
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

        if !self.plugins().is_safe_mode() && self.app.active_custom_workbench().is_none() {
            for (pid, name, panel) in self.plugins().window().panel_specs() {
                let Some(installation) = self.live_plugin_installation(pid) else {
                    continue;
                };
                secondary_dynamic.push(
                    PaletteEntry::new(
                        panel.title.clone(),
                        name,
                        PaletteTarget::OpenPanel(pid.into(), panel.id.clone(), installation.into()),
                    )
                    .kw(format!("panel 面板 {pid} {}", panel.id)),
                );
            }
        }
        if !self.plugins().is_safe_mode() {
            for (pid, name, _) in self.plugins().window().workbenches() {
                let Some(installation) = self.live_plugin_installation(pid) else {
                    continue;
                };
                let active = self
                    .app
                    .active_custom_workbench()
                    .is_some_and(|active| active.plugin_id == pid);
                secondary_dynamic.push(
                    PaletteEntry::new(
                        name,
                        loc.pick("工作台", "Workbench"),
                        PaletteTarget::Workbench(pid.into(), installation.into()),
                    )
                    .active(active)
                    .kw(format!("workbench 工作台 {pid}")),
                );
            }
            if self.app.active_custom_workbench().is_some() {
                secondary_dynamic.push(
                    PaletteEntry::new(
                        loc.pick("换回 Iris 界面", "Return to Iris"),
                        loc.pick("工作台", "Workbench"),
                        PaletteTarget::Action("exit_custom_workbench"),
                    )
                    .kw("workbench 工作台 退出"),
                );
            }
        }
        let providers = self.plugins().window().source_providers();
        for (pid, pname, cmd) in self.plugins().window().commands() {
            let Some(command) = self.menu_plugin_command(pid, &cmd.id) else {
                continue;
            };
            let bound = hint(&command.shortcut_id());
            let provider = providers
                .iter()
                .find(|(owner, spec)| owner == pid && spec.add_command_id == cmd.id);
            let (title, keywords) = if let Some((_, spec)) = provider {
                let title = match loc {
                    UiLocale::ZhHans => format_zh_prefix_label("添加", &spec.label, ""),
                    UiLocale::En => format!("Add {}", spec.label),
                };
                (
                    title,
                    format!(
                        "library source provider add meitiku sjy 媒体库：添加 {} {}",
                        spec.label, cmd.title
                    ),
                )
            } else {
                (cmd.title.clone(), String::new())
            };
            let mut entry = PaletteEntry::new(title, pname, PaletteTarget::Plugin(command))
                .keys(bound)
                .kw(format!("plugin {pid} {} {keywords}", cmd.id));
            entry.subtitle = cmd.subtitle.clone();
            secondary_dynamic.push(entry);
        }

        for preset in self.app.all_presets() {
            if !self.shortcut_target_available(&format!("preset:{}", preset.id)) {
                continue;
            }
            let active = self.settings().active_preset == preset.id;
            let name = p_str::preset_display_name(loc, &preset);
            let desc = p_str::preset_display_description(loc, &preset);
            let badge = p_str::preset_origin_badge(loc, &preset.origin);
            let bound = hint(&format!("preset:{}", preset.id));
            let mut entry = PaletteEntry::new(
                match loc {
                    UiLocale::ZhHans => format!("工作区预设：{name}"),
                    UiLocale::En => format!("Workspace Preset: {name}"),
                },
                badge,
                PaletteTarget::ActivatePreset(preset.id.clone()),
            )
            .keys(bound)
            .active(active)
            .kw(format!(
                "preset workspace mode ys yushe moshi {} {} {}",
                preset.id,
                p_str::palette_preset_title(loc, &name, false),
                if preset.id == "default" {
                    p_str::return_default_preset_action(loc)
                } else {
                    p_str::switch_preset_action(loc)
                }
            ));
            if !desc.trim().is_empty() {
                entry = entry.sub(desc);
            }
            secondary_dynamic.push(entry);
        }

        for size in iris_core::settings::UiSize::ALL {
            secondary_dynamic.push(
                PaletteEntry::new(
                    p_str::ui_size_label(size, loc),
                    "",
                    PaletteTarget::UiSize(size),
                )
                .active(self.settings().ui_size == size),
            );
        }
        let theme_title = |name: &str| match loc {
            UiLocale::ZhHans => format!("主题：{name}"),
            UiLocale::En => format!("Theme: {name}"),
        };
        for th in BUILTIN_THEMES {
            secondary_dynamic.push(
                PaletteEntry::new(
                    theme_title(th.display_name(loc)),
                    "",
                    PaletteTarget::Theme(th.id.to_string()),
                )
                .active(builtin_theme_id(&self.settings().theme_id) == Some(th.id))
                .sub(th.display_description(loc))
                .kw(format!(
                    "theme {} zt zhuti 主题：切换到 {}",
                    th.id,
                    th.display_name(loc)
                )),
            );
        }

        for opt in self.plugins().selectable_plugin_themes() {
            let active = self.settings().theme_id.eq_ignore_ascii_case(&opt.theme_id);
            let title = theme_title(&opt.display_name);
            let sub = match loc {
                UiLocale::ZhHans => format!("由插件 {} 提供的界面外观", opt.plugin_id),
                UiLocale::En => format!("Appearance provided by plugin {}", opt.plugin_id),
            };
            secondary_dynamic.push(
                PaletteEntry::new(
                    title,
                    loc.pick("插件", "Plugin"),
                    PaletteTarget::Theme(opt.theme_id),
                )
                .active(active)
                .sub(sub)
                .kw(format!("plugin theme {} zt zhuti", opt.plugin_id)),
            );
        }
    }

    fn palette_generation(&self) -> u64 {
        super::kit::stable_ui_hash((self.playback().load_generation(), self.app.privacy_epoch()))
    }

    fn palette_entries(&self, window: &Window, cx: &App) -> PaletteEntries {
        let mut query = SearchQuery::new(self.text_inputs.palette_input.text());
        let scope = self.shortcut_scope();
        let live = self.live_keymap();
        let keys = live.bindings();
        let hint = |id: &str| keys.key_hint(self.hint_target(id, scope)?, scope);
        let (mut primary, maintenance) = self.builtin_palette_entries(window, cx, &hint);
        let mut entries = Vec::new();
        let mut secondary = Vec::new();
        let loc = self.ui_locale();
        if let UpdaterState::ReadyToRestart {
            info, replacement, ..
        } = self.app.updater_state()
            && replacement.can_replace_in_place()
        {
            let title = match loc {
                UiLocale::ZhHans => format!("重启并更新到 v{}", info.version),
                UiLocale::En => format!("Restart and Update to v{}", info.version),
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

        self.dynamic_palette_entries(&mut entries, &mut secondary, !query.is_empty(), &hint);
        if query.is_empty() {
            primary.sort_by_key(frequent_rank);
            entries.append(&mut primary);
        }
        primary.extend(secondary);
        primary.extend(maintenance);
        if !query.is_empty() {
            entries.retain(|e| e.matches(&mut query));
            primary.retain(|e| e.matches(&mut query));
        }

        let store = self.catalog().store();
        let markers = self.app.visible_annotation_uri().and_then(|uri| {
            let values = store.annotations(&uri)?;
            (!values.markers.is_empty()).then_some((uri, store.annotation_revision(), values))
        });
        let mut cache = self.overlays.palette_media.borrow_mut();
        let media = PaletteMedia::current(
            &mut cache,
            &self.playback_view().state().chapters,
            self.playback().committed_generation(),
            loc,
            markers,
            query,
        );
        PaletteEntries {
            before: entries,
            media: media.entries.clone(),
            visible: media.visible.clone(),
            after: primary,
        }
    }

    pub(in crate::ui) fn move_palette_selection(
        &mut self,
        delta: isize,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.palette_entries(window, cx);
        let generation = self.palette_generation();
        let cur =
            palette_selected_index(&self.overlays.palette_selection, entries.iter(), generation);
        let Some(next) = ListCursor::move_by(cur, delta, entries.len()) else {
            return;
        };
        let Some(row) = entries.iter().nth(next) else {
            return;
        };
        self.overlays.palette_selection = OnceCell::from((next, row.element_id(generation)));
        reveal_menu_row(&self.overlays.palette_scroll, next);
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
        selection: OnceCell<(usize, ElementId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.top_overlay_layer() != Some(ActiveOverlayLayer::Palette) {
            return;
        }
        let entries = self.palette_entries(window, cx);
        let Some(index) =
            palette_selected_index(&selection, entries.iter(), self.palette_generation())
        else {
            return;
        };
        let Some(entry) = entries.iter().nth(index) else {
            return;
        };
        let target = entry.target.clone();
        self.overlays
            .close_palette_with_inputs(&mut self.text_inputs);
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);

        match target {
            PaletteTarget::Action(action_id) | PaletteTarget::Control(action_id, _) => {
                if keymap::find_action(action_id).is_none_or(|action| {
                    self.palette_capabilities(window, cx).supports(action)
                        && self.palette_target_available(action.id)
                }) {
                    self.dispatch_action_id(action_id, window, cx);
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
                ..
            } => {
                self.browse_plugin_source(&plugin_id, &source_id, None, cx);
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
            PaletteTarget::PinLocation(_) => self.pin_current_location(cx),
            PaletteTarget::ExportPhotos(_) => self.export_filtered_photos(cx),
            PaletteTarget::Workbench(plugin_id, _) => {
                self.open_custom_workbench_from_ui(&plugin_id, window, cx)
            }
            PaletteTarget::Chapter(target) => {
                self.select_chapter_target(target, cx);
            }
            PaletteTarget::Marker { position_ms, .. } => {
                let out = self.app.seek_absolute(position_ms as f64 / 1000.0);
                self.apply_playback_action(out, cx);
            }
            PaletteTarget::OpenNotes(media) => self.open_notes(media, cx),
            PaletteTarget::OpenPanel(pid, panel, _) => self.open_panel(&pid, &panel, cx),
            PaletteTarget::Plugin(command) => {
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
    let generation = m.palette_generation();
    let active_ix =
        palette_selected_index(&m.overlays.palette_selection, entries.iter(), generation);
    let scroll = m.overlays.palette_scroll.clone();
    sync_menu_rows(&scroll, entries.len(), active_ix, t.row_h);
    let results = if entries.len() == 0 {
        div()
            .w_full()
            .p(px(20.))
            .pb(px(22.))
            .text_size(t.text_md)
            .text_color(t.text_faint)
            .child(loc.pick("没有找到", "No results"))
            .into_any_element()
    } else {
        let rows = model.clone();
        let grouped = m.text_inputs.palette_input.text().trim().is_empty();
        list(scroll, move |ix, _, _| {
            let Some(entry) = entries.iter().nth(ix) else {
                return div().into_any_element();
            };
            let selected = Some(ix) == active_ix;
            let selection = entry.element_id(generation);
            let row = with_kb_focus_ring(
                div()
                    .id(selection.clone())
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
            let row = row
                .when(selected, |d| d.bg(t.selected))
                .on_click(model_listener(&rows, move |this, _, w, cx| {
                    this.run_palette_selection(OnceCell::from((ix, selection.clone())), w, cx);
                }))
                .when(selected, |d| d.border_l_2().border_color(t.accent))
                .when_some(
                    match entry.target {
                        PaletteTarget::Marker { .. } | PaletteTarget::Bookmark(_) => {
                            Some(Icon::Bookmark)
                        }
                        PaletteTarget::Chapter(_) => Some(Icon::Layers),
                        PaletteTarget::BrowsePluginSource { .. } => Some(Icon::Globe),
                        PaletteTarget::RecentMedia { .. } => Some(Icon::Play),
                        _ => None,
                    },
                    |d, glyph| d.child(icon(glyph, IconSize::Sm, t.text_dim, t)),
                )
                .child(
                    ellipsis_text(entry.title.clone())
                        .flex_1()
                        .text_size(t.text_md)
                        .text_color(t.text),
                )
                .when_some(entry.detail(), |d, info| {
                    d.child(
                        ellipsis_text(info.to_owned())
                            .max_w(px(144.))
                            .text_size(t.text_xs)
                            .text_color(t.text_dim),
                    )
                })
                .when(entry.active, |d| {
                    d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                })
                .when_some(entry.shortcut.clone(), |d, key| {
                    d.child(
                        div()
                            .whitespace_nowrap()
                            .font_family(mono_font.clone())
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(key),
                    )
                });
            let heading = section(entry, loc).filter(|label| {
                grouped
                    && (ix == 0
                        || entries
                            .iter()
                            .nth(ix - 1)
                            .and_then(|prev| section(prev, loc))
                            != Some(*label))
            });
            div()
                .w_full()
                .pb(px(2.))
                .when_some(heading, |d, label| {
                    d.child(
                        div()
                            .px(px(10.))
                            .py(px(4.))
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(label),
                    )
                })
                .child(row)
                .into_any_element()
        })
        .flex_1()
        .w_full()
        .min_h(px(0.))
        .p(px(6.))
        .into_any_element()
    };
    let viewport = window.viewport_size();
    let scrim_top = m.modal_scrim_top(t);
    let avail_h = (f32::from(viewport.height) - f32::from(scrim_top)).max(0.);
    let margin = 12.;
    let scale = t.ui_scale.max(1.0);
    let top = (avail_h * 0.08).clamp(margin, 56.);
    let width = (f32::from(viewport.width) - 2. * margin).clamp(0., (560. * scale).round());
    let height = (avail_h - top - margin).clamp(0., (552. * scale).round());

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
                                            "搜索命令、文件和书签",
                                            "Search commands, files, and bookmarks",
                                        )
                                        .into(),
                                    height: px((f32::from(t.control_h_md) + 6.).max(34.)),
                                    leading_icon: Some(Icon::Search),
                                    borderless: true,
                                },
                                Some(window),
                                cx,
                            )),
                        ),
                )
                .child(results),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_destinations_are_direct_and_recent_details_hide_paths() {
        let loc = UiLocale::ZhHans;
        let files = sidebar_mode_entry(loc, SidebarMode::Browse);
        let playlist = sidebar_mode_entry(loc, SidebarMode::Playlist);
        assert_eq!(files.title, "打开文件面板");
        assert_eq!(playlist.title, "打开播放列表");
        assert!(files.matches(&mut SearchQuery::new("files")));
        assert!(playlist.matches(&mut SearchQuery::new("队列")));
        assert_ne!(files.element_id(1), playlist.element_id(1));
        assert_eq!(
            recent_parent(&MediaUri::Local("private/Films/Movie.mp4".into())).as_deref(),
            Some("Films")
        );
        assert_eq!(
            recent_parent(&MediaUri::HttpUrl("https://example.org/?private".into())),
            None
        );
    }

    #[test]
    fn frequent_commands_have_one_order_for_actions_and_content_controls() {
        let loc = UiLocale::En;
        let mut rows = [
            sidebar_mode_entry(loc, SidebarMode::Playlist),
            PaletteEntry::new("Settings", "", PaletteTarget::Action("open_settings")),
            PaletteEntry::new("Notes", "", PaletteTarget::OpenNotes(true)),
            PaletteEntry::new("File", "", PaletteTarget::Action("open_file")),
        ];
        rows.sort_by_key(frequent_rank);
        assert_eq!(
            rows.each_ref().map(|row| section(row, loc)),
            [
                Some("Frequent"),
                Some("Frequent"),
                Some("Frequent"),
                Some("All")
            ]
        );
        assert_eq!(rows[0].title, "File");
        assert_eq!(rows[1].title, "Notes");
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
                    assert!(entry.matches(&mut SearchQuery::new(query)), "{id} {query}");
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
        let open = PaletteEntry::new("Open", "Host", PaletteTarget::Action("open_file"));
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
    fn palette_rejects_reused_chapter_numbers_even_with_the_same_load_generation() {
        let selection = OnceCell::new();
        let selected = |generation, time| {
            let target = PaletteTarget::Chapter(ChapterTarget::new(generation, 0, time));
            palette_selected_index(&selection, &[PaletteEntry::new("Intro", "", target)], 8)
        };
        assert_eq!(selected(7, 5.), Some(0));
        assert_eq!(selected(7, 9.), None);
        assert_eq!(selected(8, 5.), None);
        assert_eq!(selected(7, 5.), Some(0));
    }

    #[test]
    fn palette_row_ids_follow_targets_when_filtering_reorders_entries() {
        let first = PaletteEntry::new("Open", "Host", PaletteTarget::Action("open_file"));
        let second = PaletteEntry::new("Close", "Host", PaletteTarget::Action("close_window"));
        assert_ne!(first.element_id(3), second.element_id(3));
        let relabeled = PaletteEntry::new("打开", "Host", first.target.clone());
        assert_eq!(first.element_id(3), relabeled.element_id(3));
    }

    #[test]
    fn palette_ids_keep_private_targets_opaque_and_distinct() {
        let id = |target| {
            let row = PaletteEntry::new("row", "badge", target).element_id(3);
            assert!(matches!(&row, ElementId::NamedInteger(name, _) if name == "pal-row"));
            row
        };
        let media = |token: &str| PaletteTarget::RecentMedia {
            uri: MediaUri::HttpUrl(format!("https://private.invalid/stream?token={token}")),
            title: Some("private title".into()),
        };
        assert_ne!(id(media("one")), id(media("two")));
        let command = MenuPluginCommand::new("private-plugin", "run", "installation");
        let plugin = id(PaletteTarget::Plugin(command));
        assert_ne!(
            plugin,
            id(PaletteTarget::Plugin(MenuPluginCommand::new(
                "private-plugin",
                "run",
                "replacement"
            )))
        );
        assert_ne!(
            plugin,
            id(PaletteTarget::Plugin(MenuPluginCommand::new(
                "other-plugin",
                "run",
                "installation"
            )))
        );
        let marker = |name: &str, position_ms| PaletteTarget::Marker {
            id: name.into(),
            position_ms,
        };
        assert_ne!(id(marker("a", 62)), id(marker("a", 125)));
        assert_ne!(id(marker("a", 62)), id(marker("b", 62)));
    }

    #[test]
    fn palette_reuses_results_until_the_timeline_or_marker_visibility_changes() {
        use iris_core::store::TimeMarker;
        let chapters = |name: &str| {
            Arc::from([Chapter {
                time: 0.,
                title: name.into(),
            }])
        };
        let original = chapters("First");
        let mut cache = None;
        let mut load = |list: &Arc<[Chapter]>, generation, loc, markers, query: &str| {
            let media = PaletteMedia::current(
                &mut cache,
                list,
                generation,
                loc,
                markers,
                SearchQuery::new(query),
            );
            (media.entries.clone(), media.visible.clone())
        };
        let en = UiLocale::En;
        assert!(load(&original, 1, en, None, "").1.is_empty());
        let (a, hits) = load(&original, 1, en, None, "first");
        let (b, same) = load(&original, 1, en, None, "FIRST");
        assert!(Rc::ptr_eq(&a, &b) && Rc::ptr_eq(&hits, &same));
        assert_eq!(&*hits, &[0]);
        assert!(load(&original, 1, en, None, "").1.is_empty());
        assert!(load(&chapters("Second"), 1, en, None, "first").1.is_empty());
        let (c, empty) = load(&original, 2, en, None, "");
        assert!(empty.is_empty());
        assert_ne!(a[0].element_id(2), c[0].element_id(2));
        assert_eq!(
            load(&original, 2, UiLocale::ZhHans, None, "章节").1.len(),
            1
        );

        let mut ann = Annotations::default();
        let uri = MediaUri::Local("sample.mp4".into());
        ann.markers.insert(
            "a".into(),
            TimeMarker {
                id: "a".into(),
                position_ms: 3_000,
                label: "Tag".into(),
                color: None,
            },
        );
        assert_eq!(
            load(&original, 2, en, Some((uri.clone(), 7, &ann)), "tag")
                .1
                .len(),
            1
        );
        let mut changed = ann.clone();
        changed.markers.get_mut("a").unwrap().label = "Renamed".into();
        assert!(
            load(&original, 2, en, Some((uri, 8, &changed)), "tag")
                .1
                .is_empty()
        );
        assert!(load(&original, 2, en, None, "renamed").1.is_empty());
    }

    #[test]
    fn markers_at_the_same_time_can_be_selected_independently() {
        let rows = ["a", "b", "c"].map(|id| {
            PaletteEntry::new(
                id,
                "Marker",
                PaletteTarget::Marker {
                    id: id.into(),
                    position_ms: 33_000,
                },
            )
        });
        let selected = OnceCell::from((1, rows[1].element_id(4)));
        assert_eq!(palette_selected_index(&selected, &rows, 4), Some(1));
        assert_eq!(palette_selected_index(&selected, &rows[1..], 4), Some(0));
        assert_eq!(palette_selected_index(&selected, &rows[..1], 4), None);
        assert_eq!(palette_selected_index(&selected, &rows, 5), None);
    }

    #[test]
    fn query_matcher_handles_ascii_cjk_unicode_and_multi_field_tokens() {
        let matches = |text: &str, query: &str| SearchQuery::new(query).matches([text]);

        assert!(matches("Volume Up", "volume"));
        assert!(matches("主题：Graphite", "graphite"));
        assert!(!matches("Graphite", "obsidian"));
        assert!(matches("切换快捷键设置", "快捷键"));
        assert!(!matches("ascii only", "中文"));
        assert!(matches("Café Studio", "café"));
        assert!(!matches("Café Studio", "thé"));
        // Unicode titlecase (`Lt`), dotted capital I (`İ`), and Kelvin sign (`K`) parity.
        assert!(matches("ǅep", "ǆep"));
        assert!(matches("ᾈδης", "ᾀδης"));
        assert!(matches("İstanbul", "i"));
        assert!(matches("İstanbul", "\u{0307}"));
        assert!(matches("İstanbul", "i\u{0307}stanbul"));
        assert!(matches("300K", "300k"));
        assert!(!matches("300K", "300m"));

        let fields = ["主题：切换到 Graphite", "Theme", "zhuti graphite", "⌘⇧T"];
        assert!(SearchQuery::new("theme graphite").matches(fields));
        assert!(SearchQuery::new("切换 ⌘⇧t").matches(fields));
        assert!(!SearchQuery::new("theme missing").matches(fields));
    }
}
