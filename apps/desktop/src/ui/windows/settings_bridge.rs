//! Build owned DTO snapshots for `SettingsWindow` and dispatch user commands
//! back to `Windows`, `Desktop`, `PluginCenter`, `Keymap`, and `iris-data`.
mod backup;
mod keyboard;
pub(in crate::ui) use keyboard::apply_saved_keymap;

use super::{Desktop, Windows, preferences};
use crate::{
    platform::file_associations,
    startup,
    ui::{
        feedback, kit, plugins,
        settings::{
            AboutLink, AboutSnapshot, BundledEntry, GeneralSnapshot, GestureRow, PermissionGroup,
            PluginEntry, PluginPermission, PluginThemeEntry, PluginsSnapshot, SettingsCommand,
            SettingsState, ShortcutReview, ShortcutRow, ShortcutsSnapshot,
        },
        shortcuts,
    },
};
use gpui::{App, ClipboardItem, SharedString, WeakEntity, Window, WindowHandle, WindowId};
use iris_app::{
    Phase,
    shortcuts::{Chord, Command, Content, Edit, Gesture, GestureAction, Group, Preview, Scheme},
};
use iris_base::rt::CancelToken;
use iris_data::db::{Collection, local_uri_missing};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Path, PathBuf},
};

struct TransferGuard(CancelToken);

impl Drop for TransferGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Edits expire with their settings window, including when a different
/// player opens settings for the same profile.
pub(super) struct ShortcutEditor {
    scope: Content,
    status: Option<SharedString>,
    generation: u64,
    pending_review: Option<(ShortcutReview, Preview)>,
    transfer: Option<TransferGuard>,
}

impl Default for ShortcutEditor {
    fn default() -> Self {
        Self {
            scope: Content::Video,
            status: None,
            generation: 0,
            pending_review: None,
            transfer: None,
        }
    }
}

impl ShortcutEditor {
    fn begin(&mut self) -> u64 {
        self.transfer = None;
        self.generation += 1;
        self.pending_review = None;
        self.status = None;
        self.generation
    }

    fn begin_transfer(&mut self) -> CancelToken {
        let token = CancelToken::new();
        self.transfer = Some(TransferGuard(token.clone()));
        token
    }

    fn stage(&mut self, text: SharedString, preview: Preview) {
        let id = self.begin();
        self.pending_review = Some((ShortcutReview { id, text }, preview));
    }

    fn take(&mut self, id: u64) -> Option<Preview> {
        if id != self.generation {
            return None;
        }
        self.pending_review.take().map(|(_, preview)| preview)
    }
}

fn editor(cx: &mut App) -> Option<&mut ShortcutEditor> {
    Some(&mut cx.global_mut::<Windows>().settings.as_mut()?.editor)
}

#[derive(Clone, Copy, Debug, Default)]
struct FavoriteFlight {
    latest: u64,
    confirmed: u64,
    in_flight: usize,
}

/// Only normal windows use the persistent profile. Private and safe windows
/// may share this process but must not read the cached path or record counts.
#[derive(Default)]
pub(super) struct BridgeState {
    pub(super) plugin_status: Option<SharedString>,
    pub(super) backup_status: Option<SharedString>,
    pub(super) history_status: Option<SharedString>,
    pub(super) recent_count: usize,
    pub(super) progress_count: usize,
    pub(super) bookmarks_count: usize,
    pub(super) favorites: BTreeSet<String>,
    favorite_confirmed: BTreeSet<String>,
    favorite_flights: HashMap<String, FavoriteFlight>,
    favorite_seq: u64,
    keyboard: keyboard::Store,
    pub(super) profile_root: Option<PathBuf>,
    pub(super) counts_loaded: bool,
}

impl BridgeState {
    fn metadata(&self, mode: startup::Mode) -> GeneralSnapshot {
        if mode != startup::Mode::Normal {
            return GeneralSnapshot::default();
        }
        GeneralSnapshot {
            profile_dir_label: self.profile_root.as_ref().map(|p| p.display().to_string()),
            backup_status: self.backup_status.clone(),
            history_status: self.history_status.clone(),
            recent_count: self.recent_count,
            progress_count: self.progress_count,
            bookmarks_count: self.bookmarks_count,
            shortcuts_persisted: self.keyboard.saved().is_some(),
            ..Default::default()
        }
    }

    fn toggle_favorite_local_only(&mut self, uri: &str) -> bool {
        let next = !self.favorites.contains(uri);
        self.set_favorite_local(uri, next);
        Self::set_in_set(&mut self.favorite_confirmed, uri, next);
        next
    }

