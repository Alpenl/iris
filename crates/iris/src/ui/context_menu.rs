//! Right-click menus for the viewport, browser and playlist. Pointer and keyboard
//! activation resolve the same action against the current target before dispatch.

use crate::ui::strings::feedback;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    AnyElement, App, ClipboardItem, Context, ElementId, Entity, IntoElement, ParentElement, Pixels,
    Point, SharedString, StatefulInteractiveElement, Styled, Window, prelude::FluentBuilder, px,
};
use iris_app::sidebar_pages::{
    PlaylistEdit, PlaylistRowKey, PlaylistTarget, PlaylistView, PlaylistVirtualRow,
};
use iris_app::{ActiveSource, CatalogController};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::{CatalogItem, CatalogItemKind, QueueItem};
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::settings::{OnEof, Side, SidebarRowDensity, WindowFrame};

use super::WindowShell;
use super::actions::MenuPluginCommand;
use super::controls::playback_mode_icon;
use super::kit::list_row::with_kb_focus_ring;
use super::kit::modal::{menu_backdrop, menu_divider, menu_panel, menu_row};
use super::kit::{IconSize, ellipsis_text, hstack, icon, stable_element_id};
use super::nav::MenuKey;
use super::photo_transfer::CopyPhoto;
use super::state::{ActiveOverlayLayer, PopoverKind};
use super::strings::actions::action_title;
use super::strings::settings::media::effective_on_eof_label;
use super::views::model_listener;
use super::window_manager::{WindowLaunchAction, WindowManager};
use crate::assets::Icon;
use crate::platform::{self, reveal_in_file_manager_label};
use crate::theme::ThemeTokens;

pub(super) use super::state::{ContextMenu, ContextTarget};

