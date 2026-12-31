//! Build owned DTO snapshots for `SettingsWindow` and dispatch user commands
//! back to `Windows`, `Desktop`, `PluginCenter`, `Keymap`, and `iris-data`.
use super::{Desktop, Windows, preferences};
use crate::{
    platform::file_associations,
    startup,
    ui::{
        feedback, kit, plugins,
        settings::{
            AboutLink, AboutSnapshot, BundledEntry, GeneralSnapshot, GestureRow, PermissionGroup,
            PluginEntry, PluginPermission, PluginThemeEntry, PluginsSnapshot, SettingsCommand,
            SettingsState, ShortcutConflict, ShortcutRow, ShortcutsSnapshot,
        },
        shortcuts,
    },
};
use gpui::{App, ClipboardItem, SharedString, WeakEntity, Window, WindowHandle};
use iris_app::{
    Phase,
    shortcuts::{Chord, Command, Content, Edit, Gesture, GestureAction, Group, Preview, Scheme},
};
use iris_base::rt::CancelToken;
use iris_data::{
    backup::{self, BackupSections},
    config::{DeviceFile, SavedKeymap, SavedPresets},
    db::Collection,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub(super) struct BridgeState {
    pub(super) shortcut_scope: Content,
    pub(super) shortcut_status: Option<SharedString>,
    pub(super) pending_conflict: Option<(Content, Command, String, Preview, String)>,
    pub(super) plugin_status: Option<SharedString>,
    pub(super) backup_status: Option<SharedString>,
    pub(super) history_status: Option<SharedString>,
    pub(super) recent_count: usize,
    pub(super) progress_count: usize,
    pub(super) bookmarks_count: usize,
    pub(super) favorites: BTreeSet<String>,
    pub(super) saved_keymap: Option<SavedKeymap>,
    pub(super) shortcuts_persisted: bool,
    pub(super) presets_persisted: bool,
    pub(super) profile_root: Option<PathBuf>,
    pub(super) counts_loaded: bool,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            shortcut_scope: Content::Video,
            shortcut_status: None,
            pending_conflict: None,
            plugin_status: None,
            backup_status: None,
            history_status: None,
            recent_count: 0,
            progress_count: 0,
            bookmarks_count: 0,
            favorites: BTreeSet::new(),
            saved_keymap: None,
            shortcuts_persisted: false,
            presets_persisted: false,
            profile_root: None,
            counts_loaded: false,
        }
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn local_uri_missing(raw: &str) -> bool {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let path_part = rest.strip_prefix("localhost").unwrap_or(rest);
        if !path_part.starts_with('/') {
            return false;
        }
        let Some(decoded) = percent_decode(path_part) else {
            return false;
        };
        let path = Path::new(&decoded);
        path.is_absolute() && !path.exists()
    } else if trimmed.starts_with('/') {
        let path = Path::new(trimmed);
        path.is_absolute() && !path.exists()
    } else {
        false
    }
}

fn content_id(content: Content) -> &'static str {
    match content {
        Content::Video => "video",
        Content::Audio => "audio",
        Content::Image => "image",
        Content::Document => "document",
        Content::Idle => "idle",
    }
}

fn content_label(content: Content, english: bool) -> &'static str {
    match (content, english) {
        (Content::Video, false) => "视频",
        (Content::Video, true) => "Video",
        (Content::Audio, false) => "音频",
        (Content::Audio, true) => "Audio",
        (Content::Image, false) => "图片",
        (Content::Image, true) => "Image",
        (Content::Document, false) => "文档",
        (Content::Document, true) => "Document",
        (Content::Idle, false) => "未播放",
        (Content::Idle, true) => "Idle",
    }
}

fn scheme_label(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Iris => "Iris",
        Scheme::Mpv => "mpv",
        Scheme::PotPlayer => "PotPlayer",
        Scheme::Iina => "IINA",
    }
}

fn content_from_id(id: &str) -> Option<Content> {
    Content::ALL.into_iter().find(|&c| content_id(c) == id)
}

fn group_labels(group: Group) -> (&'static str, &'static str) {
    match group {
        Group::Playback => ("播放", "Playback"),
        Group::AudioSub => ("音频与字幕", "Audio & Subtitles"),
        Group::View => ("画面与视图", "View"),
        Group::Photo => ("照片", "Photo"),
        Group::Files => ("文件与列表", "Files & Lists"),
        Group::Window => ("窗口与界面", "Window & UI"),
    }
}

fn installed_font_families(cx: &App) -> (Vec<String>, Vec<String>) {
    let mut all = BTreeSet::new();
    for name in cx.text_system().all_font_names() {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('.')
            || trimmed.len() > 80
            || trimmed.to_ascii_lowercase().starts_with("irf-")
        {
            continue;
        }
        all.insert(trimmed.to_owned());
    }
    let ui: Vec<String> = all.iter().cloned().collect();
    let mono: Vec<String> = all
        .into_iter()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.contains("mono")
                || lower.contains("code")
                || lower.contains("menlo")
                || lower.contains("consolas")
                || lower.contains("courier")
                || lower.contains("sf mono")
        })
        .collect();
    (ui, mono)
}