    fn apply_favorite_toggle(&mut self, uri: &str) -> (bool, u64) {
        self.favorite_seq = self.favorite_seq.wrapping_add(1).max(1);
        let generation = self.favorite_seq;
        let next = !self.favorites.contains(uri);
        let flight = self.favorite_flights.entry(uri.to_owned()).or_default();
        flight.latest = generation;
        flight.in_flight += 1;
        self.set_favorite_local(uri, next);
        (next, generation)
    }

    fn finish_favorite_toggle(&mut self, uri: &str, generation: u64, next: bool, ok: bool) -> bool {
        let Some(flight) = self.favorite_flights.get_mut(uri) else {
            return false;
        };
        flight.in_flight = flight.in_flight.saturating_sub(1);
        if ok && generation > flight.confirmed {
            flight.confirmed = generation;
            Self::set_in_set(&mut self.favorite_confirmed, uri, next);
        }
        let should_reconcile = flight.in_flight == 0 || (!ok && generation == flight.latest);
        if !should_reconcile {
            return false;
        }
        let truth = self.favorite_confirmed.contains(uri);
        self.set_favorite_local(uri, truth)
    }

    fn load_favorites(&mut self, favs: BTreeSet<String>, read_seq: u64) {
        let keep_confirmed: Vec<(String, bool)> = self
            .favorite_flights
            .iter()
            .filter(|(_, flight)| flight.confirmed > read_seq)
            .map(|(uri, _)| (uri.clone(), self.favorite_confirmed.contains(uri)))
            .collect();
        let keep_optimistic: Vec<(String, bool)> = self
            .favorite_flights
            .iter()
            .filter(|(_, flight)| flight.in_flight > 0 || flight.confirmed > read_seq)
            .map(|(uri, _)| (uri.clone(), self.favorites.contains(uri)))
            .collect();
        self.favorite_confirmed = favs.clone();
        self.favorites = favs;
        for (uri, confirmed) in keep_confirmed {
            Self::set_in_set(&mut self.favorite_confirmed, &uri, confirmed);
        }
        for (uri, optimistic) in keep_optimistic {
            Self::set_in_set(&mut self.favorites, &uri, optimistic);
        }
        self.bookmarks_count = self.favorites.len();
    }

    fn set_in_set(set: &mut BTreeSet<String>, uri: &str, active: bool) -> bool {
        if active {
            set.insert(uri.to_owned())
        } else {
            set.remove(uri)
        }
    }

    fn set_favorite_local(&mut self, uri: &str, active: bool) -> bool {
        let changed = Self::set_in_set(&mut self.favorites, uri, active);
        self.bookmarks_count = self.favorites.len();
        changed
    }
}

fn tr<'a>(english: bool, zh: &'a str, en: &'a str) -> &'a str {
    if english { en } else { zh }
}

