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

impl BridgeState {
    fn apply_favorite_toggle(&mut self, uri: &str) -> bool {
        let next = !self.favorites.contains(uri);
        self.set_favorite_local(uri, next);
        next
    }

    fn set_favorite_local(&mut self, uri: &str, active: bool) {
        if active {
            self.favorites.insert(uri.to_owned());
        } else {
            self.favorites.remove(uri);
        }
        self.bookmarks_count = self.favorites.len();
    }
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

fn tr<'a>(english: bool, zh: &'a str, en: &'a str) -> &'a str {
    if english { en } else { zh }
}

fn english_pref(cx: &App) -> bool {
    preferences::resolved_english(&cx.global::<Windows>().preferences.language)
}

fn percent_decode(input: &str) -> Option<String> {
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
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
    let missing =
        |p: &str| p.starts_with('/') && Path::new(p).is_absolute() && !Path::new(p).exists();
    match raw.trim().strip_prefix("file://") {
        Some(rest) => {
            let p = rest.strip_prefix("localhost").unwrap_or(rest);
            p.starts_with('/') && percent_decode(p).is_some_and(|d| missing(&d))
        }
        None => missing(raw.trim()),
    }
}

fn content_meta(content: Content) -> (&'static str, &'static str, &'static str) {
    match content {
        Content::Video => ("video", "视频", "Video"),
        Content::Audio => ("audio", "音频", "Audio"),
        Content::Image => ("image", "图片", "Image"),
        Content::Document => ("document", "文档", "Document"),
        Content::Idle => ("idle", "未播放", "Idle"),
    }
}

fn content_id(content: Content) -> &'static str {
    content_meta(content).0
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

fn scope_changed(id: &str) -> bool {
    content_from_id(id).is_some()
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

pub(super) fn raise_window(window: &mut Window) {
    #[cfg(windows)]
    crate::platform::request_foreground(window);
    #[cfg(not(windows))]
    window.activate_window();
}

fn with_target(
    mode: startup::Mode,
    owner: &WeakEntity<Desktop>,
    cx: &mut App,
    f: impl FnOnce(&mut Desktop, &mut Window, &mut gpui::Context<Desktop>),
) -> bool {
    let Some(handle) = owner_window(mode, owner, cx) else {
        return false;
    };
    let _ = handle.update(cx, f);
    true
}

fn with_target_sync(
    mode: startup::Mode,
    owner: &WeakEntity<Desktop>,
    cx: &mut App,
    f: impl FnOnce(&mut Desktop, &mut Window, &mut gpui::Context<Desktop>),
) -> bool {
    let hit = with_target(mode, owner, cx, f);
    Windows::sync_settings_for(mode, Some(owner.clone()), None, cx);
    hit
}

fn prompt_single_path(
    cx: &App,
    files: bool,
    directories: bool,
    prompt: &'static str,
) -> impl std::future::Future<Output = Option<PathBuf>> + use<> {
    let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
        files,
        directories,
        multiple: false,
        prompt: Some(prompt.into()),
    });
    async move { rx.await.ok()?.ok()?.and_then(|v| v.into_iter().next()) }
}

fn raise_target(
    mode: startup::Mode,
    owner: &WeakEntity<Desktop>,
    cx: &mut App,
    f: impl FnOnce(&mut Desktop, &mut Window, &mut gpui::Context<Desktop>),
) {
    with_target(mode, owner, cx, |view, window, cx| {
        raise_window(window);
        f(view, window, cx);
    });
}

fn refresh_all_recent(cx: &mut App) {
    let targets: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Desktop>())
        .collect();
    for handle in targets {
        let _ = handle.update(cx, |view, _, cx| view.refresh_recent_items(cx));
    }
}

pub(super) fn owner_window(
    mode: startup::Mode,
    owner: &WeakEntity<Desktop>,
    cx: &App,
) -> Option<WindowHandle<Desktop>> {
    let (owners, owner_id) = (&cx.global::<Windows>().owners, owner.entity_id());
    cx.windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Desktop>())
        .find(|h| {
            owners
                .get(&h.window_id())
                .is_some_and(|e| e.entity_id() == owner_id)
                && h.read(cx)
                    .is_ok_and(|v| v.mode == mode && v.player.phase() != Phase::Closed)
        })
}