fn find_target_window(
    mode: startup::Mode,
    owner: &WeakEntity<Desktop>,
    cx: &App,
) -> Option<WindowHandle<Desktop>> {
    let owners = &cx.global::<Windows>().owners;
    let owner_id = owner.entity_id();
    let matching_owner = cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Desktop>())
        .find(|handle| {
            owners
                .get(&handle.window_id())
                .is_some_and(|e| e.entity_id() == owner_id)
                && handle
                    .read(cx)
                    .is_ok_and(|v| v.mode == mode && v.player.phase() != Phase::Closed)
        });
    matching_owner.or_else(|| {
        if mode != startup::Mode::Normal {
            return None;
        }
        cx.windows()
            .into_iter()
            .filter_map(|h| h.downcast::<Desktop>())
            .find(|handle| {
                handle.read(cx).is_ok_and(|v| {
                    v.mode == startup::Mode::Normal
                        && v.reference.is_none()
                        && v.player.phase() != Phase::Closed
                })
            })
    })
}

fn build_gesture_rows(target: Option<&Desktop>) -> Vec<GestureRow> {
    let map = target.map(|v| &v.keymap);
    let mut rows = Vec::new();
    for content in [Content::Video, Content::Image] {
        for &gesture in Gesture::ALL {
            let choices = gesture.choices(content);
            if choices.is_empty() {
                continue;
            }
            let current = map
                .and_then(|m| m.gesture(content, gesture))
                .map_or("", GestureAction::id);
            let mut options = vec![("".to_owned(), "无".to_owned(), "None".to_owned())];
            options.extend(
                choices
                    .iter()
                    .map(|a| (a.id().to_owned(), a.zh().to_owned(), a.en().to_owned())),
            );
            rows.push(GestureRow {
                content: content_id(content).to_owned(),
                slot: gesture.id().to_owned(),
                label_zh: gesture.zh().to_owned(),
                label_en: gesture.en().to_owned(),
                value: current.to_owned(),
                options,
            });
        }
    }
    rows
}

fn build_shortcuts_snapshot(target: Option<&Desktop>, bridge: &BridgeState) -> ShortcutsSnapshot {
    let scope = bridge.shortcut_scope;
    let map = target.map(|v| &v.keymap);
    let scheme = map.map_or(Scheme::Iris, |m| m.scheme()).id().to_owned();
    let schemes = Scheme::ALL
        .into_iter()
        .map(|s| {
            let name = scheme_label(s);
            (s.id().to_owned(), name.to_owned(), name.to_owned())
        })
        .collect();
    let scopes = Content::ALL
        .into_iter()
        .map(|c| {
            (
                content_id(c).to_owned(),
                content_label(c, false).to_owned(),
                content_label(c, true).to_owned(),
            )
        })
        .collect();
    let mut modified_count = 0usize;
    let mut rows = Vec::new();
    for &cmd in Command::ALL {
        if !cmd.applies(scope) {
            continue;
        }
        let customized = map.is_some_and(|m| m.customized(cmd, scope));
        if customized {
            modified_count += 1;
        }
        let (group_zh, group_en) = group_labels(cmd.group());
        let keys = map.map(|m| m.keys(cmd, scope)).unwrap_or_default();
        rows.push(ShortcutRow {
            id: cmd.id().to_owned(),
            group_zh: group_zh.to_owned(),
            group_en: group_en.to_owned(),
            label_zh: cmd.zh().to_owned(),
            label_en: cmd.en().to_owned(),
            keys,
            customized,
        });
    }
    let conflict = bridge
        .pending_conflict
        .as_ref()
        .map(|(_, cmd, key, _, displaced)| ShortcutConflict {
            target_id: cmd.id().to_owned(),
            conflict_key: key.clone(),
            displaced_label: displaced.clone(),
        });
    ShortcutsSnapshot {
        scheme,
        scope: content_id(scope).to_owned(),
        schemes,
        scopes,
        modified_count,
        rows,
        conflict,
        status: bridge.shortcut_status.clone(),
        persisted: bridge.shortcuts_persisted,
    }
}

fn build_plugins_snapshot(
    target: Option<&Desktop>,
    bridge: &BridgeState,
    english: bool,
    cx: &App,
) -> PluginsSnapshot {
    let Some(view) = target else {
        return PluginsSnapshot {
            available: false,
            status: bridge.plugin_status.clone(),
            ..Default::default()
        };
    };
    let window_mode = view.plugins_profile_mode();
    let center = view.plugin_center.read(cx);
    let plugins_list = center
        .summaries(window_mode, english)
        .into_iter()
        .map(|p| PluginEntry {
            name: p.id.clone(),
            id: p.id,
            version: p.version.unwrap_or_else(|| "0.0.x".into()),
            enabled: p.enabled,
            summary: p.tags.join(if english { ", " } else { "、" }),
            status_label: Some(p.status_label.to_owned()),
            is_error: p.is_error,
            can_uninstall: p.can_uninstall,
            permissions: p
                .permissions
                .into_iter()
                .map(|perm| PluginPermission {
                    capability: perm.capability_id.to_owned(),
                    label_zh: perm.label_zh.to_owned(),
                    label_en: perm.label_en.to_owned(),
                    revocable: perm.revocable,
                })
                .collect(),
            diagnostics: p.diagnostics,
        })
        .collect();
    let audit = center
        .permissions_audit(window_mode)
        .into_iter()
        .map(|g| PermissionGroup {
            capability: g.capability_id.to_owned(),
            label_zh: g.label_zh.to_owned(),
            label_en: g.label_en.to_owned(),
            plugins: g
                .entries
                .into_iter()
                .map(|e| {
                    let name = e.plugin_id.clone();
                    (e.plugin_id, name)
                })
                .collect(),
        })
        .collect();
    let bundled = center
        .bundled_summaries(english)
        .into_iter()
        .map(|b| BundledEntry {
            name: b.id.clone(),
            id: b.id,
            version: b.version,
            summary: b.summary,
            installed: b.installed,
        })
        .collect();
    let dir_label = bridge
        .profile_root
        .as_ref()
        .map(|root| plugins::plugins_dir(root).display().to_string());
    PluginsSnapshot {
        available: view.mode == startup::Mode::Normal,
        plugins: plugins_list,
        audit,
        bundled,
        dir_label,
        status: bridge.plugin_status.clone(),
    }
}