#[derive(Clone, Debug, Hash)]
enum ContextAction {
    Action(&'static str),
    Playlist(Box<PlaylistRowKey>, PlaylistEdit),
    SetPlaybackMode(OnEof),
    CopyPhoto(CopyPhoto, u64),
    SetDesktopBackground(u64),
    TrashPhoto(u64),
    ExportPhotos,
    CancelPhotoExport,
    AppendCatalogToQueue,
    QueueLocalFolder(PathBuf),
    OpenBookmark(PinnedBookmark),
    OpenNotes(bool),
    ToggleDirectory,
    ToggleSidebarRowDensity,
    RevealLocal(PathBuf),
    PluginCommand(MenuPluginCommand),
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
        active: bool,
    },
    OpenPresetsPopover,
    MinimizeWindow,
    ToggleMaximize,
    MediaOpen {
        uri: MediaUri,
        catalog_row: Option<Box<MediaUri>>,
        title: String,
        kind: Option<Kind>,
        folder_id: Option<String>,
        new_window: bool,
    },
    MediaToggleQueue {
        uri: MediaUri,
        catalog_row: Option<Box<MediaUri>>,
        title: String,
        kind: Kind,
        remove_revision: Option<u64>,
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

impl ContextAction {
    // Match the complete target, including the queue occurrence or installation.
    // A press also expires when the displayed command changes under the pointer
    // (e.g. Play becomes Pause). Only the typed action is ever dispatched.
    fn element_id(&self, label: &SharedString, generation: Option<u64>) -> ElementId {
        stable_element_id("context", (generation, self, label))
    }
}

enum ContextEntry {
    Divider,
    Header(String),
    Item {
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
        glyph: Option<Icon>,
        label: impl Into<SharedString>,
        shortcut: Option<SharedString>,
        active_accent: bool,
        action: ContextAction,
    ) -> Self {
        Self::Item {
            glyph,
            label: label.into(),
            shortcut,
            active_accent,
            checked: active_accent && matches!(action, ContextAction::SetPlaybackMode(_)),
            action,
        }
    }

    fn action(m: &WindowShell, glyph: Option<Icon>, action_id: &'static str, active: bool) -> Self {
        Self::action_labeled(
            m,
            glyph,
            action_title(m.ui_locale(), action_id),
            action_id,
            active,
        )
    }

    fn action_labeled(
        m: &WindowShell,
        glyph: Option<Icon>,
        label: impl Into<SharedString>,
        action_id: &'static str,
        active: bool,
    ) -> Self {
        Self::item(
            glyph,
            label,
            m.key_hint(action_id),
            active,
            ContextAction::Action(action_id),
        )
    }

    fn plugin_command(
        title: impl Into<SharedString>,
        command: MenuPluginCommand,
        binding: Option<SharedString>,
    ) -> Self {
        Self::item(
            None,
            title,
            binding,
            false,
            ContextAction::PluginCommand(command),
        )
    }

    fn bookmark(bookmark: &PinnedBookmark, is_current: bool) -> Self {
        Self::item(
            Some(Icon::Bookmark),
            bookmark.name.clone(),
            None,
            is_current,
            ContextAction::OpenBookmark(bookmark.clone()),
        )
    }

    fn element_id(&self, generation: Option<u64>) -> Option<ElementId> {
        match self {
            Self::Item { action, label, .. } => Some(action.element_id(label, generation)),
            _ => None,
        }
    }

    fn is_selectable(&self) -> bool {
        matches!(self, Self::Item { .. })
    }
}

impl ContextMenu {
    fn generation(&self, shell: &WindowShell) -> Option<u64> {
        match self.target {
            ContextTarget::Viewport => Some(shell.playback().load_generation()),
            ContextTarget::SidebarFolder => Some(shell.catalog().dir_generation()),
            _ => None,
        }
    }

    fn entries(&self, shell: &WindowShell, window: &Window, cx: &App) -> Vec<ContextEntry> {
        build_context_entries(
            shell,
            &self.target,
            cx.can_select_mixed_files_and_dirs(),
            crate::ui::state::is_window_maximized(window),
            window.scale_factor() as f64,
        )
    }
}

fn context_selected_index(
    entries: &[ContextEntry],
    selection: Option<&ElementId>,
    generation: Option<u64>,
) -> Option<usize> {
    let selection = selection?;
    entries
        .iter()
        .position(|row| row.element_id(generation).as_ref() == Some(selection))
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
    let entries = menu.entries(m, window, cx);
    let generation = menu.generation(m);
    let rendered_menu = Rc::new(menu.clone());

    let items: Vec<AnyElement> = entries
        .into_iter()
        .map(|entry| match entry {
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
                action,
                glyph,
                label,
                shortcut,
                active_accent,
                checked,
            } => {
                let selection = action.element_id(&label, generation);
                let kb_focused = m.overlays.context_menu_selection.as_ref() == Some(&selection);
                let menu = rendered_menu.clone();
                let row = menu_row(
                    selection.clone(),
                    glyph,
                    label,
                    shortcut,
                    active_accent,
                    t,
                    cx,
                )
                .when(checked, |d| {
                    d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                });
                with_kb_focus_ring(row, kb_focused, t)
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        if this.top_overlay_layer() != Some(ActiveOverlayLayer::ContextMenu)
                            || this.overlays.context_menu.as_ref() != Some(menu.as_ref())
                        {
                            return;
                        }
                        let mut entries = menu.entries(this, w, cx);
                        if let Some(index) = context_selected_index(
                            &entries,
                            Some(&selection),
                            menu.generation(this),
                        ) && let ContextEntry::Item { action, .. } = entries.swap_remove(index)
                        {
                            this.execute_context_action(action, w, cx);
                        }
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
    let mut entries = match target {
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
        ContextTarget::Playlist(_) | ContextTarget::Media { .. } => {
            media_context_entries(m.ui_locale(), m.catalog(), target, || m.app.playlist_view())
        }
    };

    // Only the current viewport is a supported plugin context. Browsed
    // files are never passed to a command as an implicit selection grant.
    if matches!(target, ContextTarget::Viewport) {
        let contributions = m
            .plugins()
            .window()
            .commands()
            .into_iter()
            .filter(|(_, _, spec)| spec.context_menu)
            .filter_map(|(pid, name, spec)| {
                let command = m.menu_plugin_command(pid, &spec.id)?;
                let binding = m.key_hint(&command.shortcut_id());
                Some((
                    pid,
                    name,
                    ContextEntry::plugin_command(spec.title.clone(), command, binding),
                ))
            })
            .take(32);
        let mut last_plugin = None;
        for (plugin, name, row) in contributions {
            if last_plugin.is_none() {
                entries.push(ContextEntry::Divider);
            }
            if last_plugin != Some(plugin) {
                last_plugin = Some(plugin);
                entries.push(ContextEntry::Header(name.to_string()));
            }
            entries.push(row);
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
        entries.push(ContextEntry::action(
            m,
            Some(Icon::Settings),
            "open_settings",
            false,
        ));
        entries.push(ContextEntry::action_labeled(
            m,
            Some(Icon::Sliders),
            super::strings::chrome::reset_appearance_label(loc),
            "reset_appearance",
            frameless,
        ));
        if !platform::IS_MACOS && frameless && !m.is_fullscreen() {
            entries.push(ContextEntry::Divider);
            entries.push(ContextEntry::item(
                Some(Icon::Minimize),
                loc.pick("最小化", "Minimize"),
                None,
                false,
                ContextAction::MinimizeWindow,
            ));
            entries.push(ContextEntry::item(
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
            entries.push(ContextEntry::action(m, Some(Icon::Close), "quit", false));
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
            Some(Icon::Refresh),
            super::strings::presets::return_default_preset_action(loc),
            None,
            true,
            ContextAction::Action("preset:default"),
        ));
    }
    if non_default || frameless {
        out.push(ContextEntry::item(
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
            Some(icon),
            label,
            key_hint(id),
            active,
            ContextAction::Action(id),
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
        let label = effective_on_eof_label(loc, mode, in_queue);
        out.push(ContextEntry::item(
            Some(playback_mode_icon(mode)),
            label,
            None,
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
    let mut out = vec![ContextEntry::item(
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
        ContextAction::Action("toggle_pause"),
    )];
    if !state.is_live {
        let mut push_act = |glyph, action_id: &'static str, active| {
            out.push(ContextEntry::item(
                glyph,
                action_title(loc, action_id),
                key_hint(action_id),
                active,
                ContextAction::Action(action_id),
            ));
        };
        push_act(
            Some(Icon::Repeat),
            "cycle_ab_loop",
            state.ab_start.is_some(),
        );
        if state.ab_start.is_some() || state.ab_end.is_some() {
            push_act(None, "clear_ab_loop", false);
        }
        if state.kind == Some(Kind::Video) {
            push_act(None, "frame_back", false);
            push_act(None, "frame_forward", false);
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
    let selected = !m.photo_open_failed() && !m.media_load_pending() && !session.is_failed();
    let kind = session.kind().filter(|_| selected);
    let st = session.state();
    let cur_uri = session.current_media_uri().filter(|_| selected);
    let cur_local = session
        .current()
        .filter(|_| selected)
        .map(std::path::Path::to_path_buf)
        .or_else(|| {
            cur_uri
                .as_ref()
                .and_then(|u| u.as_archive().map(|(archive, _)| archive.to_path_buf()))
        });
    let pinned = m.settings().always_on_top_mode == iris_core::settings::AlwaysOnTopMode::Always;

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
        for (icon, label, action) in [
            (
                Icon::Photo,
                loc.pick("复制图片", "Copy Image"),
                CopyPhoto::Image,
            ),
            (
                Icon::Layers,
                loc.pick("复制文件", "Copy File"),
                CopyPhoto::File,
            ),
        ] {
            if matches!(action, CopyPhoto::Image) && !m.can_copy_photo_pixels() {
                continue;
            }
            out.push(ContextEntry::item(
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
            Some(Icon::Fullscreen),
            loc.pick("设为桌面背景", "Set as Desktop Background"),
            None,
            false,
            ContextAction::SetDesktopBackground(m.playback().load_generation()),
        ));
    }
    if m.can_trash_photo() {
        out.push(ContextEntry::item(
            Some(Icon::DeleteImage),
            action_title(loc, "photo_trash"),
            m.key_hint("photo_trash"),
            false,
            ContextAction::TrashPhoto(m.playback().load_generation()),
        ));
    }
    if m.photo_transfer.exporting() {
        let cancelling = m.photo_transfer.export_cancelling();
        out.push(ContextEntry::item(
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
            out.push(ContextEntry::action_labeled(
                m,
                Some(if paused { Icon::Play } else { Icon::Pause }),
                if paused {
                    loc.pick("播放动图", "Play Animation")
                } else {
                    loc.pick("暂停动图", "Pause Animation")
                },
                "toggle_pause",
                false,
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
        out.push(ContextEntry::action_labeled(
            m,
            Some(Icon::Aspect),
            format!(
                "{aspect_prefix} · {}",
                super::strings::chrome::aspect_label(loc, st.aspect)
            ),
            "cycle_aspect",
            false,
        ));
    }
    if selected && m.playback().can_rotate_or_flip() && !m.gallery_open() {
        out.push(ContextEntry::action(
            m,
            Some(Icon::Rotate),
            "rotate_cw",
            false,
        ));
    }
    if m.can_take_screenshot() {
        out.push(ContextEntry::action(
            m,
            Some(Icon::Camera),
            "take_screenshot",
            false,
        ));
    }
    if cur_uri.is_some() {
        out.push(ContextEntry::action_labeled(
            m,
            Some(Icon::Info),
            m.info_label(),
            "toggle_info",
            m.overlays.info_open,
        ));
        out.push(ContextEntry::Divider);
    }

    out.push(ContextEntry::action(
        m,
        Some(Icon::FolderOpen),
        "open_file",
        false,
    ));
    if !can_select_mixed {
        out.push(ContextEntry::action(
            m,
            Some(Icon::Folder),
            "open_folder",
            false,
        ));
    }
    out.push(ContextEntry::action(
        m,
        Some(Icon::Globe),
        "open_url",
        false,
    ));
    out.push(ContextEntry::action(
        m,
        Some(Icon::Command),
        "open_palette",
        false,
    ));
    out.push(ContextEntry::item(
        Some(Icon::Bookmark),
        loc.pick("打开笔记", "Open Notes"),
        None,
        false,
        ContextAction::OpenNotes(false),
    ));
    if selected && m.playback_view().is_loaded() && !m.settings().privacy_mode {
        out.push(ContextEntry::item(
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
        Some(sidebar_icon),
        m.sidebar_toggle().1,
        m.key_hint("toggle_directory"),
        false,
        ContextAction::ToggleDirectory,
    ));
    out.push(ContextEntry::action_labeled(
        m,
        Some(Icon::Pin),
        super::strings::chrome::pin_toggle_label(loc, m.settings().always_on_top_mode),
        "toggle_always_on_top",
        pinned,
    ));
    let frameless = m.settings().window_frame == WindowFrame::Frameless;
    out.push(ContextEntry::action_labeled(
        m,
        Some(Icon::Frameless),
        super::strings::chrome::frame_toggle_label(loc, frameless),
        "toggle_window_frame",
        frameless,
    ));
    if let Some(p) = cur_local {
        out.push(ContextEntry::Divider);
        out.push(ContextEntry::item(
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
    let is_active = m
        .catalog()
        .visible_plugin_source()
        .is_some_and(|ps| ps.plugin_id == plugin_id && ps.source_id == source_id);
    if is_active {
        out.push(ContextEntry::item(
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
            Some(Icon::Close),
            loc.pick("移除", "Remove"),
            None,
            false,
            ContextAction::PluginSourceRemove {
                plugin_id: plugin_id.to_owned(),
                source_id: source_id.to_owned(),
                active: is_active,
            },
        ));
    }
    out
}

fn sidebar_folder_context_entries(m: &WindowShell, can_select_mixed: bool) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let mut out = Vec::new();
    if !can_select_mixed {
        out.push(ContextEntry::action(
            m,
            Some(Icon::Folder),
            "open_folder",
            false,
        ));
    }
    out.push(ContextEntry::action(
        m,
        Some(Icon::FolderOpen),
        "open_file",
        false,
    ));
    out.push(ContextEntry::action(
        m,
        Some(Icon::Globe),
        "open_url",
        false,
    ));

    let catalog = m.catalog();
    let source = catalog.visible_source();
    let local_folder = match source {
        Some(ActiveSource::Local) => catalog.local_dir().folder(),
        Some(ActiveSource::Archive) => catalog.archive_dir().map(|dir| dir.archive_path()),
        _ => None,
    };
    let has_directory = local_folder.is_some() || catalog.visible_plugin_source().is_some();
    if has_directory || catalog.playable_count() > 0 {
        out.push(ContextEntry::Divider);
        if has_directory {
            out.push(ContextEntry::action(
                m,
                Some(Icon::Refresh),
                "refresh_directory",
                false,
            ));
        }
        if catalog.playable_count() > 0 {
            let label = if source.is_none() {
                loc.pick("将收藏加入播放队列", "Add Favorites to Queue")
            } else {
                loc.pick("加入当前目录全部媒体到队列", "Add Folder Media to Queue")
            };
            out.push(ContextEntry::item(
                Some(Icon::Plus),
                label,
                None,
                false,
                ContextAction::AppendCatalogToQueue,
            ));
        }
        if let Some(p) = local_folder {
            out.push(ContextEntry::item(
                Some(Icon::Folder),
                reveal_in_file_manager_label(loc),
                None,
                false,
                ContextAction::RevealLocal(p.to_owned()),
            ));
        }
    }

    let comfortable_rows = m.settings().sidebar_row_density.is_comfortable();
    let privacy_mode = m.settings().privacy_mode;
    out.push(ContextEntry::Divider);
    out.push(ContextEntry::item(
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
    out.push(ContextEntry::action_labeled(
        m,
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
        "toggle_privacy_mode",
        privacy_mode,
    ));

    let bookmarks = catalog.bookmarks();
    if !bookmarks.is_empty() {
        out.push(ContextEntry::Divider);
        out.push(ContextEntry::Header(
            loc.pick("切换常驻书签", "Switch Bookmark").to_string(),
        ));
        let current = catalog.current_location_bookmark();
        for bm in bookmarks.iter().take(8) {
            out.push(ContextEntry::bookmark(bm, current == Some(bm)));
        }
    }
    out
}

impl ContextTarget {
    pub(super) fn directory_item(item: &CatalogItem) -> Self {
        Self::Media {
            uri: item.uri.clone(),
            catalog_row: Some(Box::new(item.row_uri().clone())),
            title: item.name.clone(),
            kind: item.media_kind(),
            folder_id: match &item.kind {
                CatalogItemKind::Folder { folder_id } => folder_id.clone(),
                CatalogItemKind::Media(_) => None,
            },
        }
    }

    pub(super) fn playlist_source(view: &PlaylistView<'_>, key: &PlaylistRowKey) -> Option<Self> {
        matches!(view.source_target(key), Some(PlaylistTarget::Catalog(_)))
            .then(|| Self::Playlist(key.clone()))
    }
}

fn context_media_row<'a>(
    catalog: &'a CatalogController,
    row: &MediaUri,
    uri: &MediaUri,
    kind: Option<Kind>,
    folder_id: Option<&str>,
) -> Option<&'a CatalogItem> {
    catalog.item_by_row_uri(row).filter(|item| {
        &item.uri == uri
            && item.media_kind() == kind
            && match &item.kind {
                CatalogItemKind::Folder { folder_id: id } => id.as_deref() == folder_id,
                CatalogItemKind::Media(_) => item.can_open_media(),
            }
    })
}

fn media_context_entries<'a>(
    loc: UiLocale,
    catalog: &CatalogController,
    target: &ContextTarget,
    playlist: impl FnOnce() -> PlaylistView<'a>,
) -> Vec<ContextEntry> {
    let queue = catalog.queue();
    let (uri, title, kind, folder_id, playlist_row, catalog_item) = match target {
        ContextTarget::Playlist(key) => {
            // The playing list can outlive the folder currently open in Browse.
            let view = playlist();
            let (name, kind, row) =
                if let Some(PlaylistTarget::Catalog(item)) = view.source_target(key) {
                    (item.name.as_str(), item.media_kind(), Some(item))
                } else if let PlaylistVirtualRow::Queue { queue_index } = key.row()
                    && view.matches_row(key)
                    && let Some(item) = view.queue_item_by_index(queue_index)
                {
                    (item.title.as_str(), Some(item.kind), None)
                } else {
                    return Vec::new();
                };
            (key.uri(), name, kind, None, Some(key), row)
        }
        ContextTarget::Media {
            uri,
            catalog_row,
            title,
            kind,
            folder_id,
        } => {
            let item = if let Some(row) = catalog_row {
                let Some(item) = context_media_row(catalog, row, uri, *kind, folder_id.as_deref())
                else {
                    return Vec::new();
                };
                Some(item)
            } else {
                None
            };
            (uri, title.as_str(), *kind, folder_id.as_deref(), None, item)
        }
        _ => unreachable!("non-media context target"),
    };
    let catalog_row = catalog_item.map(CatalogItem::row_uri);
    let mut out = Vec::new();
    let is_fav = catalog.store().is_favorite(uri);
    let in_queue = queue.contains(uri);
    let has_prog = catalog.store().watched_ratio(uri).is_some();
    let is_folder = kind.is_none();
    let open = |new_window| ContextAction::MediaOpen {
        uri: uri.clone(),
        catalog_row: catalog_row.cloned().map(Box::new),
        title: title.to_owned(),
        kind,
        folder_id: folder_id.map(str::to_owned),
        new_window,
    };

    out.push(ContextEntry::item(
        Some(if is_folder { Icon::Folder } else { Icon::Play }),
        if is_folder {
            loc.pick("进入此目录", "Open Folder")
        } else {
            loc.pick("立即打开播放", "Play Now")
        },
        None,
        false,
        match playlist_row {
            Some(key) => ContextAction::Playlist(Box::new(key.clone()), PlaylistEdit::Play),
            None => open(false),
        },
    ));
    out.push(ContextEntry::item(
        Some(Icon::Plus),
        loc.pick("在新窗口中打开", "Open in New Window"),
        None,
        false,
        open(true),
    ));

    if let Some(k) = kind
        && (in_queue || catalog_item.is_none_or(CatalogItem::is_playable))
    {
        let queue_row =
            playlist_row.filter(|key| matches!(key.row(), PlaylistVirtualRow::Queue { .. }));
        // Click and Enter resolve by ID against the live menu. A background add
        // must not turn Add into Remove, or retarget a removal to a new occurrence.
        out.push(ContextEntry::item(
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
                    remove_revision: in_queue.then(|| queue.revision()),
                },
            },
        ));
        if let Some(key) = queue_row
            && let Some(slot) = queue.slot_of(key.occurrence())
        {
            for (delta, label) in [
                (-1, loc.pick("上移", "Move Up")),
                (1, loc.pick("下移", "Move Down")),
            ] {
                if slot
                    .checked_add_signed(delta)
                    .is_some_and(|next| next < queue.len())
                {
                    out.push(ContextEntry::item(
                        None,
                        label,
                        None,
                        false,
                        ContextAction::Playlist(Box::new(key.clone()), PlaylistEdit::MoveBy(delta)),
                    ));
                }
            }
        }
    }
    if kind.is_some() {
        out.push(ContextEntry::item(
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
                Some(Icon::Plus),
                loc.pick("加入播放队列", "Add Folder to Queue"),
                None,
                false,
                ContextAction::QueueLocalFolder(dir_path),
            ));
        }
        out.push(ContextEntry::item(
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
        let entries = menu.entries(self, window, cx);
        let Some(index) = context_selected_index(
            &entries,
            self.overlays.context_menu_selection.as_ref(),
            menu.generation(self),
        ) else {
            return "none";
        };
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
            ContextAction::Action("take_screenshot") => "screenshot",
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
        self.overlays.context_menu_selection = None;
        self.wake_cursor(cx);
    }

    pub(in crate::ui) fn handle_context_menu_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.overlays.context_menu.as_ref() else {
            return false;
        };
        let child = (window.window_handle() != self.window_handle)
            .then(|| window.window_handle().window_id());
        if menu.child != child || self.top_overlay_layer() != Some(ActiveOverlayLayer::ContextMenu)
        {
            return false;
        }
        let Some(command) = MenuKey::parse(key, false) else {
            return false;
        };
        let entries = menu.entries(self, window, cx);
        let generation = menu.generation(self);
        let current = context_selected_index(
            &entries,
            self.overlays.context_menu_selection.as_ref(),
            generation,
        );
        let Some(idx) = command.target(current, entries.len(), |i| entries[i].is_selectable())
        else {
            // A row may have changed while selected. Enter belongs to the
            // menu even when there is no longer an action to perform.
            return command == MenuKey::Activate;
        };
        if command == MenuKey::Activate {
            let Some(ContextEntry::Item { action, .. }) = entries.into_iter().nth(idx) else {
                return false;
            };
            self.execute_context_action(action, window, cx);
        } else {
            self.overlays.context_menu_selection = entries[idx].element_id(generation);
            self.overlays.menu_scroll.scroll_to_item(idx);
            self.notify_ui(cx);
        }
        true
    }

    fn execute_context_action(
        &mut self,
        action: ContextAction,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_context_menu(cx);
        match action {
            ContextAction::Action(id) => {
                self.notify_ui(cx);
                if !matches!(
                    id,
                    "fit_image" | "toggle_image_size" | "toggle_filmstrip" | "toggle_slideshow"
                ) || self.playback_view().kind() == Some(Kind::Photo)
                {
                    self.dispatch_action_id(id, w, cx);
                }
            }
            ContextAction::SetPlaybackMode(mode) => {
                self.notify_ui(cx);
                self.apply_playback_mode_selection(mode, Some(w), cx);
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
            ContextAction::PluginCommand(_)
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
            | ContextAction::MediaToggleQueue { .. }
            | ContextAction::MediaPinBookmark { .. }
            | ContextAction::MediaToggleFavorite(_)
            | ContextAction::MediaResetProgress(_)
            | ContextAction::CopyText(_) => {
                self.execute_media_context_action(action, w, cx);
            }
            ContextAction::AppendCatalogToQueue => {
                let loc = self.ui_locale();
                let added = self.app.extend_queue_from_catalog();
                self.broadcast_queue_changed_now(Some(w), cx);
                self.notify_ui(cx);
                let msg = match loc {
                    UiLocale::ZhHans => format!("已加入 {added} 个项目到播放队列"),
                    UiLocale::En => format!("Added {added} item(s) to queue"),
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
            ContextAction::RevealLocal(p) => {
                cx.reveal_path(&p);
                self.notify_ui(cx);
            }
            ContextAction::OpenPresetsPopover => {
                self.toggle_popover(PopoverKind::Presets, w, cx);
            }
            ContextAction::MinimizeWindow => {
                self.minimize_window(w, cx);
            }
            ContextAction::ToggleMaximize => {
                platform::toggle_maximize(w);
                self.notify_ui(cx);
            }
        }
        self.reconcile_input_focus(w, cx);
    }

    fn queue_local_folder_async(&mut self, dir_path: PathBuf, cx: &mut Context<Self>) {
        let epoch = self.app.privacy_epoch();
        cx.spawn(async move |this, cx| {
            let items = cx
                .background_executor()
                .spawn(async move { iris_app::catalog::resolve_queue_folder(&dir_path) })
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
            self.show_toast(feedback::no_queue_media(loc), cx);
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
            ContextAction::PluginCommand(command) => {
                self.notify_ui(cx);
                self.invoke_menu_plugin_command(command, w, cx);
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
                active,
            } => {
                self.manage_plugin_source(
                    &plugin_id,
                    &source_id,
                    iris_api::SourceManageAction::Remove,
                    w,
                    cx,
                );
                if active {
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
                kind,
                folder_id,
                new_window,
            } => {
                self.notify_ui(cx);
                if new_window {
                    let wid = self.window_id;
                    let action = if kind.is_none() {
                        WindowLaunchAction::Folder { uri, folder_id }
                    } else {
                        WindowLaunchAction::MediaUri {
                            uri,
                            title: Some(title),
                        }
                    };
                    cx.defer(move |cx| {
                        WindowManager::spawn_window_with_action(Some(wid), action, cx)
                    });
                } else if let Some(row) = catalog_row {
                    if let Some(item) =
                        context_media_row(self.catalog(), &row, &uri, kind, folder_id.as_deref())
                    {
                        self.activate_directory_item(item.clone(), cx);
                    }
                } else {
                    self.open_media_uri(&uri, Some(title), cx);
                    if kind.is_some() {
                        self.dismiss_floating_sidebar_if_open(cx);
                    }
                }
            }
            ContextAction::MediaToggleQueue {
                uri,
                catalog_row,
                title,
                kind,
                remove_revision,
            } => {
                let loc = self.ui_locale();
                if remove_revision.is_some() {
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
                self.show_toast(feedback::copied(loc), cx);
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
        ContextAction, ContextEntry, ViewportPlaybackMenuState, photo_context_entries,
        viewport_playback_context_entries, viewport_preset_escape_entries,
    };
    use crate::ui::controls::playback_mode_icon;
    use crate::ui::nav::MenuKey;
    use crate::ui::sidebar::playlist::{PlaylistFocusTarget, tests::TestPlaylistRig};
    use crate::ui::strings::settings::media::on_eof_label;

    #[test]
    fn pending_play_does_not_turn_into_pause_or_move_to_another_file() {
        let entries = |paused| {
            viewport_playback_context_entries(
                UiLocale::En,
                ViewportPlaybackMenuState {
                    kind: Some(Kind::Video),
                    paused,
                    is_live: false,
                    ab_start: None,
                    ab_end: None,
                    effective_mode: OnEof::Pause,
                    in_queue: false,
                },
                |_| None,
            )
        };
        let rows = entries(true);
        let selected = rows[0].element_id(Some(7)).unwrap();
        let resolve = |rows: &[ContextEntry], generation| {
            super::context_selected_index(rows, Some(&selected), Some(generation))
        };
        assert_eq!(resolve(&rows, 7), Some(0));
        assert_eq!(resolve(&entries(false), 7), None);
        assert_eq!(resolve(&rows, 8), None);
        for entries in [rows, entries(false)] {
            let ids = entries
                .iter()
                .filter_map(|entry| entry.element_id(Some(7)))
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(
                ids.len(),
                entries.iter().filter(|entry| entry.is_selectable()).count()
            );
        }
    }

    #[test]
    fn media_menu_rejects_inverted_actions_and_reinserted_queue_rows() {
        use super::{
            ContextTarget, ElementId, QueueItem, context_selected_index, media_context_entries,
        };
        let (mut rig, current) = TestPlaylistRig::new("media-actions", &["A"], Some(0), &[]);
        let uri = current.unwrap();
        let target = ContextTarget::directory_item(rig.catalog.item_by_row_uri(&uri).unwrap());
        let menu = |rig: &TestPlaylistRig| {
            media_context_entries(UiLocale::En, &rig.catalog, &target, || rig.view(Some(&uri)))
        };
        let cursor = |rows: &[ContextEntry], accepts: fn(&ContextAction) -> bool| {
            rows.iter()
                .find(|entry| matches!(entry, ContextEntry::Item { action, .. } if accepts(action)))
                .unwrap()
                .element_id(None)
                .unwrap()
        };
        let queue_action = |a: &ContextAction| matches!(a, ContextAction::MediaToggleQueue { .. });
        // Both pointer activation and Enter resolve the original selection against live rows.
        let resolves = |rows: &[ContextEntry], selection: &ElementId| {
            let index = context_selected_index(rows, Some(selection), None);
            let enter = MenuKey::parse("enter", false).unwrap();
            assert_eq!(enter, MenuKey::Activate);
            assert_eq!(
                enter.target(index, rows.len(), |i| rows[i].is_selectable()),
                index
            );
            index.is_some()
        };
        let empty = menu(&rig);
        let add = cursor(&empty, queue_action);
        let favorite = cursor(&empty, |a| {
            matches!(a, ContextAction::MediaToggleFavorite(_))
        });
        assert!(resolves(&empty, &add));
        assert!(
            rig.catalog
                .push_queue_item(QueueItem::new(uri.clone(), "A", Kind::Video))
        );
        let queued = menu(&rig);
        let remove = cursor(&queued, queue_action);
        assert!(resolves(&queued, &remove));
        let item = rig.catalog.remove_queue_at(0).unwrap();
        assert!(rig.catalog.push_queue_item(item));
        assert!(
            rig.catalog
                .toggle_favorite(&uri, &rig.plugins, Some(&uri), None)
        );
        let replaced = menu(&rig);
        assert!(!resolves(&queued, &add));
        assert!(!resolves(&empty, &remove));
        assert!(!resolves(&replaced, &remove));
        assert!(!resolves(&replaced, &favorite));
        assert!(resolves(&queued, &favorite));
        assert!(resolves(&replaced, &cursor(&replaced, queue_action)));
    }

    #[test]
    fn folder_menu_tracks_the_directory_row_and_expires_after_navigation() {
        use super::{ContextTarget, MediaUri, media_context_entries};
        use iris_core::catalog::LocalDirectory;

        let (mut rig, current) = TestPlaylistRig::new("folder-menu", &["A"], Some(0), &[]);
        let media = current.unwrap();
        let root = media.as_local_path().unwrap().parent().unwrap();
        let child = root.join("child");
        std::fs::create_dir(&child).unwrap();
        let scan = iris_core::library::scan_local_or_share(root);
        rig.catalog.set_local_directory(
            LocalDirectory {
                folder: Some(root.to_owned()),
                entries: scan.entries,
                subfolders: scan.subfolders,
            },
            &rig.plugins,
            None,
            None,
        );
        let uri = MediaUri::Local(child.clone());
        let item = rig.catalog.item_by_row_uri(&uri).unwrap();
        let target = ContextTarget::directory_item(item);
        let menu = |rig: &TestPlaylistRig| {
            media_context_entries(UiLocale::En, &rig.catalog, &target, || unreachable!())
        };
        let entries = menu(&rig);
        for (index, separate) in [false, true].into_iter().enumerate() {
            assert!(matches!(&entries[index], ContextEntry::Item {
                action: ContextAction::MediaOpen { catalog_row: Some(row), kind: None, new_window, .. }, ..
            } if **row == uri && *new_window == separate));
        }

        rig.catalog.set_local_directory(
            LocalDirectory {
                folder: Some(child),
                ..Default::default()
            },
            &rig.plugins,
            None,
            None,
        );
        assert!(menu(&rig).is_empty());
    }

    #[test]
    fn provider_folder_keeps_its_row_while_recent_media_opens_without_one() {
        use super::{CatalogItemKind, ContextTarget, MediaUri, media_context_entries};

        let uri = MediaUri::parse("iris-plugin://demo/drive/entry");
        let alias = MediaUri::parse("iris-plugin://demo/drive/alias");
        let mut item = iris_app::fav_uri_to_catalog_item((uri.clone(), None));
        item.source_row = Some(Box::new(alias.clone()));
        item.kind = CatalogItemKind::Folder {
            folder_id: Some("target".into()),
        };
        assert!(
            matches!(ContextTarget::directory_item(&item), ContextTarget::Media {
            catalog_row: Some(row), folder_id: Some(id), kind: None, ..
        } if *row == alias && id == "target")
        );

        let (rig, _) = TestPlaylistRig::new("recent-menu", &[], None, &[]);
        let recent = ContextTarget::Media {
            uri,
            catalog_row: None,
            title: "Recent".into(),
            kind: Some(Kind::Video),
            folder_id: None,
        };
        let menu = media_context_entries(UiLocale::En, &rig.catalog, &recent, || unreachable!());
        assert!(matches!(
            menu.first(),
            Some(ContextEntry::Item {
                action: ContextAction::MediaOpen {
                    catalog_row: None,
                    kind: Some(Kind::Video),
                    new_window: false,
                    ..
                },
                ..
            })
        ));
    }

    #[test]
    fn missing_favorite_can_be_retried_or_removed_but_not_queued_until_restored() {
        use super::{ContextTarget, MediaUri, QueueItem, media_context_entries};
        use iris_core::catalog::MediaFilter;

        let (mut rig, current) = TestPlaylistRig::new("missing-video", &["A"], Some(0), &[]);
        let uri = current.unwrap();
        assert!(rig.catalog.toggle_favorite(&uri, &rig.plugins, None, None));
        rig.catalog.set_filter(MediaFilter::FavoritesOnly, None);
        let scan = rig.catalog.begin_favorite_scan().unwrap().run();
        assert!(rig.catalog.finish_favorite_scan(scan, None));
        let menu = |rig: &TestPlaylistRig, media: &MediaUri| {
            let target = ContextTarget::Media {
                uri: media.clone(),
                catalog_row: Some(Box::new(uri.clone())),
                title: "A".into(),
                kind: Some(Kind::Video),
                folder_id: None,
            };
            media_context_entries(UiLocale::En, &rig.catalog, &target, || unreachable!())
        };
        let contains = |rows: &[ContextEntry], accepts: fn(&ContextAction) -> bool| {
            rows.iter()
                .any(|e| matches!(e, ContextEntry::Item { action, .. } if accepts(action)))
        };
        let queue = |a: &ContextAction| matches!(a, ContextAction::MediaToggleQueue { .. });
        assert!(menu(&rig, &MediaUri::Local("other.mp4".into())).is_empty());
        let missing = menu(&rig, &uri);
        assert!(contains(&missing, |a| matches!(
            a,
            ContextAction::MediaOpen { .. }
        )));
        assert!(contains(&missing, |a| matches!(
            a,
            ContextAction::MediaToggleFavorite(_)
        )));
        assert!(!contains(&missing, queue));
        let row = rig.catalog.item_by_row_uri(&uri).unwrap();
        assert!(QueueItem::from_catalog_item(row).is_none());
        assert!(
            rig.catalog
                .push_queue_item(QueueItem::new(uri.clone(), "A", Kind::Video))
        );
        assert!(contains(&menu(&rig, &uri), |a| matches!(
            a,
            ContextAction::MediaToggleQueue {
                remove_revision: Some(_),
                ..
            }
        )));
        assert!(rig.catalog.remove_queue_uri(&uri));

        std::fs::write(uri.as_local_path().unwrap(), b"restored").unwrap();
        rig.catalog.invalidate_favorite_items();
        let scan = rig.catalog.begin_favorite_scan().unwrap().run();
        assert!(rig.catalog.finish_favorite_scan(scan, Some(&uri)));
        assert!(contains(&menu(&rig, &uri), queue));
        assert!(
            !rig.catalog
                .toggle_favorite(&uri, &rig.plugins, Some(&uri), None)
        );
        assert!(menu(&rig, &uri).is_empty());
    }

    #[test]
    fn media_menu_plays_the_source_row_while_browsing_another_folder() {
        use super::{ContextTarget, PlaylistEdit, media_context_entries};
        let (mut rig, current) =
            TestPlaylistRig::new("media-source", &["a1", "a2"], Some(0), &["q1", "q2"]);
        rig.catalog.set_local_directory(
            iris_core::catalog::LocalDirectory {
                folder: Some("B".into()),
                ..Default::default()
            },
            &rig.plugins,
            current.as_ref(),
            None,
        );
        let view = rig.view(current.as_ref());
        let key = PlaylistFocusTarget::Source(1).key(&view).unwrap();
        assert!(rig.catalog.item_by_row_uri(key.uri()).is_none());
        let target = ContextTarget::playlist_source(&view, &key).unwrap();
        let entries = |rig: &TestPlaylistRig, target: &ContextTarget| {
            media_context_entries(UiLocale::En, &rig.catalog, target, || {
                rig.view(current.as_ref())
            })
        };
        let rows = entries(&rig, &target);
        assert!(matches!(rows.first(), Some(ContextEntry::Item {
            action: ContextAction::Playlist(found, PlaylistEdit::Play), ..
        }) if **found == key));
        let edits = |rows: &[ContextEntry]| {
            rows.iter().any(|entry| {
                matches!(
                    entry,
                    ContextEntry::Item {
                        action: ContextAction::Playlist(
                            _,
                            PlaylistEdit::Remove | PlaylistEdit::MoveBy(_)
                        ),
                        ..
                    }
                )
            })
        };
        assert!(!edits(&rows));
        let queue = ContextTarget::Playlist(view.queue_key_at_slot(1).unwrap());
        assert!(edits(&entries(&rig, &queue)));
        assert!(rig.catalog.move_queue_slot(1, 0));
        assert!(entries(&rig, &queue).is_empty());
        assert!(entries(&rig, &target).is_empty());
    }

    #[test]
    fn bookmark_ids_do_not_retain_paths_or_match_reused_ids() {
        use super::{MediaUri, PinnedBookmark};
        let mut bookmark = PinnedBookmark {
            id: "p1".into(),
            name: "Private bookmark".into(),
            uri: MediaUri::Local("/private/secret/photos".into()),
            folder_id: None,
        };
        let first = ContextEntry::bookmark(&bookmark, false);
        let key = first.element_id(None).unwrap();
        assert!(
            matches!(&key, gpui::ElementId::NamedInteger(name, _) if name.as_ref() == "context")
        );
        assert_eq!(
            Some(key),
            ContextEntry::bookmark(&bookmark, true).element_id(None)
        );
        bookmark.uri = MediaUri::Local("/private/secret/movies".into());
        assert_ne!(
            first.element_id(None),
            ContextEntry::bookmark(&bookmark, false).element_id(None)
        );
    }

    #[test]
    fn plugin_rows_follow_the_live_binding_and_not_the_position_of_a_removed_installation() {
        use super::{MenuPluginCommand, context_selected_index};
        use iris_core::keymap::{Keymap, SCOPE_AUDIO, SCOPE_VIDEO};
        let mut saved = Keymap::default();
        saved
            .import_json(
                r#"{
            "scheme":"iris_default",
            "overrides":{"plugin:demo:play":"space","frame_forward":"space"}
        }"#,
            )
            .unwrap();
        let plugin = |installation, scope| {
            let hint = saved.key_hint_string("plugin:demo:play", scope, crate::platform::IS_MACOS);
            ContextEntry::plugin_command(
                "Play",
                MenuPluginCommand::new("demo", "play", installation),
                hint.map(Into::into),
            )
        };
        let selected = plugin("original", SCOPE_AUDIO);
        let ContextEntry::Item { shortcut, .. } = &selected else {
            panic!()
        };
        assert_eq!(shortcut.as_deref(), Some("Space"));
        let cursor = selected.element_id(Some(7)).unwrap();
        assert!(
            matches!(&cursor, gpui::ElementId::NamedInteger(name, _) if name.as_ref() == "context")
        );
        assert!(matches!(
            plugin("original", SCOPE_VIDEO),
            ContextEntry::Item { shortcut: None, .. }
        ));
        let locate = |rows: &[ContextEntry], generation| {
            context_selected_index(rows, Some(&cursor), Some(generation))
        };
        let next = || {
            ContextEntry::item(
                None,
                "Settings",
                None,
                false,
                ContextAction::Action("open_settings"),
            )
        };
        assert_eq!(
            locate(&[next(), ContextEntry::Divider, selected], 7),
            Some(2)
        );
        assert_eq!(
            locate(&[plugin("original", SCOPE_AUDIO), next()], 7),
            Some(0)
        );
        assert_eq!(locate(&[next()], 7), None);
        assert_eq!(locate(&[plugin("replacement", SCOPE_AUDIO)], 7), None);
        assert_eq!(locate(&[plugin("original", SCOPE_AUDIO)], 8), None);
    }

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
                    ContextEntry::Item {
                        action: ContextAction::Action("cycle_playback_mode" | "toggle_loop"),
                        ..
                    }
                )));
                let mode_items: Vec<_> = entries
                    .iter()
                    .filter_map(|e| match e {
                        ContextEntry::Item {
                            glyph,
                            label,
                            shortcut,
                            active_accent,
                            checked,
                            action: ContextAction::SetPlaybackMode(mode),
                        } => Some((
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
                for ((glyph, label, shortcut, active_accent, checked, mode), expected) in
                    mode_items.into_iter().zip(OnEof::ALL)
                {
                    assert_eq!(mode, expected);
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
            ContextEntry::Item {
                action: ContextAction::Action("frame_back" | "frame_forward"),
                ..
            }
        )));
        let selectable: Vec<_> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.is_selectable().then_some(i))
            .collect();
        // Play, A-B Loop, then the 5 OnEof modes.
        assert_eq!(selectable.len(), 2 + OnEof::ALL.len());
        let down = MenuKey::parse("down", false).unwrap();
        assert_eq!(down, MenuKey::Down);
        let after_ab = down.target(Some(selectable[1]), entries.len(), |i| {
            entries[i].is_selectable()
        });
        assert_eq!(after_ab, Some(selectable[2]));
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
                            label,
                            active_accent,
                            checked,
                            action: ContextAction::SetPlaybackMode(OnEof::Pause),
                            ..
                        } => Some((label.as_ref(), *active_accent, *checked)),
                        _ => None,
                    })
                    .expect("Pause entry present");
                assert_eq!(pause_item.0, pause_after_current);
                assert_eq!(pause_item.1, active_mode == OnEof::Pause);
                assert_eq!(pause_item.2, active_mode == OnEof::Pause);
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
                action: ContextAction::Action(id),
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
                action: ContextAction::Action("fit_image"),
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
                label,
                active_accent: false,
                action: ContextAction::OpenPresetsPopover,
                ..
            } if label.as_ref() == "Switch Preset…"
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
                    label,
                    active_accent: true,
                    action: ContextAction::Action("preset:default"),
                    ..
                } if label.as_ref() == "退回默认预设"
            ));
            assert!(matches!(
                &entries[1],
                ContextEntry::Item {
                    label,
                    active_accent: false,
                    action: ContextAction::OpenPresetsPopover,
                    ..
                } if label.as_ref() == "切换预设…"
            ));
        }
    }
}
