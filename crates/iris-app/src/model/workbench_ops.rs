//! Cross-controller workbench coordination on [`super::AppModel`]: single-source-of-truth
//! `Theme × WindowFrame × DockStyle`, explicit `UiTheme` permission enforcement, sidebar visibility
//! contract, `ResetAppearance`, backup import/export, and settings synced to playback/updater.
//! Single-controller workbench mutations live on [`crate::workbench::WorkbenchController`]
//! via [`AppModel::workbench_mut`].

use std::collections::BTreeSet;
use std::fmt;
use std::time::Instant;

use iris_api::UiThemeSpec;
use iris_api::v2::ErrorCode;
use iris_core::backup::{BackupError, BackupSelection};
use iris_core::catalog::SidebarMode;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::player::Command;
use iris_core::portable_import::{
    PortableImportCandidate, PortableImportError, PortableImportReport, PortableProfileFile,
};
use iris_core::settings::{
    AutoUpdateMode, DockStyle, FitWindowToVideoPreference, Hwdec, OnEof, OpenWindowSize, OsdAnchor,
    Settings, SubLang, TimelineVisibility, WindowFrame,
};
use iris_plugin_host::PluginStatus;

use super::AppModel;
use crate::playback::{PlaybackActionOutcome, SessionPort};
use crate::plugins::{
    ActiveCustomWorkbench, AuxiliaryAction, DialCancelReason, PluginBatchOutcome,
    PluginThemeOption, PluginThemeStatus, WorkbenchButtonState, WorkbenchConsentPrompt,
    WorkbenchEnterOutcome, WorkbenchExitOutcome, WorkbenchExitReason, WorkbenchPages,
    WorkbenchRangeState, build_workbench_consent_prompt,
};
use crate::telemetry::TelemetryPolicy;
use crate::workbench::{BackupImportOutcome, PersistMode, WorkbenchDomainChanges};

/// Outcome returned after copying standard profile files into `portable_data/`
/// and reloading all affected in-memory controllers.
#[derive(Clone, Debug, PartialEq)]
pub struct PortableImportOutcome {
    pub report: PortableImportReport,
    pub workbench: WorkbenchDomainChanges,
    pub settings_changed: bool,
    pub bookmarks_changed: bool,
    pub presets_changed: bool,
    pub store_changed: bool,
    pub queue_changed: bool,
    pub folder_skips_changed: bool,
}

/// Structured error returned when selecting a UI theme is rejected by plugin permissions or validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeSelectError {
    pub code: ErrorCode,
    pub message: String,
}

impl fmt::Display for ThemeSelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ThemeSelectError {}

/// Single authoritative window-shell configuration. Structure (frame, dock form, fit-to-video)
/// comes only from user settings (directly or via a workspace preset); the active plugin theme
/// contributes appearance only (`hide_dividers`, dock margin and capsule width).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectiveShellConfig {
    pub frame: WindowFrame,
    pub dock_style: DockStyle,
    pub timeline_visibility: TimelineVisibility,
    pub directory_open: bool,
    pub hide_dividers: bool,
    pub fit_window_to_video: bool,
    pub music_fit_window: bool,
    /// Floating dock max width: `Some(0.0)` = full-width, `Some(420.0..=1600.0)` = custom cap, `None` = default.
    pub floating_dock_max_width: Option<f32>,
    /// Outer margin around floating/hover dock clamped to `0.0..=48.0`.
    pub dock_margin: Option<f32>,
}

impl EffectiveShellConfig {
    /// Returns the shell layout for a frame + dock pair with no theme appearance applied.
    pub const fn preset(frame: WindowFrame, dock_style: DockStyle) -> Self {
        let frameless = matches!(frame, WindowFrame::Frameless);
        Self {
            frame,
            dock_style,
            timeline_visibility: TimelineVisibility::Auto,
            directory_open: false,
            hide_dividers: frameless,
            fit_window_to_video: false,
            music_fit_window: false,
            floating_dock_max_width: None,
            dock_margin: None,
        }
    }

    /// Resolves the shell from user settings plus the active theme's appearance hints.
    pub fn resolve(settings: &Settings, theme: Option<&UiThemeSpec>) -> Self {
        Self::resolve_from_hints(settings, theme.and_then(|t| t.shell.as_ref()))
    }

    pub(crate) fn resolve_from_hints(
        settings: &Settings,
        shell: Option<&iris_api::UiShellSpec>,
    ) -> Self {
        let mut cfg = Self::preset(settings.window_frame, settings.dock_style);
        cfg.timeline_visibility = settings.timeline_visibility;
        cfg.directory_open = settings.directory_open;
        cfg.fit_window_to_video = settings.fit_window_to_video == FitWindowToVideoPreference::On;
        cfg.music_fit_window = settings.music_fit_window;
        if let Some(shell) = shell {
            if let Some(hide_dividers) = shell.hide_dividers {
                cfg.hide_dividers = hide_dividers;
            }
            cfg.floating_dock_max_width = shell
                .floating_dock_max_width
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| {
                    if v == 0.0 {
                        0.0
                    } else {
                        v.clamp(420.0, 1600.0)
                    }
                });
            cfg.dock_margin = shell
                .dock_margin
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 48.0));
        }
        cfg
    }
}

/// Combined outcome of the `ResetAppearance` emergency shortcut (`⌘⌥⇧R` / `Ctrl+Alt+Shift+R`).
#[derive(Debug)]
pub struct ResetAppearanceOutcome {
    pub cleared_sidebar_plugins: Vec<String>,
    pub plugin_outcome: PluginBatchOutcome,
    pub workbench: WorkbenchDomainChanges,
}

impl<S> AppModel<S> {
    /// Returns the currently active plugin theme specification, if a granted & enabled plugin
    /// theme is selected and active (always `None` in Safe Mode).
    pub fn active_plugin_theme(&self) -> Option<UiThemeSpec> {
        if self.is_safe_mode() {
            return None;
        }
        self.plugins.active_theme()
    }

    /// Returns the currently active plugin theme paired with its owning installation
    /// identity and reload generation (always `None` in Safe Mode).
    pub fn active_plugin_theme_with_identity(&self) -> Option<iris_plugin_host::ActivePluginTheme> {
        if self.is_safe_mode() {
            return None;
        }
        self.plugins.active_theme_with_identity()
    }

    /// Returns the explicit structural layout direction declared by the active plugin
    /// theme (`None` in Safe Mode or when unset).
    pub fn active_plugin_theme_direction(&self) -> Option<iris_api::LayoutDirection> {
        if self.is_safe_mode() {
            return None;
        }
        self.plugins
            .active_theme_summary()
            .and_then(|summary| summary.direction)
    }

