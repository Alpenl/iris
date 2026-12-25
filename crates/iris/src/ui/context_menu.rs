//! Unified right-click context menu: `ContextTarget::Viewport` and a single
//! `ContextTarget::Media` covering local files/folders, HTTP streams, and plugin URIs,
//! with full `Up`/`Down`/`Home`/`End`/`Enter` keyboard navigation skipping dividers & headers.

use std::path::PathBuf;

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, IntoElement, ParentElement, Pixels, Point,
    SharedString, StatefulInteractiveElement, Styled, Window, prelude::FluentBuilder, px,
};
use iris_app::sidebar_pages::{PlaylistEdit, PlaylistRowKey};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::QueueItem;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::settings::{OnEof, Side, SidebarRowDensity, WindowFrame};

use super::WindowShell;
use super::actions::{
    ClearAbLoop, CycleAbLoop, CycleAspect, FrameBack, FrameForward, OpenCommandPalette, OpenFile,
    OpenFolder, OpenSettings, RefreshDirectory, RotateCw, TakeScreenshot, ToggleAlwaysOnTop,
    ToggleInfo, TogglePause, TogglePrivacyMode, ToggleWindowFrame,
};
use super::controls::playback_mode_icon;
use super::kit::list_row::with_kb_focus_ring;
use super::kit::modal::{menu_backdrop, menu_divider, menu_panel, menu_row};
use super::kit::{IconSize, ellipsis_text, hstack, icon};
use super::nav::{ListCursor, MenuKeyAction};
use super::photo_transfer::CopyPhoto;
use super::state::{BuiltinDialog, PopoverKind};
use super::strings::settings::media::on_eof_label;
use super::views::model_listener;
use super::window_manager::{WindowLaunchAction, WindowManager};
use crate::assets::Icon;
use crate::platform::{self, reveal_in_file_manager_label};
use crate::theme::ThemeTokens;

pub(super) use super::state::{ContextMenu, ContextTarget};

#[derive(Clone, Debug)]
enum ContextAction {
    Playlist(Box<PlaylistRowKey>, PlaylistEdit),
    TogglePause,
    SetPlaybackMode(OnEof),
    CycleAbLoop,
    ClearAbLoop,
    FrameBack,
    FrameForward,
    CycleAspect,
    Photo(&'static str),
    CopyPhoto(CopyPhoto, u64),
    SetDesktopBackground(u64),
    TrashPhoto(u64),
    ExportPhotos,
    CancelPhotoExport,
    RotateCw,
    TakeScreenshot,
    ToggleInfo,
    OpenFile,
    OpenFolder,
    OpenUrl,
    RefreshDirectory,
    AppendCatalogToQueue,
    QueueLocalFolder(PathBuf),
    OpenBookmark(PinnedBookmark),
    OpenCommandPalette,
    OpenNotes(bool),
    ToggleDirectory,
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
    OpenPresetsPopover,
    OpenSettings,
    ResetAppearance,
    MinimizeWindow,
    ToggleMaximize,
    Quit,
    MediaOpen {
        uri: MediaUri,
        catalog_row: Option<Box<MediaUri>>,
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
        catalog_row: Option<Box<MediaUri>>,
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
        checked: bool,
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
            checked: false,
            action,
        }
    }