fn english_pref(cx: &App) -> bool {
    let windows = cx.global::<Windows>();
    if let Some(host) = windows.settings.as_ref()
        && host.mode != startup::Mode::Normal
    {
        return host
            .owner
            .upgrade()
            .is_some_and(|view| view.read(cx).appearance.english());
    }
    preferences::resolved_english(&windows.preferences.language)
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

/// A native picker can outlive both the originating settings surface and
/// its player. Recheck both before using any selection, even after reopening
/// settings on the very same player.
pub(super) fn settings_target(
    id: WindowId,
    mode: startup::Mode,
    owner: &WeakEntity<Desktop>,
    cx: &App,
) -> Option<WindowHandle<Desktop>> {
    let windows = cx.global::<Windows>();
    let host = windows.settings.as_ref()?;
    if windows.quitting
        || host.handle.window_id() != id
        || host.mode != mode
        || host.owner.entity_id() != owner.entity_id()
        || host.handle.read(cx).is_err()
    {
        return None;
    }
    owner_window(mode, owner, cx)
}

fn allowed(mode: startup::Mode, command: &SettingsCommand) -> bool {
    use SettingsCommand::*;
    if let Save(iris_data::config::Change::Theme(id)) = command {
        // Only canonical built-ins can be shared and persisted by the profile.
        return kit::builtin_theme_id(id) == Some(id.as_str());
    }
    mode == startup::Mode::Normal
        || !matches!(
            command,
            RevealProfileDir
                | ReviewPluginTheme(_)
                | RevealRunLog
                | RevealEventsLog
                | BackupExport(_)
                | BackupRestore(_)
                | ClearRecent
                | ClearProgress
                | PruneMissing
                | PluginToggle { .. }
                | PluginRevokePermission { .. }
                | PluginUninstall(_)
                | PluginCopyDiagnostics(_)
                | PluginInstallOffline
                | PluginInstallBundled(_)
                | PluginRevealDir
                | PluginRescan
        )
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

fn build_shortcuts_snapshot(
    target: Option<&Desktop>,
    editor: &ShortcutEditor,
    persisted: bool,
) -> ShortcutsSnapshot {
    let (scope, map) = (editor.scope, target.map(|v| &v.keymap));
    let scheme = map.map_or(Scheme::Iris, |m| m.scheme()).id().to_owned();
    let schemes = Scheme::ALL
        .into_iter()
        .map(|s| {
            let n = shortcuts::scheme_name(s);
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
    let review = editor.pending_review.as_ref().map(|(info, _)| info.clone());
    ShortcutsSnapshot {
        scheme,
        scope: content_id(scope).into(),
        schemes,
        scopes,
        modified_count,
        can_reset_all: map.is_some_and(|map| map.has_edits()),
        rows,
        review,
        status: editor.status.clone(),
        persisted,
    }
}

fn build_plugins_snapshot(
    target: Option<&Desktop>,
    bridge: &BridgeState,
    english: bool,
    cx: &App,
) -> PluginsSnapshot {
    let Some(view) = target.filter(|v| v.mode == startup::Mode::Normal) else {
        return PluginsSnapshot::default();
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
        available: true,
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

#[allow(clippy::too_many_arguments)]
fn complete_favorite(
    mode: startup::Mode,
    profile_id: u64,
    session_id: u64,
    uri: String,
    generation: u64,
    next: bool,
    ok: bool,
    cx: &mut App,
) {
    let changed = {
        let windows = cx.global_mut::<Windows>();
        if windows.quitting
            || !windows.profile.as_ref().is_some_and(|current| {
                current.profile_id() == profile_id && current.session_id() == session_id
            })
        {
            return;
        }
        windows
            .bridge
            .finish_favorite_toggle(&uri, generation, next, ok)
    };
    if changed {
        Windows::sync_settings_for(mode, None, None, cx);
    }
}

pub(in crate::ui) fn toggle_favorite(mode: startup::Mode, uri: String, cx: &mut App) {
    if mode != startup::Mode::Normal || cx.global::<Windows>().quitting {
        return;
    }
    let pending = {
        let windows = cx.global_mut::<Windows>();
        if let Some(client) = windows.profile.clone() {
            let (next, generation) = windows.bridge.apply_favorite_toggle(&uri);
            Some((client, next, generation))
        } else {
            windows.bridge.toggle_favorite_local_only(&uri);
            None
        }
    };
    Windows::sync_settings_for(mode, None, None, cx);
    let Some((client, next, generation)) = pending else {
        return;
    };
    let (profile_id, session_id) = (client.profile_id(), client.session_id());
    let uri_write = uri.clone();
    let Ok(reply) = client.submit(move |db| db.set_favorite(db.session_id(), &uri_write, next))
    else {
        complete_favorite(
            mode, profile_id, session_id, uri, generation, next, false, cx,
        );
        return;
    };
    cx.spawn(async move |cx| {
        let ok = matches!(reply.recv().await, Ok(Ok(_)));
        cx.update(|cx| {
            complete_favorite(mode, profile_id, session_id, uri, generation, next, ok, cx)
        });
    })
    .detach();
}

impl Windows {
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
            let km = keyboard::read(prof);
            (root, recent, progress, favs, km)
        }) else {
            return;
        };
        let (ticket, read_seq) = {
            let b = &mut cx.global_mut::<Self>().bridge;
            (b.keyboard.begin_read(), b.favorite_seq)
        };
        cx.spawn(async move |cx| {
            let Ok((root, recent, progress, favs, km)) = reply.recv().await else {
                return;
            };
            cx.update(|cx| {
                let w = cx.global_mut::<Self>();
                if w.quitting
                    || !w.profile.as_ref().is_some_and(|current| {
                        current.profile_id() == client.profile_id()
                            && current.session_id() == client.session_id()
                    })
                {
                    return;
                }
                let b = &mut w.bridge;
                let previous = b.keyboard.saved().cloned();
                if !b.keyboard.loaded(&ticket, km) {
                    return;
                }
                (b.profile_root, b.recent_count, b.progress_count) = (root, recent, progress);
                b.load_favorites(favs, read_seq);
                b.counts_loaded = true;
                if persistent
                    && let Some(saved) = b.keyboard.saved().cloned()
                    && previous.as_ref() != Some(&saved)
                {
                    keyboard::broadcast(cx, None, previous.as_ref(), &saved);
                }
                Self::sync_settings_for(mode, None, None, cx);
            });
        })
        .detach();
    }

    pub(super) fn build_settings_state(
        mode: startup::Mode,
        owner: &WeakEntity<Desktop>,
        notice: Option<SharedString>,
        cx: &mut App,
    ) -> SettingsState {
        let base = kit::install_fonts(cx);
        let alternate_mono = base
            .has_alternate_mono()
            .then(|| base.with_alternate_mono(true).mono());
        let windows = cx.global::<Self>();
        let target = owner_window(mode, owner, cx).and_then(|h| h.read(cx).ok());
        let (prefs, persisted) = if mode == startup::Mode::Normal {
            (windows.preferences.clone(), windows.edits.is_some())
        } else {
            let prefs = target
                .map(|v| v.local_preferences.clone())
                .unwrap_or_default();
            (prefs, false)
        };
        let english = preferences::resolved_english(&prefs.language);
        let appearance = preferences::apply_appearance(base, &prefs);
        let bridge = &windows.bridge;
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
            associations_note: format!(
                "{}\n{}",
                file_associations::status_note(english),
                file_associations::thumbnails_note(english)
            ),
            associations_supported: file_associations::can_register_automatically(),
            ..bridge.metadata(mode)
        };
        let presets = target
            .map(|v| v.presets_snapshot(appearance))
            .unwrap_or_default();
        let gestures = build_gesture_rows(target);
        let initial = ShortcutEditor::default();
        let editor = windows
            .settings
            .as_ref()
            .filter(|host| host.mode == mode && host.owner.entity_id() == owner.entity_id())
            .map_or(&initial, |host| &host.editor);
        let shortcuts = build_shortcuts_snapshot(
            target,
            editor,
            mode == startup::Mode::Normal
                && windows
                    .profile
                    .as_ref()
                    .is_some_and(|client| client.persistent()),
        );
        let plugins = build_plugins_snapshot(target, bridge, english, cx);
        let plugin_themes = target
            .filter(|v| v.mode == startup::Mode::Normal)
            .map(|v| {
                let window_mode = v.plugins_profile_mode();
                let selected = v.selected_plugin_theme(cx);
                v.plugin_center
                    .read(cx)
                    .plugin_themes(window_mode, v.appearance.colors())
                    .into_iter()
                    .map(|item| PluginThemeEntry {
                        selected: selected == Some(&item.owner),
                        owner: item.owner,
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

    pub(super) fn handle_settings_command(
        settings: WindowId,
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        command: SettingsCommand,
        cx: &mut App,
    ) {
        if !allowed(mode, &command) {
            return;
        }
        let Some(target) = settings_target(settings, mode, &owner, cx) else {
            return;
        };
        match command {
            SettingsCommand::ReviewPluginTheme(registration) => {
                raise_target(mode, &owner, cx, |view, window, cx| {
                    view.begin_plugin_theme_review(registration, window, cx);
                });
            }
            SettingsCommand::Save(change) => {
                if matches!(change, iris_data::config::Change::Theme(_)) {
                    with_target(mode, &owner, cx, |view, window, cx| {
                        if view.selected_plugin_theme(cx).is_some() {
                            view.restore_workspace(window, cx);
                        }
                    });
                }
                Self::save_changes(mode, Some(owner), vec![change], cx)
            }
            SettingsCommand::OpenHelp => raise_target(mode, &owner, cx, Desktop::begin_help),
            SettingsCommand::OpenOutputChannels => {
                if let Ok(Err(message)) = target.update(cx, |view, window, cx| {
                    view.show_output_channels(window, cx)
                        .inspect(|_| raise_window(window))
                }) {
                    Self::sync_settings_for(mode, Some(owner), Some(message.into()), cx);
                }
            }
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
            SettingsCommand::BackupExport(s) => {
                Self::run_backup_flow(settings, mode, owner, true, s, cx)
            }
            SettingsCommand::BackupRestore(s) => {
                Self::run_backup_flow(settings, mode, owner, false, s, cx)
            }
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
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::SetGesture {
                content,
                slot,
                action,
            } => {
                let (Some(content), Some(gesture)) =
                    (content_from_id(&content), Gesture::from_id(&slot))
                else {
                    return;
                };
                let parsed = match action.as_deref() {
                    Some(id) if !id.is_empty() => {
                        let Some(action) = GestureAction::from_id(id) else {
                            return;
                        };
                        Some(action)
                    }
                    _ => None,
                };
                if let Some(target) = settings_target(settings, mode, &owner, cx)
                    && let Ok(view) = target.read(cx)
                    && let Ok(preview) = view.keymap.edit_gesture(content, gesture, parsed)
                {
                    keyboard::commit(settings, mode, &owner, preview, cx);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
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
                            if settings_target(settings, mode, &owner, cx).is_some() {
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
                if let Some(scheme) = Scheme::from_id(&id)
                    && let Some(target) = settings_target(settings, mode, &owner, cx)
                    && let Ok(view) = target.read(cx)
                    && scheme != view.keymap.scheme()
                {
                    keyboard::propose(settings, mode, &owner, view.keymap.switch(scheme), None, cx);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutScope(id) => {
                if let Some(scope) = content_from_id(&id)
                    && let Some(state) = editor(cx)
                {
                    state.begin();
                    state.scope = scope;
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutRecord {
                scope,
                id,
                ctrl,
                alt,
                shift,
                platform,
                key,
            } => {
                let Some(scope) = content_from_id(&scope)
                    .filter(|scope| editor(cx).is_some_and(|e| e.scope == *scope))
                else {
                    return;
                };
                let Some(cmd) = Command::from_id(&id) else {
                    return;
                };
                let Some(target) = settings_target(settings, mode, &owner, cx) else {
                    return;
                };
                let Ok(view) = target.read(cx) else { return };
                let edit = Chord::from_parts(&key, platform, ctrl, alt, shift).and_then(|chord| {
                    view.keymap.edit(
                        cmd,
                        scope,
                        Edit::Replace(&chord.portable(view.keymap.host())),
                    )
                });
                match edit {
                    Ok(preview) => keyboard::propose(settings, mode, &owner, preview, None, cx),
                    Err(_) => keyboard::status(
                        view.appearance.label(
                            "此按键不可用于该命令。",
                            "That key cannot be assigned here.",
                        ),
                        cx,
                    ),
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutApply(id) => {
                if let Some(preview) = editor(cx).and_then(|state| state.take(id)) {
                    keyboard::commit(settings, mode, &owner, preview, cx);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutCancel(id) => {
                if let Some(state) = editor(cx) {
                    state.take(id);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutReset { scope, id } => {
                if let Some(scope) = content_from_id(&scope)
                    && editor(cx).is_some_and(|e| e.scope == scope)
                    && let Some(command) = Command::from_id(&id)
                    && let Some(target) = settings_target(settings, mode, &owner, cx)
                    && let Ok(view) = target.read(cx)
                    && view.keymap.customized(command, scope)
                    && let Ok(preview) = view.keymap.edit(command, scope, Edit::Reset)
                {
                    keyboard::propose(settings, mode, &owner, preview, None, cx);
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutResetAll => {
                if let Some(target) = settings_target(settings, mode, &owner, cx)
                    && let Ok(view) = target.read(cx)
                {
                    keyboard::propose(
                        settings,
                        mode,
                        &owner,
                        view.keymap.preview_reset_all(),
                        None,
                        cx,
                    );
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            }
            SettingsCommand::ShortcutImport | SettingsCommand::ShortcutExport => {
                let export = matches!(command, SettingsCommand::ShortcutExport);
                Self::run_shortcut_transfer(settings, mode, owner, export, cx);
            }
            SettingsCommand::PluginToggle { id, enabled } => {
                if enabled {
                    raise_target(mode, &owner, cx, |v, w, cx| {
                        v.begin_plugin_enable(id, w, cx)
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

    fn run_shortcut_transfer(
        settings: WindowId,
        mode: startup::Mode,
        owner: WeakEntity<Desktop>,
        export: bool,
        cx: &mut App,
    ) {
        let Some((scope, generation)) = editor(cx).map(|state| (state.scope, state.begin())) else {
            return;
        };
        let en = english_pref(cx);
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
            let prepared = cx.update(|cx| {
                let handle = settings_target(settings, mode, &owner, cx).filter(|_| {
                    editor(cx)
                        .is_some_and(|state| state.scope == scope && state.generation == generation)
                })?;
                let view = handle.read(cx).ok()?;
                let (map, a) = (view.keymap.clone(), view.appearance);
                let token = editor(cx)?.begin_transfer();
                Some((map, a, token))
            });
            let Some((map, a, token)) = prepared else {
                return;
            };
            let bg_token = token.clone();
            let outcome = cx
                .background_executor()
                .spawn(async move { transfer_shortcuts(&path, &map, scope, export, &bg_token, a) })
                .await;
            cx.update(|cx| {
                if token.is_cancelled()
                    || settings_target(settings, mode, &owner, cx).is_none()
                    || !editor(cx)
                        .is_some_and(|state| state.scope == scope && state.generation == generation)
                {
                    return;
                }
                match outcome {
                    Ok(None) => {
                        keyboard::status(a.label("已导出快捷键。", "Shortcuts exported."), cx)
                    }
                    Ok(Some(preview)) => keyboard::propose(
                        settings,
                        mode,
                        &owner,
                        preview,
                        Some(Desktop::keymap_import_message(Some(scope), a)),
                        cx,
                    ),
                    Err(err) => keyboard::status(err, cx),
                }
                Self::sync_settings_for(mode, Some(owner), None, cx);
            });
        })
        .detach();
    }
}

fn transfer_shortcuts(
    path: &Path,
    map: &iris_app::shortcuts::Keymap,
    scope: Content,
    export: bool,
    token: &CancelToken,
    a: kit::Appearance,
) -> Result<Option<Preview>, &'static str> {
    if export {
        Desktop::export_keymap_file(path, map, Some(scope), token, a).map(|()| None)
    } else {
        Desktop::import_keymap_file(path, map, Some(scope), token, a).map(Some)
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
    use super::*;
    use iris_data::backup::BackupSections;
    use startup::Mode;

    #[test]
    fn only_builtin_swatches_can_change_persisted_preferences() {
        use iris_data::config::Change;
        let mut index = iris_plugin_host::manifest::ManifestIndex::default();
        let owner = index
            .register(include_bytes!(
                "../../../../../examples/plugins/slate-minimal/plugin.json"
            ))
            .unwrap();
        let invalid = SettingsCommand::Save(Change::Theme(format!("plugin:{}", owner.id())));
        let swatch = SettingsCommand::ReviewPluginTheme(owner);
        for mode in [Mode::Normal, Mode::Private, Mode::Safe] {
            assert!(!allowed(mode, &invalid));
            assert_eq!(allowed(mode, &swatch), mode == Mode::Normal);
            for theme in kit::builtin_themes() {
                assert!(allowed(
                    mode,
                    &SettingsCommand::Save(Change::Theme(theme.id.to_owned()))
                ));
            }
        }
    }

    #[test]
    fn a_warm_normal_profile_exposes_neither_paths_nor_counts_to_restricted_windows() {
        let bridge = BridgeState {
            profile_root: Some(PathBuf::from("synthetic-profile")),
            backup_status: Some("synthetic backup".into()),
            history_status: Some("synthetic history".into()),
            plugin_status: Some("synthetic plugin".into()),
            keyboard: keyboard::Store::Ready(Some(
                shortcuts::save_keyboard(&iris_app::shortcuts::Keymap::default()).unwrap(),
            )),
            counts_loaded: true,
            recent_count: 8,
            progress_count: 3,
            bookmarks_count: 2,
            ..Default::default()
        };
        let normal = bridge.metadata(Mode::Normal);
        assert_eq!(
            normal.profile_dir_label.as_deref(),
            Some("synthetic-profile")
        );
        assert_eq!(
            (
                normal.recent_count,
                normal.progress_count,
                normal.bookmarks_count
            ),
            (8, 3, 2)
        );
        assert!(normal.backup_status.is_some() && normal.history_status.is_some());
        assert!(normal.shortcuts_persisted);
        for mode in [
            Mode::Private,
            Mode::Safe,
            #[cfg(feature = "devtools")]
            Mode::Probe,
        ] {
            assert_eq!(bridge.metadata(mode), GeneralSnapshot::default());
            for action in [
                SettingsCommand::RevealProfileDir,
                SettingsCommand::RevealRunLog,
                SettingsCommand::RevealEventsLog,
                SettingsCommand::PluginRevealDir,
                SettingsCommand::PluginCopyDiagnostics("synthetic".into()),
                SettingsCommand::BackupRestore(BackupSections::default()),
                SettingsCommand::BackupExport(BackupSections::default()),
                SettingsCommand::PruneMissing,
                SettingsCommand::ClearRecent,
                SettingsCommand::ClearProgress,
            ] {
                assert!(!allowed(mode, &action));
                assert!(allowed(Mode::Normal, &action));
            }
            assert!(allowed(mode, &SettingsCommand::OpenHelp));
            assert!(allowed(mode, &SettingsCommand::OpenFeedback));
            assert!(allowed(mode, &SettingsCommand::OpenOutputChannels));
        }
        assert_eq!(bridge.metadata(Mode::Normal), normal);
    }

    #[test]
    fn reopening_settings_does_not_inherit_another_editors_conflict() {
        let keymap = iris_app::shortcuts::Keymap::default();
        let mut previous = ShortcutEditor {
            scope: Content::Audio,
            ..Default::default()
        };
        previous.stage("first".into(), keymap.switch(Scheme::Mpv));
        let expired = previous.generation;
        previous.stage("second".into(), keymap.switch(Scheme::PotPlayer));
        assert!(previous.take(expired).is_none());
        previous.status = Some("previous owner".into());
        let current = build_shortcuts_snapshot(None, &previous, true);
        assert!(current.review.is_some() && current.status.is_some());
        assert_eq!(current.scope, "audio");
        let id = current.review.unwrap().id;
        assert_eq!(
            previous.take(id).unwrap().candidate().scheme(),
            Scheme::PotPlayer
        );
        assert!(previous.take(id).is_none());
        let fresh = build_shortcuts_snapshot(None, &ShortcutEditor::default(), false);
        assert!(fresh.review.is_none() && fresh.status.is_none());
        assert_eq!(fresh.scope, "video");
        assert!(!fresh.persisted);
    }

    #[test]
    fn favorite_toggle_and_rollback_restore_previous_set_and_count() {
        let mut bridge = BridgeState::default();
        let uri = "file:///tmp/movie.mp4";
        let (added, g1) = bridge.apply_favorite_toggle(uri);
        assert!(added);
        assert!(bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 1);

        // Simulate submit/persistence failure rollback.
        assert!(bridge.finish_favorite_toggle(uri, g1, added, false));
        assert!(!bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 0);

        // Toggle on -> persist succeeds -> toggle off -> rollback restores favorite.
        let (on, g2) = bridge.apply_favorite_toggle(uri);
        assert!(on);
        assert!(!bridge.finish_favorite_toggle(uri, g2, on, true));
        let (removed, g3) = bridge.apply_favorite_toggle(uri);
        assert!(!removed);
        assert_eq!(bridge.bookmarks_count, 0);
        assert!(bridge.finish_favorite_toggle(uri, g3, removed, false));
        assert!(bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 1);
    }

    #[test]
    fn ir099_counterexample_stale_failure_does_not_invert_favorites() {
        let uri = "file:///tmp/movie.mp4";

        // 1. Report sequence: [Err, Ok, Ok] in order -> SQLite ends true, memory must stay true.
        let mut bridge = BridgeState::default();
        let (n1, g1) = bridge.apply_favorite_toggle(uri);
        let (n2, g2) = bridge.apply_favorite_toggle(uri);
        let (n3, g3) = bridge.apply_favorite_toggle(uri);
        assert_eq!((n1, n2, n3), (true, false, true));
        assert!(!bridge.finish_favorite_toggle(uri, g1, n1, false));
        assert!(bridge.favorites.contains(uri));
        assert!(!bridge.finish_favorite_toggle(uri, g2, n2, true));
        assert!(bridge.favorites.contains(uri));
        assert!(!bridge.finish_favorite_toggle(uri, g3, n3, true));
        assert!(bridge.favorites.contains(uri));
        assert_eq!(bridge.bookmarks_count, 1);

        // 2. Out-of-order completion: latest succeeds first, older Ok then older Err arrive late.
        let mut ooo = BridgeState::default();
        let (n1, g1) = ooo.apply_favorite_toggle(uri);
        let (n2, g2) = ooo.apply_favorite_toggle(uri);
        let (n3, g3) = ooo.apply_favorite_toggle(uri);
        ooo.finish_favorite_toggle(uri, g3, n3, true);
        ooo.finish_favorite_toggle(uri, g2, n2, true);
        ooo.finish_favorite_toggle(uri, g1, n1, false);
        assert!(ooo.favorites.contains(uri));
        assert_eq!(ooo.bookmarks_count, 1);

        // 3. [Ok(1), Err(2)] arriving out-of-order (Err(2) first, Ok(1) second) reconciles to true.
        let mut rev = BridgeState::default();
        let (n1, g1) = rev.apply_favorite_toggle(uri);
        let (n2, g2) = rev.apply_favorite_toggle(uri);
        rev.finish_favorite_toggle(uri, g2, n2, false);
        assert!(!rev.favorites.contains(uri));
        assert!(rev.finish_favorite_toggle(uri, g1, n1, true));
        assert!(rev.favorites.contains(uri));
        assert_eq!(rev.bookmarks_count, 1);

        // 4. [Err, Err] from initial false stays false.
        let mut both_err = BridgeState::default();
        let (n1, g1) = both_err.apply_favorite_toggle(uri);
        let (n2, g2) = both_err.apply_favorite_toggle(uri);
        both_err.finish_favorite_toggle(uri, g1, n1, false);
        both_err.finish_favorite_toggle(uri, g2, n2, false);
        assert!(!both_err.favorites.contains(uri));
        assert_eq!(both_err.bookmarks_count, 0);

        // 5. Stale refresh_settings_metadata read must not clobber a newer confirmed toggle.
        let mut synced = BridgeState::default();
        let read_seq = synced.favorite_seq;
        let (n1, g1) = synced.apply_favorite_toggle(uri);
        synced.finish_favorite_toggle(uri, g1, n1, true);
        synced.load_favorites(
            BTreeSet::from(["file:///tmp/other.mp4".to_owned()]),
            read_seq,
        );
        assert!(synced.favorites.contains(uri));
        assert!(synced.favorite_confirmed.contains(uri));
        assert!(synced.favorites.contains("file:///tmp/other.mp4"));
        assert_eq!(synced.bookmarks_count, 2);

        // 6. In-flight toggle racing with refresh_settings_metadata returning SQLite true,
        //    followed by toggle failure, must reconcile to the refreshed SQLite true baseline.
        let mut inflight_fail = BridgeState::default();
        let read_seq = inflight_fail.favorite_seq;
        let (n1, g1) = inflight_fail.apply_favorite_toggle(uri);
        inflight_fail.load_favorites(BTreeSet::from([uri.to_owned()]), read_seq);
        assert!(inflight_fail.favorite_confirmed.contains(uri));
        assert!(inflight_fail.favorites.contains(uri));
        inflight_fail.finish_favorite_toggle(uri, g1, n1, false);
        assert!(inflight_fail.favorites.contains(uri));
        assert_eq!(inflight_fail.bookmarks_count, 1);

        // 7. Toggle failing (e.g. SubmitError::Busy) before refresh_settings_metadata returns
        //    must still adopt SQLite true when the refresh completes.
        let mut failed_then_refresh = BridgeState::default();
        let read_seq = failed_then_refresh.favorite_seq;
        let (n1, g1) = failed_then_refresh.apply_favorite_toggle(uri);
        failed_then_refresh.finish_favorite_toggle(uri, g1, n1, false);
        assert!(!failed_then_refresh.favorites.contains(uri));
        failed_then_refresh.load_favorites(BTreeSet::from([uri.to_owned()]), read_seq);
        assert!(failed_then_refresh.favorite_confirmed.contains(uri));
        assert!(failed_then_refresh.favorites.contains(uri));
        assert_eq!(failed_then_refresh.bookmarks_count, 1);
    }

    #[test]
    fn prune_missing_uses_fail_closed_local_uri_check() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let live = root.join("live.mkv");
        let missing = root.join("missing.mkv");
        std::fs::write(&live, b"ok").unwrap();
        assert!(!local_uri_missing(live.to_str().unwrap()));
        assert!(local_uri_missing(missing.to_str().unwrap()));
        assert!(!local_uri_missing("https://example.invalid/stream.mp4"));
    }

    #[test]
    fn shortcut_export_writes_one_valid_file_in_selected_folder_and_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap();
        let mut map = iris_app::shortcuts::Keymap::default();
        let edit = map
            .edit(Command::TogglePause, Content::Video, Edit::Replace("f12"))
            .unwrap();
        map.confirm(edit).unwrap();
        let token = CancelToken::new();
        let a = kit::Appearance::default();

        // Counterexample: passing a pre-joined file path fails and creates nothing.
        assert!(
            Desktop::export_keymap_file(
                &folder.join("iris-shortcuts.json"),
                &map,
                Some(Content::Video),
                &token,
                a,
            )
            .is_err()
        );
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

        // Normal control: passing the selected folder creates exactly one valid file.
        assert_eq!(
            transfer_shortcuts(&folder, &map, Content::Video, true, &token, a).map(|p| p.is_some()),
            Ok(false)
        );
        let files: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, [std::ffi::OsString::from("iris-keymap-video.json")]);
        let exported = folder.join("iris-keymap-video.json");
        let original_bytes = std::fs::read(&exported).unwrap();

        // Duplicate export into the same folder never overwrites the existing file.
        assert!(transfer_shortcuts(&folder, &map, Content::Video, true, &token, a).is_err());
        assert_eq!(std::fs::read(&exported).unwrap(), original_bytes);

        // Round-trip import restores the exported Video shortcut.
        let preview = transfer_shortcuts(
            &exported,
            &iris_app::shortcuts::Keymap::default(),
            Content::Video,
            false,
            &token,
            a,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            preview
                .candidate()
                .recorded(Command::TogglePause, Content::Video),
            ["f12"]
        );

        // Closing or advancing the editor cancels an in-flight transfer token.
        let mut editor = ShortcutEditor::default();
        let first = editor.begin_transfer();
        assert!(!first.is_cancelled());
        editor.begin();
        assert!(first.is_cancelled());
        assert!(transfer_shortcuts(&folder, &map, Content::Audio, true, &first, a).is_err());
        assert!(!folder.join("iris-keymap-audio.json").exists());

        let second = editor.begin_transfer();
        assert!(!second.is_cancelled());
        drop(editor);
        assert!(second.is_cancelled());
    }
}
