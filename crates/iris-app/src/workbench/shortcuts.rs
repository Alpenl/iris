//! Shortcut recording normalization, reserved-chord protection, scope-aware
//! conflict detection, scheme switching, and binding reset on [`super::WorkbenchController`].

use std::collections::BTreeSet;

pub use iris_core::keymap::ShortcutRecordMode;
use iris_core::keymap::{self, BindingResult, KeymapImportError, KeymapScheme, ShortcutConflict};

use super::{WorkbenchController, WorkbenchDomainChanges};

/// Typed domain result of recording one normalized keystroke for `target_id`.
#[derive(Clone, Debug, PartialEq)]
pub enum ShortcutRecordOutcome {
    /// Chord could not be normalized (e.g. bare modifier press); recorder stays armed.
    Ignored,
    /// Escape was pressed or the recorded slot is no longer valid.
    Cancelled,
    /// Reserved emergency shortcut (`reset_appearance`) pressed; pass through to action system.
    PassThroughReserved(&'static str),
    /// Every affected slot and the exact edit that may subsequently be confirmed.
    Conflict(ShortcutConflict),
    /// The candidate could not be saved. Existing bindings are unchanged.
    SaveFailed,
    /// Chord bound and persisted to `keymap.json`; caller should rebind GPUI keys.
    Bound {
        display: String,
        changes: WorkbenchDomainChanges,
    },
}

impl WorkbenchController {
    /// Evaluates a raw GPUI keystroke against the active shortcut recorder target.
    #[allow(clippy::too_many_arguments)]
    pub fn record_shortcut_keystroke(
        &mut self,
        target_id: &str,
        mode: &ShortcutRecordMode,
        key: &str,
        modifiers_cmd: bool,
        modifiers_ctrl: bool,
        modifiers_alt: bool,
        modifiers_shift: bool,
        is_macos: bool,
        inactive: &BTreeSet<String>,
    ) -> ShortcutRecordOutcome {
        let Some(spec) = keymap::normalize_gpui_keystroke_for_os(
            key,
            modifiers_cmd,
            modifiers_ctrl,
            modifiers_alt,
            modifiers_shift,
            is_macos,
        ) else {
            return ShortcutRecordOutcome::Ignored;
        };
        self.record_normalized_shortcut(target_id, mode, &spec, is_macos, inactive)
    }

    /// Evaluates an already-normalized portable shortcut spec (e.g. `"secondary-k"`, `"escape"`).
    pub fn record_normalized_shortcut(
        &mut self,
        target_id: &str,
        mode: &ShortcutRecordMode,
        spec: &str,
        is_macos: bool,
        inactive: &BTreeSet<String>,
    ) -> ShortcutRecordOutcome {
        let Some(canonical) = keymap::canonical_binding(spec) else {
            return ShortcutRecordOutcome::Ignored;
        };
        if canonical == "escape" {
            return ShortcutRecordOutcome::Cancelled;
        }
        if keymap::reserved_for_os(&canonical, is_macos) == Some("reset_appearance") {
            return ShortcutRecordOutcome::PassThroughReserved("reset_appearance");
        }
        if let Some(os_id) = keymap::os_reserved_window_shortcut(&canonical, is_macos) {
            return ShortcutRecordOutcome::PassThroughReserved(os_id);
        }
        Self::record_result(
            self.keymap
                .record_binding(target_id, mode, &canonical, is_macos, inactive),
            || keymap::format_keystroke_display(&canonical, is_macos),
        )
    }

    pub fn confirm_shortcut(
        &mut self,
        shown: &ShortcutConflict,
        inactive: &BTreeSet<String>,
    ) -> ShortcutRecordOutcome {
        Self::record_result(self.keymap.confirm_binding(shown, inactive), || {
            shown.display()
        })
    }

    fn record_result(
        result: BindingResult,
        display: impl FnOnce() -> String,
    ) -> ShortcutRecordOutcome {
        match result {
            BindingResult::Conflict(pending) => ShortcutRecordOutcome::Conflict(pending),
            BindingResult::Rejected => ShortcutRecordOutcome::Cancelled,
            BindingResult::SaveFailed => ShortcutRecordOutcome::SaveFailed,
            BindingResult::Applied => ShortcutRecordOutcome::Bound {
                display: display(),
                changes: Self::keymap_domain_changes(),
            },
        }
    }

    pub fn remove_shortcut_binding(
        &mut self,
        target_id: &str,
        keystroke: &str,
    ) -> Option<WorkbenchDomainChanges> {
        self.keymap
            .remove_binding(target_id, keystroke)
            .then(Self::keymap_domain_changes)
    }

    pub fn unbind_shortcut(&mut self, target_id: &str) -> Option<WorkbenchDomainChanges> {
        self.keymap
            .unbind(target_id)
            .then(Self::keymap_domain_changes)
    }

    pub fn export_keymap_json(&self) -> Result<String, String> {
        self.keymap.export_json().map_err(|error| {
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                self.locale.pick(
                    "未能完整读取快捷键，请先保留并修复 keymap.json，再导出。",
                    "Shortcuts could not be read. Keep a copy of keymap.json and repair it before exporting.",
                ).to_owned()
            } else {
                self.locale.pick("导出快捷键失败", "Failed to export shortcuts").to_owned()
            }
        })
    }

    pub fn import_keymap_json(
        &mut self,
        raw: &str,
    ) -> Result<(usize, WorkbenchDomainChanges), String> {
        let count = self.keymap.import_json(raw).map_err(|err| {
            match err {
                KeymapImportError::TooLarge => self.locale.pick(
                    "快捷键 JSON 体积过大（上限 256 KiB）",
                    "Keymap JSON is too large (256 KiB limit)",
                ),
                KeymapImportError::InvalidJson(_) => self
                    .locale
                    .pick("快捷键 JSON 格式无效", "Invalid keymap JSON format"),
                KeymapImportError::WriteBlocked => self.locale.pick(
                    "快捷键配置已写入保护（请先修复损坏的 keymap.json）",
                    "Keymap config is write-blocked (repair corrupt keymap.json first)",
                ),
                KeymapImportError::Io(_) => self.locale.pick(
                    "保存快捷键配置失败（请检查磁盘权限或空间）",
                    "Failed to save keymap.json (check disk permissions or space)",
                ),
            }
            .to_owned()
        })?;
        Ok((count, Self::keymap_domain_changes()))
    }

    pub fn reset_shortcut_binding(&mut self, target_id: &str) -> Option<WorkbenchDomainChanges> {
        self.keymap
            .reset_binding(target_id)
            .then(Self::keymap_domain_changes)
    }

    pub fn reset_all_shortcuts(&mut self) -> Option<WorkbenchDomainChanges> {
        self.keymap.reset_all().then(Self::keymap_domain_changes)
    }

    pub fn set_keymap_scheme(&mut self, scheme: KeymapScheme) -> Option<WorkbenchDomainChanges> {
        self.keymap
            .set_scheme(scheme)
            .then(Self::keymap_domain_changes)
    }

    const fn keymap_domain_changes() -> WorkbenchDomainChanges {
        WorkbenchDomainChanges::keymap()
    }
}