    /// Returns the display name of the active plugin theme when one is currently active
    /// (always `None` in Safe Mode).
    pub fn active_plugin_theme_name(&self) -> Option<String> {
        if self.is_safe_mode() {
            return None;
        }
        self.plugins
            .active_theme_display_name(&self.workbench.settings.theme_id)
    }

    /// Single authoritative resolution of the active window shell configuration.
    ///
    /// Skips plugin theme hints in Safe Mode, and applies a window-local custom workbench
    /// `frame_override` ONLY to this window's [`EffectiveShellConfig`] without ever
    /// mutating persisted `settings.window_frame`.
    pub fn effective_shell_config(&self) -> EffectiveShellConfig {
        let theme_shell = (!self.is_safe_mode())
            .then(|| {
                self.plugins
                    .active_theme_summary()
                    .and_then(|t| t.shell.as_ref())
            })
            .flatten();
        let mut cfg =
            EffectiveShellConfig::resolve_from_hints(&self.workbench.settings, theme_shell);
        if let Some(frame) = self
            .custom_workbench
            .as_ref()
            .and_then(|wb| wb.frame_override)
        {
            cfg.frame = frame;
            if matches!(frame, WindowFrame::Frameless) {
                cfg.hide_dividers = true;
            }
        }
        cfg
    }

    /// Returns this window's active custom workbench state, if any (strictly window-local).
    pub fn active_custom_workbench(&self) -> Option<&ActiveCustomWorkbench> {
        self.custom_workbench.as_ref()
    }

    /// Mutable access to this window's active custom workbench state (dial, button, pages).
    pub fn active_custom_workbench_mut(&mut self) -> Option<&mut ActiveCustomWorkbench> {
        self.custom_workbench.as_mut()
    }

    /// Returns the non-blocking fault notice from the most recent custom workbench fallback, if any.
    pub fn last_workbench_fault_notice(&self) -> Option<&str> {
        self.last_workbench_fault_notice.as_deref()
    }

    /// Clears the last custom workbench fault notice after the UI acknowledges or dismisses it.
    pub fn clear_workbench_fault_notice(&mut self) {
        self.last_workbench_fault_notice = None;
    }

    /// Builds a host-derived, localized consent prompt from `plugin_id`'s validated
    /// workbench bundle (`DerivedWorkbenchScope`) and granted permissions.
    pub fn workbench_consent_prompt(&self, plugin_id: &str) -> Option<WorkbenchConsentPrompt> {
        if self.is_safe_mode() {
            return None;
        }
        let info = self.plugins.list().iter().find(|p| p.id == plugin_id)?;
        if !info.enabled
            || matches!(
                info.status,
                PluginStatus::Disabled | PluginStatus::Failed(_) | PluginStatus::FaultSuspended
            )
        {
            return None;
        }
        let manifest = info
            .binding
            .as_ref()
            .map(|b| b.manifest.as_ref())
            .or(info.manifest.as_deref())?;
        manifest.workbench.as_ref()?;
        let bundle = self.plugins.workbench_bundle(plugin_id)?;
        build_workbench_consent_prompt(info, manifest, &bundle, self.active_locale)
    }

    fn resolve_bundle_locale_tag(
        &self,
        bundle: &iris_plugin_host::ValidatedWorkbenchBundle,
    ) -> String {
        let explicit = match self.workbench.settings.locale {
            AppLocale::System => None,
            AppLocale::ZhHans => Some("zh-Hans"),
            AppLocale::En => Some("en"),
        };
        let sys_slice: Vec<&str> = self.system_locale_tag.as_deref().into_iter().collect();
        bundle
            .resolve_locale_tag(explicit, &sys_slice)
            .unwrap_or_else(|| match self.active_locale {
                UiLocale::ZhHans => "zh-Hans".to_owned(),
                UiLocale::En => "en".to_owned(),
            })
    }

    pub(super) fn refresh_custom_workbench_locale(&mut self) {
        let next_locale = self
            .custom_workbench
            .as_ref()
            .map(|wb| self.resolve_bundle_locale_tag(&wb.bundle));
        if let (Some(wb), Some(loc)) = (self.custom_workbench.as_mut(), next_locale) {
            wb.active_locale = loc;
        }
    }
}