fn build_gesture_rows(target: Option<&Desktop>) -> Vec<GestureRow> {
    let map = target.map(|v| &v.keymap);
    let mut rows = Vec::new();
    for content in [Content::Video, Content::Image] {
        for &g in Gesture::ALL {
            let choices = g.choices(content);
            if choices.is_empty() {
                continue;
            }
            let value = map
                .and_then(|m| m.gesture(content, g))
                .map_or("", GestureAction::id)
                .to_owned();
            let mut options = vec![(String::new(), "无".into(), "None".into())];
            options.extend(
                choices
                    .iter()
                    .map(|a| (a.id().into(), a.zh().into(), a.en().into())),
            );
            rows.push(GestureRow {
                content: content_id(content).into(),
                slot: g.id().into(),
                label_zh: g.zh().into(),
                label_en: g.en().into(),
                value,
                options,
            });
        }
    }
    rows
}

fn build_shortcuts_snapshot(target: Option<&Desktop>, bridge: &BridgeState) -> ShortcutsSnapshot {
    let (scope, map) = (bridge.shortcut_scope, target.map(|v| &v.keymap));
    let scheme = map.map_or(Scheme::Iris, |m| m.scheme()).id().to_owned();
    let schemes = Scheme::ALL
        .into_iter()
        .map(|s| {
            let n = scheme_label(s);
            (s.id().into(), n.into(), n.into())
        })
        .collect();
    let scopes = Content::ALL
        .into_iter()
        .map(|c| {
            let (id, zh, en) = content_meta(c);
            (id.into(), zh.into(), en.into())
        })
        .collect();
    let (mut modified_count, mut rows) = (0usize, Vec::new());
    for &cmd in Command::ALL.iter().filter(|c| c.applies(scope)) {
        let customized = map.is_some_and(|m| m.customized(cmd, scope));
        modified_count += usize::from(customized);
        let (gzh, gen_l) = group_labels(cmd.group());
        rows.push(ShortcutRow {
            id: cmd.id().into(),
            group_zh: gzh.into(),
            group_en: gen_l.into(),
            label_zh: cmd.zh().into(),
            label_en: cmd.en().into(),
            keys: map.map(|m| m.keys(cmd, scope)).unwrap_or_default(),
            customized,
        });
    }
    let conflict = bridge
        .pending_conflict
        .as_ref()
        .map(|(_, cmd, key, _, d)| ShortcutConflict {
            target_id: cmd.id().into(),
            conflict_key: key.clone(),
            displaced_label: d.clone(),
        });
    ShortcutsSnapshot {
        scheme,
        scope: content_id(scope).into(),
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
    let wmode = view.plugins_profile_mode();
    let center = view.plugin_center.read(cx);
    let sep = tr(english, "、", ", ");
    let plugins = center
        .summaries(wmode, english)
        .into_iter()
        .map(|p| PluginEntry {
            name: p.id.clone(),
            id: p.id,
            version: p.version.unwrap_or_else(|| "0.0.x".into()),
            enabled: p.enabled,
            summary: p.tags.join(sep),
            status_label: Some(p.status_label.into()),
            is_error: p.is_error,
            can_uninstall: p.can_uninstall,
            permissions: p
                .permissions
                .into_iter()
                .map(|pm| PluginPermission {
                    capability: pm.capability_id.into(),
                    label_zh: pm.label_zh.into(),
                    label_en: pm.label_en.into(),
                    revocable: pm.revocable,
                })
                .collect(),
        })
        .collect();
    let audit = center
        .permissions_audit(wmode)
        .into_iter()
        .map(|g| PermissionGroup {
            capability: g.capability_id.into(),
            label_zh: g.label_zh.into(),
            label_en: g.label_en.into(),
            plugins: g
                .entries
                .into_iter()
                .map(|e| (e.plugin_id.clone(), e.plugin_id))
                .collect(),
        })
        .collect();
    let bundled = center
        .bundled_summaries(wmode, english)
        .into_iter()
        .map(|b| BundledEntry {
            name: b.name,
            id: b.id,
            version: b.version,
            summary: b.summary,
            installed: b.installed,
        })
        .collect();
    let dir_label = bridge
        .profile_root
        .as_ref()
        .map(|r| plugins::plugins_dir(r).display().to_string());
    PluginsSnapshot {
        available: view.mode == startup::Mode::Normal,
        plugins,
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
            id: l.id.into(),
            label_zh: l.label_zh.into(),
            label_en: l.label_en.into(),
            desc_zh: l.desc_zh.into(),
            desc_en: l.desc_en.into(),
            url: l.url.into(),
        })
        .collect();
    let update_status = tr(
        english,
        "离线构建 — 未启用自动下载更新，可前往发行说明手动查看新版本。",
        "Offline build — automatic downloads are disabled. Check Releases manually.",
    )
    .to_owned();
    AboutSnapshot {
        version: env!("CARGO_PKG_VERSION"),
        update_status,
        run_log_available: false,
        events_log_available: false,
        links,
    }
}

