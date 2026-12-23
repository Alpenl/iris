//! Unified right-click context menu: `ContextTarget::Viewport` and a single
//! `ContextTarget::Media` covering local files/folders, HTTP streams, and plugin URIs,
//! with full `Up`/`Down`/`Home`/`End`/`Enter` keyboard navigation skipping dividers & headers.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement, Styled, Window, px,
};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::QueueItem;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::settings::{SidebarRowDensity, WindowFrame};

use super::WindowShell;
use super::actions::{
    CycleAspect, OpenFile, OpenFolder, OpenSettings, RefreshDirectory, TakeScreenshot,
    ToggleAlwaysOnTop, ToggleInfo, TogglePrivacyMode, ToggleWindowFrame,
};
use super::kit::list_row::with_kb_focus_ring;
use super::kit::modal::{menu_backdrop, menu_divider, menu_panel, menu_row};
use super::kit::{ellipsis_text, hstack};
use super::nav::{ListCursor, MenuKeyAction};
use super::photo_transfer::CopyPhoto;
use super::state::BuiltinDialog;
use super::views::model_listener;
use super::window_manager::{WindowLaunchAction, WindowManager};
use crate::assets::Icon;
use crate::platform::{self, reveal_in_file_manager_label};
use crate::theme::ThemeTokens;

pub(super) use super::state::{ContextMenu, ContextTarget};

#[derive(Clone, Debug)]
enum ContextAction {
    CycleAspect,
    CopyPhoto(CopyPhoto, u64),
    ExportPhotos,
    CancelPhotoExport,
    TakeScreenshot,
    ToggleInfo,
    OpenFile,
    OpenFolder,
    OpenUrl,
    RefreshDirectory,
    AppendCatalogToQueue,
    QueueLocalFolder(PathBuf),
    OpenBookmark(PinnedBookmark),
    ToggleSidebarRowDensity,
    TogglePrivacyMode,
    ToggleAlwaysOnTop,
    ToggleWindowFrame,
    RevealLocal(PathBuf),
    PluginCommand {
        plugin_id: String,
        command_id: String,
    },
    PluginSourceRefresh {
        plugin_id: String,
        source_id: String,
    },
    PluginSourceEdit {
        plugin_id: String,
        source_id: String,
        source_name: String,
    },
    PluginSourceRemove {
        plugin_id: String,
        source_id: String,
    },
    ReturnDefaultPreset,
    OpenSettings,
    MinimizeWindow,
    ToggleMaximize,
    Quit,
    MediaOpen {
        uri: MediaUri,
        title: String,
        is_folder: bool,
        folder_id: Option<String>,
    },
    MediaOpenInNewWindow {
        uri: MediaUri,
        title: String,
        is_folder: bool,
        folder_id: Option<String>,
    },
    MediaToggleQueue {
        uri: MediaUri,
        title: String,
        kind: Kind,
        in_queue: bool,
    },
    MediaPinBookmark {
        uri: MediaUri,
        title: String,
        folder_id: Option<String>,
    },
    MediaToggleFavorite(MediaUri),
    MediaResetProgress(MediaUri),
    CopyText(String),
}

enum ContextEntry {
    Divider,
    Header(String),
    Item {
        id: SharedString,
        glyph: Option<Icon>,
        label: SharedString,
        shortcut: Option<SharedString>,
        active_accent: bool,
        action: ContextAction,
    },
}

impl ContextEntry {
    fn item(
        id: impl Into<SharedString>,
        glyph: Option<Icon>,
        label: impl Into<SharedString>,
        shortcut: Option<SharedString>,
        active_accent: bool,
        action: ContextAction,
    ) -> Self {
        Self::Item {
            id: id.into(),
            glyph,
            label: label.into(),
            shortcut,
            active_accent,
            action,
        }
    }

    fn is_selectable(&self) -> bool {
        matches!(self, Self::Item { .. })
    }
}

