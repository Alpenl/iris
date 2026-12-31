//! Owned view DTOs and command enum exchanged between the standalone Settings
//! window and the host (`ui::windows`). Keeping everything plain owned data
//! preserves a strict one-way edge: `windows -> settings -> {kit, input}`.

use gpui::{App, SharedString, Window};
use iris_data::{
    backup::BackupSections,
    config::{Change, Preferences},
};

/// All seven categories in the Settings sidebar matching `mock/index.html`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Category {
    General,
    #[default]
    Appearance,
    Playback,
    Tracks,
    Shortcuts,
    Plugins,
    About,
}

impl Category {
    pub(crate) const ALL: [Self; 7] = [
        Self::General,
        Self::Appearance,
        Self::Playback,
        Self::Tracks,
        Self::Shortcuts,
        Self::Plugins,
        Self::About,
    ];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Appearance => 1,
            Self::Playback => 2,
            Self::Tracks => 3,
            Self::Shortcuts => 4,
            Self::Plugins => 5,
            Self::About => 6,
        }
    }

    pub(crate) const fn id(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Appearance => "appearance",
            Self::Playback => "playback",
            Self::Tracks => "tracks",
            Self::Shortcuts => "shortcuts",
            Self::Plugins => "plugins",
            Self::About => "about",
        }
    }

    pub(crate) const fn label(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::General, false) => "常规",
            (Self::General, true) => "General",
            (Self::Appearance, false) => "外观",
            (Self::Appearance, true) => "Appearance",
            (Self::Playback, false) => "播放",
            (Self::Playback, true) => "Playback",
            (Self::Tracks, false) => "字幕与音频",
            (Self::Tracks, true) => "Tracks & Audio",
            (Self::Shortcuts, false) => "快捷键",
            (Self::Shortcuts, true) => "Shortcuts",
            (Self::Plugins, false) => "插件",
            (Self::Plugins, true) => "Plugins",
            (Self::About, false) => "关于",
            (Self::About, true) => "About",
        }
    }
}

/// Detail subpages navigated under a parent [`Category`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(in crate::ui) enum Subpage {
    Account,
    Files,
    Backup,
    History,
    Presets,
    PluginPerms,
    PluginAdd,
    PluginDetail(String),
}

impl Subpage {
    pub(crate) fn parent(&self) -> Category {
        match self {
            Self::Account | Self::Files | Self::Backup | Self::History => Category::General,
            Self::Presets => Category::Appearance,
            Self::PluginPerms | Self::PluginAdd | Self::PluginDetail(_) => Category::Plugins,
        }
    }

    pub(crate) fn label(&self, english: bool, plugins: &[PluginEntry]) -> String {
        match (self, english) {
            (Self::Account, false) => "账号与本机诊断".into(),
            (Self::Account, true) => "Account & Local Diagnostics".into(),
            (Self::Files, false) => "文件关联与缩略图".into(),
            (Self::Files, true) => "File Associations & Thumbnails".into(),
            (Self::Backup, false) => "备份与还原".into(),
            (Self::Backup, true) => "Backup & Restore".into(),
            (Self::History, false) => "历史与数据".into(),
            (Self::History, true) => "History & Data".into(),
            (Self::Presets, false) => "工作区预设".into(),
            (Self::Presets, true) => "Workspace Presets".into(),
            (Self::PluginPerms, false) => "权限总览".into(),
            (Self::PluginPerms, true) => "Permissions Overview".into(),
            (Self::PluginAdd, false) => "添加插件".into(),
            (Self::PluginAdd, true) => "Add Plugin".into(),
            (Self::PluginDetail(id), _) => plugins
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| id.clone()),
        }
    }
}