fn build_about_snapshot(english: bool) -> AboutSnapshot {
    let links = feedback::help_links()
        .into_iter()
        .map(|l| AboutLink {
            id: l.id.to_owned(),
            label_zh: l.label_zh.to_owned(),
            label_en: l.label_en.to_owned(),
            desc_zh: l.desc_zh.to_owned(),
            desc_en: l.desc_en.to_owned(),
            url: l.url.to_owned(),
        })
        .collect();
    AboutSnapshot {
        version: env!("CARGO_PKG_VERSION"),
        update_status: if english {
            "Offline build — automatic downloads are disabled. Check Releases manually."
        } else {
            "离线构建 — 未启用自动下载更新，可前往发行说明手动查看新版本。"
        }
        .to_owned(),
        run_log_available: false,
        events_log_available: false,
        links,
    }
}

pub(in crate::ui) fn is_favorite(uri: &str, cx: &App) -> bool {
    cx.try_global::<Windows>()
        .is_some_and(|w| w.bridge.favorites.contains(uri))
}

pub(in crate::ui) fn toggle_favorite(mode: startup::Mode, uri: String, cx: &mut App) {
    if mode != startup::Mode::Normal {
        return;
    }
    let (client, next) = {
        let windows = cx.global_mut::<Windows>();
        let next = !windows.bridge.favorites.contains(&uri);
        if next {
            windows.bridge.favorites.insert(uri.clone());
        } else {
            windows.bridge.favorites.remove(&uri);
        }
        windows.bridge.bookmarks_count = windows.bridge.favorites.len();
        (windows.profile.clone(), next)
    };
    Windows::sync_settings_for(mode, None, None, cx);
    let Some(client) = client else {
        return;
    };
    let uri_write = uri.clone();
    let Ok(reply) = client.submit(move |db| db.set_favorite(db.session_id(), &uri_write, next))
    else {
        return;
    };
    cx.spawn(async move |cx| {
        let result = reply.recv().await;
        if !matches!(result, Ok(Ok(_))) {
            cx.update(|cx| {
                let windows = cx.global_mut::<Windows>();
                if next {
                    windows.bridge.favorites.remove(&uri);
                } else {
                    windows.bridge.favorites.insert(uri);
                }
                windows.bridge.bookmarks_count = windows.bridge.favorites.len();
                Windows::sync_settings_for(mode, None, None, cx);
            });
        }
    })
    .detach();
}

pub(in crate::ui) fn apply_saved_keymap(keymap: &mut iris_app::shortcuts::Keymap, cx: &App) {
    if let Some(saved) = cx
        .try_global::<Windows>()
        .and_then(|w| w.bridge.saved_keymap.as_ref())
        && let Ok(preview) = shortcuts::preview_json(keymap, saved.payload.as_bytes())
    {
        let _ = keymap.confirm(preview);
    }
}