pub(super) fn render_context_menu(
    model: &Entity<WindowShell>,
    menu: &ContextMenu,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    const BASE_MENU_W: f32 = 268.;
    let vp = window.viewport_size();
    let (vw, vh) = (f32::from(vp.width), f32::from(vp.height));
    let entries = build_context_entries(
        m,
        &menu.target,
        cx.can_select_mixed_files_and_dirs(),
        WindowShell::is_window_maximized(window),
    );
    let focused_ix = m
        .overlays
        .context_menu_index
        .filter(|&i| entries.get(i).is_some_and(ContextEntry::is_selectable));

    let items: Vec<AnyElement> = entries
        .into_iter()
        .enumerate()
        .map(|(ix, entry)| match entry {
            ContextEntry::Divider => menu_divider(t).into_any_element(),
            ContextEntry::Header(name) => hstack(0.)
                .w_full()
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .child(
                    ellipsis_text(name)
                        .flex_1()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint),
                )
                .into_any_element(),
            ContextEntry::Item {
                id,
                glyph,
                label,
                shortcut,
                active_accent,
                action,
            } => {
                let kb_focused = focused_ix == Some(ix);
                let row = menu_row(id, glyph, label, shortcut, active_accent, t, cx);
                with_kb_focus_ring(row, kb_focused, t)
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.execute_context_action(action.clone(), w, cx);
                    }))
                    .into_any_element()
            }
        })
        .collect();

    let scaled_w = (BASE_MENU_W * t.ui_scale.max(1.0)).round();
    let scaled_cap_h = (460. * t.ui_scale.max(1.0)).round();
    let menu_w = scaled_w.min((vw - 16.).max(140.));
    let max_h = (vh - 16.).clamp(96., scaled_cap_h);
    let est_h = (items.len() as f32 * f32::from(t.row_h) + 8.).clamp(96., max_h);
    let x = f32::from(menu.pos.x).clamp(8., (vw - menu_w - 8.).max(8.));
    let y = f32::from(menu.pos.y).clamp(8., (vh - est_h - 8.).max(8.));

    menu_backdrop("context-backdrop", model, |this, window, cx| {
        this.dismiss_context_menu(cx);
        this.reconcile_input_focus(window, cx);
        this.reconcile_dock_hover(window, cx);
        this.notify_ui(cx);
    })
    .child(
        menu_panel("context-menu", menu_w, max_h, &m.overlays.menu_scroll, t)
            .left(px(x))
            .top(px(y))
            .children(items),
    )
    .child(super::kit::list_row::scroll_indicator(
        m.overlays.menu_scroll.clone(),
        t,
    ))
}

fn build_context_entries(
    m: &WindowShell,
    target: &ContextTarget,
    can_select_mixed: bool,
    window_maximized: bool,
) -> Vec<ContextEntry> {
    let mut entries = match target {
        ContextTarget::Viewport => viewport_context_entries(m, can_select_mixed),
        ContextTarget::SidebarFolder => sidebar_folder_context_entries(m, can_select_mixed),
        ContextTarget::PluginSource {
            plugin_id,
            source_id,
            source_name,
            configurable,
            removable,
        } => plugin_source_context_entries(
            m,
            plugin_id,
            source_id,
            source_name,
            *configurable,
            *removable,
        ),
        ContextTarget::Media {
            uri,
            title,
            kind,
            folder_id,
        } => media_context_entries(m, uri, title, *kind, folder_id.as_deref()),
    };

    // Only the current viewport is a supported plugin context. Browsed
    // files are never passed to a command as an implicit selection grant.
    if matches!(target, ContextTarget::Viewport) {
        let commands = m.plugins().commands();
        let contributions: Vec<_> = commands
            .into_iter()
            .filter(|(_, _, c)| c.context_menu)
            .take(32)
            .collect();
        if !contributions.is_empty() {
            entries.push(ContextEntry::Divider);
            let mut last_plugin = "";
            for (plugin, name, command) in contributions {
                if plugin != last_plugin {
                    last_plugin = plugin;
                    entries.push(ContextEntry::Header(name.to_string()));
                }
                let pid = plugin.to_owned();
                let cid = command.id.clone();
                entries.push(ContextEntry::item(
                    format!("cm-plugin-{pid}-{cid}"),
                    None,
                    command.title.clone(),
                    None,
                    false,
                    ContextAction::PluginCommand {
                        plugin_id: pid,
                        command_id: cid,
                    },
                ));
            }
        }
        // Settings and the way out of a preset stay reachable with any theme or layout.
        // Frameless Windows also offers system actions while the header is out of view.
        let loc = m.ui_locale();
        let frameless = m.settings().window_frame == WindowFrame::Frameless;
        entries.push(ContextEntry::Divider);
        if m.settings().active_preset != "default" {
            entries.push(ContextEntry::item(
                "cm-vp-return-default-preset",
                Some(Icon::Refresh),
                super::strings::presets::return_default_preset_action(loc),
                None,
                true,
                ContextAction::ReturnDefaultPreset,
            ));
        }
        entries.push(ContextEntry::item(
            "cm-vp-settings",
            Some(Icon::Settings),
            super::strings::actions::action_title(loc, "open_settings"),
            m.key_hint("open_settings"),
            false,
            ContextAction::OpenSettings,
        ));
        if !platform::IS_MACOS && frameless && !m.is_fullscreen() {
            entries.push(ContextEntry::Divider);
            entries.push(ContextEntry::item(
                "cm-vp-minimize",
                Some(Icon::Minimize),
                loc.pick("最小化", "Minimize"),
                None,
                false,
                ContextAction::MinimizeWindow,
            ));
            entries.push(ContextEntry::item(
                "cm-vp-maximize",
                Some(if window_maximized {
                    Icon::Restore
                } else {
                    Icon::Maximize
                }),
                if window_maximized {
                    loc.pick("还原窗口", "Restore Window")
                } else {
                    loc.pick("最大化", "Maximize")
                },
                None,
                false,
                ContextAction::ToggleMaximize,
            ));
            entries.push(ContextEntry::item(
                "cm-vp-quit",
                Some(Icon::Close),
                super::strings::actions::action_title(loc, "quit"),
                m.key_hint("quit"),
                false,
                ContextAction::Quit,
            ));
        }
    }

    entries
}