impl<S: SessionPort> AppModel<S> {
    /// Switches THIS window only into `plugin_id`'s custom workbench (NEVER mutates
    /// `settings.window_frame`, `disabled_plugins`, `PresetRuntime`, or sibling windows).
    ///
    /// Saves `current_normal_window_size` into `pre_enter_normal_size` ONCE on entry
    /// (preserving the original normal size when switching directly between custom workbenches).
    pub fn select_custom_workbench(
        &mut self,
        plugin_id: &str,
        current_normal_window_size: Option<(u32, u32)>,
        approved_prompt: Option<&WorkbenchConsentPrompt>,
    ) -> Result<WorkbenchEnterOutcome, String> {
        if self.is_safe_mode() {
            return Err(self
                .active_locale
                .pick(
                    "安全模式下不可启用插件自定义工作台",
                    "Custom plugin workbenches are disabled in Safe Mode",
                )
                .to_owned());
        }
        let info = self
            .plugins
            .list()
            .iter()
            .find(|p| p.id == plugin_id)
            .ok_or_else(|| {
                self.active_locale
                    .pick("未找到该插件工作台", "Plugin workbench not found")
                    .to_owned()
            })?;
        if !info.enabled
            || matches!(
                info.status,
                PluginStatus::Disabled | PluginStatus::Failed(_) | PluginStatus::FaultSuspended
            )
        {
            return Err(self
                .active_locale
                .pick(
                    "该插件当前未启用或处于异常状态，无法打开工作台",
                    "This plugin is disabled or unavailable; cannot open workbench",
                )
                .to_owned());
        }
        let manifest = info
            .binding
            .as_ref()
            .map(|b| b.manifest.as_ref())
            .or(info.manifest.as_deref())
            .ok_or_else(|| {
                self.active_locale
                    .pick("插件清单不可用", "Plugin manifest unavailable")
                    .to_owned()
            })?;
        let spec = manifest.workbench.clone().ok_or_else(|| {
            self.active_locale
                .pick(
                    "该插件未声明自定义工作台",
                    "This plugin does not declare a custom workbench",
                )
                .to_owned()
        })?;
        let bundle = self.plugins.workbench_bundle(plugin_id).ok_or_else(|| {
            self.active_locale
                .pick(
                    "插件工作台视图校验未通过或资源缺失",
                    "Plugin workbench bundle is unavailable or invalid",
                )
                .to_owned()
        })?;
        let installed = info
            .binding
            .as_ref()
            .filter(|b| b.is_live())
            .map(|b| &b.installed)
            .or(info.installed.as_ref())
            .ok_or_else(|| {
                self.active_locale
                    .pick(
                        "插件安装记录不可用",
                        "Plugin installation record unavailable",
                    )
                    .to_owned()
            })?;
        let installation_id = installed.installation_id.clone();
        let content_digest = installed.digest;

        // The same plugin ID can be replaced or reinstalled while a consent
        // dialog is open. Only approve the exact package the user reviewed.
        let identity = (installation_id.clone(), content_digest);
        if self.approved_custom_workbenches.get(plugin_id) != Some(&identity) {
            let prompt =
                build_workbench_consent_prompt(info, manifest, &bundle, self.active_locale)
                    .ok_or_else(|| {
                        self.active_locale
                            .pick(
                                "无法生成工作台权限说明",
                                "Unable to build workbench consent summary",
                            )
                            .to_owned()
                    })?;
            if approved_prompt != Some(&prompt) {
                return Ok(WorkbenchEnterOutcome::ConsentRequired(Box::new(prompt)));
            }
        }

        // Reserve the new instance before revoking the current one.
        let workbench_instance_id = self
            .plugins
            .open_workbench_instance()
            .map_err(|code| crate::i18n::error_code_label(self.active_locale, code).to_owned())?;
        self.approved_custom_workbenches
            .insert(plugin_id.to_owned(), identity);

        // Preserve pre-enter normal window size ONCE across workbench-to-workbench switches.
        let mut closed_auxiliary = Vec::new();
        let preserved_normal_size = if let Some(prev) = self.custom_workbench.take() {
            self.set_audio_analysis_mode(iris_core::player::AudioAnalysisMode::Off);
            if self
                .plugins
                .close_catalog_visits(self.playback.session_mut())
            {
                self.finish_cancelled_opening_group();
            }
            closed_auxiliary = prev.open_auxiliary_targets();
            self.plugins
                .close_workbench_instance(prev.workbench_instance_id);
            let _ = self.plugins.release_plugin_ui(&prev.plugin_id);
            prev.pre_enter_normal_size.or(current_normal_window_size)
        } else {
            current_normal_window_size
        };

        let frame_override = spec
            .window
            .as_ref()
            .and_then(|w| w.frame)
            .map(ActiveCustomWorkbench::map_window_frame);
        let initial_size = spec
            .window
            .as_ref()
            .and_then(|w| w.initial_size)
            .map(|[w, h]| (w, h));
        let active_locale = self.resolve_bundle_locale_tag(&bundle);
        let pages = bundle
            .main_view
            .as_ref()
            .map(|view| WorkbenchPages::from_view(&view.root))
            .unwrap_or_default();
        self.pending_workbench_exit = None;
        self.custom_workbench = Some(ActiveCustomWorkbench {
            plugin_id: plugin_id.to_owned(),
            installation_id,
            content_digest,
            workbench_instance_id,
            spec,
            bundle,
            pre_enter_normal_size: preserved_normal_size,
            initial_size_applied: initial_size.is_some(),
            frame_override,
            active_locale,
            pages,
            auxiliary_open: BTreeSet::new(),
            range: WorkbenchRangeState::default(),
            button: WorkbenchButtonState::default(),
        });
        self.last_workbench_fault_notice = None;
        Ok(WorkbenchEnterOutcome::Entered {
            workbench_instance_id,
            initial_size,
            frame_override,
            closed_auxiliary,
        })
    }

    /// Exits this window's active custom workbench back to the default host UI, closing all
    /// child auxiliary targets, revoking the workbench instance ID, clearing `frame_override`,
    /// and returning `pre_enter_normal_size` while keeping playback, queue, tracks, and all
    /// shared user settings untouched.
    pub fn exit_custom_workbench(
        &mut self,
        reason: WorkbenchExitReason,
    ) -> Option<WorkbenchExitOutcome> {
        self.pending_workbench_exit = None;
        let mut wb = self.custom_workbench.take()?;
        self.set_audio_analysis_mode(iris_core::player::AudioAnalysisMode::Off);
        if self
            .plugins
            .close_catalog_visits(self.playback.session_mut())
        {
            self.finish_cancelled_opening_group();
        }
        wb.cancel_interactions(DialCancelReason::TargetReplaced);
        let closed_auxiliary = wb.open_auxiliary_targets();
        wb.auxiliary_open.clear();
        self.plugins
            .close_workbench_instance(wb.workbench_instance_id);
        let _ = self.plugins.release_plugin_ui(&wb.plugin_id);
        let fault_notice = match reason {
            WorkbenchExitReason::FatalFault(detail) => {
                let plugin_name = self.plugins.display_name(&wb.plugin_id);
                let msg = match self.active_locale {
                    UiLocale::ZhHans => {
                        format!("工作台「{plugin_name}」发生异常，已自动回退到默认界面 · {detail}")
                    }
                    UiLocale::En => {
                        format!(
                            "Workbench \"{plugin_name}\" encountered a fault and fell back to default UI · {detail}"
                        )
                    }
                };
                self.last_workbench_fault_notice = Some(msg.clone());
                Some(msg)
            }
            _ => None,
        };
        Some(WorkbenchExitOutcome {
            exited_plugin_id: wb.plugin_id,
            closed_workbench_instance_id: wb.workbench_instance_id,
            closed_auxiliary,
            restore_normal_size: wb.pre_enter_normal_size,
            fault_notice,
        })
    }

    /// Immediately exits the active custom workbench on a fatal fault, recording a non-blocking
    /// fault notice and returning the restoration delta.
    pub fn fallback_custom_workbench_on_fault(
        &mut self,
        reason: impl Into<String>,
    ) -> Option<WorkbenchExitOutcome> {
        self.exit_custom_workbench(WorkbenchExitReason::FatalFault(reason.into()))
    }

    /// Exits the active custom workbench and preserves its [`WorkbenchExitOutcome`] so the
    /// next [`Self::reconcile_custom_workbench`] call delivers `closed_auxiliary` and
    /// `restore_normal_size` to the host shell instead of discarding them.
    pub(super) fn exit_and_stash_custom_workbench(&mut self, reason: WorkbenchExitReason) {
        if let Some(exit) = self.exit_custom_workbench(reason) {
            self.pending_workbench_exit = Some(exit);
        }
    }

