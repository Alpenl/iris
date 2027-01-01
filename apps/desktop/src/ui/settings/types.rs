//! Owned view DTOs and command enum exchanged between the standalone Settings
//! window and the host (`ui::windows`). Keeping everything plain owned data
//! preserves a strict one-way edge: `windows -> settings -> {kit, input}`.

use gpui::{App, SharedString, Window};
use iris_app::diagnostics::LocalPreview;
use iris_data::{
    backup::BackupSections,
    config::{Change, Preferences},
};

macro_rules! define_categories {
    ($( $(#[$meta:meta])* $v:ident => ($id:literal, $zh:literal, $en:literal) ),+ $(,)?) => {
        /// All seven categories in the Settings sidebar matching `mock/index.html`.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub(in crate::ui) enum Category { $( $(#[$meta])* $v ),+ }

        impl Category {
            pub(crate) const ALL: [Self; 7] = [ $( Self::$v ),+ ];
            pub(crate) const fn index(self) -> usize { self as usize }
            pub(crate) const fn id(self) -> &'static str {
                match self { $( Self::$v => $id ),+ }
            }
            pub(crate) const fn label(self, english: bool) -> &'static str {
                let (zh, en) = match self { $( Self::$v => ($zh, $en) ),+ };
                if english { en } else { zh }
            }
        }
    };
}

define_categories! {
    General => ("general", "常规", "General"),
    #[default]
    Appearance => ("appearance", "外观", "Appearance"),
    Playback => ("playback", "播放", "Playback"),
    Tracks => ("tracks", "字幕与音频", "Tracks & Audio"),
    Shortcuts => ("shortcuts", "快捷键", "Shortcuts"),
    Plugins => ("plugins", "插件", "Plugins"),
    About => ("about", "关于", "About"),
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
        let (zh, en) = match self {
            Self::Account => ("账号与本机诊断", "Account & Local Diagnostics"),
            Self::Files => ("文件关联与缩略图", "File Associations & Thumbnails"),
            Self::Backup => ("备份与还原", "Backup & Restore"),
            Self::History => ("历史与数据", "History & Data"),
            Self::Presets => ("工作区预设", "Workspace Presets"),
            Self::PluginPerms => ("权限总览", "Permissions Overview"),
            Self::PluginAdd => ("添加插件", "Add Plugin"),
            Self::PluginDetail(id) => {
                return plugins
                    .iter()
                    .find(|p| p.id == *id)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| id.clone());
            }
        };
        if english { en } else { zh }.into()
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
    pub error_preview: Option<LocalPreview>,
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
pub(in crate::ui) struct ShortcutReview {
    pub id: u64,
    pub text: SharedString,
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
    pub can_reset_all: bool,
    pub rows: Vec<ShortcutRow>,
    pub review: Option<ShortcutReview>,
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
    pub owner: iris_plugin_host::manifest::Registration,
    pub selected: bool,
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
    ReviewPluginTheme(iris_plugin_host::manifest::Registration),
    SetLocalRecording(bool),
    ClearErrorCounts(Option<LocalPreview>),
    RevealProfileDir,
    BackupExport(BackupSections),
    BackupRestore(BackupSections),
    PruneMissing,
    ClearRecent,
    ClearProgress,
    OpenFileAssociationsHelp,
    OpenOutputChannels,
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
        scope: String,
        id: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
        platform: bool,
        key: String,
    },
    ShortcutApply(u64),
    ShortcutCancel(u64),
    ShortcutReset {
        scope: String,
        id: String,
    },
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
    OpenHelp,
}

pub(in crate::ui) type CommandHandler =
    Box<dyn Fn(SettingsCommand, &mut Window, &mut App) + 'static>;

/// Host callback keeping `ui::settings` free of reverse imports to `ui::windows`.
pub(in crate::ui) struct SettingsActions {
    pub on_command: CommandHandler,
}