fn viewport_context_entries(m: &WindowShell, can_select_mixed: bool) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let kind = session.kind();
    let pinned = m.always_on_top_target();

    let mut out = Vec::new();
    if m.can_copy_photo() {
        for (id, icon, label, action) in [
            (
                "cm-vp-copy-image",
                Icon::Photo,
                loc.pick("复制图片", "Copy Image"),
                CopyPhoto::Image,
            ),
            (
                "cm-vp-copy-file",
                Icon::Layers,
                loc.pick("复制文件", "Copy File"),
                CopyPhoto::File,
            ),
        ] {
            if matches!(action, CopyPhoto::Image) && !m.can_copy_photo_pixels() {
                continue;
            }
            out.push(ContextEntry::item(
                id,
                Some(icon),
                label,
                None,
                false,
                ContextAction::CopyPhoto(action, m.playback().load_generation()),
            ));
        }
    }
    if m.photo_transfer.exporting() {
        let cancelling = m.photo_transfer.export_cancelling();
        out.push(ContextEntry::item(
            "cm-vp-cancel-export",
            Some(Icon::Close),
            if cancelling {
                loc.pick("正在取消复制照片…", "Cancelling Photo Export…")
            } else {
                loc.pick("取消复制照片", "Cancel Photo Export")
            },
            None,
            cancelling,
            ContextAction::CancelPhotoExport,
        ));
    } else if (kind == Some(Kind::Photo) || m.gallery_open()) && m.can_export_photos() {
        out.push(ContextEntry::item(
            "cm-vp-export-photos",
            Some(Icon::Folder),
            loc.pick("复制筛选结果到文件夹…", "Copy Filtered Photos to Folder…"),
            None,
            false,
            ContextAction::ExportPhotos,
        ));
    }

    if kind == Some(Kind::Video) {
        out.push(ContextEntry::item(
            "cm-vp-shot",
            Some(Icon::Camera),
            super::strings::actions::action_title(loc, "take_screenshot"),
            m.key_hint("take_screenshot"),
            false,
            ContextAction::TakeScreenshot,
        ));
        let aspect_prefix = loc.pick("画面比例", "Aspect Ratio");
        out.push(ContextEntry::item(
            "cm-vp-aspect",
            Some(Icon::Aspect),
            format!(
                "{aspect_prefix} · {}",
                super::strings::chrome::aspect_label(loc, session.state().aspect)
            ),
            m.key_hint("cycle_aspect"),
            false,
            ContextAction::CycleAspect,
        ));
    }
    if session.current_media_uri().is_some() {
        out.push(ContextEntry::item(
            "cm-vp-info",
            Some(Icon::Info),
            m.info_label(),
            m.key_hint("toggle_info"),
            m.overlays.info_open,
            ContextAction::ToggleInfo,
        ));
    }
    if let Some(path) = session.current() {
        out.push(ContextEntry::item(
            "cm-vp-reveal",
            Some(Icon::Folder),
            reveal_in_file_manager_label(loc),
            None,
            false,
            ContextAction::RevealLocal(path.to_path_buf()),
        ));
    }
    if !out.is_empty() {
        out.push(ContextEntry::Divider);
    }

    out.push(ContextEntry::item(
        "cm-vp-open",
        Some(Icon::FolderOpen),
        super::strings::actions::action_title(loc, "open_file"),
        m.key_hint("open_file"),
        false,
        ContextAction::OpenFile,
    ));
    if !can_select_mixed {
        out.push(ContextEntry::item(
            "cm-vp-open-folder",
            Some(Icon::Folder),
            super::strings::actions::action_title(loc, "open_folder"),
            m.key_hint("open_folder"),
            false,
            ContextAction::OpenFolder,
        ));
    }
    out.push(ContextEntry::item(
        "cm-vp-url",
        Some(Icon::Globe),
        super::strings::chrome::open_stream_label(loc),
        m.key_hint("open_url"),
        false,
        ContextAction::OpenUrl,
    ));
    out.push(ContextEntry::Divider);
    out.push(ContextEntry::item(
        "cm-vp-pin",
        Some(Icon::Pin),
        if pinned {
            loc.pick("取消窗口置顶", "Disable Always on Top")
        } else {
            loc.pick("窗口置顶", "Always on Top")
        },
        m.key_hint("toggle_always_on_top"),
        pinned,
        ContextAction::ToggleAlwaysOnTop,
    ));
    let frameless = m.settings().window_frame == WindowFrame::Frameless;
    out.push(ContextEntry::item(
        "cm-vp-frameless",
        Some(Icon::Frameless),
        super::strings::chrome::frame_toggle_label(loc, frameless),
        m.key_hint("toggle_window_frame"),
        frameless,
        ContextAction::ToggleWindowFrame,
    ));
    out
}