pub(in crate::ui) fn is_favorite(uri: &str, cx: &App) -> bool {
    cx.try_global::<Windows>()
        .is_some_and(|w| w.bridge.favorites.contains(uri))
}

fn revert_favorite(mode: startup::Mode, uri: String, next: bool, cx: &mut App) {
    let windows = cx.global_mut::<Windows>();
    if windows.quitting {
        return;
    }
    windows.bridge.set_favorite_local(&uri, !next);
    Windows::sync_settings_for(mode, None, None, cx);
}

pub(in crate::ui) fn toggle_favorite(mode: startup::Mode, uri: String, cx: &mut App) {
    if mode != startup::Mode::Normal {
        return;
    }
    let (client, next) = {
        let windows = cx.global_mut::<Windows>();
        let next = windows.bridge.apply_favorite_toggle(&uri);
        (windows.profile.clone(), next)
    };
    Windows::sync_settings_for(mode, None, None, cx);
    let Some(client) = client else {
        return;
    };
    let uri_write = uri.clone();
    let Ok(reply) = client.submit(move |db| db.set_favorite(db.session_id(), &uri_write, next))
    else {
        revert_favorite(mode, uri, next, cx);
        return;
    };
    cx.spawn(async move |cx| {
        if !matches!(reply.recv().await, Ok(Ok(_))) {
            cx.update(|cx| revert_favorite(mode, uri, next, cx));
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

fn broadcast_keymap(cx: &mut App, exclude: Option<gpui::WindowId>, payload: &str) {
    let targets: Vec<_> = cx
        .windows()
        .into_iter()
        .filter_map(|h| h.downcast::<Desktop>())
        .filter(|h| {
            Some(h.window_id()) != exclude
                && h.read(cx).is_ok_and(|v| v.mode == startup::Mode::Normal)
        })
        .collect();
    for handle in targets {
        let _ = handle.update(cx, |view, _, cx| {
            if let Ok(preview) = shortcuts::preview_json(&view.keymap, payload.as_bytes())
                && view.confirm_keymap(preview)
            {
                cx.notify();
            }
        });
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
        let Some(source) = owner_window(mode, owner, cx) else {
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
        broadcast_keymap(cx, Some(source.window_id()), &saved.payload);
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
        let Some(client) = ({
            let w = cx.global::<Self>();
            (!w.quitting && !w.bridge.counts_loaded)
                .then(|| w.profile.clone())
                .flatten()
        }) else {
            return;
        };
        let persistent = client.persistent();
        let Ok(reply) = client.submit(|db| {
            let prof = db.profile();
            let root = prof.root().ok().map(Path::to_path_buf);
            let recent = db.count_prefix(Collection::Queue, "recent/").unwrap_or(0);
            let progress = db
                .count_prefix(Collection::Progress, "progress/")
                .unwrap_or(0);
            let favs: BTreeSet<String> = db
                .list_favorites()
                .unwrap_or_default()
                .into_iter()
                .collect();
            let km = DeviceFile::keymap(prof)
                .and_then(|mut f| f.read::<SavedKeymap>())
                .ok()
                .flatten();
            let pr = DeviceFile::presets(prof)
                .and_then(|mut f| f.read::<SavedPresets>())
                .ok()
                .flatten()
                .is_some();
            (root, recent, progress, favs, km, pr)
        }) else {
            return;
        };
        cx.spawn(async move |cx| {
            let Ok((root, recent, progress, favs, km, pr)) = reply.recv().await else {
                return;
            };
            cx.update(|cx| {
                let w = cx.global_mut::<Self>();
                if w.quitting {
                    return;
                }
                let b = &mut w.bridge;
                (b.profile_root, b.recent_count, b.progress_count) = (root, recent, progress);
                (b.bookmarks_count, b.favorites) = (favs.len(), favs);
                (b.shortcuts_persisted, b.presets_persisted, b.counts_loaded) =
                    (persistent, pr, true);
                if let Some(saved) = km {
                    b.saved_keymap = Some(saved.clone());
                    broadcast_keymap(cx, None, &saved.payload);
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
        let target_handle = owner.and_then(|o| owner_window(mode, o, cx));
        let target_entity = target_handle.and_then(|h| {
            let id = h.window_id();
            cx.global::<Self>().owners.get(&id).cloned()
        });
        let target = target_entity.as_ref().map(|e| e.read(cx));
        let bridge = &cx.global::<Self>().bridge;
        let (local_recording, error_count, error_preview) = target
            .map(|v| {
                let summary = feedback::inspect_local_diagnostics(v.mode, &v.diagnostics);
                (summary.recording, summary.count, summary.preview)
            })
            .unwrap_or_default();
        let general = GeneralSnapshot {
            local_recording,
            error_count,
            error_preview,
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
            general,
            presets,
            gestures,
            shortcuts,
            plugins,
            plugin_themes,
            about,
        }
    }

    fn finish_keymap_cmd(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        applied: bool,
        clear_conflict: bool,
        cx: &mut App,
    ) {
        if clear_conflict {
            cx.global_mut::<Self>().bridge.pending_conflict = None;
        }
        if applied {
            Self::persist_and_broadcast_keymap(mode, &owner, cx);
        }
        Self::sync_settings_for(mode, Some(owner), None, cx);
    }

    pub(super) fn handle_settings_command(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        command: SettingsCommand,
        cx: &mut App,
    ) {
        if cx.global::<Self>().quitting {
            return;
        }
        match command {
            SettingsCommand::Save(change) => {
                Self::save_changes(mode, Some(owner), vec![change], cx)
            }
            SettingsCommand::OpenHelp => raise_target(mode, &owner, cx, Desktop::begin_help),
            SettingsCommand::OpenFeedback => {
                raise_target(mode, &owner, cx, Desktop::begin_feedback)
            }
            SettingsCommand::ExportDiagnostics => {
                raise_target(mode, &owner, cx, Desktop::begin_diagnostics_export);
            }
            SettingsCommand::SetLocalRecording(enabled) => {
                with_target_sync(mode, &owner, cx, |view, _, cx| {
                    view.message = Some(feedback::set_local_diagnostics_recording(
                        view.mode,
                        &mut view.diagnostics,
                        enabled,
                        view.appearance,
                    ));
                    cx.notify();
                });
            }
            SettingsCommand::ClearErrorCounts(reviewed) => {
                with_target_sync(mode, &owner, cx, |view, _, cx| {
                    view.message = Some(feedback::clear_local_diagnostics(
                        view.mode,
                        &mut view.diagnostics,
                        reviewed,
                        view.appearance,
                    ));
                    cx.notify();
                });
            }
            SettingsCommand::RevealProfileDir
            | SettingsCommand::RevealRunLog
            | SettingsCommand::RevealEventsLog => {
                if let Some(root) = cx.global::<Self>().bridge.profile_root.clone() {
                    cx.reveal_path(&root);
                }
            }
            SettingsCommand::BackupExport(s) => Self::run_backup_flow(mode, owner, true, s, cx),
            SettingsCommand::BackupRestore(s) => Self::run_backup_flow(mode, owner, false, s, cx),
            SettingsCommand::PruneMissing => {
                Self::run_history_op(mode, owner, HistoryOp::Prune, cx)
            }
            SettingsCommand::ClearRecent => {
                Self::run_history_op(mode, owner, HistoryOp::Recent, cx)
            }
            SettingsCommand::ClearProgress => {
                Self::run_history_op(mode, owner, HistoryOp::Progress, cx)
            }
            SettingsCommand::OpenFileAssociationsHelp => {
                let steps = file_associations::guidance_steps(english_pref(cx)).join("\n");
                Self::sync_settings_for(mode, Some(owner), Some(steps.into()), cx);
            }
            SettingsCommand::PresetSelect(id) => {
                with_target_sync(mode, &owner, cx, |v, w, cx| {
                    _ = v.select_preset_id(&id, w, cx)
                });
            }
            SettingsCommand::PresetSaveCurrent => {
                with_target_sync(mode, &owner, cx, |v, w, cx| {
                    _ = v.save_current_preset(w, cx)
                });
            }
            SettingsCommand::PresetDelete(id) => {
                with_target_sync(mode, &owner, cx, |v, w, cx| {
                    _ = v.delete_preset_id(&id, w, cx)
                });
            }
            SettingsCommand::PresetImport | SettingsCommand::PresetExport => {
                let export = matches!(command, SettingsCommand::PresetExport);
                raise_target(mode, &owner, cx, |v, w, cx| {
                    v.start_preset_transfer(export, w, cx)
                });
            }
            SettingsCommand::SetGesture {
                content,
                slot,
                action,
            } => {
                let mut applied = false;
                if let (Some(content), Some(gesture)) =
                    (content_from_id(&content), Gesture::from_id(&slot))
                {
                    let parsed = action
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .and_then(GestureAction::from_id);
                    with_target(mode, &owner, cx, |view, _, cx| {
                        if let Ok(preview) = view.keymap.edit_gesture(content, gesture, parsed) {
                            let changes = preview.gesture_changes().to_vec();
                            if view.confirm_keymap(preview) {
                                applied = true;
                                if view.mode == startup::Mode::Normal
                                    && let Some(controls) = &view.device_controls
                                {
                                    let _ = controls.gestures(&changes);
                                }
                            }
                            cx.notify();
                        }
                    });
                }
                Self::finish_keymap_cmd(mode, owner, applied, false, cx);
            }
            SettingsCommand::PickScreenshotDir => {
                let prompt = if english_pref(cx) {
                    "Choose screenshot folder"
                } else {
                    "选择默认截图目录"
                };
                let picked = prompt_single_path(cx, false, true, prompt);
                cx.spawn(async move |cx| {
                    if let Some(folder) = picked.await
                        && let Some(text) = folder.to_str().map(str::to_owned)
                    {
                        cx.update(|cx| {
                            if !cx.global::<Self>().quitting {
                                let changes = vec![iris_data::config::Change::ScreenshotDir(text)];
                                Self::save_changes(mode, Some(owner), changes, cx);
                            }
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
                let path = PathBuf::from(&dir);
                if !dir.is_empty() && path.is_absolute() && path.is_dir() {
                    cx.reveal_path(&path);
                }
            }
            SettingsCommand::ShortcutScheme(id) => {
                let mut applied = false;
                if let Some(scheme) = Scheme::from_id(&id) {
                    with_target(mode, &owner, cx, |view, _, cx| {
                        applied = view.confirm_keymap(view.keymap.switch(scheme));
                        cx.notify();
                    });
                }
                Self::finish_keymap_cmd(mode, owner, applied, true, cx);
            }
            SettingsCommand::ShortcutScope(id) => {
                if let Some(scope) = content_from_id(&id) {
                    cx.global_mut::<Self>().bridge.shortcut_scope = scope;
                }
                Self::finish_keymap_cmd(mode, owner, false, scope_changed(&id), cx);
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
                let Some(&cmd) = Command::ALL.iter().find(|c| c.id() == id) else {
                    return;
                };
                let invalid = |en| {
                    tr(
                        en,
                        "此按键不可用于该命令。",
                        "That key cannot be assigned here.",
                    )
                };
                let Ok(chord) = Chord::from_parts(&key, platform, ctrl, alt, shift) else {
                    cx.global_mut::<Self>().bridge.shortcut_status =
                        Some(invalid(english_pref(cx)).into());
                    return Self::sync_settings_for(mode, Some(owner), None, cx);
                };
                let (mut status_msg, mut pending, mut applied) = (None, None, false);
                with_target(mode, &owner, cx, |view, _, cx| {
                    let (en, host) = (view.appearance.english(), view.keymap.host());
                    let (spec, display) = (chord.portable(host), chord.display(host));
                    match view.keymap.edit(cmd, scope, Edit::Replace(&spec)) {
                        Ok(preview) if preview.conflicts().is_empty() => {
                            if view.confirm_keymap(preview) {
                                applied = true;
                                let m = if en {
                                    format!("Updated {} → {display}", cmd.en())
                                } else {
                                    format!("已修改「{}」→ {display}", cmd.zh())
                                };
                                status_msg = Some(m.into());
                            }
                            cx.notify();
                        }
                        Ok(preview) => {
                            use iris_app::shortcuts::Blocker;
                            let displaced = preview
                                .conflicts()
                                .iter()
                                .map(|c| match c.with {
                                    Blocker::Command(o) => tr(en, o.zh(), o.en()),
                                    Blocker::Host(_) => {
                                        tr(en, "系统或界面保留", "System/UI reserved")
                                    }
                                    Blocker::Ambiguous => tr(en, "重复绑定", "Duplicate binding"),
                                })
                                .collect::<Vec<_>>()
                                .join(" / ");
                            pending = Some((scope, cmd, display, preview, displaced));
                            cx.notify();
                        }
                        Err(_) => status_msg = Some(invalid(en).into()),
                    }
                });
                let bridge = &mut cx.global_mut::<Self>().bridge;
                bridge.pending_conflict = pending;
                bridge.shortcut_status = status_msg;
                Self::finish_keymap_cmd(mode, owner, applied, false, cx);
            }
            SettingsCommand::ShortcutApplyConflict => {
                let mut applied = false;
                let had = cx.global_mut::<Self>().bridge.pending_conflict.take();
                if let Some((_, _, _, preview, _)) = had {
                    with_target(mode, &owner, cx, |view, _, cx| {
                        applied = view.confirm_keymap(preview);
                        cx.notify();
                    });
                    if !applied {
                        let msg = if english_pref(cx) {
                            "Conflict preview expired. Record the key again."
                        } else {
                            "快捷键冲突预览已过期，请重新录制。"
                        };
                        cx.global_mut::<Self>().bridge.shortcut_status = Some(msg.into());
                    }
                }
                Self::finish_keymap_cmd(mode, owner, applied, false, cx);
            }
            SettingsCommand::ShortcutCancelConflict => {
                Self::finish_keymap_cmd(mode, owner, false, true, cx);
            }
            SettingsCommand::ShortcutResetAll => {
                let applied = with_target(mode, &owner, cx, |view, _, cx| {
                    view.reset_keymap();
                    cx.notify();
                });
                Self::finish_keymap_cmd(mode, owner, applied, true, cx);
            }
            SettingsCommand::ShortcutImport | SettingsCommand::ShortcutExport => {
                let export = matches!(command, SettingsCommand::ShortcutExport);
                Self::run_shortcut_transfer(mode, owner, export, cx);
            }
            SettingsCommand::PluginToggle { id, enabled } => {
                if enabled {
                    raise_target(mode, &owner, cx, |v, w, cx| {
                        v.begin_plugins_for(Some(&id), w, cx)
                    });
                    Self::sync_settings_for(mode, Some(owner), None, cx);
                } else {
                    with_target_sync(mode, &owner, cx, |view, window, cx| {
                        let wmode = view.plugins_profile_mode();
                        view.plugin_center.update(cx, |center, cx| {
                            if center.disable_plugin(wmode, &id) {
                                cx.notify();
                            }
                        });
                        view.recheck_plugin_surfaces(window, cx);
                        cx.notify();
                    });
                }
            }
            SettingsCommand::PluginRevokePermission { id, capability } => {
                if let Some(cap) = plugins::parse_capability_id(&capability) {
                    with_target(mode, &owner, cx, |view, window, cx| {
                        let wmode = view.plugins_profile_mode();
                        view.plugin_center.update(cx, |center, cx| {
                            if center.revoke_plugin_permission(wmode, &id, cap) {
                                cx.notify();
                            }
                        });
                        view.recheck_plugin_surfaces(window, cx);
                        cx.notify();
                    });
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PluginUninstall(id) => {
                raise_target(mode, &owner, cx, |v, w, cx| {
                    v.begin_plugin_uninstall(&id, w, cx)
                });
            }
            SettingsCommand::PluginCopyDiagnostics(id) => {
                let text = owner_window(mode, &owner, cx).and_then(|h| {
                    let v = h.read(cx).ok()?;
                    v.plugin_center.read(cx).format_plugin_diagnostics(
                        v.plugins_profile_mode(),
                        &id,
                        v.appearance.english(),
                    )
                });
                if let Some(text) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    let msg = if english_pref(cx) {
                        "Diagnostics copied to clipboard."
                    } else {
                        "已复制插件诊断摘要。"
                    };
                    cx.global_mut::<Self>().bridge.plugin_status = Some(msg.into());
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::PluginInstallBundled(id) => {
                raise_target(mode, &owner, cx, |v, w, cx| {
                    v.begin_bundled_review(id, w, cx)
                });
            }
            SettingsCommand::PluginInstallOffline => {
                raise_target(mode, &owner, cx, |v, w, cx| {
                    v.begin_plugin_package_review(w, cx)
                });
            }
            SettingsCommand::PluginRevealDir => {
                if let Some(root) = cx.global::<Self>().bridge.profile_root.clone() {
                    let dir = plugins::plugins_dir(&root);
                    cx.reveal_path(if dir.exists() { &dir } else { &root });
                }
            }
            SettingsCommand::PluginRescan => {
                raise_target(mode, &owner, cx, |v, w, cx| v.trigger_plugin_rescan(w, cx));
            }
            SettingsCommand::OpenLink(url) => {
                if feedback::help_links().iter().any(|link| link.url == url) {
                    cx.open_url(&url);
                }
            }
        }
    }

    fn run_history_op(
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        op: HistoryOp,
        cx: &mut App,
    ) {
        let Some(client) = (mode == startup::Mode::Normal)
            .then(|| cx.global::<Self>().profile.clone())
            .flatten()
        else {
            return;
        };
        let session = client.session_id();
        let clears = cx
            .global::<Self>()
            .history
            .as_ref()
            .map(|history| history.borrow().clears.clone())
            .unwrap_or_default();
        let en = english_pref(cx);
        let Ok(reply) = client.submit(move |db| -> Result<_, iris_data::db::DbError> {
            match op {
                HistoryOp::Recent => Ok((clears.clear_recent(db)?, None)),
                HistoryOp::Progress => Ok((clears.clear_progress(db)?, None)),
                HistoryOp::Prune => {
                    let n = db.prune_missing(db.session_id(), local_uri_missing)?;
                    let r = db.count_prefix(Collection::Queue, "recent/").unwrap_or(0);
                    let p = db
                        .count_prefix(Collection::Progress, "progress/")
                        .unwrap_or(0);
                    Ok((n, Some((r, p))))
                }
            }
        }) else {
            return;
        };
        cx.spawn(async move |cx| {
            let result = reply.recv().await;
            cx.update(|cx| {
                let w = cx.global_mut::<Self>();
                if w.quitting || w.profile.as_ref().is_none_or(|p| p.session_id() != session) {
                    return;
                }
                let prune = matches!(op, HistoryOp::Prune);
                let changed = matches!(result, Ok(Ok(_)));
                w.bridge.history_status = Some(match result {
                    Ok(Ok((n, counts))) => {
                        match (op, counts) {
                            (HistoryOp::Recent, _) => w.bridge.recent_count = 0,
                            (HistoryOp::Progress, _) => w.bridge.progress_count = 0,
                            (HistoryOp::Prune, Some((r, p))) => {
                                (w.bridge.recent_count, w.bridge.progress_count) = (r, p);
                            }
                            _ => {}
                        }
                        if prune {
                            if en {
                                format!("Removed {n} missing local record(s).")
                            } else {
                                format!("已清理 {n} 条失效的本地记录。")
                            }
                        } else if en {
                            format!("Cleared {n} record(s).")
                        } else {
                            format!("已清除 {n} 条记录。")
                        }
                        .into()
                    }
                    _ => tr(
                        en,
                        if prune {
                            "未能清理失效记录，请检查资料目录。"
                        } else {
                            "未能清除记录，请检查资料目录。"
                        },
                        if prune {
                            "Could not prune missing records. Check the profile folder."
                        } else {
                            "Could not clear history. Check the profile folder."
                        },
                    )
                    .into(),
                });
                if changed {
                    refresh_all_recent(cx);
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
        let Some(client) = (mode == startup::Mode::Normal && sections.any())
            .then(|| cx.global::<Self>().profile.clone())
            .flatten()
        else {
            return;
        };
        let en = english_pref(cx);
        let prompt = if export {
            tr(en, "选择备份保存文件夹", "Choose backup destination folder")
        } else {
            tr(
                en,
                "选择要恢复的备份文件夹",
                "Choose backup folder to restore",
            )
        };
        let picked = prompt_single_path(cx, false, true, prompt);
        cx.spawn(async move |cx| {
            let Some(folder) = picked.await else { return };
            let Ok(reply) = client.submit(move |db| {
                let res = if export {
                    backup::export_selective(db, &folder, sections)
                } else {
                    backup::restore_selective(db, &folder, sections)
                };
                res.map_err(|_| ())
            }) else {
                return;
            };
            let result = reply.recv().await;
            cx.update(|cx| {
                if cx.global::<Self>().quitting {
                    return;
                }
                let status = match result {
                    Ok(Ok(r)) => {
                        if !export {
                            cx.global_mut::<Self>().bridge.counts_loaded = false;
                        }
                        let yn = |b: bool| {
                            tr(
                                en,
                                if b { "是" } else { "否" },
                                if b { "yes" } else { "no" },
                            )
                        };
                        let (s, k) = (yn(r.settings), yn(r.shortcuts));
                        if en {
                            let v = if export { "Exported" } else { "Restored" };
                            format!(
                                "{v} (settings: {s}, shortcuts: {k}, presets: {}, bookmarks: {}).",
                                r.presets, r.bookmarks
                            )
                        } else {
                            let v = if export {
                                "已导出备份"
                            } else {
                                "已恢复备份"
                            };
                            format!(
                                "{v}（设置：{s}，快捷键：{k}，预设：{}，收藏：{}）。",
                                r.presets, r.bookmarks
                            )
                        }
                    }
                    _ => tr(
                        en,
                        "备份操作失败，请检查文件夹及所选项目。",
                        "Backup operation failed. Check folder permissions and selected sections.",
                    )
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
        let (scope, en) = (cx.global::<Self>().bridge.shortcut_scope, english_pref(cx));
        let prompt = if export {
            tr(
                en,
                "选择快捷键导出文件夹",
                "Choose folder to export shortcuts JSON",
            )
        } else {
            tr(en, "选择快捷键 JSON 文件", "Choose shortcuts JSON file")
        };
        let picked = prompt_single_path(cx, !export, export, prompt);
        cx.spawn(async move |cx| {
            let Some(path) = picked.await else { return };
            let Some(handle) = cx.update(|cx| {
                (!cx.global::<Self>().quitting)
                    .then(|| owner_window(mode, &owner, cx))
                    .flatten()
            }) else {
                return;
            };
            let (message, imported) = cx.update(|cx| {
                handle
                    .update(cx, |view, _, cx| {
                        let (a, token) = (view.appearance, CancelToken::new());
                        if export {
                            let dest = path.join("iris-shortcuts.json");
                            return match Desktop::export_keymap_file(
                                &dest,
                                &view.keymap,
                                Some(scope),
                                &token,
                                a,
                            ) {
                                Ok(()) => (
                                    a.label("已导出快捷键。", "Shortcuts exported.").into(),
                                    false,
                                ),
                                Err(err) => (err.into(), false),
                            };
                        }
                        match Desktop::import_keymap_file(
                            &path,
                            &view.keymap,
                            Some(scope),
                            &token,
                            a,
                        ) {
                            Ok(preview) => {
                                if view.confirm_keymap(preview) {
                                    cx.notify();
                                    (Desktop::keymap_import_message(Some(scope), a), true)
                                } else {
                                    (
                                        a.label(
                                            "快捷键预览已失效，请重新导入。",
                                            "Shortcut preview expired. Please import again.",
                                        )
                                        .into(),
                                        false,
                                    )
                                }
                            }
                            Err(err) => (err.into(), false),
                        }
                    })
                    .unwrap_or_default()
            });
            cx.update(|cx| {
                if cx.global::<Self>().quitting {
                    return;
                }
                if imported {
                    cx.global_mut::<Self>().bridge.pending_conflict = None;
                    Self::persist_and_broadcast_keymap(mode, &owner, cx);
                }
                cx.global_mut::<Self>().bridge.shortcut_status = Some(message.into());
                Self::sync_settings_for(mode, Some(owner), None, cx);
            });
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
enum HistoryOp {
    Recent,
    Progress,
    Prune,
}

#[cfg(test)]
mod tests {
    use super::BridgeState;

    #[test]
    fn favorite_toggle_and_rollback_restore_previous_set_and_count() {
        let mut bridge = BridgeState::default();
        let uri = "file:///tmp/movie.mp4";
        let added = bridge.apply_favorite_toggle(uri);
        assert!(added);
        assert!(bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 1);

        // Simulate submit/persistence failure rollback.
        bridge.set_favorite_local(uri, !added);
        assert!(!bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 0);

        // Toggle on -> persist succeeds -> toggle off -> rollback restores favorite.
        assert!(bridge.apply_favorite_toggle(uri));
        let removed = bridge.apply_favorite_toggle(uri);
        assert!(!removed);
        assert_eq!(bridge.bookmarks_count, 0);
        bridge.set_favorite_local(uri, !removed);
        assert!(bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 1);
    }
}
