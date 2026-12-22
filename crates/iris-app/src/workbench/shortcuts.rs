//! Shortcut recording normalization, reserved-chord protection, scope-aware
//! conflict detection, scheme switching, and binding reset on [`super::WorkbenchController`].

use iris_core::keymap::{self, ConflictTarget, KeymapImportError, KeymapScheme};

use super::{WorkbenchController, WorkbenchDomainChanges};

/// Whether shortcut recording replaces an existing binding slot or appends a new binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShortcutRecordMode {
    /// Replace a specific existing key binding (`Some(old_key)`) or the primary slot (`None`).
    Replace(Option<String>),
    /// Append an additional binding (or set the primary binding if currently unbound).
    Add,
}

/// Typed domain result of recording one normalized keystroke for `target_id`.
#[derive(Clone, Debug, PartialEq)]
pub enum ShortcutRecordOutcome {
    /// Chord could not be normalized (e.g. bare modifier press); recorder stays armed.
    Ignored,
    /// `Escape` pressed; cancel active recording without modifying bindings.
    Cancelled,
    /// Reserved emergency shortcut (`reset_appearance`) pressed; pass through to action system.
    PassThroughReserved(&'static str),
    /// Chord conflicts with an existing reserved/action/plugin shortcut in overlapping scope.
    Conflict {
        display: String,
        canonical: String,
        target: ConflictTarget,
    },
    /// The candidate could not be saved. Existing bindings are unchanged.
    SaveFailed,
    /// Chord bound and persisted to `keymap.json`; caller should rebind GPUI keys.
    Bound {
        display: String,
        changes: WorkbenchDomainChanges,
    },
}

impl WorkbenchController {
    /// Returns the formatted display label for `action_id` under the active `Keymap`, if bound.
    pub fn key_hint_string(&self, action_id: &str, is_macos: bool) -> Option<String> {
        let raw = self.keymap.effective_key(action_id);
        if raw.is_empty() {
            return None;
        }
        let disp = keymap::format_keystroke_display(&raw, is_macos);
        (!disp.is_empty()).then_some(disp)
    }

    /// Evaluates a raw GPUI keystroke against the active shortcut recorder target.
    #[allow(clippy::too_many_arguments)]
    pub fn record_shortcut_keystroke(
        &mut self,
        target_id: &str,
        context_pred: &str,
        mode: &ShortcutRecordMode,
        key: &str,
        modifiers_cmd: bool,
        modifiers_ctrl: bool,
        modifiers_alt: bool,
        modifiers_shift: bool,
        is_macos: bool,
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
        self.record_normalized_shortcut(target_id, context_pred, mode, &spec, is_macos)
    }

    /// Evaluates an already-normalized portable shortcut spec (e.g. `"secondary-k"`, `"escape"`).
    pub fn record_normalized_shortcut(
        &mut self,
        target_id: &str,
        context_pred: &str,
        mode: &ShortcutRecordMode,
        spec: &str,
        is_macos: bool,
    ) -> ShortcutRecordOutcome {
        let Some(canonical) = keymap::canonical_binding(spec) else {
            return ShortcutRecordOutcome::Ignored;
        };
        if canonical == "escape" {
            return ShortcutRecordOutcome::Cancelled;
        }
        if keymap::reserved_shortcut(&canonical) == Some("reset_appearance") {
            return ShortcutRecordOutcome::PassThroughReserved("reset_appearance");
        }
        if let Some(os_id) = keymap::os_reserved_window_shortcut(&canonical, is_macos) {
            return ShortcutRecordOutcome::PassThroughReserved(os_id);
        }
        let display = keymap::format_keystroke_display(&canonical, is_macos);
        if let Some(conflict) = self
            .keymap
            .find_conflict(context_pred, &canonical, target_id)
        {
            return ShortcutRecordOutcome::Conflict {
                display,
                canonical,
                target: conflict,
            };
        }
        let ok = match mode {
            ShortcutRecordMode::Replace(Some(old_key)) => {
                self.keymap.replace_binding(target_id, old_key, canonical)
            }
            ShortcutRecordMode::Replace(None) => self.keymap.set_binding(target_id, canonical),
            ShortcutRecordMode::Add => self.keymap.add_binding(target_id, canonical),
        };
        if !ok {
            return ShortcutRecordOutcome::SaveFailed;
        }
        ShortcutRecordOutcome::Bound {
            display,
            changes: Self::keymap_domain_changes(),
        }
    }

    pub fn add_shortcut_binding(
        &mut self,
        target_id: &str,
        canonical: &str,
    ) -> Option<WorkbenchDomainChanges> {
        self.keymap
            .add_binding(target_id, canonical.to_string())
            .then(Self::keymap_domain_changes)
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

    pub fn force_override_shortcut(
        &mut self,
        target_id: &str,
        context_pred: &str,
        mode: &ShortcutRecordMode,
        canonical: &str,
    ) -> Option<WorkbenchDomainChanges> {
        let ok = match mode {
            ShortcutRecordMode::Replace(Some(old_key)) => self.keymap.force_replace_binding(
                target_id,
                context_pred,
                old_key,
                canonical.to_string(),
            ),
            ShortcutRecordMode::Replace(None) => {
                self.keymap
                    .force_set_binding(target_id, context_pred, canonical.to_string())
            }
            ShortcutRecordMode::Add => {
                self.keymap
                    .force_add_binding(target_id, context_pred, canonical.to_string())
            }
        };
        ok.then(Self::keymap_domain_changes)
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