    /// Keep the validated layout independent of optional guest decoration.
    /// Disabled, suspended or replaced installations lose the entire workbench.
    pub fn reconcile_custom_workbench(&mut self) -> Option<WorkbenchExitOutcome> {
        if let Some(pending) = self.pending_workbench_exit.take() {
            return Some(pending);
        }
        let wb = self.custom_workbench.as_mut()?;
        let plugin_id = &wb.plugin_id;
        let Some(info) = self.plugins.list().iter().find(|p| &p.id == plugin_id) else {
            return self.exit_custom_workbench(WorkbenchExitReason::PluginUninstalled);
        };
        if !info.enabled {
            return self.exit_custom_workbench(WorkbenchExitReason::PluginDisabled);
        }
        let installed = info
            .binding
            .as_ref()
            .filter(|b| b.is_live())
            .map(|b| &b.installed)
            .or(info.installed.as_ref());
        let identity_changed = installed.is_none_or(|ins| {
            ins.installation_id != wb.installation_id || ins.digest != wb.content_digest
        });
        if identity_changed {
            let reason = self
                .active_locale
                .pick(
                    "插件已更新或重新安装，需要重新打开工作台",
                    "Plugin was updated or reinstalled; reopen workbench",
                )
                .to_owned();
            return self.fallback_custom_workbench_on_fault(reason);
        }
        match info.status {
            PluginStatus::FaultSuspended => {
                let reason = self
                    .active_locale
                    .pick("插件因异常已暂停", "Plugin was suspended after fault")
                    .to_owned();
                return self.fallback_custom_workbench_on_fault(reason);
            }
            PluginStatus::Failed(_) if !wb.bundle.derived_scope.region_ids.is_empty() => {
                // The host blocks further guest calls. Drop dynamic nodes so the
                // same approved controls render with the static region fallback.
                return None;
            }
            PluginStatus::Failed(code) => {
                let reason = crate::i18n::error_code_label(self.active_locale, code).to_owned();
                return self.fallback_custom_workbench_on_fault(reason);
            }
            _ => {}
        }
        None
    }
}

impl<S> AppModel<S> {
    /// Opens or focuses a declared auxiliary window for this window's active custom workbench.
    /// Enforces at most 1 instance per `(window, target_id)` and the per-window budget.
    pub fn open_auxiliary_window(&mut self, target_id: &str) -> AuxiliaryAction {
        let Some(wb) = self.custom_workbench.as_mut() else {
            return AuxiliaryAction::NoActiveWorkbench;
        };
        wb.open_auxiliary_window(target_id)
    }

    /// Closes a tracked auxiliary window target for this window's active custom workbench.
    pub fn close_auxiliary_window(&mut self, target_id: &str) -> bool {
        self.custom_workbench
            .as_mut()
            .is_some_and(|wb| wb.close_auxiliary_window(target_id))
    }

    /// Lists currently open auxiliary window target IDs belonging to this window's custom workbench.
    pub fn open_auxiliary_targets(&self) -> Vec<String> {
        self.custom_workbench
            .as_ref()
            .map_or_else(Vec::new, ActiveCustomWorkbench::open_auxiliary_targets)
    }

    /// Records a manual host window resize while inside a custom workbench.
    ///
    /// By contract (06§4), manually resizing inside a custom mini workbench NEVER overwrites
    /// `pre_enter_normal_size` and NEVER writes `settings.window_width/height`.
    pub fn note_custom_workbench_resized(&mut self, _new_size: (u32, u32)) {
        // Intentionally preserves `pre_enter_normal_size` and `settings.window_width/height`.
    }

    /// Updates persisted `settings.fit_window_to_video` cleanly.
    pub fn set_fit_window_to_video(
        &mut self,
        pref: FitWindowToVideoPreference,
    ) -> WorkbenchDomainChanges {
        self.workbench.set_fit_window_to_video(pref)
    }

    /// Updates persisted `settings.open_window_size` cleanly.
    pub fn set_open_window_size(&mut self, size: OpenWindowSize) -> WorkbenchDomainChanges {
        self.workbench.set_open_window_size(size)
    }

    /// Returns `true` when the active workspace preset explicitly owns window dimensions.
    pub fn preset_owns_window_size(&self) -> bool {
        self.workbench.preset_owns_window_size()
    }

    /// Updates persisted `settings.music_fit_window` cleanly.
    pub fn set_music_fit_window(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        self.workbench.set_music_fit_window(enabled)
    }

    /// Returns the active OSD anchor directly from user settings (single source of truth).
    pub fn effective_osd_anchor(&self) -> OsdAnchor {
        self.workbench.settings.osd_anchor
    }

    /// Updates persisted `settings.window_frame`.
    pub fn set_window_frame(&mut self, frame: WindowFrame) -> WorkbenchDomainChanges {
        self.workbench.set_window_frame(frame)
    }

    /// Updates persisted `settings.dock_style`.
    pub fn set_dock_style(&mut self, style: DockStyle) -> WorkbenchDomainChanges {
        self.workbench.set_dock_style(style)
    }

    /// Updates persisted `settings.timeline_visibility`.
    pub fn set_timeline_visibility(
        &mut self,
        visibility: iris_core::settings::TimelineVisibility,
    ) -> WorkbenchDomainChanges {
        self.workbench.set_timeline_visibility(visibility)
    }

    /// Updates persisted `settings.timeline_curve`.
    pub fn set_timeline_curve(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        self.workbench.set_timeline_curve(enabled)
    }

    /// Updates persisted `settings.dock_precision_controls`.
    pub fn set_dock_precision_controls(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        self.workbench.set_dock_precision_controls(enabled)
    }

    /// Atomically updates persisted `settings.window_frame` and `settings.dock_style`.
    pub fn set_window_layout(
        &mut self,
        frame: WindowFrame,
        style: DockStyle,
    ) -> WorkbenchDomainChanges {
        self.workbench.set_window_layout(frame, style)
    }

    /// Validates and selects `theme_id` (built-in or `"plugin:<id>"`).
    ///
    /// Propagates `Err(ThemeSelectError { code: ErrorCode::Denied, .. })` when a plugin lacks
    /// `Capability::UiTheme`, rejecting the switch while preserving the previous `theme_id`.
    pub fn set_theme_id(
        &mut self,
        theme_id: &str,
    ) -> Result<WorkbenchDomainChanges, ThemeSelectError> {
        let clean = theme_id.trim();
        let next = if clean.is_empty() { "graphite" } else { clean };
        self.plugins
            .select_theme(next)
            .map_err(|code| ThemeSelectError {
                code,
                message: crate::i18n::theme_select_error_label(self.active_locale, code),
            })?;
        Ok(self.workbench.set_theme_id(next))
    }