#[cfg(feature = "devtools")]
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct SnapshotConfig {
    pub category: Category,
    pub subpage: Option<Subpage>,
    pub advanced: bool,
    pub query: Option<String>,
    pub jump_first: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct GeneralSnapshot {
    pub local_recording: Option<bool>,
    pub error_count: usize,
    pub profile_dir_label: Option<String>,
    pub associations_note: String,
    pub associations_supported: bool,
    pub backup_status: Option<SharedString>,
    pub history_status: Option<SharedString>,
    pub recent_count: usize,
    pub progress_count: usize,
    pub bookmarks_count: usize,
    pub shortcuts_persisted: bool,
    pub presets_persisted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PresetEntry {
    pub id: String,
    pub label: String,
    pub desc: String,
    pub active: bool,
    pub deletable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct PresetsSnapshot {
    pub active_name: Option<String>,
    pub has_personal: bool,
    pub items: Vec<PresetEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct GestureRow {
    pub content: String,
    pub slot: String,
    pub label_zh: String,
    pub label_en: String,
    pub value: String,
    /// `(action_id_or_empty_for_none, zh, en)`
    pub options: Vec<(String, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct ShortcutRow {
    pub id: String,
    pub group_zh: String,
    pub group_en: String,
    pub label_zh: String,
    pub label_en: String,
    pub keys: Vec<String>,
    pub customized: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct ShortcutConflict {
    pub target_id: String,
    pub conflict_key: String,
    pub displaced_label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct ShortcutsSnapshot {
    pub scheme: String,
    pub scope: String,
    /// `(id, zh, en)`
    pub schemes: Vec<(String, String, String)>,
    /// `(id, zh, en)`
    pub scopes: Vec<(String, String, String)>,
    pub modified_count: usize,
    pub rows: Vec<ShortcutRow>,
    pub conflict: Option<ShortcutConflict>,
    pub status: Option<SharedString>,
    pub persisted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginPermission {
    pub capability: String,
    pub label_zh: String,
    pub label_en: String,
    pub revocable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub summary: String,
    pub status_label: Option<String>,
    pub is_error: bool,
    pub can_uninstall: bool,
    pub permissions: Vec<PluginPermission>,
    pub diagnostics: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PermissionGroup {
    pub capability: String,
    pub label_zh: String,
    pub label_en: String,
    /// `(plugin_id, plugin_name)`
    pub plugins: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct BundledEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub installed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct PluginsSnapshot {
    pub available: bool,
    pub plugins: Vec<PluginEntry>,
    pub audit: Vec<PermissionGroup>,
    pub bundled: Vec<BundledEntry>,
    pub dir_label: Option<String>,
    pub status: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct AboutLink {
    pub id: String,
    pub label_zh: String,
    pub label_en: String,
    pub desc_zh: String,
    pub desc_en: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct AboutSnapshot {
    pub version: &'static str,
    pub update_status: String,
    pub run_log_available: bool,
    pub events_log_available: bool,
    pub links: Vec<AboutLink>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginThemeEntry {
    pub plugin_id: String,
    pub theme_id: String,
    pub label: String,
    pub window_rgb: u32,
    pub panel_rgb: u32,
    pub accent_rgb: u32,
}

/// Complete read-only snapshot pushed from `ui::windows` into `SettingsWindow`.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct SettingsState {
    pub preferences: Preferences,
    pub persisted: bool,
    pub resolved_english: bool,
    pub notice: Option<SharedString>,
    pub alternate_mono: Option<&'static str>,
    pub installed_ui_fonts: Vec<String>,
    pub installed_mono_fonts: Vec<String>,
    pub plugin_themes: Vec<PluginThemeEntry>,
    pub general: GeneralSnapshot,
    pub presets: PresetsSnapshot,
    pub gestures: Vec<GestureRow>,
    pub shortcuts: ShortcutsSnapshot,
    pub plugins: PluginsSnapshot,
    pub about: AboutSnapshot,
}

/// Every user-initiated mutation emitted by `SettingsWindow` to the host.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum SettingsCommand {
    Save(Change),
    SetLocalRecording(bool),
    ClearErrorCounts,
    RevealProfileDir,
    BackupExport(BackupSections),
    BackupRestore(BackupSections),
    PruneMissing,
    ClearRecent,
    ClearProgress,
    OpenFileAssociationsHelp,
    PresetSelect(String),
    PresetSaveCurrent,
    PresetDelete(String),
    PresetImport,
    PresetExport,
    SetGesture {
        content: String,
        slot: String,
        action: Option<String>,
    },
    PickScreenshotDir,
    RevealScreenshotDir,
    ShortcutScheme(String),
    ShortcutScope(String),
    ShortcutRecord {
        id: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
        platform: bool,
        key: String,
    },
    ShortcutApplyConflict,
    ShortcutCancelConflict,
    ShortcutReset(String),
    ShortcutResetAll,
    ShortcutImport,
    ShortcutExport,
    PluginToggle {
        id: String,
        enabled: bool,
    },
    PluginRevokePermission {
        id: String,
        capability: String,
    },
    PluginUninstall(String),
    PluginCopyDiagnostics(String),
    PluginInstallOffline,
    PluginInstallBundled(String),
    PluginRevealDir,
    PluginRescan,
    OpenLink(String),
    RevealRunLog,
    RevealEventsLog,
    ExportDiagnostics,
    OpenFeedback,
}

pub(in crate::ui) type CommandHandler =
    Box<dyn Fn(SettingsCommand, &mut Window, &mut App) + 'static>;

/// Host callback keeping `ui::settings` free of reverse imports to `ui::windows`.
pub(in crate::ui) struct SettingsActions {
    pub on_command: CommandHandler,
}