fn plugin_source_context_entries(
    m: &WindowShell,
    plugin_id: &str,
    source_id: &str,
    source_name: &str,
    configurable: bool,
    removable: bool,
) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let mut out = Vec::new();
    let is_active = matches!(
        m.catalog().active_source(),
        iris_app::ActiveSource::Plugin(ps)
            if ps.plugin_id == plugin_id && ps.source_id == source_id
    );
    if is_active {
        out.push(ContextEntry::item(
            "cm-ps-refresh",
            Some(Icon::Refresh),
            loc.pick("刷新", "Refresh"),
            None,
            false,
            ContextAction::PluginSourceRefresh {
                plugin_id: plugin_id.to_owned(),
                source_id: source_id.to_owned(),
            },
        ));
    }
    if configurable {
        out.push(ContextEntry::item(
            "cm-ps-edit",
            Some(Icon::Sliders),
            loc.pick("编辑", "Edit"),
            None,
            false,
            ContextAction::PluginSourceEdit {
                plugin_id: plugin_id.to_owned(),
                source_id: source_id.to_owned(),
                source_name: source_name.to_owned(),
            },
        ));
    }
    if removable {
        if !out.is_empty() {
            out.push(ContextEntry::Divider);
        }
        out.push(ContextEntry::item(
            "cm-ps-remove",
            Some(Icon::Close),
            loc.pick("移除", "Remove"),
            None,
            false,
            ContextAction::PluginSourceRemove {
                plugin_id: plugin_id.to_owned(),
                source_id: source_id.to_owned(),
            },
        ));
    }
    out
}

fn sidebar_folder_context_entries(m: &WindowShell, can_select_mixed: bool) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let mut out = Vec::new();
    if !can_select_mixed {
        out.push(ContextEntry::item(
            "cm-sbf-open-folder",
            Some(Icon::Folder),
            super::strings::actions::action_title(loc, "open_folder"),
            m.key_hint("open_folder"),
            false,
            ContextAction::OpenFolder,
        ));
    }
    out.push(ContextEntry::item(
        "cm-sbf-open-file",
        Some(Icon::FolderOpen),
        super::strings::actions::action_title(loc, "open_file"),
        m.key_hint("open_file"),
        false,
        ContextAction::OpenFile,
    ));
    out.push(ContextEntry::item(
        "cm-sbf-open-url",
        Some(Icon::Globe),
        super::strings::chrome::open_stream_label(loc),
        m.key_hint("open_url"),
        false,
        ContextAction::OpenUrl,
    ));

    let local_folder = m
        .catalog()
        .active_source()
        .is_local()
        .then(|| {
            m.catalog()
                .local_dir()
                .folder()
                .map(std::path::Path::to_path_buf)
        })
        .flatten();
    let has_active_dir = local_folder.is_some() || !m.catalog().active_source().is_local();
    let has_playable_items = m.catalog().playable_count() > 0;

    if has_active_dir {
        out.push(ContextEntry::Divider);
        out.push(ContextEntry::item(
            "cm-sbf-refresh",
            Some(Icon::Refresh),
            super::strings::actions::action_title(loc, "refresh_directory"),
            m.key_hint("refresh_directory"),
            false,
            ContextAction::RefreshDirectory,
        ));
        if has_playable_items {
            out.push(ContextEntry::item(
                "cm-sbf-queue-all",
                Some(Icon::Plus),
                loc.pick("加入当前目录全部媒体到队列", "Add Folder Media to Queue"),
                None,
                false,
                ContextAction::AppendCatalogToQueue,
            ));
        }
        if let Some(p) = local_folder {
            out.push(ContextEntry::item(
                "cm-sbf-reveal",
                Some(Icon::Folder),
                reveal_in_file_manager_label(loc),
                None,
                false,
                ContextAction::RevealLocal(p),
            ));
        }
    }

    let comfortable_rows = m.settings().sidebar_row_density.is_comfortable();
    let privacy_mode = m.settings().privacy_mode;
    out.push(ContextEntry::Divider);
    out.push(ContextEntry::item(
        "cm-sbf-row-density",
        Some(Icon::Filmstrip),
        if comfortable_rows {
            loc.pick("切换为紧凑列表 (1×)", "Compact List (1×)")
        } else {
            loc.pick("切换为大封面列表 (2×)", "Large Cover List (2×)")
        },
        None,
        comfortable_rows,
        ContextAction::ToggleSidebarRowDensity,
    ));
    out.push(ContextEntry::item(
        "cm-sbf-privacy-mode",
        Some(if privacy_mode {
            Icon::Check
        } else {
            Icon::Info
        }),
        if privacy_mode {
            loc.pick("隐私模式（已开启）", "Privacy Mode (On)")
        } else {
            loc.pick("开启隐私模式", "Enable Privacy Mode")
        },
        m.key_hint("toggle_privacy_mode"),
        privacy_mode,
        ContextAction::TogglePrivacyMode,
    ));

    let bookmarks = m.catalog().bookmarks();
    if !bookmarks.is_empty() {
        out.push(ContextEntry::Divider);
        out.push(ContextEntry::Header(
            loc.pick("切换常驻书签", "Switch Bookmark").to_string(),
        ));
        let cur_bm_id = m.catalog().current_location_bookmark_id();
        for (i, bm) in bookmarks.iter().take(8).enumerate() {
            let is_cur = cur_bm_id == Some(bm.id.as_str());
            out.push(ContextEntry::item(
                format!("cm-sbf-bm-{i}"),
                Some(Icon::Bookmark),
                bm.name.clone(),
                None,
                is_cur,
                ContextAction::OpenBookmark(bm.clone()),
            ));
        }
    }
    out
}