    /// Validates `settings.theme_id` against `self.plugins.select_theme` and falls back to
    /// `baseline.theme_id` (when preset-owned or `preserve_baseline`) or `"graphite"`.
    /// Returns `(active_plugin_theme_spec, fell_back)`.
    pub(super) fn reconcile_selected_theme(
        &mut self,
        preserve_baseline: bool,
    ) -> (Option<UiThemeSpec>, bool) {
        let theme_id = self.workbench.settings.theme_id.clone();
        match self.plugins.select_theme(&theme_id) {
            Ok(spec) => (spec, false),
            Err(err) => {
                log::warn!(
                    "active theme `{theme_id}` rejected by plugin host ({err:?}); falling back"
                );
                if preserve_baseline
                    || self
                        .workbench
                        .preset_rt
                        .owns_theme(&self.workbench.settings)
                {
                    let base = self.workbench.baseline_settings().theme_id.clone();
                    if base != theme_id
                        && let Ok(base_spec) = self.plugins.select_theme(&base)
                    {
                        self.workbench.fallback_rejected_preset_theme(&base);
                        return (base_spec, true);
                    }
                    let _ = self.plugins.select_theme("graphite");
                    self.workbench.fallback_rejected_preset_theme("graphite");
                } else {
                    let _ = self.plugins.select_theme("graphite");
                    let _ = self.workbench.set_theme_id("graphite");
                }
                (None, true)
            }
        }
    }

    /// Synchronizes the active plugin theme with `settings.theme_id` and returns
    /// `(theme_id, plugin_theme_spec, ui_size)` for resolving UI `ThemeTokens`.
    ///
    /// If a persisted `"plugin:<id>"` theme is rejected by permissions or validation, falls back
    /// cleanly to `"graphite"` instead of silently swallowing the error.
    pub fn select_active_theme(
        &mut self,
    ) -> (String, Option<UiThemeSpec>, iris_core::settings::UiSize) {
        let (theme_id, plugin_theme, ui_size) = self.select_active_theme_with_identity();
        (theme_id, plugin_theme.map(|t| t.spec), ui_size)
    }

    /// Synchronizes the active plugin theme with `settings.theme_id` and returns
    /// `(theme_id, active_plugin_theme_with_identity, ui_size)` so presentation shells
    /// can scope bundled custom font assets strictly per `(plugin_id, digest, generation)`.
    pub fn select_active_theme_with_identity(
        &mut self,
    ) -> (
        String,
        Option<iris_plugin_host::ActivePluginTheme>,
        iris_core::settings::UiSize,
    ) {
        let theme_id = self.workbench.settings.theme_id.clone();
        if self.is_safe_mode() {
            // In Safe Mode, never apply plugin themes AND never overwrite the user's persisted
            // `settings.theme_id` on disk.
            let effective = if theme_id.starts_with("plugin:") {
                "graphite".to_owned()
            } else {
                theme_id
            };
            return (effective, None, self.workbench.settings.ui_size);
        }
        let _ = self.reconcile_selected_theme(false);
        (
            self.workbench.settings.theme_id.clone(),
            self.plugins.active_theme_with_identity(),
            self.workbench.settings.ui_size,
        )
    }

    /// Lists enabled plugins that BOTH declare a theme AND hold an active `Capability::UiTheme` grant.
    pub fn selectable_plugin_themes(&self) -> Vec<PluginThemeOption> {
        self.plugins.selectable_plugin_themes()
    }

    /// Returns the explicit theme grant/activation status of `plugin_id`.
    pub fn plugin_theme_status(&self, plugin_id: &str) -> PluginThemeStatus {
        self.plugins
            .plugin_theme_status(plugin_id, &self.workbench.settings.theme_id)
    }

    pub fn write_blocked_configs(&self) -> Vec<&'static str> {
        let mut blocked = self.workbench.write_blocked_configs();
        if self.catalog.locations().is_write_blocked() {
            blocked.push("locations.json");
        }
        if self.catalog.is_queue_write_blocked() {
            blocked.push("queue.json");
        }
        if self.catalog.store().is_records_write_blocked() {
            blocked.push("records.tsv");
        }
        if self.catalog.store().is_recent_write_blocked() {
            blocked.push("recent.tsv");
        }
        blocked
    }

    /// Exports selected user configuration sections into a portable UTF-8 JSON backup bundle.
    pub fn export_profile_bundle_json(
        &self,
        app_version: &str,
        selection: BackupSelection,
    ) -> Result<String, BackupError> {
        if selection.bookmarks && self.catalog.locations().is_write_blocked() {
            return Err(BackupError::WriteBlocked(vec!["locations.json"]));
        }
        self.workbench
            .export_profile_bundle_json(app_version, selection, self.catalog.bookmarks())
    }

    /// The plugin whose active preset took the whole sidebar (`layout.exclusive_sidebar`).
    /// While set, only that plugin's panel, toolbar buttons and status badges are shown.
    pub fn exclusive_sidebar_plugin(&self) -> Option<&str> {
        let plugin_id =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)?;
        self.plugins
            .preset_claims_sidebar(plugin_id)
            .then_some(plugin_id)
    }

    /// Whether `plugin_id`'s panel, toolbar buttons and status badges are shown right now.
    pub fn plugin_surface_visible(&self, plugin_id: &str) -> bool {
        self.exclusive_sidebar_plugin()
            .is_none_or(|owner| owner == plugin_id)
    }

    /// The sidebar page on screen. An exclusive plugin preset keeps both pages; it only
    /// locks the root of `Browse` to its plugin.
    pub fn sidebar_mode(&self) -> SidebarMode {
        self.catalog.sidebar_mode()
    }

    pub fn set_sidebar_mode(&mut self, mode: SidebarMode) {
        self.catalog.set_sidebar_mode(mode);
    }

    pub fn cycle_sidebar_mode(&mut self) -> SidebarMode {
        self.catalog.cycle_sidebar_mode()
    }

    /// True when media is currently loaded or loading in this window.
    pub fn has_active_media(&self) -> bool
    where
        S: SessionPort,
    {
        self.playback.pending_path().is_some()
            || self.playback.session().current().is_some()
            || self.playback.session().current_media_uri().is_some()
    }

    /// Applies the default sidebar page rule when opening the sidebar without an explicit
    /// user or preset page choice: `Playlist` when media is loaded/loading, else `Browse`.
    pub fn apply_default_sidebar_mode_on_open(&mut self) -> SidebarMode
    where
        S: SessionPort,
    {
        let has_media = self.has_active_media();
        self.catalog.apply_default_sidebar_mode_on_open(has_media)
    }

    fn reconcile_auto_update_mode(
        &mut self,
        prev_mode: AutoUpdateMode,
        mode: AutoUpdateMode,
        now: Instant,
    ) -> bool {
        match mode {
            AutoUpdateMode::Off => self.updater.cancel_and_reset(),
            AutoUpdateMode::AutoDownload if prev_mode != AutoUpdateMode::AutoDownload => {
                if !self.updater.download_available() {
                    let _ = self.updater.check_for_updates(false, mode, now);
                }
                false
            }
            AutoUpdateMode::NotifyOnly if prev_mode != AutoUpdateMode::NotifyOnly => {
                let _ = self.updater.check_for_updates(false, mode, now);
                false
            }
            _ => false,
        }
    }

    pub fn telemetry_policy(&self) -> TelemetryPolicy {
        let settings = self.settings();
        if !settings.telemetry_enabled
            || settings.privacy_mode
            || self.is_safe_mode()
            || self.workbench.is_settings_write_blocked()
            || self.workbench.settings_save_pending()
        {
            TelemetryPolicy::Off
        } else if settings.telemetry_errors {
            TelemetryPolicy::Diagnostics
        } else {
            TelemetryPolicy::Activity
        }
    }

    pub fn set_telemetry_enabled(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        self.workbench
            .commit_settings_edit(PersistMode::Immediate, |s| s.telemetry_enabled = enabled)
    }

    pub fn set_telemetry_errors(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        self.workbench
            .commit_settings_edit(PersistMode::Immediate, |s| s.telemetry_errors = enabled)
    }

    pub fn set_auto_update_mode(
        &mut self,
        mode: AutoUpdateMode,
        now: Instant,
    ) -> Option<WorkbenchDomainChanges> {
        let prev_mode = self.workbench.settings.auto_update;
        let mut changes = self.workbench.set_auto_update_mode(mode);
        if self.reconcile_auto_update_mode(prev_mode, mode, now) && changes.is_none() {
            changes = Some(WorkbenchDomainChanges::changed());
        }
        changes
    }
}