    fn checked_item(
        id: impl Into<SharedString>,
        glyph: Option<Icon>,
        label: impl Into<SharedString>,
        checked: bool,
        action: ContextAction,
    ) -> Self {
        Self::Item {
            id: id.into(),
            glyph,
            label: label.into(),
            shortcut: None,
            active_accent: checked,
            checked,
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
        window.scale_factor() as f64,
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
                checked,
                action,
            } => {
                let kb_focused = focused_ix == Some(ix);
                let row = menu_row(id, glyph, label, shortcut, active_accent, t, cx)
                    .when(checked, |d| {
                        d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                    });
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
    scale_factor: f64,
) -> Vec<ContextEntry> {
    let mut entries =
        match target {
            ContextTarget::Viewport => viewport_context_entries(m, can_select_mixed, scale_factor),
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
            ContextTarget::Queue(key) => {
                let view = m.app.playlist_view();
                if !view.matches_row(key) {
                    return Vec::new();
                }
                let Some(item) = view.queue_item_by_index(key.occurrence()) else {
                    return Vec::new();
                };
                media_context_entries(
                    m,
                    &item.uri,
                    &item.title,
                    Some(item.kind),
                    None,
                    Some(key),
                    None,
                )
            }
            ContextTarget::Media {
                uri,
                catalog_row,
                title,
                kind,
                folder_id,
            } => {
                if let Some(row) = catalog_row
                    && !m.catalog().items().iter().any(|item| {
                        item.row_uri() == &**row && &item.uri == uri && item.is_playable()
                    })
                {
                    return Vec::new();
                }
                media_context_entries(
                    m,
                    uri,
                    title,
                    *kind,
                    folder_id.as_deref(),
                    None,
                    catalog_row.as_deref(),
                )
            }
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
        // Keep the settings and recovery actions accessible even with a custom theme.
        // Frameless Windows also offers system actions while the header is out of view.
        let loc = m.ui_locale();
        let frameless = m.settings().window_frame == WindowFrame::Frameless;
        entries.push(ContextEntry::Divider);
        entries.extend(viewport_preset_escape_entries(
            loc,
            &m.settings().active_preset,
            frameless,
        ));
        entries.push(ContextEntry::item(
            "cm-vp-settings",
            Some(Icon::Settings),
            super::strings::actions::action_title(loc, "open_settings"),
            m.key_hint("open_settings"),
            false,
            ContextAction::OpenSettings,
        ));
        entries.push(ContextEntry::item(
            "cm-vp-reset-ui",
            Some(Icon::Sliders),
            super::strings::chrome::reset_appearance_label(loc),
            m.key_hint("reset_appearance"),
            frameless,
            ContextAction::ResetAppearance,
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

fn viewport_preset_escape_entries(
    loc: UiLocale,
    active_preset: &str,
    frameless: bool,
) -> Vec<ContextEntry> {
    let mut out = Vec::new();
    let non_default = active_preset != "default";
    if non_default {
        out.push(ContextEntry::item(
            "cm-vp-return-default-preset",
            Some(Icon::Refresh),
            super::strings::presets::return_default_preset_action(loc),
            None,
            true,
            ContextAction::ReturnDefaultPreset,
        ));
    }
    if non_default || frameless {
        out.push(ContextEntry::item(
            "cm-vp-switch-preset",
            Some(Icon::Layers),
            super::strings::presets::switch_preset_action(loc),
            None,
            false,
            ContextAction::OpenPresetsPopover,
        ));
    }
    out
}

fn photo_context_entries(
    loc: UiLocale,
    fits_window: bool,
    actual_size: bool,
    filmstrip: Option<bool>,
    slideshow: Option<bool>,
    key_hint: impl Fn(&str) -> Option<SharedString>,
) -> Vec<ContextEntry> {
    let mut entries = Vec::with_capacity(4);
    let mut add = |id: &'static str, icon, label: &'static str, active| {
        entries.push(ContextEntry::item(
            format!("cm-vp-{id}"),
            Some(icon),
            label,
            key_hint(id),
            active,
            ContextAction::Photo(id),
        ));
    };
    add(
        "fit_image",
        Icon::Fit,
        loc.pick("适应窗口", "Fit to Window"),
        fits_window,
    );
    add(
        "toggle_image_size",
        Icon::Photo,
        loc.pick("原始大小 (1:1)", "Actual Size (1:1)"),
        actual_size,
    );
    if let Some(on) = filmstrip {
        add(
            "toggle_filmstrip",
            Icon::Filmstrip,
            if on {
                loc.pick("隐藏缩略图条", "Hide Filmstrip")
            } else {
                loc.pick("显示缩略图条", "Show Filmstrip")
            },
            on,
        );
    }
    if let Some(on) = slideshow {
        add(
            "toggle_slideshow",
            if on { Icon::Pause } else { Icon::Play },
            if on {
                loc.pick("暂停幻灯片", "Pause Slideshow")
            } else {
                loc.pick("开始幻灯片", "Start Slideshow")
            },
            on,
        );
    }
    entries
}

struct ViewportPlaybackMenuState {
    kind: Option<Kind>,
    paused: bool,
    is_live: bool,
    ab_start: Option<f64>,
    ab_end: Option<f64>,
    effective_mode: OnEof,
    in_queue: bool,
}

fn after_playback_entry_id(mode: OnEof) -> &'static str {
    match mode {
        OnEof::Pause => "cm-vp-eof-pause",
        OnEof::Next => "cm-vp-eof-next",
        OnEof::RepeatAll => "cm-vp-eof-repeat-all",
        OnEof::Loop => "cm-vp-eof-loop",
        OnEof::Shuffle => "cm-vp-eof-shuffle",
    }
}

fn after_playback_context_entries(
    loc: UiLocale,
    current: OnEof,
    in_queue: bool,
) -> Vec<ContextEntry> {
    let mut out = Vec::with_capacity(OnEof::ALL.len() + 1);
    out.push(ContextEntry::Header(
        loc.pick("播完后", "After Playback").to_string(),
    ));
    for mode in OnEof::ALL {
        let label = if in_queue && mode == OnEof::Pause {
            loc.pick("本曲播完暂停", "Pause After Current")
        } else {
            on_eof_label(loc, mode)
        };
        out.push(ContextEntry::checked_item(
            after_playback_entry_id(mode),
            Some(playback_mode_icon(mode)),
            label,
            current == mode,
            ContextAction::SetPlaybackMode(mode),
        ));
    }
    out
}

fn viewport_playback_context_entries(
    loc: UiLocale,
    state: ViewportPlaybackMenuState,
    key_hint: impl Fn(&str) -> Option<SharedString>,
) -> Vec<ContextEntry> {
    if !matches!(state.kind, Some(Kind::Video | Kind::Audio)) {
        return Vec::new();
    }
    let mut out = Vec::new();
    out.push(ContextEntry::item(
        "cm-vp-play",
        Some(if state.paused {
            Icon::Play
        } else {
            Icon::Pause
        }),
        if state.paused {
            loc.pick("播放", "Play")
        } else {
            loc.pick("暂停", "Pause")
        },
        key_hint("toggle_pause"),
        false,
        ContextAction::TogglePause,
    ));
    if !state.is_live {
        out.push(ContextEntry::item(
            "cm-vp-ab",
            Some(Icon::Repeat),
            super::strings::actions::action_title(loc, "cycle_ab_loop"),
            key_hint("cycle_ab_loop"),
            state.ab_start.is_some(),
            ContextAction::CycleAbLoop,
        ));
        if state.ab_start.is_some() || state.ab_end.is_some() {
            out.push(ContextEntry::item(
                "cm-vp-ab-clear",
                None,
                super::strings::actions::action_title(loc, "clear_ab_loop"),
                key_hint("clear_ab_loop"),
                false,
                ContextAction::ClearAbLoop,
            ));
        }
        if state.kind == Some(Kind::Video) {
            out.push(ContextEntry::item(
                "cm-vp-frame-back",
                None,
                super::strings::actions::action_title(loc, "frame_back"),
                key_hint("frame_back"),
                false,
                ContextAction::FrameBack,
            ));
            out.push(ContextEntry::item(
                "cm-vp-frame-forward",
                None,
                super::strings::actions::action_title(loc, "frame_forward"),
                key_hint("frame_forward"),
                false,
                ContextAction::FrameForward,
            ));
        }
        out.push(ContextEntry::Divider);
        out.extend(after_playback_context_entries(
            loc,
            state.effective_mode,
            state.in_queue,
        ));
    }
    out.push(ContextEntry::Divider);
    out
}

fn viewport_context_entries(
    m: &WindowShell,
    can_select_mixed: bool,
    scale_factor: f64,
) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let kind = session.kind();
    let st = session.state();
    let cur_uri = session.current_media_uri();
    let cur_local = session
        .current()
        .map(std::path::Path::to_path_buf)
        .or_else(|| {
            cur_uri
                .as_ref()
                .and_then(|u| u.as_archive().map(|(archive, _)| archive.to_path_buf()))
        });
    let pinned = m.always_on_top_target();

    let mut out = viewport_playback_context_entries(
        loc,
        ViewportPlaybackMenuState {
            kind,
            paused: st.paused,
            is_live: st.is_live,
            ab_start: st.ab_start,
            ab_end: st.ab_end,
            effective_mode: m.app.effective_playback_mode(),
            in_queue: m.app.is_queue_active_for_current(),
        },
        |id| m.key_hint(id),
    );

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
    if m.can_set_desktop_background() {
        out.push(ContextEntry::item(
            "cm-vp-desktop-background",
            Some(Icon::Fullscreen),
            loc.pick("设为桌面背景", "Set as Desktop Background"),
            None,
            false,
            ContextAction::SetDesktopBackground(m.playback().load_generation()),
        ));
    }
    if m.can_trash_photo() {
        out.push(ContextEntry::item(
            "cm-vp-trash-photo",
            Some(Icon::DeleteImage),
            super::strings::actions::action_title(loc, "photo_trash"),
            m.key_hint("photo_trash"),
            false,
            ContextAction::TrashPhoto(m.playback().load_generation()),
        ));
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

    if kind == Some(Kind::Photo) && !session.is_failed() {
        if m.photo_animated() {
            let paused = m.photo_animation_paused();
            out.push(ContextEntry::item(
                "cm-vp-animation",
                Some(if paused { Icon::Play } else { Icon::Pause }),
                if paused {
                    loc.pick("播放动图", "Play Animation")
                } else {
                    loc.pick("暂停动图", "Pause Animation")
                },
                m.key_hint("toggle_pause"),
                false,
                ContextAction::TogglePause,
            ));
        }
        let playing = m.catalog_ui.slideshow.is_active();
        out.extend(photo_context_entries(
            loc,
            m.photo_fits_window(),
            m.photo_at_actual_size(scale_factor),
            m.photo_filmstrip_available()
                .then_some(m.settings().photo_filmstrip),
            (playing || m.can_step_photo(1)).then_some(playing),
            |id| m.key_hint(id),
        ));
        out.push(ContextEntry::Divider);
    }
    if kind == Some(Kind::Video) {
        let aspect_prefix = loc.pick("画面比例", "Aspect Ratio");
        out.push(ContextEntry::item(
            "cm-vp-aspect",
            Some(Icon::Aspect),
            format!(
                "{aspect_prefix} · {}",
                super::strings::chrome::aspect_label(loc, st.aspect)
            ),
            m.key_hint("cycle_aspect"),
            false,
            ContextAction::CycleAspect,
        ));
    }
    if matches!(kind, Some(Kind::Video | Kind::Photo)) {
        out.push(ContextEntry::item(
            "cm-vp-rot",
            Some(Icon::Rotate),
            super::strings::actions::action_title(loc, "rotate_cw"),
            m.key_hint("rotate_cw"),
            false,
            ContextAction::RotateCw,
        ));
    }
    if kind == Some(Kind::Video)
        || (kind == Some(Kind::Photo)
            && !m.photo_animated()
            && !m.photos.comparing()
            && !m.photo_open_failed()
            && (session.native_photo_rotation().is_none() || m.can_copy_photo_pixels()))
    {
        out.push(ContextEntry::item(
            "cm-vp-shot",
            Some(Icon::Camera),
            super::strings::actions::action_title(loc, "take_screenshot"),
            m.key_hint("take_screenshot"),
            false,
            ContextAction::TakeScreenshot,
        ));
    }
    if cur_uri.is_some() {
        out.push(ContextEntry::item(
            "cm-vp-info",
            Some(Icon::Info),
            m.info_label(),
            m.key_hint("toggle_info"),
            m.overlays.info_open,
            ContextAction::ToggleInfo,
        ));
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
    out.push(ContextEntry::item(
        "cm-vp-palette",
        Some(Icon::Command),
        super::strings::actions::action_title(loc, "open_palette"),
        m.key_hint("open_palette"),
        false,
        ContextAction::OpenCommandPalette,
    ));
    out.push(ContextEntry::item(
        "cm-vp-notes",
        Some(Icon::Bookmark),
        loc.pick("打开笔记", "Open Notes"),
        None,
        false,
        ContextAction::OpenNotes(false),
    ));
    if m.playback_view().is_loaded() && !m.settings().privacy_mode && !m.media_load_pending() {
        out.push(ContextEntry::item(
            "cm-vp-media-notes",
            Some(Icon::Bookmark),
            loc.pick("打开当前媒体笔记", "Open Current Media Notes"),
            None,
            false,
            ContextAction::OpenNotes(true),
        ));
    }
    let sidebar_icon = if m.page_open() || m.settings().directory_side == Side::Left {
        Icon::PanelLeft
    } else {
        Icon::PanelRight
    };
    out.push(ContextEntry::item(
        "cm-vp-sidebar",
        Some(sidebar_icon),
        m.sidebar_toggle().1,
        m.key_hint("toggle_directory"),
        false,
        ContextAction::ToggleDirectory,
    ));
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
    if let Some(p) = cur_local {
        out.push(ContextEntry::Divider);
        out.push(ContextEntry::item(
            "cm-vp-reveal",
            Some(Icon::Folder),
            reveal_in_file_manager_label(loc),
            None,
            false,
            ContextAction::RevealLocal(p),
        ));
    }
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

    let local_folder = match m.catalog().active_source() {
        iris_app::ActiveSource::Local => m
            .catalog()
            .local_dir()
            .folder()
            .map(std::path::Path::to_path_buf),
        iris_app::ActiveSource::Archive => m
            .catalog()
            .archive_dir()
            .map(|d| d.archive_path().to_path_buf()),
        iris_app::ActiveSource::Plugin(_) => None,
    };
    let has_active_dir = local_folder.is_some()
        || matches!(
            m.catalog().active_source(),
            iris_app::ActiveSource::Plugin(_)
        );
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
        let current = m.catalog().current_location_bookmark();
        for (i, bm) in bookmarks.iter().take(8).enumerate() {
            let is_cur = current == Some(bm);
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
    queue_row: Option<&PlaylistRowKey>,
    catalog_row: Option<&MediaUri>,
) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let mut out = Vec::new();
    let is_fav = m.catalog().store().is_favorite(uri);
    let in_queue = m.catalog().queue().contains(uri);
    let has_prog = m.catalog().store().watched_ratio(uri).is_some();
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
        match queue_row {
            Some(key) => ContextAction::Playlist(Box::new(key.clone()), PlaylistEdit::Play),
            None => ContextAction::MediaOpen {
                uri: uri.clone(),
                catalog_row: catalog_row.cloned().map(Box::new),
                title: title.to_owned(),
                is_folder,
                folder_id: folder_id.map(str::to_owned),
            },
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
            queue_row.map(|_| {
                gpui::SharedString::from(if crate::platform::IS_MACOS {
                    "⌫"
                } else {
                    "Del"
                })
            }),
            in_queue,
            match queue_row {
                Some(key) => ContextAction::Playlist(Box::new(key.clone()), PlaylistEdit::Remove),
                None => ContextAction::MediaToggleQueue {
                    uri: uri.clone(),
                    catalog_row: catalog_row.cloned().map(Box::new),
                    title: title.to_owned(),
                    kind: k,
                    in_queue,
                },
            },
        ));
        if let Some(key) = queue_row {
            let view = m.app.playlist_view();
            if let Some(slot) = view.queue_slot(key.occurrence()) {
                for (id, delta, label) in [
                    ("cm-q-up", -1, loc.pick("上移", "Move Up")),
                    ("cm-q-down", 1, loc.pick("下移", "Move Down")),
                ] {
                    if slot
                        .checked_add_signed(delta)
                        .is_some_and(|next| next < view.queue_len())
                    {
                        out.push(ContextEntry::item(
                            id,
                            None,
                            label,
                            None,
                            false,
                            ContextAction::Playlist(
                                Box::new(key.clone()),
                                PlaylistEdit::MoveBy(delta),
                            ),
                        ));
                    }
                }
            }
        }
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

    let reveal_path = match uri {
        MediaUri::Local(p) => Some(p.clone()),
        MediaUri::Archive { archive, .. } => Some(archive.clone()),
        MediaUri::HttpUrl(_) | MediaUri::Plugin { .. } => None,
    };
    if let Some(p) = reveal_path {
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
            window.scale_factor() as f64,
        );
        let Some(ContextEntry::Item { action, .. }) = entries.get(index) else {
            return "none";
        };
        match action {
            ContextAction::CopyPhoto(CopyPhoto::Image, _) => "image",
            ContextAction::CopyPhoto(CopyPhoto::File, _) => "file",
            ContextAction::SetDesktopBackground(_) => "background",
            ContextAction::TrashPhoto(_) => "trash",
            ContextAction::ExportPhotos => "export",
            ContextAction::CancelPhotoExport => "cancel",
            ContextAction::TakeScreenshot => "screenshot",
            _ => "other",
        }
    }

    pub(in crate::ui) fn child_context_menu(
        model: &Entity<Self>,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let menu = model.read(cx).overlays.context_menu.as_ref()?;
        (menu.child == Some(window.window_handle().window_id()))
            .then(|| render_context_menu(model, menu, window, cx).into_any_element())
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
        self.overlays.open_context_menu_with_inputs(
            ContextMenu {
                pos,
                target,
                child: (window.window_handle() != self.window_handle)
                    .then(|| window.window_handle().window_id()),
            },
            &mut self.text_inputs,
        );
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
            window.scale_factor() as f64,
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
            ContextAction::TogglePause
            | ContextAction::SetPlaybackMode(_)
            | ContextAction::CycleAbLoop
            | ContextAction::ClearAbLoop
            | ContextAction::FrameBack
            | ContextAction::FrameForward
            | ContextAction::CycleAspect
            | ContextAction::Photo(_)
            | ContextAction::CopyPhoto(..)
            | ContextAction::SetDesktopBackground(_)
            | ContextAction::TrashPhoto(_)
            | ContextAction::ExportPhotos
            | ContextAction::CancelPhotoExport
            | ContextAction::RotateCw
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
            ContextAction::Playlist(key, edit) => {
                if edit == PlaylistEdit::Remove {
                    self.remove_playlist_queue_row(&key, false, Some(w), cx);
                } else if self.activate_playlist_row(&key, edit, cx) && edit != PlaylistEdit::Play {
                    self.clamp_playlist_focus();
                    self.broadcast_queue_changed_now(Some(w), cx);
                    self.notify_ui(cx);
                }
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
            ContextAction::TogglePause => {
                self.notify_ui(cx);
                self.toggle_pause(&TogglePause, w, cx);
            }
            ContextAction::SetPlaybackMode(mode) => {
                self.notify_ui(cx);
                self.apply_playback_mode_selection(mode, Some(w), cx);
            }
            ContextAction::CycleAbLoop => {
                self.notify_ui(cx);
                self.cycle_ab_loop(&CycleAbLoop, w, cx);
            }
            ContextAction::ClearAbLoop => {
                self.notify_ui(cx);
                self.clear_ab_loop(&ClearAbLoop, w, cx);
            }
            ContextAction::FrameBack => {
                self.notify_ui(cx);
                self.frame_back(&FrameBack, w, cx);
            }
            ContextAction::FrameForward => {
                self.notify_ui(cx);
                self.frame_forward(&FrameForward, w, cx);
            }
            ContextAction::CycleAspect => {
                self.notify_ui(cx);
                self.cycle_aspect(&CycleAspect, w, cx);
            }
            ContextAction::Photo(id) => {
                self.notify_ui(cx);
                if self.playback_view().kind() == Some(Kind::Photo) {
                    self.dispatch_action_id(id, w, cx);
                }
            }
            ContextAction::CopyPhoto(kind, generation) => {
                self.notify_ui(cx);
                if generation == self.playback().load_generation() {
                    self.copy_photo(kind, w, cx);
                }
            }
            ContextAction::SetDesktopBackground(generation) => {
                self.notify_ui(cx);
                if generation == self.playback().load_generation() {
                    self.set_desktop_background(w, cx);
                }
            }
            ContextAction::TrashPhoto(generation) => {
                self.notify_ui(cx);
                if generation == self.playback().load_generation() {
                    self.trash_current_photo(w, cx);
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
            ContextAction::RotateCw => {
                self.notify_ui(cx);
                self.rotate_cw(&RotateCw, w, cx);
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
            ContextAction::OpenNotes(media) => self.open_notes(media, cx),
            ContextAction::OpenCommandPalette => {
                self.open_command_palette(&OpenCommandPalette, w, cx);
            }
            ContextAction::ToggleDirectory => {
                self.toggle_directory_with_kb(false, w, cx);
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
            ContextAction::OpenPresetsPopover => {
                self.toggle_popover(PopoverKind::Presets, w, cx);
            }
            ContextAction::OpenSettings => {
                self.open_settings(&OpenSettings, w, cx);
            }
            ContextAction::ResetAppearance => {
                self.reset_appearance(w, cx);
            }
            ContextAction::MinimizeWindow => {
                self.minimize_window(w, cx);
            }
            ContextAction::ToggleMaximize => {
                platform::toggle_maximize(w);
                self.notify_ui(cx);
            }
            ContextAction::Quit => {
                crate::ui::WindowManager::request_quit(cx);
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
                    if resolved.metadata().is_ok_and(|m| m.is_file())
                        && iris_core::archive::is_archive(&resolved)
                    {
                        iris_core::archive::index_archive(&resolved)
                            .map(|dir| {
                                let archive = dir.archive_path().to_path_buf();
                                dir.entries
                                    .into_iter()
                                    .map(|e| {
                                        QueueItem::new(
                                            MediaUri::archive(&archive, e.entry_path),
                                            e.name,
                                            e.kind,
                                        )
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        library::scan_local_or_share(&resolved)
                            .entries
                            .into_iter()
                            .map(|e| QueueItem::from_local_entry(&e))
                            .collect()
                    }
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
        let (added, auto_open) = self.app.insert_queue_items(items, None, idle);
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
                catalog_row,
                title,
                is_folder,
                folder_id,
            } => {
                self.notify_ui(cx);
                if is_folder {
                    match &uri {
                        MediaUri::Local(p) => self.open_path(p, cx),
                        MediaUri::Archive { archive, entry } => {
                            self.open_archive_entry(archive, entry, cx);
                        }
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
                    if let Some(row) = catalog_row {
                        let Some(item) = self
                            .catalog()
                            .items()
                            .iter()
                            .find(|item| item.row_uri() == &*row && item.uri == uri)
                            .cloned()
                        else {
                            return;
                        };
                        self.open_catalog_item(item, cx);
                    } else {
                        self.open_media_uri(&uri, Some(title), cx);
                    }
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
                catalog_row,
                title,
                kind,
                in_queue,
            } => {
                let loc = self.ui_locale();
                if in_queue {
                    self.app.remove_queue_uri(&uri);
                    self.show_queue_update(loc.pick("已从播放队列移除", "Removed from queue"), cx);
                } else {
                    let item = QueueItem::new(uri, title, kind);
                    let added = match catalog_row {
                        Some(row) => {
                            self.app
                                .insert_catalog_queue_item(item, &row, None, false)
                                .0
                                > 0
                        }
                        None => self.app.push_queue_item(item),
                    };
                    if !added {
                        return;
                    }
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

#[cfg(test)]
mod tests {
    use iris_core::library::Kind;
    use iris_core::locale::UiLocale;
    use iris_core::settings::OnEof;

    use super::{
        ContextAction, ContextEntry, ViewportPlaybackMenuState, after_playback_entry_id,
        photo_context_entries, viewport_playback_context_entries, viewport_preset_escape_entries,
    };
    use crate::ui::controls::playback_mode_icon;
    use crate::ui::nav::{ListCursor, MenuKeyAction};
    use crate::ui::strings::settings::media::on_eof_label;

    #[test]
    fn viewport_playback_menu_lists_all_five_after_playback_modes_with_active_check() {
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let expected_header = loc.pick("播完后", "After Playback");
            for active_mode in OnEof::ALL {
                let entries = viewport_playback_context_entries(
                    loc,
                    ViewportPlaybackMenuState {
                        kind: Some(Kind::Video),
                        paused: false,
                        is_live: false,
                        ab_start: None,
                        ab_end: None,
                        effective_mode: active_mode,
                        in_queue: false,
                    },
                    |_| None,
                );
                assert!(
                    entries
                        .iter()
                        .any(|e| matches!(e, ContextEntry::Header(h) if h == expected_header)),
                    "missing after-playback header for {loc:?}"
                );
                // Legacy redundant cycle/loop items must not reappear.
                assert!(!entries.iter().any(|e| matches!(
                    e,
                    ContextEntry::Item { id, .. }
                        if matches!(id.as_ref(), "cm-vp-playback-mode" | "cm-vp-loop")
                )));
                let mode_items: Vec<_> = entries
                    .iter()
                    .filter_map(|e| match e {
                        ContextEntry::Item {
                            id,
                            glyph,
                            label,
                            shortcut,
                            active_accent,
                            checked,
                            action: ContextAction::SetPlaybackMode(mode),
                        } => Some((
                            id.as_ref(),
                            *glyph,
                            label.as_ref(),
                            shortcut.as_ref(),
                            *active_accent,
                            *checked,
                            *mode,
                        )),
                        _ => None,
                    })
                    .collect();
                assert_eq!(mode_items.len(), OnEof::ALL.len());
                for ((id, glyph, label, shortcut, active_accent, checked, mode), expected) in
                    mode_items.into_iter().zip(OnEof::ALL)
                {
                    assert_eq!(mode, expected);
                    assert_eq!(id, after_playback_entry_id(expected));
                    assert_eq!(glyph, Some(playback_mode_icon(expected)));
                    assert_eq!(label, on_eof_label(loc, expected));
                    assert!(shortcut.is_none());
                    assert_eq!(checked, expected == active_mode);
                    assert_eq!(active_accent, expected == active_mode);
                }
            }
        }

        // Keyboard navigation skips the Divider and Header straight onto all 5 modes.
        let entries = viewport_playback_context_entries(
            UiLocale::ZhHans,
            ViewportPlaybackMenuState {
                kind: Some(Kind::Audio),
                paused: true,
                is_live: false,
                ab_start: None,
                ab_end: None,
                effective_mode: OnEof::RepeatAll,
                in_queue: false,
            },
            |_| None,
        );
        // Audio omits video-only frame stepping but retains all 5 after-playback modes.
        assert!(!entries.iter().any(|e| matches!(
            e,
            ContextEntry::Item { id, .. }
                if matches!(id.as_ref(), "cm-vp-frame-back" | "cm-vp-frame-forward")
        )));
        let selectable: Vec<_> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.is_selectable().then_some(i))
            .collect();
        // Play, A-B Loop, then the 5 OnEof modes.
        assert_eq!(selectable.len(), 2 + OnEof::ALL.len());
        let after_ab =
            ListCursor::handle_menu_key("down", Some(selectable[1]), entries.len(), false, |i| {
                entries[i].is_selectable()
            });
        assert_eq!(after_ab, Some(MenuKeyAction::Move(selectable[2])));
        assert!(matches!(
            &entries[selectable[2]],
            ContextEntry::Item {
                action: ContextAction::SetPlaybackMode(OnEof::Pause),
                ..
            }
        ));
    }

    #[test]
    fn viewport_playback_menu_supports_active_queue_pause_after_current_and_skips_live_and_photo() {
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            let pause_after_current = loc.pick("本曲播完暂停", "Pause After Current");
            for active_mode in [OnEof::Pause, OnEof::RepeatAll] {
                let entries = viewport_playback_context_entries(
                    loc,
                    ViewportPlaybackMenuState {
                        kind: Some(Kind::Video),
                        paused: false,
                        is_live: false,
                        ab_start: None,
                        ab_end: None,
                        effective_mode: active_mode,
                        in_queue: true,
                    },
                    |_| None,
                );
                let pause_item = entries
                    .iter()
                    .find_map(|e| match e {
                        ContextEntry::Item {
                            id,
                            label,
                            active_accent,
                            checked,
                            action: ContextAction::SetPlaybackMode(OnEof::Pause),
                            ..
                        } => Some((id.as_ref(), label.as_ref(), *active_accent, *checked)),
                        _ => None,
                    })
                    .expect("Pause entry present");
                assert_eq!(pause_item.0, "cm-vp-eof-pause");
                assert_eq!(pause_item.1, pause_after_current);
                assert_eq!(pause_item.2, active_mode == OnEof::Pause);
                assert_eq!(pause_item.3, active_mode == OnEof::Pause);
            }
        }

        // Live streams expose only Play/Pause + trailing divider, no after-playback modes.
        let live = viewport_playback_context_entries(
            UiLocale::ZhHans,
            ViewportPlaybackMenuState {
                kind: Some(Kind::Video),
                paused: false,
                is_live: true,
                ab_start: None,
                ab_end: None,
                effective_mode: OnEof::Pause,
                in_queue: false,
            },
            |_| None,
        );
        assert!(!live.iter().any(|e| matches!(
            e,
            ContextEntry::Item {
                action: ContextAction::SetPlaybackMode(_),
                ..
            } | ContextEntry::Header(_)
        )));

        // Photos and idle viewports are completely unaffected.
        for kind in [Some(Kind::Photo), None] {
            assert!(
                viewport_playback_context_entries(
                    UiLocale::ZhHans,
                    ViewportPlaybackMenuState {
                        kind,
                        paused: false,
                        is_live: false,
                        ab_start: None,
                        ab_end: None,
                        effective_mode: OnEof::Next,
                        in_queue: false,
                    },
                    |_| None,
                )
                .is_empty()
            );
        }
    }

    #[test]
    fn photo_menu_uses_current_view_and_live_bindings_and_omits_unavailable_actions() {
        let entries = photo_context_entries(
            UiLocale::ZhHans,
            false,
            true,
            Some(true),
            Some(false),
            |id| (id == "toggle_image_size").then(|| "Alt+1".into()),
        );
        assert_eq!(entries.len(), 4);
        for (entry, (expected, text, enabled)) in entries.iter().zip([
            ("fit_image", "适应窗口", false),
            ("toggle_image_size", "原始大小 (1:1)", true),
            ("toggle_filmstrip", "隐藏缩略图条", true),
            ("toggle_slideshow", "开始幻灯片", false),
        ]) {
            let ContextEntry::Item {
                label,
                action: ContextAction::Photo(id),
                active_accent,
                shortcut,
                ..
            } = entry
            else {
                panic!("expected a photo action")
            };
            assert_eq!(*id, expected);
            assert!(iris_core::keymap::find_action(id).is_some());
            assert_eq!(label.as_ref(), text);
            assert_eq!(*active_accent, enabled);
            assert_eq!(
                shortcut.as_ref().map(gpui::SharedString::as_str),
                (expected == "toggle_image_size").then_some("Alt+1")
            );
        }
        let single = photo_context_entries(UiLocale::En, true, false, None, None, |_| None);
        assert_eq!(single.len(), 2);
        assert!(matches!(
            &single[0],
            ContextEntry::Item {
                active_accent: true,
                action: ContextAction::Photo("fit_image"),
                ..
            }
        ));
        let playing =
            photo_context_entries(UiLocale::En, false, false, Some(false), Some(true), |_| {
                None
            });
        assert!(
            matches!(&playing[2], ContextEntry::Item {label, active_accent: false, ..} if label.as_ref() == "Show Filmstrip")
        );
        assert!(
            matches!(&playing[3], ContextEntry::Item {label, active_accent: true, ..} if label.as_ref() == "Pause Slideshow")
        );
    }

    #[test]
    fn viewport_preset_escape_entries_cover_non_default_presets_and_frameless() {
        assert!(viewport_preset_escape_entries(UiLocale::ZhHans, "default", false).is_empty());

        let frameless_default = viewport_preset_escape_entries(UiLocale::En, "default", true);
        assert_eq!(frameless_default.len(), 1);
        assert!(matches!(
            &frameless_default[0],
            ContextEntry::Item {
                id,
                label,
                active_accent: false,
                action: ContextAction::OpenPresetsPopover,
                ..
            } if id.as_ref() == "cm-vp-switch-preset" && label.as_ref() == "Switch Preset…"
        ));

        for non_standard in [false, true] {
            let entries = viewport_preset_escape_entries(
                UiLocale::ZhHans,
                "plugin:hongguo:binge-16-9",
                non_standard,
            );
            assert_eq!(entries.len(), 2);
            assert!(matches!(
                &entries[0],
                ContextEntry::Item {
                    id,
                    label,
                    active_accent: true,
                    action: ContextAction::ReturnDefaultPreset,
                    ..
                } if id.as_ref() == "cm-vp-return-default-preset"
                    && label.as_ref() == "退回默认预设"
            ));
            assert!(matches!(
                &entries[1],
                ContextEntry::Item {
                    id,
                    label,
                    active_accent: false,
                    action: ContextAction::OpenPresetsPopover,
                    ..
                } if id.as_ref() == "cm-vp-switch-preset" && label.as_ref() == "切换预设…"
            ));
        }
    }
}