fn media_context_entries(
    m: &WindowShell,
    uri: &MediaUri,
    title: &str,
    kind: Option<Kind>,
    folder_id: Option<&str>,
) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let mut out = Vec::new();
    let is_fav = m.catalog().store().is_favorite(uri);
    let in_queue = m.catalog().queue().contains(uri);
    let has_prog = m.catalog().store().progress_ratio(uri).is_some();
    let is_folder = kind.is_none();

    out.push(ContextEntry::item(
        "cm-m-open",
        Some(if is_folder { Icon::Folder } else { Icon::Play }),
        if is_folder {
            loc.pick("进入此目录", "Open Folder")
        } else {
            loc.pick("立即打开播放", "Play Now")
        },
        None,
        false,
        ContextAction::MediaOpen {
            uri: uri.clone(),
            title: title.to_owned(),
            is_folder,
            folder_id: folder_id.map(str::to_owned),
        },
    ));
    out.push(ContextEntry::item(
        "cm-m-open-new-window",
        Some(Icon::Plus),
        loc.pick("在新窗口中打开", "Open in New Window"),
        None,
        false,
        ContextAction::MediaOpenInNewWindow {
            uri: uri.clone(),
            title: title.to_owned(),
            is_folder,
            folder_id: folder_id.map(str::to_owned),
        },
    ));

    if let Some(k) = kind {
        out.push(ContextEntry::item(
            "cm-m-queue",
            Some(if in_queue { Icon::Close } else { Icon::Plus }),
            if in_queue {
                loc.pick("从播放队列移除", "Remove from Queue")
            } else {
                loc.pick("加入播放队列", "Add to Queue")
            },
            None,
            in_queue,
            ContextAction::MediaToggleQueue {
                uri: uri.clone(),
                title: title.to_owned(),
                kind: k,
                in_queue,
            },
        ));
        out.push(ContextEntry::item(
            "cm-m-fav",
            Some(if is_fav { Icon::StarFill } else { Icon::Star }),
            if is_fav {
                loc.pick("取消收藏", "Remove Favorite")
            } else {
                loc.pick("加入收藏", "Add to Favorites")
            },
            None,
            is_fav,
            ContextAction::MediaToggleFavorite(uri.clone()),
        ));
    } else {
        if let Some(dir_path) = uri.as_local_path().map(std::path::Path::to_path_buf) {
            out.push(ContextEntry::item(
                "cm-m-queue-dir",
                Some(Icon::Plus),
                loc.pick("加入播放队列", "Add Folder to Queue"),
                None,
                false,
                ContextAction::QueueLocalFolder(dir_path),
            ));
        }
        out.push(ContextEntry::item(
            "cm-m-bm",
            Some(Icon::Bookmark),
            loc.pick("固定到常驻书签", "Pin Bookmark"),
            None,
            false,
            ContextAction::MediaPinBookmark {
                uri: uri.clone(),
                title: title.to_owned(),
                folder_id: folder_id.map(str::to_owned),
            },
        ));
    }

    if has_prog {
        out.push(ContextEntry::item(
            "cm-m-rst",
            Some(Icon::Refresh),
            loc.pick("清除播放进度记录", "Reset Playback Progress"),
            None,
            false,
            ContextAction::MediaResetProgress(uri.clone()),
        ));
    }

    out.push(ContextEntry::Divider);

    if let Some(p) = uri.as_local_path().map(std::path::Path::to_path_buf) {
        out.push(ContextEntry::item(
            "cm-m-reveal",
            Some(Icon::Folder),
            reveal_in_file_manager_label(loc),
            None,
            false,
            ContextAction::RevealLocal(p),
        ));
    }

    let copy_str = match uri {
        MediaUri::Local(p) => p.display().to_string(),
        other => other.to_uri_string(),
    };
    out.push(ContextEntry::item(
        "cm-m-copy",
        Some(Icon::Link),
        loc.pick("复制路径 / URI", "Copy Path / URI"),
        None,
        false,
        ContextAction::CopyText(copy_str),
    ));
    out
}