impl<S: SessionPort> AppModel<S> {
    /// Identifies the privacy interval of an asynchronous file picker or import.
    pub fn privacy_epoch(&self) -> u64 {
        self.privacy_epoch
    }

    pub(super) fn sync_privacy(&mut self) {
        self.playback
            .set_privacy_mode(self.workbench.settings.privacy_mode);
        if self
            .catalog
            .sync_queue_privacy(self.workbench.settings.privacy_mode)
        {
            self.privacy_epoch = self.privacy_epoch.wrapping_add(1);
            self.set_audio_analysis_mode(iris_core::player::AudioAnalysisMode::Off);
            self.plugins
                .on_privacy_changed(self.playback.session(), &self.workbench.settings);
            self.photo_edits = Default::default();
            self.set_photo_filter(Default::default());
            self.cancel_in_flight_media_loads();
            if self.catalog.invalidate_capture_sort() {
                self.rebuild_directory_rows();
            }
            // A private video's folder stays private until another public open.
            self.playback.forget_folder_skip();
            if !self.is_queue_active_for_current() {
                self.queue_pause_after_each = false;
            }
        }
    }

    pub fn set_privacy_mode(&mut self, enabled: bool) -> WorkbenchDomainChanges {
        let changes = self.workbench.set_privacy_mode(enabled);
        self.sync_privacy();
        changes
    }

    pub fn toggle_privacy_mode(&mut self) -> (bool, WorkbenchDomainChanges) {
        let enabled = !self.workbench.settings.privacy_mode;
        (enabled, self.set_privacy_mode(enabled))
    }

    pub fn set_on_eof(&mut self, val: OnEof) -> WorkbenchDomainChanges {
        if !val.is_loop_file() {
            self.last_non_loop_on_eof = val;
        }
        if self.workbench.settings.on_eof != val {
            self.catalog.invalidate_playlist_rows();
        }
        let changes = self.workbench.set_on_eof(val);
        self.playback.session_mut().set_on_eof_loop(val);
        changes
    }

    pub fn set_hwdec(&mut self, val: Hwdec) -> WorkbenchDomainChanges {
        let changes = self.workbench.set_hwdec(val);
        self.playback.session_mut().set_hwdec(val);
        changes
    }

    pub fn set_sub_lang(&mut self, val: SubLang) -> WorkbenchDomainChanges {
        let changes = self.workbench.set_sub_lang(val);
        self.playback.session_mut().set_sub_lang(val);
        changes
    }

    /// Whether the host shows the subtitle text itself, so mpv must not draw it.
    pub fn withhold_subtitles(&mut self, withheld: bool) {
        self.playback.session_mut().withhold_subtitles(withheld);
    }

    pub fn step_sub_scale(&mut self, delta: f64) -> WorkbenchDomainChanges {
        let (scale, changes) = self.workbench.step_sub_scale(delta);
        self.playback.session_mut().set_sub_scale(scale);
        changes
    }

    pub fn reset_sub_scale(&mut self) -> WorkbenchDomainChanges {
        let (scale, changes) = self.workbench.reset_sub_scale();
        self.playback.session_mut().set_sub_scale(scale);
        changes
    }

    pub fn set_audio_device(
        &mut self,
        dev_name: String,
    ) -> (PlaybackActionOutcome, WorkbenchDomainChanges) {
        let changes = self.workbench.set_audio_device(dev_name.clone());
        let playback_out = self
            .playback
            .execute_command(Command::SetAudioDevice(dev_name));
        (playback_out, changes)
    }

    /// Reconciles live plugin enablement against `disabled_plugins`, releasing automation
    /// ownership and stashing any custom workbench exit for newly disabled plugins.
    pub(super) fn reconcile_plugin_enablement_delta(
        &mut self,
        disabled_plugins: &[String],
        now: Instant,
    ) -> (Vec<(String, bool)>, Vec<String>, PluginBatchOutcome) {
        let toggles: Vec<(String, bool)> = self
            .plugins
            .list()
            .iter()
            .filter_map(|p| {
                let want_enabled = !disabled_plugins.iter().any(|d| d == &p.id);
                (p.enabled != want_enabled).then(|| (p.id.clone(), want_enabled))
            })
            .collect();
        let mut cleared_sidebar_plugins = Vec::new();
        let mut out = PluginBatchOutcome::default();
        for (pid, want_enabled) in &toggles {
            if !*want_enabled {
                cleared_sidebar_plugins.push(pid.clone());
                self.playback.release_automation_owner(pid);
                if self
                    .custom_workbench
                    .as_ref()
                    .is_some_and(|wb| wb.plugin_id == *pid)
                {
                    self.exit_and_stash_custom_workbench(WorkbenchExitReason::PluginDisabled);
                }
            }
            let step_out = self.with_plugin_ctx(|ctrl, ctx| {
                ctrl.toggle_plugin_enabled(ctx, pid, *want_enabled, now)
            });
            out.merge(step_out);
        }
        (toggles, cleared_sidebar_plugins, out)
    }