impl Windows {
    fn persist_and_broadcast_keymap(
        mode: startup::Mode,
        owner: &WeakEntity<Desktop>,
        cx: &mut App,
    ) {
        if mode != startup::Mode::Normal {
            return;
        }
        let Some(source) = find_target_window(mode, owner, cx) else {
            return;
        };
        let encoded = source.read(cx).ok().and_then(|view| {
            let bytes = shortcuts::export_json(&view.keymap).ok()?;
            let payload = String::from_utf8(bytes).ok()?;
            let scheme = view.keymap.scheme().id().to_owned();
            let saved = SavedKeymap { scheme, payload };
            saved.validate().ok()?;
            Some(saved)
        });
        let Some(saved) = encoded else {
            return;
        };
        let source_id = source.window_id();
        let others: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|h| h.downcast::<Desktop>())
            .filter(|h| {
                h.window_id() != source_id
                    && h.read(cx).is_ok_and(|v| v.mode == startup::Mode::Normal)
            })
            .collect();
        for other in others {
            let payload = saved.payload.clone();
            let _ = other.update(cx, |view, _, cx| {
                if let Ok(preview) = shortcuts::preview_json(&view.keymap, payload.as_bytes()) {
                    let _ = view.keymap.confirm(preview);
                    cx.notify();
                }
            });
        }
        let client = {
            let windows = cx.global_mut::<Self>();
            windows.bridge.saved_keymap = Some(saved.clone());
            windows.bridge.shortcuts_persisted = windows.profile.is_some();
            windows.profile.clone()
        };
        let Some(client) = client else {
            return;
        };
        let saved_write = saved.clone();
        let _ = client.submit(move |db| {
            let Ok(mut file) = DeviceFile::keymap(db.profile()) else {
                return;
            };
            if file.read::<SavedKeymap>().is_ok() {
                let _ = file.commit(&saved_write);
            }
        });
    }

    pub(super) fn refresh_settings_metadata(mode: startup::Mode, cx: &mut App) {
        if mode != startup::Mode::Normal {
            return;
        }
        let client = {
            let windows = cx.global::<Self>();
            if windows.quitting || windows.bridge.counts_loaded {
                return;
            }
            windows.profile.clone()
        };
        let Some(client) = client else {
            return;
        };
        let persistent = client.persistent();
        let Ok(reply) = client.submit(|db| {
            let root = db.profile().root().ok().map(Path::to_path_buf);
            let recent = db.count_prefix(Collection::Queue, "recent/").unwrap_or(0);
            let progress = db
                .count_prefix(Collection::Progress, "progress/")
                .unwrap_or(0);
            let favorites: BTreeSet<String> = db
                .list_favorites()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let saved_keymap = DeviceFile::keymap(db.profile())
                .and_then(|mut f| f.read::<SavedKeymap>())
                .ok()
                .flatten();
            let presets_persisted = DeviceFile::presets(db.profile())
                .and_then(|mut f| f.read::<SavedPresets>())
                .ok()
                .flatten()
                .is_some();
            (
                root,
                recent,
                progress,
                favorites,
                saved_keymap,
                presets_persisted,
            )
        }) else {
            return;
        };
        cx.spawn(async move |cx| {
            let Ok((root, recent, progress, favorites, saved_keymap, presets_persisted)) =
                reply.recv().await
            else {
                return;
            };
            cx.update(|cx| {
                let windows = cx.global_mut::<Self>();
                if windows.quitting {
                    return;
                }
                windows.bridge.profile_root = root;
                windows.bridge.recent_count = recent;
                windows.bridge.progress_count = progress;
                windows.bridge.bookmarks_count = favorites.len();
                windows.bridge.favorites = favorites;
                windows.bridge.shortcuts_persisted = persistent;
                windows.bridge.presets_persisted = presets_persisted;
                if let Some(ref saved) = saved_keymap {
                    windows.bridge.saved_keymap = Some(saved.clone());
                }
                windows.bridge.counts_loaded = true;
                if let Some(saved) = saved_keymap {
                    let targets: Vec<_> = cx
                        .windows()
                        .into_iter()
                        .filter_map(|h| h.downcast::<Desktop>())
                        .filter(|h| h.read(cx).is_ok_and(|v| v.mode == startup::Mode::Normal))
                        .collect();
                    for handle in targets {
                        let payload = saved.payload.clone();
                        let _ = handle.update(cx, |view, _, cx| {
                            if let Ok(preview) =
                                shortcuts::preview_json(&view.keymap, payload.as_bytes())
                            {
                                let _ = view.keymap.confirm(preview);
                                cx.notify();
                            }
                        });
                    }
                }
                Self::sync_settings_for(mode, None, None, cx);
            });
        })
        .detach();
    }

    pub(super) fn build_settings_state(
        mode: startup::Mode,
        owner: Option<&WeakEntity<Desktop>>,
        notice: Option<SharedString>,
        cx: &mut App,
    ) -> SettingsState {
        let base = kit::install_fonts(cx);
        let alternate_mono = base
            .has_alternate_mono()
            .then(|| base.with_alternate_mono(true).mono());
        let (installed_ui_fonts, installed_mono_fonts) = installed_font_families(cx);
        let (prefs, persisted) = if mode == startup::Mode::Normal {
            let windows = cx.global::<Self>();
            (windows.preferences.clone(), windows.edits.is_some())
        } else {
            let prefs = owner
                .and_then(WeakEntity::upgrade)
                .map(|entity| entity.read(cx).local_preferences.clone())
                .unwrap_or_default();
            (prefs, false)
        };
        let english = preferences::resolved_english(&prefs.language);
        let appearance = preferences::apply_appearance(base, &prefs);
        let target_handle = owner.and_then(|o| find_target_window(mode, o, cx));
        let target_entity = target_handle.and_then(|h| {
            let id = h.window_id();
            cx.global::<Self>().owners.get(&id).cloned()
        });
        let target = target_entity.as_ref().map(|e| e.read(cx));
        let bridge = &cx.global::<Self>().bridge;
        let (local_recording, error_count) = target
            .map(|v| {
                let summary =
                    feedback::inspect_local_diagnostics(v.mode, &v.diagnostics, appearance);
                (summary.recording, summary.count)
            })
            .unwrap_or((None, 0));
        let general = GeneralSnapshot {
            local_recording,
            error_count,
            profile_dir_label: bridge
                .profile_root
                .as_ref()
                .map(|p| p.display().to_string()),
            associations_note: format!(
                "{}\n{}",
                file_associations::status_note(english),
                file_associations::thumbnails_note(english)
            ),
            associations_supported: file_associations::can_register_automatically(),
            backup_status: bridge.backup_status.clone(),
            history_status: bridge.history_status.clone(),
            recent_count: bridge.recent_count,
            progress_count: bridge.progress_count,
            bookmarks_count: bridge.bookmarks_count,
            shortcuts_persisted: bridge.shortcuts_persisted,
            presets_persisted: bridge.presets_persisted,
        };
        let presets = target
            .map(|v| v.presets_snapshot(appearance))
            .unwrap_or_default();
        let gestures = build_gesture_rows(target);
        let shortcuts = build_shortcuts_snapshot(target, bridge);
        let plugins = build_plugins_snapshot(target, bridge, english, cx);
        let plugin_themes = target
            .map(|v| {
                let window_mode = v.plugins_profile_mode();
                v.plugin_center
                    .read(cx)
                    .plugin_themes(window_mode)
                    .into_iter()
                    .map(|item| PluginThemeEntry {
                        plugin_id: item.plugin_id,
                        theme_id: item.theme_id,
                        label: item.label,
                        window_rgb: item.window_rgb,
                        panel_rgb: item.panel_rgb,
                        accent_rgb: item.accent_rgb,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let about = build_about_snapshot(english);
        SettingsState {
            preferences: prefs,
            persisted,
            resolved_english: english,
            notice,
            alternate_mono,
            installed_ui_fonts,
            installed_mono_fonts,
            general,
            presets,
            gestures,
            shortcuts,
            plugins,
            plugin_themes,
            about,
        }
    }

    pub(super) fn handle_settings_command(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        command: SettingsCommand,
        window: &mut Window,
        cx: &mut App,
    ) {
        if cx.global::<Self>().quitting {
            return;
        }
        match command {
            SettingsCommand::Save(change) => {
                Self::save_changes(mode, Some(owner), vec![change], cx);
            }
            SettingsCommand::OpenFeedback => {
                Self::open_feedback(mode, owner, cx);
            }
            SettingsCommand::SetLocalRecording(enabled) => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, _, cx| {
                        let msg = feedback::set_local_diagnostics_recording(
                            view.mode,
                            &mut view.diagnostics,
                            enabled,
                            view.appearance,
                        );
                        view.message = Some(msg);
                        cx.notify();
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ClearErrorCounts => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, _, cx| {
                        let summary = feedback::inspect_local_diagnostics(
                            view.mode,
                            &view.diagnostics,
                            view.appearance,
                        );
                        let msg = feedback::clear_local_diagnostics(
                            view.mode,
                            &mut view.diagnostics,
                            summary.preview,
                            view.appearance,
                        );
                        view.message = Some(msg);
                        cx.notify();
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::RevealProfileDir => {
                if let Some(root) = cx.global::<Self>().bridge.profile_root.clone() {
                    cx.reveal_path(&root);
                }
            }
            SettingsCommand::BackupExport(sections) => {
                Self::run_backup_flow(mode, owner, true, sections, cx)
            }
            SettingsCommand::BackupRestore(sections) => {
                Self::run_backup_flow(mode, owner, false, sections, cx)
            }
            SettingsCommand::PruneMissing => Self::run_prune_missing(mode, owner, cx),
            SettingsCommand::ClearRecent => Self::run_clear_history(mode, owner, true, cx),
            SettingsCommand::ClearProgress => Self::run_clear_history(mode, owner, false, cx),
            SettingsCommand::OpenFileAssociationsHelp => {
                let english =
                    preferences::resolved_english(&cx.global::<Self>().preferences.language);
                let steps = file_associations::guidance_steps(english).join("\n");
                Self::sync_settings_for(mode, Some(owner), Some(steps.into()), cx);
            }
            SettingsCommand::PresetSelect(id) => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        let _ = view.select_preset_id(&id, window, cx);
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PresetSaveCurrent => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        let _ = view.save_current_preset(window, cx);
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PresetDelete(id) => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        let _ = view.delete_preset_id(&id, window, cx);
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PresetImport | SettingsCommand::PresetExport => {
                let export = matches!(command, SettingsCommand::PresetExport);
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        #[cfg(windows)]
                        crate::platform::request_foreground(window);
                        #[cfg(not(windows))]
                        window.activate_window();
                        view.start_preset_transfer(export, window, cx);
                    });
                }
            }
            SettingsCommand::SetGesture {
                content,
                slot,
                action,
            } => {
                if let (Some(content), Some(gesture)) =
                    (content_from_id(&content), Gesture::from_id(&slot))
                {
                    let parsed_action = action
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .and_then(GestureAction::from_id);
                    if let Some(handle) = find_target_window(mode, &owner, cx) {
                        let _ = handle.update(cx, |view, _, cx| {
                            if let Ok(preview) =
                                view.keymap.edit_gesture(content, gesture, parsed_action)
                            {
                                let changes = preview.gesture_changes().to_vec();
                                if view.keymap.confirm(preview).is_ok()
                                    && view.mode == startup::Mode::Normal
                                    && let Some(controls) = &view.device_controls
                                {
                                    let _ = controls.gestures(&changes);
                                }
                                cx.notify();
                            }
                        });
                    }
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PickScreenshotDir => {
                let english =
                    preferences::resolved_english(&cx.global::<Self>().preferences.language);
                let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(
                        if english {
                            "Choose screenshot folder"
                        } else {
                            "选择默认截图目录"
                        }
                        .into(),
                    ),
                });
                cx.spawn(async move |cx| {
                    if let Ok(Ok(Some(paths))) = picked.await
                        && let Some(folder) = paths.into_iter().next()
                        && let Some(text) = folder.to_str()
                    {
                        let value = text.to_owned();
                        cx.update(|cx| {
                            Self::save_changes(
                                mode,
                                Some(owner),
                                vec![iris_data::config::Change::ScreenshotDir(value)],
                                cx,
                            );
                        });
                    }
                })
                .detach();
            }
            SettingsCommand::RevealScreenshotDir => {
                let dir = if mode == startup::Mode::Normal {
                    cx.global::<Self>().preferences.screenshot_dir.clone()
                } else {
                    owner
                        .upgrade()
                        .map(|e| e.read(cx).local_preferences.screenshot_dir.clone())
                        .unwrap_or_default()
                };
                if !dir.is_empty() {
                    let path = PathBuf::from(dir);
                    if path.is_absolute() && path.is_dir() {
                        cx.reveal_path(&path);
                    }
                }
            }
            SettingsCommand::ShortcutScheme(id) => {
                if let Some(scheme) = Scheme::from_id(&id)
                    && let Some(handle) = find_target_window(mode, &owner, cx)
                {
                    let _ = handle.update(cx, |view, _, cx| {
                        let preview = view.keymap.switch(scheme);
                        let _ = view.keymap.confirm(preview);
                        cx.notify();
                    });
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                cx.global_mut::<Self>().bridge.pending_conflict = None;
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutScope(id) => {
                if let Some(scope) = content_from_id(&id) {
                    cx.global_mut::<Self>().bridge.shortcut_scope = scope;
                    cx.global_mut::<Self>().bridge.pending_conflict = None;
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutRecord {
                id,
                ctrl,
                alt,
                shift,
                platform,
                key,
            } => {
                let scope = cx.global::<Self>().bridge.shortcut_scope;
                let Some(cmd) = Command::ALL.iter().copied().find(|c| c.id() == id) else {
                    return;
                };
                let Ok(chord) = Chord::from_parts(&key, platform, ctrl, alt, shift) else {
                    return;
                };
                let mut status_msg = None;
                let mut pending = None;
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, _, cx| {
                        let english = view.appearance.english();
                        let host = view.keymap.host();
                        let spec = chord.portable(host);
                        let display = chord.display(host);
                        match view.keymap.edit(cmd, scope, Edit::Replace(&spec)) {
                            Ok(preview) => {
                                if preview.conflicts().is_empty() {
                                    let _ = view.keymap.confirm(preview);
                                    status_msg = Some(
                                        if english {
                                            format!("Updated {} → {display}", cmd.en())
                                        } else {
                                            format!("已修改「{}」→ {display}", cmd.zh())
                                        }
                                        .into(),
                                    );
                                } else {
                                    let displaced = preview
                                        .conflicts()
                                        .iter()
                                        .map(|c| match c.with {
                                            iris_app::shortcuts::Blocker::Command(other) => {
                                                if english {
                                                    other.en().to_owned()
                                                } else {
                                                    other.zh().to_owned()
                                                }
                                            }
                                            iris_app::shortcuts::Blocker::Host(_) => {
                                                if english {
                                                    "System/UI reserved".to_owned()
                                                } else {
                                                    "系统或界面保留".to_owned()
                                                }
                                            }
                                            iris_app::shortcuts::Blocker::Ambiguous => {
                                                if english {
                                                    "Duplicate binding".to_owned()
                                                } else {
                                                    "重复绑定".to_owned()
                                                }
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                        .join(" / ");
                                    pending = Some((scope, cmd, display, preview, displaced));
                                }
                                cx.notify();
                            }
                            Err(_) => {
                                status_msg = Some(
                                    if english {
                                        "That key cannot be assigned here."
                                    } else {
                                        "此按键不可用于该命令。"
                                    }
                                    .into(),
                                );
                            }
                        }
                    });
                }
                let persist = pending.is_none() && status_msg.is_some();
                let bridge = &mut cx.global_mut::<Self>().bridge;
                bridge.pending_conflict = pending;
                bridge.shortcut_status = status_msg;
                if persist {
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutApplyConflict => {
                let pending = cx.global_mut::<Self>().bridge.pending_conflict.take();
                if let Some((_, _, _, preview, _)) = pending
                    && let Some(handle) = find_target_window(mode, &owner, cx)
                {
                    let _ = handle.update(cx, |view, _, cx| {
                        let _ = view.keymap.confirm(preview);
                        cx.notify();
                    });
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutCancelConflict => {
                cx.global_mut::<Self>().bridge.pending_conflict = None;
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutReset(id) => {
                let scope = cx.global::<Self>().bridge.shortcut_scope;
                if let Some(cmd) = Command::ALL.iter().copied().find(|c| c.id() == id)
                    && let Some(handle) = find_target_window(mode, &owner, cx)
                {
                    let _ = handle.update(cx, |view, _, cx| {
                        if let Ok(preview) = view.keymap.edit(cmd, scope, Edit::Reset) {
                            let _ = view.keymap.confirm(preview);
                            cx.notify();
                        }
                    });
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                cx.global_mut::<Self>().bridge.pending_conflict = None;
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutResetAll => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, _, cx| {
                        view.keymap.reset_all();
                        cx.notify();
                    });
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                cx.global_mut::<Self>().bridge.pending_conflict = None;
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutImport | SettingsCommand::ShortcutExport => {
                let export = matches!(command, SettingsCommand::ShortcutExport);
                Self::run_shortcut_transfer(mode, owner, export, cx);
            }
            SettingsCommand::PluginToggle { id, enabled } => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    if enabled {
                        let _ = handle.update(cx, |view, window, cx| {
                            #[cfg(windows)]
                            crate::platform::request_foreground(window);
                            #[cfg(not(windows))]
                            window.activate_window();
                            view.begin_plugins_for(Some(&id), window, cx);
                        });
                    } else {
                        let _ = handle.update(cx, |view, _, cx| {
                            let mode = view.plugins_profile_mode();
                            view.plugin_center.update(cx, |center, _| {
                                let _ = center.disable_plugin(mode, &id);
                            });
                            cx.notify();
                        });
                    }
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PluginRevokePermission { id, capability } => {
                if let Some(cap) = plugins::parse_capability_id(&capability)
                    && let Some(handle) = find_target_window(mode, &owner, cx)
                {
                    let _ = handle.update(cx, |view, _, cx| {
                        let mode = view.plugins_profile_mode();
                        view.plugin_center.update(cx, |center, _| {
                            let _ = center.revoke_plugin_permission(mode, &id, cap);
                        });
                        cx.notify();
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PluginUninstall(id) => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        #[cfg(windows)]
                        crate::platform::request_foreground(window);
                        #[cfg(not(windows))]
                        window.activate_window();
                        view.begin_plugin_uninstall(&id, window, cx);
                    });
                }
            }
            SettingsCommand::PluginCopyDiagnostics(id) => {
                let text = find_target_window(mode, &owner, cx).and_then(|handle| {
                    let id_clone = id.clone();
                    handle.read(cx).ok().and_then(|v| {
                        let english = v.appearance.english();
                        let wmode = v.plugins_profile_mode();
                        v.plugin_center
                            .read(cx)
                            .format_plugin_diagnostics(wmode, &id_clone, english)
                    })
                });
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    let english =
                        preferences::resolved_english(&cx.global::<Self>().preferences.language);
                    cx.global_mut::<Self>().bridge.plugin_status = Some(
                        if english {
                            "Diagnostics copied to clipboard."
                        } else {
                            "已复制插件诊断摘要。"
                        }
                        .into(),
                    );
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PluginInstallOffline | SettingsCommand::PluginInstallBundled(_) => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        #[cfg(windows)]
                        crate::platform::request_foreground(window);
                        #[cfg(not(windows))]
                        window.activate_window();
                        view.begin_plugin_package_review(window, cx);
                    });
                }
            }
            SettingsCommand::PluginRevealDir => {
                if let Some(root) = cx.global::<Self>().bridge.profile_root.clone() {
                    let dir = plugins::plugins_dir(&root);
                    let target = if dir.exists() { dir } else { root };
                    cx.reveal_path(&target);
                }
            }
            SettingsCommand::PluginRescan => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        #[cfg(windows)]
                        crate::platform::request_foreground(window);
                        #[cfg(not(windows))]
                        window.activate_window();
                        view.trigger_plugin_rescan(window, cx);
                    });
                }
            }
            SettingsCommand::OpenLink(url) => {
                if feedback::help_links().iter().any(|link| link.url == url) {
                    cx.open_url(&url);
                }
            }
            SettingsCommand::RevealRunLog | SettingsCommand::RevealEventsLog => {
                if let Some(root) = cx.global::<Self>().bridge.profile_root.clone() {
                    cx.reveal_path(&root);
                }
            }
            SettingsCommand::ExportDiagnostics => {
                if let Some(handle) = find_target_window(mode, &owner, cx) {
                    let _ = handle.update(cx, |view, window, cx| {
                        #[cfg(windows)]
                        crate::platform::request_foreground(window);
                        #[cfg(not(windows))]
                        window.activate_window();
                        view.begin_feedback(window, cx);
                    });
                }
            }
        }
        let _ = window;
    }

    fn run_clear_history(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        recent: bool,
        cx: &mut App,
    ) {
        if mode != startup::Mode::Normal {
            return;
        }
        let client = cx.global::<Self>().profile.clone();
        let Some(client) = client else {
            return;
        };
        let english = preferences::resolved_english(&cx.global::<Self>().preferences.language);
        let reply = if recent {
            client.submit(|db| db.clear_recent(db.session_id()))
        } else {
            client.submit(|db| db.clear_progress(db.session_id()))
        };
        let Ok(reply) = reply else {
            return;
        };
        cx.spawn(async move |cx| {
            let result = reply.recv().await;
            cx.update(|cx| {
                let windows = cx.global_mut::<Self>();
                match result {
                    Ok(Ok(count)) => {
                        if recent {
                            windows.bridge.recent_count = 0;
                        } else {
                            windows.bridge.progress_count = 0;
                        }
                        windows.bridge.history_status = Some(
                            if english {
                                format!("Cleared {count} record(s).")
                            } else {
                                format!("已清除 {count} 条记录。")
                            }
                            .into(),
                        );
                    }
                    _ => {
                        windows.bridge.history_status = Some(
                            if english {
                                "Could not clear history. Check the profile folder."
                            } else {
                                "未能清除记录，请检查资料目录。"
                            }
                            .into(),
                        );
                    }
                }
                if recent {
                    let targets: Vec<_> = cx
                        .windows()
                        .into_iter()
                        .filter_map(|h| h.downcast::<Desktop>())
                        .collect();
                    for handle in targets {
                        let _ = handle.update(cx, |view, _, cx| {
                            view.refresh_recent_items(cx);
                        });
                    }
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            });
        })
        .detach();
    }

    fn run_prune_missing(mode: startup::Mode, owner: WeakEntity<Desktop>, cx: &mut App) {
        if mode != startup::Mode::Normal {
            return;
        }
        let client = cx.global::<Self>().profile.clone();
        let Some(client) = client else {
            return;
        };
        let english = preferences::resolved_english(&cx.global::<Self>().preferences.language);
        let Ok(reply) = client.submit(|db| {
            let pruned = db.prune_missing(db.session_id(), local_uri_missing)?;
            let recent = db.count_prefix(Collection::Queue, "recent/").unwrap_or(0);
            let progress = db
                .count_prefix(Collection::Progress, "progress/")
                .unwrap_or(0);
            Ok::<_, iris_data::db::DbError>((pruned, recent, progress))
        }) else {
            return;
        };
        cx.spawn(async move |cx| {
            let result = reply.recv().await;
            cx.update(|cx| {
                let windows = cx.global_mut::<Self>();
                match result {
                    Ok(Ok((pruned, recent, progress))) => {
                        windows.bridge.recent_count = recent;
                        windows.bridge.progress_count = progress;
                        windows.bridge.history_status = Some(
                            if english {
                                format!("Removed {pruned} missing local record(s).")
                            } else {
                                format!("已清理 {pruned} 条失效的本地记录。")
                            }
                            .into(),
                        );
                    }
                    _ => {
                        windows.bridge.history_status = Some(
                            if english {
                                "Could not prune missing records. Check the profile folder."
                            } else {
                                "未能清理失效记录，请检查资料目录。"
                            }
                            .into(),
                        );
                    }
                }
                let targets: Vec<_> = cx
                    .windows()
                    .into_iter()
                    .filter_map(|h| h.downcast::<Desktop>())
                    .collect();
                for handle in targets {
                    let _ = handle.update(cx, |view, _, cx| {
                        view.refresh_recent_items(cx);
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            });
        })
        .detach();
    }

    fn run_backup_flow(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        export: bool,
        sections: BackupSections,
        cx: &mut App,
    ) {
        if mode != startup::Mode::Normal || !sections.any() {
            return;
        }
        let client = cx.global::<Self>().profile.clone();
        let Some(client) = client else {
            return;
        };
        let english = preferences::resolved_english(&cx.global::<Self>().preferences.language);
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                if export {
                    if english {
                        "Choose backup destination folder"
                    } else {
                        "选择备份保存文件夹"
                    }
                } else if english {
                    "Choose backup folder to restore"
                } else {
                    "选择要恢复的备份文件夹"
                }
                .into(),
            ),
        });
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let reply = if export {
                client.submit(move |db| {
                    backup::export_selective(db, &folder, sections).map_err(|_| ())
                })
            } else {
                client.submit(move |db| {
                    backup::restore_selective(db, &folder, sections).map_err(|_| ())
                })
            };
            let Ok(reply) = reply else {
                return;
            };
            let result = reply.recv().await;
            cx.update(|cx| {
                let status = match (export, result) {
                    (true, Ok(Ok(r))) => if english {
                        format!(
                            "Exported (settings: {}, shortcuts: {}, presets: {}, bookmarks: {}).",
                            if r.settings { "yes" } else { "no" },
                            if r.shortcuts { "yes" } else { "no" },
                            r.presets,
                            r.bookmarks,
                        )
                    } else {
                        format!(
                            "已导出备份（设置：{}，快捷键：{}，预设：{}，收藏：{}）。",
                            if r.settings { "是" } else { "否" },
                            if r.shortcuts { "是" } else { "否" },
                            r.presets,
                            r.bookmarks,
                        )
                    },
                    (false, Ok(Ok(r))) => {
                        let windows = cx.global_mut::<Self>();
                        windows.bridge.counts_loaded = false;
                        if english {
                            format!(
                                "Restored (settings: {}, shortcuts: {}, presets: {}, bookmarks: {}).",
                                if r.settings { "yes" } else { "no" },
                                if r.shortcuts { "yes" } else { "no" },
                                r.presets,
                                r.bookmarks,
                            )
                        } else {
                            format!(
                                "已恢复备份（设置：{}，快捷键：{}，预设：{}，收藏：{}）。",
                                if r.settings { "是" } else { "否" },
                                if r.shortcuts { "是" } else { "否" },
                                r.presets,
                                r.bookmarks,
                            )
                        }
                    }
                    _ => if english {
                        "Backup operation failed. Check folder permissions and selected sections."
                    } else {
                        "备份操作失败，请检查文件夹及所选项目。"
                    }
                    .to_owned(),
                };
                cx.global_mut::<Self>().bridge.backup_status = Some(status.into());
                Self::refresh_settings_metadata(mode, cx);
                Self::sync_settings_for(mode, Some(owner), None, cx);
            });
        })
        .detach();
    }

    fn run_shortcut_transfer(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        export: bool,
        cx: &mut App,
    ) {
        let scope = cx.global::<Self>().bridge.shortcut_scope;
        let english = preferences::resolved_english(&cx.global::<Self>().preferences.language);
        let picked = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !export,
            directories: export,
            multiple: false,
            prompt: Some(
                if export {
                    if english {
                        "Choose folder to export shortcuts JSON"
                    } else {
                        "选择快捷键导出文件夹"
                    }
                } else if english {
                    "Choose shortcuts JSON file"
                } else {
                    "选择快捷键 JSON 文件"
                }
                .into(),
            ),
        });
        cx.spawn(async move |cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let target = cx.update(|cx| find_target_window(mode, &owner, cx));
            let Some(handle) = target else {
                return;
            };
            let (message, imported) = cx.update(|cx| {
                handle
                    .update(cx, |view, _, _| {
                        let a = view.appearance;
                        let token = CancelToken::new();
                        if export {
                            let dest = path.join("iris-shortcuts.json");
                            match Desktop::export_keymap_file(
                                &dest,
                                &view.keymap,
                                Some(scope),
                                &token,
                                a,
                            ) {
                                Ok(()) => (
                                    a.label("已导出快捷键。", "Shortcuts exported.").to_owned(),
                                    false,
                                ),
                                Err(err) => (err.to_owned(), false),
                            }
                        } else {
                            match Desktop::import_keymap_file(
                                &path,
                                &view.keymap,
                                Some(scope),
                                &token,
                                a,
                            ) {
                                Ok(preview) => {
                                    let _ = view.keymap.confirm(preview);
                                    (Desktop::keymap_import_message(Some(scope), a), true)
                                }
                                Err(err) => (err.to_owned(), false),
                            }
                        }
                    })
                    .unwrap_or_default()
            });
            cx.update(|cx| {
                if imported {
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                cx.global_mut::<Self>().bridge.shortcut_status = Some(message.into());
                Self::sync_settings_for(mode, Some(owner), None, cx);
            });
        })
        .detach();
    }
}