impl WindowShell {
    /// Read the action that Enter would trigger. Only fixed labels are
    /// observable; the probe never returns the selected path or menu text.
    #[cfg(feature = "devtools")]
    pub(super) fn focused_transfer_action(&self, window: &Window, cx: &App) -> &'static str {
        let Some(menu) = &self.overlays.context_menu else {
            return "closed";
        };
        let Some(index) = self.overlays.context_menu_index else {
            return "none";
        };
        let entries = build_context_entries(
            self,
            &menu.target,
            cx.can_select_mixed_files_and_dirs(),
            WindowShell::is_window_maximized(window),
        );
        let Some(ContextEntry::Item { action, .. }) = entries.get(index) else {
            return "none";
        };
        match action {
            ContextAction::CopyPhoto(CopyPhoto::Image, _) => "image",
            ContextAction::CopyPhoto(CopyPhoto::File, _) => "file",
            ContextAction::ExportPhotos => "export",
            ContextAction::CancelPhotoExport => "cancel",
            ContextAction::TakeScreenshot => "screenshot",
            _ => "other",
        }
    }

    pub(in crate::ui) fn open_context_menu_at(
        &mut self,
        pos: Point<Pixels>,
        target: ContextTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_anchored_menu() {
            return;
        }
        self.overlays
            .open_context_menu_with_inputs(ContextMenu { pos, target }, &mut self.text_inputs);
        self.reconcile_input_focus(window, cx);
        cx.stop_propagation();
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn toggle_context_menu_at(
        &mut self,
        pos: Point<Pixels>,
        target: ContextTarget,
        same_target: impl FnOnce(&ContextTarget) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_anchored_menu() {
            return;
        }
        if self
            .overlays
            .context_menu
            .as_ref()
            .is_some_and(|menu| same_target(&menu.target))
        {
            self.dismiss_context_menu(cx);
            self.reconcile_input_focus(window, cx);
            self.reconcile_dock_hover(window, cx);
            cx.stop_propagation();
            self.notify_ui(cx);
            return;
        }
        self.open_context_menu_at(pos, target, window, cx);
    }

    fn dismiss_context_menu(&mut self, cx: &mut Context<Self>) {
        self.overlays.context_menu = None;
        self.overlays.context_menu_index = None;
        self.wake_cursor(cx);
    }

    pub(in crate::ui) fn handle_context_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let can_select_mixed = cx.can_select_mixed_files_and_dirs();
        let Some(menu) = self.overlays.context_menu.as_ref() else {
            return false;
        };
        let entries = build_context_entries(
            self,
            &menu.target,
            can_select_mixed,
            WindowShell::is_window_maximized(window),
        );
        let len = entries.len();
        match ListCursor::handle_menu_key(key, self.overlays.context_menu_index, len, false, |i| {
            entries[i].is_selectable()
        }) {
            Some(MenuKeyAction::Move(idx)) => {
                self.overlays.context_menu_index = Some(idx);
                self.overlays.menu_scroll.scroll_to_item(idx);
                self.notify_ui(cx);
                true
            }
            Some(MenuKeyAction::Activate(idx)) => {
                if let Some(ContextEntry::Item { action, .. }) = entries.into_iter().nth(idx) {
                    self.execute_context_action(action, window, cx);
                    true
                } else {
                    false
                }
            }
            None => false,
        }
    }

    fn execute_context_action(
        &mut self,
        action: ContextAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_context_menu(cx);
        match action {
            ContextAction::CycleAspect
            | ContextAction::CopyPhoto(..)
            | ContextAction::ExportPhotos
            | ContextAction::CancelPhotoExport
            | ContextAction::TakeScreenshot
            | ContextAction::ToggleInfo => {
                self.execute_playback_context_action(action, w, cx);
            }
            ContextAction::PluginCommand { .. }
            | ContextAction::PluginSourceRefresh { .. }
            | ContextAction::PluginSourceEdit { .. }
            | ContextAction::PluginSourceRemove { .. } => {
                self.execute_plugin_context_action(action, w, cx);
            }
            ContextAction::MediaOpen { .. }
            | ContextAction::MediaOpenInNewWindow { .. }
            | ContextAction::MediaToggleQueue { .. }
            | ContextAction::MediaPinBookmark { .. }
            | ContextAction::MediaToggleFavorite(_)
            | ContextAction::MediaResetProgress(_)
            | ContextAction::CopyText(_) => {
                self.execute_media_context_action(action, w, cx);
            }
            other => {
                self.execute_workspace_context_action(other, w, cx);
            }
        }
        self.reconcile_input_focus(w, cx);
    }

    fn execute_playback_context_action(
        &mut self,
        action: ContextAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ContextAction::CycleAspect => {
                self.notify_ui(cx);
                self.cycle_aspect(&CycleAspect, w, cx);
            }
            ContextAction::CopyPhoto(kind, generation) => {
                self.notify_ui(cx);
                if generation == self.playback().load_generation() {
                    self.copy_photo(kind, w, cx);
                }
            }
            ContextAction::ExportPhotos => {
                self.notify_ui(cx);
                self.export_filtered_photos(cx);
            }
            ContextAction::CancelPhotoExport => {
                let _ = self.photo_transfer.cancel_export();
                self.notify_ui(cx);
            }
            ContextAction::TakeScreenshot => {
                self.notify_ui(cx);
                self.take_screenshot(&TakeScreenshot, w, cx);
            }
            ContextAction::ToggleInfo => {
                self.notify_ui(cx);
                self.toggle_info(&ToggleInfo, w, cx);
            }
            _ => unreachable!("non-playback context action"),
        }
    }

    fn execute_workspace_context_action(
        &mut self,
        action: ContextAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ContextAction::OpenFile => {
                self.notify_ui(cx);
                self.open_file(&OpenFile, w, cx);
            }
            ContextAction::OpenFolder => {
                self.notify_ui(cx);
                self.open_folder(&OpenFolder, w, cx);
            }
            ContextAction::OpenUrl => {
                self.open_builtin_dialog(BuiltinDialog::OpenUrl, w, cx);
            }
            ContextAction::RefreshDirectory => {
                self.notify_ui(cx);
                self.refresh_directory(&RefreshDirectory, w, cx);
            }
            ContextAction::AppendCatalogToQueue => {
                let loc = self.ui_locale();
                let added = self.app.extend_queue_from_catalog();
                self.broadcast_queue_changed_now(Some(w), cx);
                self.notify_ui(cx);
                let msg = match loc {
                    UiLocale::ZhHans => format!("已加入 {added} 个目录条目"),
                    UiLocale::En => format!("Added {added} folder item(s)"),
                };
                self.show_queue_update(msg, cx);
            }
            ContextAction::QueueLocalFolder(dir_path) => {
                self.queue_local_folder_async(dir_path, cx);
            }
            ContextAction::OpenBookmark(bm) => {
                self.notify_ui(cx);
                self.open_bookmark(&bm, cx);
            }
            ContextAction::ToggleSidebarRowDensity => {
                let loc = self.ui_locale();
                let (next, wb) = self.app.workbench_mut().toggle_sidebar_row_density();
                self.apply_workbench_changes(wb, Some(w), cx);
                self.show_toast(
                    match next {
                        SidebarRowDensity::Comfortable => {
                            loc.pick("侧栏列表：大封面 (2×)", "Sidebar List: Large Covers (2×)")
                        }
                        SidebarRowDensity::Compact => {
                            loc.pick("侧栏列表：紧凑 (1×)", "Sidebar List: Compact (1×)")
                        }
                    },
                    cx,
                );
            }
            ContextAction::TogglePrivacyMode => {
                self.toggle_privacy_mode(&TogglePrivacyMode, w, cx);
            }
            ContextAction::ToggleAlwaysOnTop => {
                self.toggle_always_on_top(&ToggleAlwaysOnTop, w, cx);
            }
            ContextAction::ToggleWindowFrame => {
                self.toggle_window_frame_action(&ToggleWindowFrame, w, cx);
            }
            ContextAction::RevealLocal(p) => {
                cx.reveal_path(&p);
                self.notify_ui(cx);
            }
            ContextAction::ReturnDefaultPreset => {
                self.activate_preset("default", Some(w), cx);
            }
            ContextAction::OpenSettings => {
                self.open_settings(&OpenSettings, w, cx);
            }
            ContextAction::MinimizeWindow => {
                self.minimize_window(w, cx);
            }
            ContextAction::ToggleMaximize => {
                platform::toggle_maximize(w);
                self.notify_ui(cx);
            }
            ContextAction::Quit => {
                cx.quit();
            }
            _ => unreachable!("non-workspace context action"),
        }
    }

    fn queue_local_folder_async(&mut self, dir_path: PathBuf, cx: &mut Context<Self>) {
        let epoch = self.app.privacy_epoch();
        cx.spawn(async move |this, cx| {
            let items: Vec<QueueItem> = cx
                .background_executor()
                .spawn(async move {
                    let resolved = library::safe_resolve_path(&dir_path);
                    library::scan_local_or_share(&resolved)
                        .entries
                        .into_iter()
                        .map(|e| QueueItem::from_local_entry(&e))
                        .collect()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_queue_local_folder(epoch, items, cx);
            });
        })
        .detach();
    }

    fn finish_queue_local_folder(
        &mut self,
        epoch: u64,
        items: Vec<QueueItem>,
        cx: &mut Context<Self>,
    ) {
        if self.app.privacy_epoch() != epoch {
            return;
        }
        let loc = self.ui_locale();
        if items.is_empty() {
            self.show_toast(
                loc.pick(
                    "该文件夹内没有可加入队列的媒体",
                    "No playable media found in folder",
                ),
                cx,
            );
            return;
        }
        let idle = self.playback_view().current_media_uri().is_none() && !self.media_load_pending();
        let (added, auto_open) = self.app.extend_queue_with_idle_check(items, idle);
        self.broadcast_queue_changed_now(None, cx);
        if let Some(q) = auto_open {
            self.open_media_uri(&q.uri, Some(q.title), cx);
        }
        self.notify_ui(cx);
        let msg = if added == 0 {
            loc.pick(
                "该目录媒体已在播放队列中",
                "Folder items are already in queue",
            )
            .to_owned()
        } else {
            match loc {
                UiLocale::ZhHans => format!("已追加 {added} 个目录媒体到播放队列"),
                UiLocale::En => format!("Added {added} folder item(s) to queue"),
            }
        };
        self.show_queue_update(msg, cx);
    }

    fn execute_plugin_context_action(
        &mut self,
        action: ContextAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ContextAction::PluginCommand {
                plugin_id,
                command_id,
            } => {
                self.notify_ui(cx);
                self.invoke_plugin_command(&plugin_id, &command_id, w, cx);
            }
            ContextAction::PluginSourceRefresh {
                plugin_id,
                source_id,
            } => {
                self.refresh_plugin_source(&plugin_id, &source_id, cx);
            }
            ContextAction::PluginSourceEdit {
                plugin_id,
                source_id,
                source_name,
            } => {
                self.open_inline_source_edit(&plugin_id, &source_id, &source_name, None, w, cx);
            }
            ContextAction::PluginSourceRemove {
                plugin_id,
                source_id,
            } => {
                let removing_active = matches!(
                    self.catalog().active_source(),
                    iris_app::ActiveSource::Plugin(ps)
                        if ps.plugin_id == plugin_id && ps.source_id == source_id
                );
                self.manage_plugin_source(
                    &plugin_id,
                    &source_id,
                    iris_api::SourceManageAction::Remove,
                    w,
                    cx,
                );
                if removing_active {
                    self.show_browse_page(super::state::BrowsePage::Home, cx);
                }
            }
            _ => unreachable!("non-plugin context action"),
        }
    }

    fn execute_media_context_action(
        &mut self,
        action: ContextAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ContextAction::MediaOpen {
                uri,
                title,
                is_folder,
                folder_id,
            } => {
                self.notify_ui(cx);
                if is_folder {
                    match &uri {
                        MediaUri::Local(p) => self.open_path(p, cx),
                        MediaUri::Plugin {
                            plugin_id,
                            source_id,
                            entry_id,
                        } => {
                            let f = folder_id.or_else(|| Some(entry_id.clone()));
                            self.browse_plugin_source(plugin_id, source_id, f, None, None, cx);
                        }
                        MediaUri::HttpUrl(url) => {
                            self.open_direct_stream_url(url, Some(title), cx);
                        }
                    }
                } else {
                    self.open_media_uri(&uri, Some(title), cx);
                    self.dismiss_floating_sidebar_if_open(cx);
                }
            }
            ContextAction::MediaOpenInNewWindow {
                uri,
                title,
                is_folder,
                folder_id,
            } => {
                self.notify_ui(cx);
                let wid = self.window_id;
                let action = if is_folder {
                    WindowLaunchAction::Folder { uri, folder_id }
                } else {
                    WindowLaunchAction::MediaUri {
                        uri,
                        title: Some(title),
                    }
                };
                cx.defer(move |cx| WindowManager::spawn_window_with_action(Some(wid), action, cx));
            }
            ContextAction::MediaToggleQueue {
                uri,
                title,
                kind,
                in_queue,
            } => {
                let loc = self.ui_locale();
                if in_queue {
                    self.app.remove_queue_uri(&uri);
                    self.show_queue_update(loc.pick("已从播放队列移除", "Removed from queue"), cx);
                } else {
                    self.app.push_queue_item(QueueItem::new(uri, title, kind));
                    self.show_queue_update(loc.pick("已加入播放队列", "Added to queue"), cx);
                }
                self.broadcast_queue_changed_now(Some(w), cx);
                self.notify_ui(cx);
            }
            ContextAction::MediaPinBookmark {
                uri,
                title,
                folder_id,
            } => {
                self.pin_bookmark(title, uri, folder_id, cx);
            }
            ContextAction::MediaToggleFavorite(uri) => {
                self.app.toggle_favorite(&uri);
                if !self.catalog().is_favorite_scan_in_flight() {
                    self.catalog_ui.favorite_scan = None;
                }
                self.scan_visible_favorites(cx);
                let wid = self.window_id;
                cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
                self.notify_ui(cx);
            }
            ContextAction::MediaResetProgress(uri) => {
                self.reset_item_progress(&uri, cx);
            }
            ContextAction::CopyText(copy_str) => {
                cx.write_to_clipboard(ClipboardItem::new_string(copy_str));
                let loc = self.ui_locale();
                self.show_toast(loc.pick("已复制到剪贴板", "Copied to clipboard"), cx);
            }
            _ => unreachable!("non-media context action"),
        }
    }
}