    /// Guardrail #3: exits any active plugin preset, reverts non-appearance preset overrides
    /// back to personal baseline (so they are never baked into `settings.conf`), disables all
    /// active `UiTheme` plugins, dismisses plugin modals, clears active plugin theme selection,
    /// restores Graphite appearance + `"default"` preset, and pushes restored settings to playback.
    pub fn reset_appearance(&mut self, now: Instant) -> ResetAppearanceOutcome {
        self.exit_and_stash_custom_workbench(WorkbenchExitReason::ResetAppearance);
        let mut plugin_outcome = PluginBatchOutcome::default();
        if let Some(pid) =
            iris_core::preset::parse_plugin_preset_id(&self.workbench.settings.active_preset)
        {
            let pid = pid.to_owned();
            let out =
                self.with_plugin_ctx(|ctrl, ctx| ctrl.send_preset_deactivated(ctx, &pid, now));
            plugin_outcome.merge(out);
        }
        self.plugins.clear_deferred_preset_activation();
        // Revert untouched preset-owned fields BEFORE disabling offending theme plugins so
        // non-appearance overrides (`window_size`, `seek_step`, `sub_scale`, `on_eof`, etc.)
        // are restored to the user's clean baseline while emergency plugin disables still win.
        let reverted_tr = self.workbench.revert_active_preset_for_appearance_reset();
        let plugins = &mut self.plugins;
        let player = self.playback.session_mut();
        let settings = &mut self.workbench.settings;
        let (cleared_sidebar_plugins, reset_out) =
            self.catalog.with_plugin_parts(|store, active_source| {
                plugins.reset_theme_plugins_and_modals(player, store, settings, active_source, now)
            });
        plugin_outcome.merge(reset_out);
        let workbench = self
            .workbench
            .finish_appearance_reset(Some(reverted_tr.clone()));
        for err in self.apply_preset_playback(&reverted_tr) {
            log::warn!("restoring preset playback settings failed: {err:#}");
        }
        if reverted_tr.restore_local_source && !self.catalog.active_source().is_local() {
            plugin_outcome.merge(self.browse_local_source());
        }
        if let Some(mode) = reverted_tr.sidebar_mode {
            self.set_sidebar_mode(mode);
        }
        self.reconcile_automation_owners();
        self.reconcile_plugin_outcome(&mut plugin_outcome);
        ResetAppearanceOutcome {
            cleared_sidebar_plugins,
            plugin_outcome,
            workbench,
        }
    }

    /// Validates all selected configuration sections before restoring them from a portable backup
    /// bundle, reconciling playback settings, locale, catalog sort order, plugin enablement,
    /// auto-update policy, plugin themes, and active workspace preset state.
    pub fn import_profile_bundle_bytes(
        &mut self,
        bytes: &[u8],
        selection: BackupSelection,
        now: Instant,
    ) -> Result<(BackupImportOutcome, PluginBatchOutcome), BackupError> {
        let prev_auto_update = self.workbench.settings.auto_update;
        let prev_active_preset = self.workbench.settings.active_preset.clone();
        let mut outcome = self.workbench.import_profile_bundle_bytes(
            bytes,
            selection,
            self.catalog.locations_mut(),
        )?;
        let plugin_outcome = self.reconcile_reloaded_workbench(
            prev_auto_update,
            &prev_active_preset,
            outcome.settings_changed,
            outcome.presets_changed,
            &mut outcome.workbench,
            now,
        );
        Ok((outcome, plugin_outcome))
    }

    /// Retire a sibling's replaced edits without reacquiring the importer’s lock.
    pub fn retire_imported_edits(&mut self, files: &[PortableProfileFile]) {
        self.catalog.retire_imported_edits(files);
    }

    /// Copies the confirmed files and reloads all affected controllers in memory.
    pub fn import_portable_profile_from(
        &mut self,
        candidate: &PortableImportCandidate,
        now: Instant,
        retire_peer_edits: impl FnOnce(&[PortableProfileFile]),
    ) -> Result<(PortableImportOutcome, PluginBatchOutcome), PortableImportError> {
        // The portable importer retains telemetry choices from the locked file.
        // An unsaved opt-out may exist only in memory. Allow a normal save retry
        // instead of replacing it or latching a permanent file error.
        if self.workbench.settings_save_pending()
            && candidate
                .available_files
                .contains(&PortableProfileFile::Settings)
        {
            return Err(PortableImportError::TargetWriteBlocked(vec![
                PortableProfileFile::Settings.file_name(),
            ]));
        }
        let target_dir = &candidate.target_dir;
        let mut blocked = self.write_blocked_configs();
        if self.catalog.store().is_annotations_write_blocked() {
            blocked.push(PortableProfileFile::Annotations.file_name());
        }

        let report = self
            .catalog
            .copy_portable_profile(candidate, &blocked, retire_peer_edits)
            .inspect_err(|err| {
                self.workbench
                    .block_profile_writes(self.catalog.locations_mut(), err.blocked_targets());
            })?;

        let prev_auto_update = self.workbench.settings.auto_update;
        let prev_active_preset = self.workbench.settings.active_preset.clone();
        let (mut workbench, settings_changed, presets_changed) = self
            .workbench
            .reload_imported_files(target_dir, &report.copied_files);
        let (bookmarks_changed, store_changed, queue_changed) =
            self.catalog.reload_imported_stores(
                target_dir,
                &report.copied_files,
                self.workbench.settings.privacy_mode,
            );
        let folder_skips_changed = report
            .copied_files
            .contains(&PortableProfileFile::FolderSkips);
        if store_changed {
            self.photo_edits.observe(self.catalog.store());
        }
        if store_changed || bookmarks_changed || queue_changed {
            self.rebuild_directory_rows();
        }
        if folder_skips_changed {
            let _ = self.refresh_folder_skip();
        }

        let plugin_outcome = self.reconcile_reloaded_workbench(
            prev_auto_update,
            &prev_active_preset,
            settings_changed,
            presets_changed,
            &mut workbench,
            now,
        );

        Ok((
            PortableImportOutcome {
                report,
                workbench,
                settings_changed,
                bookmarks_changed,
                presets_changed,
                store_changed,
                queue_changed,
                folder_skips_changed,
            },
            plugin_outcome,
        ))
    }

