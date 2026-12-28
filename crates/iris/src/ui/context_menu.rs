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
use iris_app::{ActiveSource, CatalogController, PluginController};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::QueueItem;
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::AspectMode;
use iris_core::settings::WindowFrame;

use super::WindowShell;
use super::actions::MenuPluginCommand;
use super::kit::list_row::with_kb_focus_ring;
use super::kit::modal::{menu_backdrop, menu_divider, menu_panel, menu_row};
use super::kit::{IconSize, ellipsis_text, hstack, icon, stable_element_id};
use super::nav::MenuKey;
use super::photo_transfer::CopyPhoto;
use super::state::ActiveOverlayLayer;
use super::strings::actions::action_title;
use super::views::model_listener;
use super::window_manager::{WindowLaunchAction, WindowManager};
use crate::assets::Icon;
use crate::platform::{self, reveal_in_file_manager_label};
use crate::theme::ThemeTokens;

pub(super) use super::state::{ContextMenu, ContextTarget};

#[derive(Clone, Debug, Hash)]
enum ContextAction {
    Action(&'static str),
    AspectMenu,
    Back,
    SetAspect(usize),
    Playlist(Box<PlaylistRowKey>, PlaylistEdit),
    CopyPhoto(CopyPhoto, u64),
    SetDesktopBackground(u64),
    TrashPhoto(u64),
    ExportPhotos,
    CancelPhotoExport,
    AppendCatalogToQueue,
    QueueLocalFolder(PathBuf),
    OpenBookmark(PinnedBookmark),
    OpenMediaNotes,
    ToggleSidebarRowDensity(bool),
    RemoveBookmark(PinnedBookmark),
    PlayFolder {
        uri: MediaUri,
        title: String,
        row: Option<Box<MediaUri>>,
        view: Option<u64>,
    },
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
    MinimizeWindow,
    ToggleMaximize,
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
        change: QueueChange,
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

#[derive(Clone, Debug, Hash)]
enum QueueChange {
    Add,
    PlayNext(u64),
    Remove(u64),
}

fn bookmark_confirm_key(bookmark: &PinnedBookmark) -> String {
    format!("remove-bookmark-{}", super::kit::stable_ui_hash(bookmark))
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
    Disabled(Icon, &'static str),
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
            checked: active_accent
                && matches!(
                    action,
                    ContextAction::OpenBookmark(_)
                        | ContextAction::ToggleSidebarRowDensity(_)
                        | ContextAction::SetAspect(_)
                ),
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
        let installation = match &self.target {
            ContextTarget::PluginSource { plugin_id, .. }
            | ContextTarget::Media {
                uri: MediaUri::Plugin { plugin_id, .. },
                ..
            } => shell.live_plugin_installation(plugin_id),
            ContextTarget::Playlist(key) => match key.uri() {
                MediaUri::Plugin { plugin_id, .. } => shell.live_plugin_installation(plugin_id),
                _ => None,
            },
            _ => None,
        };
        Some(super::kit::stable_ui_hash((
            shell.app.privacy_epoch(),
            shell.playback().load_generation(),
            shell.catalog().dir_generation(),
            installation,
        )))
    }

    fn entries(&self, shell: &WindowShell, window: &Window, _cx: &App) -> Vec<ContextEntry> {
        let entries = build_context_entries(
            shell,
            &self.target,
            crate::ui::state::is_window_maximized(window),
            window.scale_factor() as f64,
        );
        let parent = shell.overlays.context_submenu_parent.as_ref();
        if let Some(index) = context_selected_index(&entries, parent, self.generation(shell))
            && matches!(
                entries[index],
                ContextEntry::Item {
                    action: ContextAction::AspectMenu,
                    ..
                }
            )
        {
            return aspect_entries(shell.ui_locale(), shell.playback_view().state().aspect);
        }
        entries
    }
}

const ASPECT_MODES: [AspectMode; 5] = [
    AspectMode::Original,
    AspectMode::Ratio16x9,
    AspectMode::Ratio4x3,
    AspectMode::Ratio21x9,
    AspectMode::FillCrop,
];

fn aspect_entries(loc: UiLocale, active: AspectMode) -> Vec<ContextEntry> {
    let mut entries = vec![
        ContextEntry::item(
            None,
            loc.pick("‹ 返回", "‹ Back"),
            None,
            false,
            ContextAction::Back,
        ),
        ContextEntry::Divider,
    ];
    entries.extend(ASPECT_MODES.into_iter().enumerate().map(|(ix, mode)| {
        ContextEntry::item(
            None,
            super::strings::chrome::aspect_label(loc, mode),
            None,
            mode == active,
            ContextAction::SetAspect(ix),
        )
    }));
    entries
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
            ContextEntry::Disabled(glyph, label) => hstack(8.)
                .h(t.row_h)
                .w_full()
                .flex_none()
                .px(px(10.))
                .text_size(t.text_md)
                .text_color(t.text_faint)
                .child(icon(glyph, IconSize::Sm, t.text_faint, t))
                .child(ellipsis_text(label))
                .into_any_element(),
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
                let danger = matches!(
                    action,
                    ContextAction::RemoveBookmark(_)
                        | ContextAction::TrashPhoto(_)
                        | ContextAction::PluginSourceRemove { .. }
                );
                let row = menu_row(
                    selection.clone(),
                    glyph,
                    label,
                    shortcut,
                    active_accent,
                    t,
                    cx,
                )
                .when(danger, |d| d.text_color(t.danger))
                .when(matches!(action, ContextAction::AspectMenu), |d| {
                    d.child("›")
                })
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
    window_maximized: bool,
    scale_factor: f64,
) -> Vec<ContextEntry> {
    let mut entries = match target {
        ContextTarget::Viewport => viewport_context_entries(m, scale_factor),
        ContextTarget::SidebarFolder => sidebar_folder_context_entries(m),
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
        ContextTarget::Playlist(_) | ContextTarget::Media { .. } => media_context_entries(
            m.ui_locale(),
            m.catalog(),
            m.plugins(),
            target,
            || m.app.playlist_view(),
            m.app.current_favorite_target().as_ref(),
            m.key_hint("toggle_favorite"),
        ),
    };

    if let Some(ContextEntry::Item {
        action: ContextAction::RemoveBookmark(bookmark),
        label,
        ..
    }) = entries.last_mut()
        && m.is_confirming(&bookmark_confirm_key(bookmark))
    {
        *label = m
            .ui_locale()
            .pick("确认移除书签", "Confirm Remove Bookmark")
            .into();
    }

    // Only the current viewport is a supported plugin context. Browsed
    // files are never passed to a command as an implicit selection grant.
    if matches!(target, ContextTarget::Viewport) {
        let commands = m.plugins().window().commands();
        let mut total = 0;
        for group in commands.chunk_by(|a, b| a.0 == b.0) {
            let mut count = 0;
            for &(pid, name, spec) in group {
                if !spec.context_menu {
                    continue;
                }
                let Some(command) = m.menu_plugin_command(pid, &spec.id) else {
                    continue;
                };
                if count == 0 {
                    if total == 0 {
                        entries.push(ContextEntry::Divider);
                    }
                    entries.push(ContextEntry::Header(name.to_string()));
                }
                let binding = m.key_hint(&command.shortcut_id());
                entries.push(ContextEntry::plugin_command(
                    plugin_row_title(name, &spec.title).to_owned(),
                    command,
                    binding,
                ));
                total += 1;
                count += 1;
                if count == 3 || total == 32 {
                    break;
                }
            }
            if total == 32 {
                break;
            }
        }
        // In frameless mode the title bar may be hidden. Keep an escape
        // route even on an empty viewport or when the gallery is active.
        let loc = m.ui_locale();
        let frameless = m.settings().window_frame == WindowFrame::Frameless;
        if frameless {
            entries.push(ContextEntry::Divider);
            entries.push(ContextEntry::action_labeled(
                m,
                Some(Icon::Frameless),
                super::strings::chrome::frame_toggle_label(loc, true),
                "toggle_window_frame",
                false,
            ));
        }
        if !platform::IS_MACOS && frameless && !m.is_fullscreen() {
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
                    loc.pick("还原", "Restore")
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

fn plugin_row_title<'a>(name: &str, title: &'a str) -> &'a str {
    title
        .strip_prefix(name)
        .and_then(|tail| tail.trim_start().strip_prefix([':', '：']))
        .map(str::trim_start)
        .filter(|s| !s.is_empty())
        .unwrap_or(title)
}

fn photo_zoom_action(actual_size: bool) -> (Icon, &'static str) {
    if actual_size {
        (Icon::Fit, "fit_image")
    } else {
        (Icon::Photo, "toggle_image_size")
    }
}

struct ViewportPlaybackMenuState {
    kind: Option<Kind>,
    paused: bool,
    is_live: bool,
    ab_start: Option<f64>,
    ab_end: Option<f64>,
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
        let step = match (state.ab_start, state.ab_end) {
            (None, _) => loc.pick("设起点", "Set Start"),
            (Some(_), None) => loc.pick("设终点", "Set End"),
            (Some(_), Some(_)) => loc.pick("调整", "Adjust"),
        };
        out.push(ContextEntry::item(
            Some(Icon::Repeat),
            format!("{} · {step}", action_title(loc, "cycle_ab_loop")),
            key_hint("cycle_ab_loop"),
            false,
            ContextAction::Action("cycle_ab_loop"),
        ));
        if state.ab_start.is_some() || state.ab_end.is_some() {
            out.push(ContextEntry::item(
                None,
                action_title(loc, "clear_ab_loop"),
                key_hint("clear_ab_loop"),
                false,
                ContextAction::Action("clear_ab_loop"),
            ));
        }
    }
    out
}

fn separate(out: &mut Vec<ContextEntry>) {
    if !matches!(out.last(), None | Some(ContextEntry::Divider)) {
        out.push(ContextEntry::Divider);
    }
}

fn viewport_context_entries(m: &WindowShell, scale_factor: f64) -> Vec<ContextEntry> {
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
    let gallery = m.gallery_open();
    let photo = !gallery && kind == Some(Kind::Photo);
    let av = !gallery && matches!(kind, Some(Kind::Audio | Kind::Video));

    let mut out = viewport_playback_context_entries(
        loc,
        ViewportPlaybackMenuState {
            kind: kind.filter(|_| av),
            paused: st.paused,
            is_live: st.is_live,
            ab_start: st.ab_start,
            ab_end: st.ab_end,
        },
        |id| m.key_hint(id),
    );

    if (photo || gallery) && m.photo_transfer.exporting() {
        out.push(if m.photo_transfer.export_cancelling() {
            ContextEntry::Disabled(
                Icon::Close,
                loc.pick("正在取消复制照片", "Cancelling Photo Copy"),
            )
        } else {
            ContextEntry::item(
                Some(Icon::Close),
                loc.pick("取消复制照片", "Cancel Photo Copy"),
                None,
                false,
                ContextAction::CancelPhotoExport,
            )
        });
        separate(&mut out);
    }
    if photo && m.photo_animated() {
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
        separate(&mut out);
    }
    if (photo || gallery) && m.can_copy_photo() {
        if photo && m.can_copy_photo_pixels() {
            out.push(ContextEntry::item(
                Some(Icon::Photo),
                loc.pick("复制图片", "Copy Image"),
                None,
                false,
                ContextAction::CopyPhoto(CopyPhoto::Image, m.playback().load_generation()),
            ));
        }
        out.push(ContextEntry::item(
            Some(Icon::Layers),
            loc.pick("复制文件", "Copy File"),
            None,
            false,
            ContextAction::CopyPhoto(CopyPhoto::File, m.playback().load_generation()),
        ));
    }
    if gallery && !m.photo_transfer.exporting() && m.can_export_photos() {
        out.push(ContextEntry::item(
            Some(Icon::Folder),
            loc.pick("复制筛选结果到文件夹", "Copy Filtered Photos to Folder"),
            None,
            false,
            ContextAction::ExportPhotos,
        ));
    }
    if photo && m.photo_interactive() {
        separate(&mut out);
        let (glyph, id) = photo_zoom_action(m.photo_at_actual_size(scale_factor));
        out.push(ContextEntry::action(m, Some(glyph), id, false));
        if m.playback().can_rotate_or_flip() {
            out.push(ContextEntry::action(
                m,
                Some(Icon::Rotate),
                "rotate_cw",
                false,
            ));
        }
    }
    if av && kind == Some(Kind::Video) {
        out.push(ContextEntry::item(
            Some(Icon::Aspect),
            format!(
                "{} · {}",
                action_title(loc, "cycle_aspect"),
                super::strings::chrome::aspect_label(loc, st.aspect)
            ),
            m.key_hint("cycle_aspect"),
            false,
            ContextAction::AspectMenu,
        ));
        if m.can_take_screenshot() {
            out.push(ContextEntry::action(
                m,
                Some(Icon::Camera),
                "take_screenshot",
                false,
            ));
        }
    }
    if let Some(uri) = cur_uri.as_ref() {
        separate(&mut out);
        if !gallery && session.may_share_current_identity() {
            let favorite = m.catalog().store().is_favorite(uri);
            out.push(ContextEntry::action_labeled(
                m,
                Some(if favorite { Icon::StarFill } else { Icon::Star }),
                favorite_label(loc, favorite),
                "toggle_favorite",
                false,
            ));
        }
        if av && session.is_loaded() && !m.settings().privacy_mode {
            out.push(ContextEntry::item(
                Some(Icon::Bookmark),
                loc.pick("记笔记", "Take Notes"),
                None,
                false,
                ContextAction::OpenMediaNotes,
            ));
        }
        out.push(ContextEntry::action(
            m,
            Some(Icon::Info),
            "toggle_info",
            m.overlays.info_open,
        ));
        if photo && m.can_set_desktop_background() {
            out.push(ContextEntry::item(
                Some(Icon::Fullscreen),
                loc.pick("设为桌面背景", "Set as Desktop Background"),
                None,
                false,
                ContextAction::SetDesktopBackground(m.playback().load_generation()),
            ));
        }
        if let Some(path) = cur_local {
            out.push(ContextEntry::item(
                Some(Icon::Folder),
                reveal_in_file_manager_label(loc),
                None,
                false,
                ContextAction::RevealLocal(path),
            ));
        }
    }
    if (photo || gallery) && m.can_trash_photo() {
        separate(&mut out);
        out.push(ContextEntry::item(
            Some(Icon::DeleteImage),
            action_title(loc, "photo_trash"),
            m.key_hint("photo_trash"),
            false,
            ContextAction::TrashPhoto(m.playback().load_generation()),
        ));
    }
    if !photo && !gallery {
        separate(&mut out);
        out.push(ContextEntry::action(
            m,
            Some(Icon::FolderOpen),
            "open_file",
            false,
        ));
        if !av {
            out.push(ContextEntry::action(
                m,
                Some(Icon::Globe),
                "open_url",
                false,
            ));
            separate(&mut out);
            out.push(ContextEntry::action(
                m,
                Some(Icon::Command),
                "open_palette",
                false,
            ));
        }
    }
    if matches!(out.last(), Some(ContextEntry::Divider)) {
        out.pop();
    }
    out
}

fn queue_added_label(loc: UiLocale, added: usize) -> String {
    match (loc, added) {
        (_, 0) => loc
            .pick("都已在播放列表里", "Already in the playlist")
            .into(),
        (UiLocale::ZhHans, _) => format!("已加入 {added} 项"),
        (UiLocale::En, 1) => "Added 1 item".into(),
        (UiLocale::En, _) => format!("Added {added} items"),
    }
}

fn favorite_label(loc: UiLocale, favorite: bool) -> &'static str {
    if favorite {
        loc.pick("取消收藏", "Unfavorite")
    } else {
        loc.pick("收藏", "Favorite")
    }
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
    let Some(source) = m
        .plugins()
        .browsable_media_sources()
        .into_iter()
        .find(|src| src.plugin_id == plugin_id && src.id == source_id && src.name == source_name)
    else {
        return out;
    };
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
    if configurable && source.configurable {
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
    if removable && source.removable {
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

fn sidebar_folder_context_entries(m: &WindowShell) -> Vec<ContextEntry> {
    let loc = m.ui_locale();
    let mut out = Vec::new();
    let catalog = m.catalog();
    let source = catalog.visible_source();
    let local_folder = match source {
        Some(ActiveSource::Local) => catalog.local_dir().folder(),
        Some(ActiveSource::Archive) => catalog.archive_dir().map(|dir| dir.archive_path()),
        _ => None,
    };
    let has_directory = local_folder.is_some() || catalog.visible_plugin_source().is_some();
    if has_directory || catalog.playable_count() > 0 {
        if has_directory {
            out.push(ContextEntry::action_labeled(
                m,
                Some(Icon::Refresh),
                loc.pick("刷新", "Refresh"),
                "refresh_directory",
                false,
            ));
        }
        if catalog.playable_count() > 0 {
            let label = loc.pick("全部加入队列", "Add All to Queue");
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
    separate(&mut out);
    out.push(ContextEntry::item(
        Some(Icon::Filmstrip),
        loc.pick("大封面", "Large Covers"),
        None,
        comfortable_rows,
        ContextAction::ToggleSidebarRowDensity(comfortable_rows),
    ));
    let bookmarks = catalog.bookmarks();
    if !bookmarks.is_empty() {
        out.push(ContextEntry::Divider);
        out.push(ContextEntry::Header(
            loc.pick("书签", "Bookmarks").to_string(),
        ));
        let current = catalog.current_location_bookmark();
        for bm in bookmarks {
            out.push(ContextEntry::bookmark(bm, current == Some(bm)));
        }
    }
    out
}

impl ContextTarget {
    pub(super) fn playlist_source(view: &PlaylistView<'_>, key: &PlaylistRowKey) -> Option<Self> {
        view.source_target(key)
            .is_some()
            .then(|| Self::Playlist(key.clone()))
    }
}

// A playable folder may resolve to a media ID shared by other rows.
// catalog_item_from_source_entry keeps its occurrence in folder_id.
fn folder_source_row(uri: &MediaUri, folder_id: Option<&str>) -> Option<Box<MediaUri>> {
    let MediaUri::Plugin {
        plugin_id,
        source_id,
        entry_id,
    } = uri
    else {
        return None;
    };
    let folder = folder_id.filter(|id| *id != entry_id.as_str())?;
    Some(Box::new(MediaUri::Plugin {
        plugin_id: plugin_id.clone(),
        source_id: source_id.clone(),
        entry_id: folder.to_owned(),
    }))
}

fn media_context_entries<'a>(
    loc: UiLocale,
    catalog: &CatalogController,
    plugins: &PluginController,
    target: &ContextTarget,
    playlist: impl FnOnce() -> PlaylistView<'a>,
    current: Option<&MediaUri>,
    favorite_key: Option<SharedString>,
) -> Vec<ContextEntry> {
    let queue = catalog.queue();
    let (uri, title, kind, folder_id, playlist_row, catalog_row, history) = match target {
        ContextTarget::Playlist(key) => {
            // The playing list can outlive the folder currently open in Browse.
            let view = playlist();
            if !view.matches_row(key) {
                return Vec::new();
            }
            let (name, kind, row) = match key.row() {
                PlaylistVirtualRow::Source { .. } => match view.source_target(key) {
                    Some(PlaylistTarget::Catalog(item)) => {
                        (item.name.as_str(), item.media_kind(), Some(item.row_uri()))
                    }
                    Some(PlaylistTarget::PluginEntry) => {
                        let Some(item) = plugins.playlist().get(key.occurrence()) else {
                            return Vec::new();
                        };
                        let kind = match item.kind {
                            Some(iris_api::SourceEntryKind::Audio) => Kind::Audio,
                            Some(iris_api::SourceEntryKind::Photo) => Kind::Photo,
                            _ => Kind::Video,
                        };
                        (item.title.as_str(), Some(kind), None)
                    }
                    None => return Vec::new(),
                },
                PlaylistVirtualRow::Queue { queue_index } => {
                    let Some(item) = view.queue_item_by_index(queue_index) else {
                        return Vec::new();
                    };
                    (item.title.as_str(), Some(item.kind), None)
                }
                PlaylistVirtualRow::PlayedQueue { played_index } => {
                    let Some(item) = view.played_queue_item(played_index) else {
                        return Vec::new();
                    };
                    (item.title.as_str(), Some(item.kind), None)
                }
                _ => return Vec::new(),
            };
            let history = match key.row() {
                PlaylistVirtualRow::PlayedQueue { .. } => true,
                PlaylistVirtualRow::Source { source_index } => {
                    view.current_source_index() == Some(source_index)
                        || view.played_slots().contains(&source_index)
                }
                _ => false,
            };
            (key.uri(), name, kind, None, Some(key), row, history)
        }
        ContextTarget::Media {
            uri,
            catalog_row,
            title,
            kind,
            folder_id,
        } => {
            if let Some(row) = catalog_row
                && !catalog
                    .item_by_row_uri(row)
                    .is_some_and(|item| &item.uri == uri && item.is_playable())
            {
                return Vec::new();
            }
            // A folder without an explicit ID opens at its entry ID. Keep
            // bookmarks and new windows on that exact same destination.
            let folder_id = match (kind, uri) {
                (None, MediaUri::Plugin { entry_id, .. }) => {
                    Some(folder_id.as_deref().unwrap_or(entry_id))
                }
                _ => folder_id.as_deref(),
            };
            (
                uri,
                title.as_str(),
                *kind,
                folder_id,
                None,
                catalog_row.as_deref(),
                catalog_row.is_none() && current == Some(uri) && kind.is_some(),
            )
        }
        _ => unreachable!("non-media context target"),
    };
    let mut out = Vec::new();
    let is_fav = catalog.store().is_favorite(uri);
    let in_queue = queue.contains(uri);
    let is_folder = kind.is_none();
    let has_prog = !is_folder && catalog.store().watched_ratio(uri).is_some();
    let folder_row = folder_source_row(uri, folder_id);

    let queue_row =
        playlist_row.filter(|key| matches!(key.row(), PlaylistVirtualRow::Queue { .. }));
    let playing = current == Some(uri);
    let shareable = uri.may_share_identity();
    let bookmark = is_folder
        .then(|| {
            catalog.bookmarks().iter().find(|b| {
                if b.folder_id.as_deref() != folder_id {
                    return false;
                }
                match (&b.uri, uri) {
                    (
                        MediaUri::Plugin {
                            plugin_id: a,
                            source_id: s,
                            ..
                        },
                        MediaUri::Plugin {
                            plugin_id: b,
                            source_id: t,
                            ..
                        },
                    ) => a == b && s == t,
                    _ => &b.uri == uri,
                }
            })
        })
        .flatten();
    if !history {
        out.push(ContextEntry::item(
            Some(if is_folder { Icon::Folder } else { Icon::Play }),
            if is_folder {
                loc.pick("打开", "Open")
            } else {
                loc.pick("播放", "Play")
            },
            None,
            false,
            match playlist_row {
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
        if let Some(k) = kind {
            let change = |change| ContextAction::MediaToggleQueue {
                uri: uri.clone(),
                catalog_row: catalog_row.cloned().map(Box::new),
                title: title.to_owned(),
                kind: k,
                change,
            };
            if shareable && (!playing || queue_row.is_none()) {
                out.push(ContextEntry::item(
                    Some(Icon::Play),
                    loc.pick("下一项播放", "Play Next"),
                    None,
                    false,
                    match queue_row {
                        Some(key) => {
                            ContextAction::Playlist(Box::new(key.clone()), PlaylistEdit::PlayNext)
                        }
                        None => change(QueueChange::PlayNext(queue.revision())),
                    },
                ));
            }
            if let Some(key) = queue_row {
                if let Some(slot) = queue.slot_of(key.occurrence()) {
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
                                ContextAction::Playlist(
                                    Box::new(key.clone()),
                                    PlaylistEdit::MoveBy(delta),
                                ),
                            ));
                        }
                    }
                }
            } else if shareable {
                let (glyph, label, edit) = if in_queue {
                    (
                        Icon::Close,
                        loc.pick("移出队列", "Remove from Queue"),
                        QueueChange::Remove(queue.revision()),
                    )
                } else {
                    (
                        Icon::Plus,
                        loc.pick("加入队列", "Add to Queue"),
                        QueueChange::Add,
                    )
                };
                out.push(ContextEntry::item(
                    Some(glyph),
                    label,
                    None,
                    false,
                    change(edit),
                ));
            }
            separate(&mut out);
        } else {
            let view = catalog
                .visible_source()
                .and_then(|source| plugins.live_browse_view(source))
                .filter(|_| {
                    plugins
                        .source_entry_for_target(folder_row.as_deref().unwrap_or(uri), uri)
                        .is_some_and(|entry| {
                            entry.kind == iris_api::SourceEntryKind::Folder && entry.is_playable()
                        })
                });
            if matches!(uri, MediaUri::Local(_)) || view.is_some() {
                out.push(ContextEntry::item(
                    Some(Icon::Play),
                    loc.pick("播放文件夹", "Play Folder"),
                    None,
                    false,
                    ContextAction::PlayFolder {
                        uri: uri.clone(),
                        title: title.to_owned(),
                        row: folder_row.clone(),
                        view: view.map(|id| id.0),
                    },
                ));
            }
        }
    }
    if !shareable {
        if matches!(out.last(), Some(ContextEntry::Divider)) {
            out.pop();
        }
        return out;
    }
    if !is_folder {
        out.push(ContextEntry::item(
            Some(if is_fav { Icon::StarFill } else { Icon::Star }),
            favorite_label(loc, is_fav),
            favorite_key.filter(|_| playing),
            false,
            ContextAction::MediaToggleFavorite(uri.clone()),
        ));
    }
    out.push(ContextEntry::item(
        Some(Icon::Plus),
        loc.pick("在新窗口打开", "Open in New Window"),
        None,
        false,
        ContextAction::MediaOpenInNewWindow {
            uri: uri.clone(),
            title: title.to_owned(),
            is_folder,
            folder_id: folder_id.map(str::to_owned),
        },
    ));
    if is_folder {
        if let Some(dir_path) = uri.as_local_path() {
            out.push(ContextEntry::item(
                Some(Icon::Plus),
                loc.pick("全部加入队列", "Add All to Queue"),
                None,
                false,
                ContextAction::QueueLocalFolder(dir_path.to_owned()),
            ));
        }
        separate(&mut out);
        if bookmark.is_none() {
            out.push(ContextEntry::item(
                Some(Icon::Bookmark),
                loc.pick("固定为书签", "Pin Bookmark"),
                None,
                false,
                ContextAction::MediaPinBookmark {
                    uri: folder_row.as_deref().unwrap_or(uri).clone(),
                    title: title.to_owned(),
                    folder_id: folder_id.map(str::to_owned),
                },
            ));
        }
    }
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
        if uri.as_local_path().is_some() {
            loc.pick("复制路径", "Copy Path")
        } else {
            loc.pick("复制链接", "Copy Link")
        },
        None,
        false,
        ContextAction::CopyText(copy_str),
    ));
    if has_prog || queue_row.is_some() || bookmark.is_some() {
        separate(&mut out);
    }
    if has_prog {
        out.push(ContextEntry::item(
            Some(Icon::Refresh),
            loc.pick("清除观看进度", "Clear Watch Progress"),
            None,
            false,
            ContextAction::MediaResetProgress(uri.clone()),
        ));
    }
    if let Some(key) = queue_row {
        out.push(ContextEntry::item(
            Some(Icon::Close),
            loc.pick("移出队列", "Remove from Queue"),
            Some(if platform::IS_MACOS { "⌫" } else { "Del" }.into()),
            false,
            ContextAction::Playlist(Box::new(key.clone()), PlaylistEdit::Remove),
        ));
    }
    if let Some(bookmark) = bookmark {
        out.push(ContextEntry::item(
            Some(Icon::Close),
            loc.pick("移除书签", "Remove Bookmark"),
            None,
            false,
            ContextAction::RemoveBookmark(bookmark.clone()),
        ));
    }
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
        self.overlays.context_submenu_parent = None;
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
        if matches!(key, "left" | "escape") && self.overlays.context_submenu_parent.is_some() {
            self.overlays.leave_context_submenu();
            self.notify_ui(cx);
            return true;
        }
        let Some(command) = MenuKey::parse(if key == "right" { "enter" } else { key }, false)
        else {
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
            if key == "right" && !matches!(action, ContextAction::AspectMenu) {
                return true;
            }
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
        if matches!(action, ContextAction::AspectMenu) {
            let Some(menu) = &self.overlays.context_menu else {
                return;
            };
            let generation = menu.generation(self);
            let rows = menu.entries(self, w, cx);
            let parent = rows.iter().find(|entry| {
                matches!(
                    entry,
                    ContextEntry::Item {
                        action: ContextAction::AspectMenu,
                        ..
                    }
                )
            });
            self.overlays.context_submenu_parent =
                parent.and_then(|entry| entry.element_id(generation));
            let choices = aspect_entries(self.ui_locale(), self.playback_view().state().aspect);
            self.overlays.context_menu_selection = choices
                .iter()
                .find(|entry| matches!(entry, ContextEntry::Item { checked: true, .. }))
                .and_then(|entry| entry.element_id(generation));
            self.overlays.reset_menu_scroll();
            self.notify_ui(cx);
            return;
        }
        if let ContextAction::RemoveBookmark(bookmark) = &action
            && !self.confirm_destructive(bookmark_confirm_key(bookmark), cx)
        {
            let label = self
                .ui_locale()
                .pick("确认移除书签", "Confirm Remove Bookmark")
                .into();
            if let Some(menu) = &self.overlays.context_menu {
                self.overlays.context_menu_selection =
                    Some(action.element_id(&label, menu.generation(self)));
            }
            return;
        }
        if matches!(action, ContextAction::Back) {
            self.overlays.leave_context_submenu();
            self.notify_ui(cx);
            return;
        }
        self.dismiss_context_menu(cx);
        match action {
            ContextAction::SetAspect(index) => {
                let out = self.app.playback_mut().set_aspect(ASPECT_MODES[index]);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            ContextAction::AspectMenu | ContextAction::Back => {
                unreachable!("navigation stays in the menu")
            }
            ContextAction::Action(id) => {
                self.notify_ui(cx);
                self.dispatch_action_id(id, w, cx);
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
            | ContextAction::MediaOpenInNewWindow { .. }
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
                let msg = queue_added_label(loc, added);
                self.show_queue_update(msg, cx);
            }
            ContextAction::QueueLocalFolder(dir_path) => {
                self.queue_local_folder_async(dir_path, cx);
            }
            ContextAction::RemoveBookmark(bookmark) => self.remove_bookmark(&bookmark, cx),
            ContextAction::PlayFolder {
                uri, title, row, ..
            } => {
                match &uri {
                    MediaUri::Local(path) => self.open_path(path, cx),
                    MediaUri::Plugin {
                        plugin_id,
                        source_id,
                        entry_id,
                    } => self.open_plugin_item(
                        iris_app::ResolveEntryParams {
                            plugin_id,
                            source_id,
                            entry_id,
                            title: Some(title),
                            variant: None,
                        },
                        row,
                        None,
                        cx,
                    ),
                    _ => return,
                }
                self.dismiss_floating_sidebar_if_open(cx);
            }
            ContextAction::OpenBookmark(bm) => {
                self.notify_ui(cx);
                self.open_bookmark(&bm, cx);
            }
            ContextAction::OpenMediaNotes => self.open_notes(true, cx),
            ContextAction::ToggleSidebarRowDensity(_) => {
                let (_, wb) = self.app.workbench_mut().toggle_sidebar_row_density();
                self.apply_workbench_changes(wb, Some(w), cx);
            }
            ContextAction::RevealLocal(p) => {
                cx.reveal_path(&p);
                self.notify_ui(cx);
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

    // Browsing must not implicitly play the first entry or unpack a video from an archive.
    fn browse_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        use iris_core::player::PreparedDirectory;
        self.browse_local_source(cx);
        let epoch = self.app.privacy_epoch();
        let revision = self.catalog().dir_generation();
        let generation = self.playback().load_generation();
        cx.spawn(async move |this, cx| {
            let directory = cx
                .background_executor()
                .spawn(async move {
                    let path = iris_core::library::safe_resolve_path(&path);
                    if path.is_dir() {
                        let scan = iris_core::library::scan_local_or_share(&path);
                        Some(PreparedDirectory::Local(
                            iris_core::catalog::LocalDirectory {
                                folder: Some(path),
                                entries: scan.entries,
                                subfolders: scan.subfolders,
                            }
                            .into(),
                        ))
                    } else if iris_core::archive::is_archive(&path) {
                        iris_core::archive::index_archive(&path)
                            .ok()
                            .map(|dir| PreparedDirectory::Archive(dir.into()))
                    } else {
                        None
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() != epoch
                    || this.catalog().dir_generation() != revision
                    || this.playback().load_generation() != generation
                {
                    return;
                }
                let Some(directory) = directory else {
                    this.show_toast(
                        this.ui_locale()
                            .pick("文件夹打不开", "Couldn’t open folder"),
                        cx,
                    );
                    return;
                };
                this.app.catalog_mut().install_prepared_directory(directory);
                this.app.rebuild_directory_rows();
                this.refresh_gallery(cx);
                this.ensure_filmstrip_thumbnails(cx);
                this.notify_ui(cx);
            });
        })
        .detach();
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
        let msg = queue_added_label(loc, added);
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
                is_folder,
                folder_id,
            } => {
                self.notify_ui(cx);
                if is_folder {
                    match &uri {
                        MediaUri::Local(p) => self.browse_folder(p.clone(), cx),
                        MediaUri::Archive { archive, entry } => {
                            self.open_archive_entry(archive, entry, cx);
                        }
                        MediaUri::Plugin {
                            plugin_id,
                            source_id,
                            ..
                        } => {
                            self.browse_plugin_source(plugin_id, source_id, folder_id, cx);
                        }
                        MediaUri::HttpUrl(url) => {
                            self.open_direct_stream_url(url, Some(title), cx);
                        }
                    }
                } else {
                    if let Some(row) = catalog_row {
                        let Some(item) = self
                            .catalog()
                            .item_by_row_uri(&row)
                            .filter(|item| item.uri == uri && item.is_playable())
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
                change,
            } => {
                let loc = self.ui_locale();
                if matches!(change, QueueChange::Remove(_)) {
                    self.app.remove_queue_uri(&uri);
                    self.show_queue_update(loc.pick("已移除", "Removed from queue"), cx);
                } else {
                    let item = QueueItem::new(uri, title, kind);
                    let next = matches!(change, QueueChange::PlayNext(_));
                    if let Some(row) = catalog_row
                        && matches!(&item.uri, MediaUri::Plugin { .. })
                        && !self.catalog().queue().contains(&item.uri)
                    {
                        // Record the live source grant before moving the queued occurrence.
                        if self
                            .app
                            .insert_catalog_queue_item(item.clone(), &row, None, false)
                            .0
                            == 0
                        {
                            return;
                        }
                    } else if !next && !self.app.push_queue_item(item.clone()) {
                        return;
                    }
                    if next {
                        self.app.insert_queue_next(item);
                    }
                    self.show_queue_update(
                        if next {
                            loc.pick("下一项播放", "Playing next")
                        } else {
                            loc.pick("已加入播放列表", "Added to queue")
                        },
                        cx,
                    );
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
                if self.app.current_favorite_target().as_ref() == Some(&uri) {
                    self.toggle_favorite(cx);
                    return;
                }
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

    use super::{
        ContextAction, ContextEntry, ViewportPlaybackMenuState, photo_zoom_action,
        viewport_playback_context_entries,
    };
    use crate::ui::nav::MenuKey;
    use crate::ui::sidebar::playlist::{PlaylistFocusTarget, tests::TestPlaylistRig};

    #[test]
    fn aspect_choices_follow_player_order_and_only_check_the_active_value() {
        use super::{ASPECT_MODES, aspect_entries};
        for (ix, aspect) in ASPECT_MODES.into_iter().enumerate() {
            assert_eq!(aspect.next(), ASPECT_MODES[(ix + 1) % ASPECT_MODES.len()]);
            let rows = aspect_entries(UiLocale::En, aspect);
            assert!(matches!(
                &rows[0],
                ContextEntry::Item {
                    action: ContextAction::Back,
                    ..
                }
            ));
            let checked: Vec<_> = rows
                .iter()
                .filter_map(|row| match row {
                    ContextEntry::Item {
                        action: ContextAction::SetAspect(index),
                        checked: true,
                        ..
                    } => Some(*index),
                    _ => None,
                })
                .collect();
            assert_eq!(checked, [ix]);
            assert_ne!(rows[2].element_id(Some(7)), rows[2].element_id(Some(8)));
        }
    }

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
        let target = ContextTarget::Media {
            uri: uri.clone(),
            catalog_row: Some(Box::new(uri.clone())),
            title: "A".into(),
            kind: Some(Kind::Video),
            folder_id: None,
        };
        let menu = |rig: &TestPlaylistRig| {
            media_context_entries(
                UiLocale::En,
                &rig.catalog,
                &rig.plugins,
                &target,
                || rig.view(Some(&uri)),
                Some(&uri),
                None,
            )
        };
        let cursor = |rows: &[ContextEntry], accepts: fn(&ContextAction) -> bool| {
            rows.iter()
                .find(|entry| matches!(entry, ContextEntry::Item { action, .. } if accepts(action)))
                .unwrap()
                .element_id(None)
                .unwrap()
        };
        let queue_action = |a: &ContextAction| {
            matches!(
                a,
                ContextAction::MediaToggleQueue {
                    change: super::QueueChange::Add | super::QueueChange::Remove(_),
                    ..
                }
            )
        };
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
        let play_next = cursor(&empty, |a| {
            matches!(
                a,
                ContextAction::MediaToggleQueue {
                    change: super::QueueChange::PlayNext(_),
                    ..
                }
            )
        });
        assert_ne!(add, play_next);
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
        assert!(!resolves(&queued, &play_next));
        assert!(!resolves(&empty, &remove));
        assert!(!resolves(&replaced, &remove));
        assert!(!resolves(&replaced, &favorite));
        assert!(resolves(&queued, &favorite));
        assert!(resolves(&replaced, &cursor(&replaced, queue_action)));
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
            media_context_entries(
                UiLocale::En,
                &rig.catalog,
                &rig.plugins,
                target,
                || rig.view(current.as_ref()),
                current.as_ref(),
                None,
            )
        };
        let now = PlaylistFocusTarget::Source(0).key(&view).unwrap();
        assert!(matches!(
            entries(&rig, &ContextTarget::Playlist(now)).first(),
            Some(ContextEntry::Item {
                action: ContextAction::MediaToggleFavorite(_),
                ..
            })
        ));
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
        assert!(matches!(
            &rows[1],
            ContextEntry::Item {
                action: ContextAction::MediaToggleQueue {
                    change: super::QueueChange::PlayNext(_),
                    ..
                },
                ..
            }
        ));
        let queue = ContextTarget::Playlist(view.queue_key_at_slot(1).unwrap());
        let queued = entries(&rig, &queue);
        assert!(edits(&queued));
        assert!(matches!(
            &queued[1],
            ContextEntry::Item {
                action: ContextAction::Playlist(_, PlaylistEdit::PlayNext),
                ..
            }
        ));
        assert!(matches!(
            queued.last(),
            Some(ContextEntry::Item {
                action: ContextAction::Playlist(_, PlaylistEdit::Remove),
                shortcut: Some(_),
                ..
            })
        ));
        assert!(rig.catalog.move_queue_slot(1, 0));
        assert!(entries(&rig, &queue).is_empty());
        assert!(entries(&rig, &target).is_empty());
    }

    #[test]
    fn current_row_offers_only_safe_information_actions_and_uses_the_live_favorite_key() {
        use super::{ContextTarget, MediaUri, media_context_entries};
        let (rig, current) = TestPlaylistRig::new("now-playing", &["A"], Some(0), &[]);
        let rows = |uri: MediaUri| {
            media_context_entries(
                UiLocale::En,
                &rig.catalog,
                &rig.plugins,
                &ContextTarget::Media {
                    uri: uri.clone(),
                    catalog_row: None,
                    title: "A".into(),
                    kind: Some(Kind::Video),
                    folder_id: None,
                },
                || rig.view(Some(&uri)),
                Some(&uri),
                Some("F8".into()),
            )
        };
        let current = rows(current.unwrap());
        assert!(
            matches!(&current[0], ContextEntry::Item {action: ContextAction::MediaToggleFavorite(_), shortcut: Some(key), ..} if key.as_ref() == "F8")
        );
        assert!(current.iter().any(|row| matches!(
            row,
            ContextEntry::Item {
                action: ContextAction::CopyText(_),
                ..
            }
        )));
        assert!(!current.iter().any(|row| matches!(
            row,
            ContextEntry::Item {
                action: ContextAction::MediaOpen { .. } | ContextAction::MediaToggleQueue { .. },
                ..
            }
        )));
        assert!(
            rows(MediaUri::HttpUrl(
                "https://example.org/?token=private".into()
            ))
            .is_empty()
        );
    }

    #[test]
    fn two_folders_playing_the_same_media_keep_their_own_bookmark_identity() {
        use super::{ContextTarget, MediaUri, media_context_entries};
        let (mut rig, _) = TestPlaylistRig::new("folder-alias", &[], None, &[]);
        let plugin = |id: &str| MediaUri::Plugin {
            plugin_id: "demo".into(),
            source_id: "source".into(),
            entry_id: id.into(),
        };
        let rows = |rig: &TestPlaylistRig, folder: &str| {
            media_context_entries(
                UiLocale::En,
                &rig.catalog,
                &rig.plugins,
                &ContextTarget::Media {
                    uri: plugin("shared-video"),
                    catalog_row: None,
                    title: folder.into(),
                    kind: None,
                    folder_id: Some(folder.into()),
                },
                || rig.view(None),
                None,
                None,
            )
        };
        let pin = rows(&rig, "first")
            .into_iter()
            .find_map(|row| match row {
                ContextEntry::Item {
                    action:
                        ContextAction::MediaPinBookmark {
                            uri,
                            title,
                            folder_id,
                        },
                    ..
                } => Some((title, uri, folder_id)),
                _ => None,
            })
            .unwrap();
        assert_eq!(pin.1, plugin("first"));
        assert_eq!(pin.2.as_deref(), Some("first"));
        let bookmark = rig.catalog.pin_bookmark(pin.0, pin.1, pin.2).unwrap();
        assert!(
            matches!(rows(&rig,"first").last(), Some(ContextEntry::Item {action: ContextAction::RemoveBookmark(found), ..}) if found == &bookmark)
        );
        assert!(!rows(&rig, "second").iter().any(|row| matches!(
            row,
            ContextEntry::Item {
                action: ContextAction::RemoveBookmark(_),
                ..
            }
        )));
    }

    #[test]
    fn folder_browse_play_queue_and_bookmark_actions_are_distinct() {
        use super::{ContextTarget, MediaUri, media_context_entries};
        let (mut rig, _) = TestPlaylistRig::new("folder-actions", &["A"], None, &[]);
        let uri = MediaUri::Local(rig.catalog.local_dir().folder().unwrap().to_owned());
        let target = ContextTarget::Media {
            uri: uri.clone(),
            catalog_row: None,
            title: "Folder".into(),
            kind: None,
            folder_id: None,
        };
        let rows = |rig: &TestPlaylistRig| {
            media_context_entries(
                UiLocale::En,
                &rig.catalog,
                &rig.plugins,
                &target,
                || rig.view(None),
                None,
                None,
            )
        };
        let first = rows(&rig);
        assert!(matches!(
            &first[0],
            ContextEntry::Item {
                action: ContextAction::MediaOpen {
                    is_folder: true,
                    ..
                },
                ..
            }
        ));
        assert!(matches!(
            &first[1],
            ContextEntry::Item {
                action: ContextAction::PlayFolder { .. },
                ..
            }
        ));
        assert!(matches!(
            &first[3],
            ContextEntry::Item {
                action: ContextAction::QueueLocalFolder(_),
                ..
            }
        ));
        let pin = first
            .iter()
            .find(|row| {
                matches!(
                    row,
                    ContextEntry::Item {
                        action: ContextAction::MediaPinBookmark { .. },
                        ..
                    }
                )
            })
            .unwrap()
            .element_id(None);
        let bookmark = rig
            .catalog
            .pin_bookmark("Folder".into(), uri, None)
            .unwrap();
        let pinned = rows(&rig);
        assert!(super::context_selected_index(&pinned, pin.as_ref(), None).is_none());
        assert!(
            matches!(pinned.last(), Some(ContextEntry::Item {action: ContextAction::RemoveBookmark(b), ..}) if *b == bookmark)
        );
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
    fn playback_menu_only_offers_the_next_loop_step_and_clear_when_needed() {
        for kind in [Kind::Video, Kind::Audio] {
            for (a, b, step) in [
                (None, None, "Set Start"),
                (Some(1.), None, "Set End"),
                (Some(1.), Some(5.), "Adjust"),
            ] {
                let menu = |is_live| {
                    viewport_playback_context_entries(
                        UiLocale::En,
                        ViewportPlaybackMenuState {
                            kind: Some(kind),
                            paused: false,
                            is_live,
                            ab_start: a,
                            ab_end: b,
                        },
                        |id| Some(id.to_string().into()),
                    )
                };
                let rows = menu(false);
                assert_eq!(rows.len(), if a.is_some() { 3 } else { 2 });
                assert!(matches!(&rows[1], ContextEntry::Item {
                    label, shortcut: Some(key), action: ContextAction::Action("cycle_ab_loop"), ..
                } if label.ends_with(step) && key.as_ref() == "cycle_ab_loop"));
                if a.is_some() {
                    assert!(matches!(
                        rows[2],
                        ContextEntry::Item {
                            action: ContextAction::Action("clear_ab_loop"),
                            ..
                        }
                    ));
                }
                assert!(matches!(
                    &menu(true)[..],
                    [ContextEntry::Item {
                        action: ContextAction::Action("toggle_pause"),
                        ..
                    }]
                ));
            }
        }
    }

    #[test]
    fn photo_zoom_offers_one_destination_and_cancelling_is_not_selectable() {
        assert_eq!(photo_zoom_action(true).1, "fit_image");
        assert_eq!(photo_zoom_action(false).1, "toggle_image_size");
        let row = ContextEntry::Disabled(crate::assets::Icon::Close, "Cancelling");
        assert!(!row.is_selectable());
        assert!(row.element_id(Some(9)).is_none());
    }

    #[test]
    fn only_the_exact_plugin_name_is_redundant_under_a_group_header() {
        assert_eq!(super::plugin_row_title("Demo", "Demo: Run"), "Run");
        assert_eq!(super::plugin_row_title("示例", "示例：切换"), "切换");
        assert_eq!(super::plugin_row_title("Demo", "Demo: "), "Demo: ");
        assert_eq!(
            super::plugin_row_title("Demo", "Demo tools: Run"),
            "Demo tools: Run"
        );
    }
}
