//! Window-local confirmation sessions and their displayed targets.
use std::{cell::Cell, fmt, rc::Rc};

use futures::channel::oneshot;
use iris_core::{
    backup::BackupSelection, keymap::Keymap, media_uri::MediaUri, preset::WorkspacePreset,
};
use iris_plugin_host::SafeModePluginRecord;

use super::PluginInstallTarget;

/// Each opening owns a new allocation. Keep that allocation alive in the
/// listener, even when a replacement has exactly the same contents. Payloads
/// can include private history or shortcuts, so never format them for logs.
pub(crate) struct Confirmation<T>(pub(in crate::ui) Rc<T>);

impl<T> Confirmation<T> {
    pub(in crate::ui) fn identity(&self) -> *const T {
        Rc::as_ptr(&self.0)
    }
}

impl<T> Clone for Confirmation<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> PartialEq for Confirmation<T> {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl<T> Eq for Confirmation<T> {}

impl<T> fmt::Debug for Confirmation<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Confirmation")
    }
}

/// Remember the privacy interval seen by the trigger, including while
/// a detached Files panel hands the request to its player window.
pub(crate) enum HistoryOrigin {
    Home(u64),
    Sidebar(u64),
    Settings(u64),
}

pub(crate) enum DestructiveAction {
    ClearRecent {
        origin: HistoryOrigin,
        recent: Vec<MediaUri>,
    },
    ClearProgress(HistoryOrigin),
    ClearDiagnostics(PluginInstallTarget),
    PruneMissing(HistoryOrigin),
    DeletePreset(Box<WorkspacePreset>),
    ResetShortcuts(Keymap),
    /// The importing task owns the validated bytes and cross-window request.
    /// Only an explicit acceptance can resume it.
    RestoreBackup {
        present: BackupSelection,
        shortcut_count: usize,
        confirmed: Cell<Option<oneshot::Sender<()>>>,
    },
}

pub(crate) enum UninstallTarget {
    Installed {
        installation: PluginInstallTarget,
        name: String,
    },
    SafeMode(SafeModePluginRecord),
}