    /// Applies imported `Settings` playback/photo baselines uniformly onto live and idle
    /// [`SessionPort`] instances (`apply_settings`, `photo_background`, `audio_device`,
    /// `volume`, `muted`, `sub_visible`, and `speed`), recording user speed ownership so
    /// stale `speed_before_automation` from a prior rule never clobbers the imported baseline.
    fn apply_imported_session_baseline(&mut self) {
        let idle = !self.playback.session().is_loaded() && !self.has_media_load_pending();
        let active = self.workbench.settings.clone();
        let session_settings = self.session_settings();
        {
            let session = self.playback.session_mut();
            session.apply_settings(&session_settings);
            session.set_initial_photo_background(active.photo_background);
            let _ = session.set_photo_background(active.photo_background);
            let audio_dev = if active.audio_device.is_empty() {
                "auto".to_owned()
            } else {
                active.audio_device.clone()
            };
            let _ = session.execute(Command::SetAudioDevice(audio_dev));
            if let Some(vol) = active.volume {
                let _ = session.execute(Command::SetVolume(vol));
            } else if idle {
                let _ = session.execute(Command::SetVolume(100.0));
            }
            // Apply `SetMute` AFTER `SetVolume` because `SetVolume(> 0)` clears mute.
            let _ = session.execute(Command::SetMute(active.muted));
            let _ = session.execute(Command::SetSubVisibility(active.sub_visible));
        }
        if let Some(speed) = active.speed {
            let _ = self
                .playback
                .session_mut()
                .execute(Command::SetSpeed(speed));
            self.playback
                .record_user_ownership(iris_core::ownership::ControlledStateKey::PlaybackSpeed);
        } else if idle
            || self
                .playback
                .ownership()
                .active_owner(iris_core::ownership::ControlledStateKey::PlaybackSpeed)
                .is_none()
        {
            let _ = self.playback.session_mut().execute(Command::SetSpeed(1.0));
            self.playback
                .record_user_ownership(iris_core::ownership::ControlledStateKey::PlaybackSpeed);
        }
    }

    fn reconcile_reloaded_workbench(
        &mut self,
        prev_auto_update: AutoUpdateMode,
        prev_active_preset: &str,
        settings_changed: bool,
        presets_changed: bool,
        workbench: &mut WorkbenchDomainChanges,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut plugin_outcome = PluginBatchOutcome::default();
        if settings_changed {
            self.sync_privacy();
            self.sync_last_non_loop_on_eof();
            if let Some(old_pid) = iris_core::preset::parse_plugin_preset_id(prev_active_preset) {
                let old_pid = old_pid.to_owned();
                let out = self
                    .with_plugin_ctx(|ctrl, ctx| ctrl.send_preset_deactivated(ctx, &old_pid, now));
                plugin_outcome.merge(out);
            }
            self.plugins.clear_deferred_preset_activation();
            if workbench.locale_changed {
                let tag = self.system_locale_tag.clone();
                let _ = self.set_system_locale_tag(tag);
            }
            let active_settings = self.workbench.settings.clone();
            self.apply_imported_session_baseline();
            if (self.catalog.sort_by(), self.catalog.sort_order())
                != (active_settings.sort_by, active_settings.sort_order)
            {
                let cur_uri = self.playback.session().current_media_uri();
                let cur_local = self.playback.session().current();
                self.catalog.set_sort(
                    active_settings.sort_by,
                    active_settings.sort_order,
                    &self.plugins,
                    cur_uri.as_ref(),
                    cur_local,
                );
            }
            // Reconcile live plugin enablement against restored `settings.disabled_plugins`.
            if !self.is_safe_mode() {
                let (plugin_toggles, _, toggle_out) =
                    self.reconcile_plugin_enablement_delta(&active_settings.disabled_plugins, now);
                plugin_outcome.merge(toggle_out);
                self.reconcile_plugin_outcome(&mut plugin_outcome);
                if !plugin_toggles.is_empty()
                    && (plugin_outcome.dirty_slots.theme || plugin_outcome.domain.theme_changed)
                {
                    workbench.theme_changed = true;
                    workbench.layout_changed = true;
                }
            }
            // Reconcile updater lifecycle against restored `settings.auto_update`.
            if self.reconcile_auto_update_mode(prev_auto_update, active_settings.auto_update, now) {
                workbench.changed = true;
            }
            if !self.is_safe_mode()
                && (self.reconcile_missing_plugin_theme() || self.reconcile_selected_theme(false).1)
            {
                workbench.theme_changed = true;
            }
            // Reconcile imported `active_preset` onto `PresetRuntime` and live settings.
            let wanted = self.workbench.settings.active_preset.trim().to_owned();
            if wanted.is_empty() || wanted == "default" {
                if self.workbench.settings.active_preset != "default" {
                    self.workbench
                        .preset_rt
                        .reset_active_preset_to_default(&mut self.workbench.settings);
                }
            } else if iris_core::preset::is_plugin_preset_id(&wanted) {
                if !self.is_safe_mode() {
                    self.workbench.pending_startup_preset = Some(wanted);
                    if let Some(sw) = self.reconcile_plugin_presets(None, now) {
                        plugin_outcome.merge(sw.plugin_outcome);
                        workbench.merge(sw.workbench);
                    }
                }
            } else if let Some(preset) = self.workbench.presets().get(&wanted).cloned() {
                let initial_layout = self.capture_current_layout_snap(None);
                let step = self
                    .workbench
                    .apply_resolved_startup_preset(&preset, initial_layout);
                let sw = self.finish_preset_switch_step(
                    &wanted,
                    preset.localized_name(self.active_locale).to_owned(),
                    step,
                    false,
                    now,
                );
                plugin_outcome.merge(sw.plugin_outcome);
                workbench.merge(sw.workbench);
            } else if !self.workbench.is_presets_write_blocked() {
                self.workbench
                    .preset_rt
                    .reset_active_preset_to_default(&mut self.workbench.settings);
            }
        } else if presets_changed {
            let cur_active = self.workbench.settings.active_preset.clone();
            if cur_active != "default"
                && !iris_core::preset::is_plugin_preset_id(&cur_active)
                && !iris_core::preset::PresetManager::is_builtin_id(&cur_active)
            {
                let target_id = if self.workbench.presets().get(&cur_active).is_some() {
                    cur_active.as_str()
                } else {
                    "default"
                };
                if let Some(sw) = self.switch_preset(target_id, None, now) {
                    plugin_outcome.merge(sw.plugin_outcome);
                    workbench.merge(sw.workbench);
                }
            }
        }
        plugin_outcome
    }

    pub(super) fn reconcile_missing_plugin_theme(&mut self) -> bool {
        if self.is_safe_mode() {
            return false;
        }
        let plugins = &self.plugins;
        let fell_back = self.workbench.ensure_valid_plugin_theme(|pid| {
            plugins
                .list()
                .iter()
                .any(|p| p.id == pid && p.has_ui_theme_grant())
        });
        if fell_back {
            let _ = self.plugins.select_theme("graphite");
        }
        fell_back
    }
}
