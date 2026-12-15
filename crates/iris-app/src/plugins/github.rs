//! Headless orchestration for npm-style GitHub plugin installation, periodic
//! update checks, playback-idle deferred hot-reloads, and capability escalation reviews.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iris_api::v2::Capability;
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{
    GithubCheckTarget, GithubPluginSpec, GithubSourceRecord, PluginRegistry, PluginUpdaterConfig,
    PluginUpdaterEvent, PluginUpdaterHandle, parse_github_plugin_spec,
};

use super::PluginController;
use super::ports::{PluginBatchOutcome, PluginContext, SessionPort};

pub const PLUGIN_AUTO_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

/// Per-plugin GitHub update badge/action state exposed to Settings -> Plugins UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PluginGithubCardState {
    /// Verified update downloaded; waiting for current playback of this plugin to end.
    PendingPlaybackIdle { version: String },
    /// Update requests new capabilities or changed network rules; awaits user approval.
    PendingPermissionReview {
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
    },
}

struct StagedIdleUpdate {
    manual: bool,
    retry_card: Option<PluginGithubCardState>,
    version: String,
    download_url: String,
    bytes: Vec<u8>,
    source: GithubSourceRecord,
}

#[derive(Clone)]
struct PendingGithubReviewMeta {
    download_url: String,
    source: GithubSourceRecord,
}

#[derive(Clone)]
struct EscalatedGithubUpgrade {
    card: PluginGithubCardState,
    meta: Option<PendingGithubReviewMeta>,
}

/// Lightweight app-wide mirror of GitHub installer / community directory state synced
/// across open windows so Settings → Plugins reflects shared background progress.
#[derive(Clone, Debug, Default)]
pub struct PluginGithubMirror {
    pub installing_spec: Option<String>,
    pub checking_updates: bool,
    pub directory_registry: Option<PluginRegistry>,
    pub directory_loading: bool,
    pub directory_last_error: Option<String>,
}

#[derive(Default)]
pub(super) struct GithubPluginOrchestrator {
    pub handle: Option<Arc<PluginUpdaterHandle>>,
    pub installing_spec: Option<String>,
    pub installing_parsed: Option<GithubPluginSpec>,
    pub checking_updates: bool,
    pub last_auto_check: Option<Instant>,
    deferred_idle: BTreeMap<String, StagedIdleUpdate>,
    in_flight_upgrade_meta: BTreeMap<String, PendingGithubReviewMeta>,
    blocked_auto_updates: BTreeSet<String>,
    escalated: BTreeMap<String, EscalatedGithubUpgrade>,
    fetching_review: BTreeMap<String, EscalatedGithubUpgrade>,
}

impl PluginController {
    /// Returns the attached GitHub plugin updater handle (`None` in Safe Mode).
    pub fn github_updater_handle(&self) -> Option<&Arc<PluginUpdaterHandle>> {
        self.github.handle.as_ref()
    }

    /// Activates the live GitHub plugin installer & auto-updater bound to this window's waker.
    pub fn enable_github_updater(&mut self) {
        self.enable_github_updater_with_config(PluginUpdaterConfig::default());
    }

    /// Activates the GitHub plugin installer & auto-updater with custom endpoints (for loopback E2E tests).
    pub fn enable_github_updater_with_config(&mut self, config: PluginUpdaterConfig) {
        if self.safe_mode {
            return;
        }
        if self.owns_github_updater
            && let Some(prev) = self.github.handle.take()
        {
            prev.shutdown();
        }
        self.github.handle = Some(Arc::new(PluginUpdaterHandle::new(
            config,
            self.window.waker(),
        )));
        self.owns_github_updater = true;
    }

    pub fn export_github_mirror(&self) -> PluginGithubMirror {
        PluginGithubMirror {
            installing_spec: self.github.installing_spec.clone(),
            checking_updates: self.github.checking_updates,
            directory_registry: self.directory.registry.clone(),
            directory_loading: self.directory.loading,
            directory_last_error: self.directory.last_error.clone(),
        }
    }

    pub fn apply_github_mirror(&mut self, mirror: &PluginGithubMirror) -> bool {
        let mut changed = false;
        if self.github.installing_spec != mirror.installing_spec {
            self.github.installing_spec = mirror.installing_spec.clone();
            if self.github.installing_spec.is_none() {
                self.github.installing_parsed = None;
            }
            changed = true;
        }
        if self.github.checking_updates != mirror.checking_updates {
            self.github.checking_updates = mirror.checking_updates;
            changed = true;
        }
        if self.directory.loading != mirror.directory_loading {
            self.directory.loading = mirror.directory_loading;
            changed = true;
        }
        if self.directory.last_error != mirror.directory_last_error {
            self.directory.last_error = mirror.directory_last_error.clone();
            changed = true;
        }
        if let Some(reg) = &mirror.directory_registry {
            let needs_update = self.directory.registry.as_ref().is_none_or(|cur| {
                cur.updated_at != reg.updated_at || cur.entries.len() != reg.entries.len()
            });
            if needs_update {
                self.directory.registry = Some(reg.clone());
                changed = true;
            }
        }
        changed
    }

    /// Returns the plugin ID(s) currently actively playing media inside this window.
    pub fn active_playing_plugin_ids<P: SessionPort>(&self, player: &P) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        let st = player.state();
        if !st.loaded || st.ended {
            return ids;
        }
        if let Some(MediaUri::Plugin { plugin_id, .. }) = player.current_media_uri() {
            ids.insert(plugin_id);
        }
        if !self.stream.scoped_released
            && let Some(pid) = &self.stream.stream_plugin
        {
            ids.insert(pid.clone());
        }
        ids
    }

    /// Drains queued events from a shared app-level [`PluginUpdaterHandle`] on the
    /// deterministic target window chosen by `WindowManager`, deferring hot-reloads
    /// whenever the plugin is actively playing in *any* open window.
    pub fn drain_shared_github_updater_events<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        self.drain_github_updater_events_ref(&mut ctx, Some(active_plugins_elsewhere))
    }

    pub fn is_github_installing(&self) -> Option<&str> {
        self.github.installing_spec.as_deref()
    }

    /// Returns `true` when `raw_spec` matches an install currently fetching or queued.
    pub fn is_github_spec_installing(&self, raw_spec: &str) -> bool {
        parse_github_plugin_spec(raw_spec).is_ok_and(|spec| {
            self.github
                .handle
                .as_ref()
                .is_some_and(|handle| handle.is_install_in_flight(&spec))
                || self
                    .github
                    .installing_parsed
                    .as_ref()
                    .is_some_and(|cur| cur.matches_same_package(&spec))
        })
    }

    pub fn is_checking_github_updates(&self) -> bool {
        self.github.checking_updates
    }

    pub fn github_card_state(&self, plugin_id: &str) -> Option<PluginGithubCardState> {
        if let Some(esc) = self.github.escalated.get(plugin_id) {
            return Some(esc.card.clone());
        }
        self.github.deferred_idle.get(plugin_id).map(|st| {
            PluginGithubCardState::PendingPlaybackIdle {
                version: st.version.clone(),
            }
        })
    }

    /// Validates an npm-style GitHub specifier synchronously, then starts an asynchronous
    /// download + SHA-256 verification job that opens the Host Permission Review modal on completion.
    pub fn install_plugin_from_github(
        &mut self,
        raw_spec: &str,
    ) -> Result<PluginBatchOutcome, String> {
        if self.safe_mode {
            return Err(self
                .locale
                .pick(
                    "安全模式下无法安装或下载插件",
                    "Plugin installation is disabled in Safe Mode",
                )
                .to_owned());
        }
        if self.github.installing_spec.is_some() {
            return Err(self
                .locale
                .pick(
                    "已有 GitHub 插件正在下载或等待审核，请稍候",
                    "Another GitHub plugin download or review is already in progress",
                )
                .to_owned());
        }
        let Some(handle) = self.github.handle.as_ref() else {
            return Err(self
                .locale
                .pick("插件更新服务未启用", "Plugin updater service is disabled")
                .to_owned());
        };
        let spec = parse_github_plugin_spec(raw_spec)?;
        let label = spec.display_spec();
        handle.start_install(spec.clone())?;
        self.github.installing_spec = Some(label.clone());
        self.github.installing_parsed = Some(spec);
        let mut out = PluginBatchOutcome {
            status_changed: true,
            ..Default::default()
        };
        let msg = match self.locale {
            iris_core::locale::UiLocale::ZhHans => format!("正在从 {label} 拉取并校验插件包…"),
            iris_core::locale::UiLocale::En => {
                format!("Downloading and verifying plugin from {label}…")
            }
        };
        out.push_toast(msg, false);
        Ok(out)
    }

    /// Triggers an asynchronous GitHub Release update check for installed GitHub plugins.
    /// Returns `(started, eligible_count)`.
    pub fn check_github_updates(
        &mut self,
        manual: bool,
        only_plugin: Option<&str>,
        now: Instant,
    ) -> (bool, usize) {
        if self.safe_mode {
            return (false, 0);
        }
        if !self
            .github
            .handle
            .as_ref()
            .is_some_and(|handle| handle.is_enabled())
        {
            return (false, 0);
        }
        if !manual
            && let Some(prev) = self.github.last_auto_check
            && now.saturating_duration_since(prev) < PLUGIN_AUTO_CHECK_INTERVAL
        {
            return (false, 0);
        }

        let mut targets = Vec::new();
        for info in self.window.list() {
            if let Some(filter_id) = only_plugin
                && info.id != filter_id
            {
                continue;
            }
            let Some(installed) = &info.installed else {
                continue;
            };
            let Some(gh) = installed.github.as_deref() else {
                continue;
            };
            if gh.is_pinned() {
                continue;
            }
            if only_plugin.is_none() && !gh.auto_update {
                continue;
            }
            // Provenance belongs to the verified installation record. A broken
            // package must not hide the update that can repair it after review.
            targets.push(GithubCheckTarget {
                plugin_id: info.id.clone(),
                plugin_name: self.display_name(&info.id),
                current_version: info
                    .manifest
                    .as_ref()
                    .map(|manifest| manifest.version.clone()),
                source: gh.clone(),
            });
        }

        let count = targets.len();
        if count == 0 {
            if !manual {
                self.github.last_auto_check = Some(now);
            }
            return (false, 0);
        }

        let started = self
            .github
            .handle
            .as_ref()
            .is_some_and(|handle| handle.start_update_check(manual, targets));
        if started {
            self.github.checking_updates = true;
            if !manual {
                self.github.last_auto_check = Some(now);
            }
        }
        (started, count)
    }

    pub fn set_plugin_github_policy(
        &mut self,
        plugin_id: &str,
        auto_update: bool,
        unpin: bool,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if let Err(err) = self.window.set_github_policy(plugin_id, auto_update, unpin) {
            let prefix = self
                .locale
                .pick("更新插件策略失败", "Failed to update plugin policy");
            out.push_toast(
                format!(
                    "{prefix} · {}",
                    crate::i18n::error_code_label(self.locale, err)
                ),
                true,
            );
        }
        out
    }

    pub fn open_plugin_github_review(&mut self, plugin_id: &str) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let Some(entry) = self.github.escalated.remove(plugin_id) else {
            out.push_toast(
                self.locale.pick(
                    "当前没有待审核的插件权限升级，请重新检查更新",
                    "No pending permission upgrade to review; check for updates again",
                ),
                true,
            );
            return out;
        };
        let (Some(meta), PluginGithubCardState::PendingPermissionReview { version, .. }) =
            (entry.meta.clone(), &entry.card)
        else {
            self.github.escalated.insert(plugin_id.to_owned(), entry);
            out.push_toast(
                self.locale.pick(
                    "无法打开插件升级权限审核，请重新检查更新",
                    "Unable to open plugin upgrade review; check for updates again",
                ),
                true,
            );
            return out;
        };
        let Some(handle) = self.github.handle.as_ref() else {
            self.github.escalated.insert(plugin_id.to_owned(), entry);
            out.push_toast(
                self.locale.pick(
                    "插件更新服务未启用，无法打开权限审核",
                    "Plugin updater service is disabled; unable to open upgrade review",
                ),
                true,
            );
            return out;
        };
        match handle.start_review_fetch(
            plugin_id.to_owned(),
            version.clone(),
            meta.download_url,
            meta.source,
        ) {
            Ok(()) => {
                self.github
                    .fetching_review
                    .insert(plugin_id.to_owned(), entry);
                out.status_changed = true;
            }
            Err(err) => {
                self.github.escalated.insert(plugin_id.to_owned(), entry);
                let prefix = self.locale.pick(
                    "无法打开插件升级权限审核",
                    "Unable to open plugin upgrade review",
                );
                out.push_toast(format!("{prefix} · {err}"), true);
            }
        }
        out
    }

    pub(super) fn on_github_policy_updated(&mut self, plugin_id: &str, allowed: bool) {
        self.github.deferred_idle.remove(plugin_id);
        // Notices can arrive before the refreshed catalog is published.
        if allowed {
            self.github.blocked_auto_updates.remove(plugin_id);
        } else {
            self.github
                .blocked_auto_updates
                .insert(plugin_id.to_owned());
        }
    }

    pub(super) fn clear_plugin_github_state(&mut self, plugin_id: &str) {
        self.github.blocked_auto_updates.remove(plugin_id);
        self.github.deferred_idle.remove(plugin_id);
        self.github.in_flight_upgrade_meta.remove(plugin_id);
        self.github.escalated.remove(plugin_id);
        self.github.fetching_review.remove(plugin_id);
    }

    pub(super) fn record_github_escalated(
        &mut self,
        plugin_id: String,
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
    ) {
        self.github.deferred_idle.remove(&plugin_id);
        let meta = self
            .github
            .in_flight_upgrade_meta
            .remove(&plugin_id)
            .or_else(|| {
                self.github
                    .escalated
                    .get(&plugin_id)
                    .and_then(|e| e.meta.clone())
            });
        self.github.escalated.insert(
            plugin_id,
            EscalatedGithubUpgrade {
                card: PluginGithubCardState::PendingPermissionReview {
                    version,
                    new_permissions,
                    network_changed,
                },
                meta,
            },
        );
    }

    pub(super) fn is_plugin_actively_playing<P: SessionPort>(
        &self,
        player: &P,
        plugin_id: &str,
    ) -> bool {
        let st = player.state();
        if !st.loaded || st.ended {
            return false;
        }
        let owns_uri = matches!(
            player.current_media_uri(),
            Some(MediaUri::Plugin { plugin_id: ref p, .. }) if p == plugin_id
        );
        let owns_stream = !self.stream.scoped_released
            && (self.stream.stream_plugin.as_deref() == Some(plugin_id)
                || self.window.has_active_stream_for(Some(plugin_id)));
        owns_uri || owns_stream
    }

    /// Flushes deferred playback-idle GitHub plugin updates when neither this window nor
    /// any sibling window (`active_plugins_elsewhere`) is actively playing the plugin.
    pub fn flush_shared_idle_github_updates<P: SessionPort>(
        &mut self,
        player: &P,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        self.flush_idle_github_updates_ref(player, Some(active_plugins_elsewhere))
    }

    pub(super) fn flush_idle_github_updates_ref<P: SessionPort>(
        &mut self,
        player: &P,
        active_plugins_elsewhere: Option<&BTreeSet<String>>,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if self.github.deferred_idle.is_empty() {
            return out;
        }
        let ready_ids: Vec<String> = self
            .github
            .deferred_idle
            .keys()
            .filter(|pid| {
                !active_plugins_elsewhere.is_some_and(|active| active.contains(*pid))
                    && !self.is_plugin_actively_playing(player, pid)
            })
            .cloned()
            .collect();
        for pid in ready_ids {
            if let Some(staged) = self.github.deferred_idle.remove(&pid) {
                if self.window.list().iter().all(|info| info.id != pid) {
                    self.clear_plugin_github_state(&pid);
                    continue;
                }
                self.github.in_flight_upgrade_meta.insert(
                    pid.clone(),
                    PendingGithubReviewMeta {
                        download_url: staged.download_url,
                        source: staged.source.clone(),
                    },
                );
                if let Err(err) =
                    self.window
                        .apply_github_update(staged.bytes, staged.source, staged.manual)
                {
                    let meta = self.github.in_flight_upgrade_meta.remove(&pid);
                    if let Some(card) = staged.retry_card {
                        self.github
                            .escalated
                            .insert(pid.clone(), EscalatedGithubUpgrade { card, meta });
                    }
                    log::warn!("GitHub update submission failed for {pid}: {err:?}");
                    let err_label = crate::i18n::error_code_label(self.locale, err);
                    let plugin_name = self.display_name(&pid);
                    let msg = match self.locale {
                        iris_core::locale::UiLocale::ZhHans => {
                            format!("应用 {plugin_name} 更新失败 · {err_label}")
                        }
                        iris_core::locale::UiLocale::En => {
                            format!("Failed to apply update for {plugin_name} · {err_label}")
                        }
                    };
                    out.push_toast(msg, true);
                }
                out.status_changed = true;
            }
        }
        out
    }

    pub(super) fn drain_github_updater_events_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        active_plugins_elsewhere: Option<&BTreeSet<String>>,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if self.safe_mode {
            return out;
        }
        let Some(events) = self
            .github
            .handle
            .as_ref()
            .map(|handle| handle.drain_events(32))
        else {
            return out;
        };
        if events.is_empty() {
            return out;
        }
        for ev in events {
            match ev {
                PluginUpdaterEvent::InstallStarted { spec_label } => {
                    self.github.installing_spec = Some(spec_label);
                    out.status_changed = true;
                }
                PluginUpdaterEvent::InstallFetched { spec_label, result } => {
                    if self.github.installing_spec.as_deref() == Some(spec_label.as_str()) {
                        self.github.installing_spec = None;
                        self.github.installing_parsed = None;
                    }
                    out.status_changed = true;
                    match result {
                        Ok((bytes, record)) => {
                            if let Err(err) = self.window.review_github_package(bytes, record) {
                                let prefix = self.locale.pick(
                                    "提交 GitHub 插件审核失败",
                                    "Failed to submit GitHub plugin review",
                                );
                                out.push_toast(
                                    format!(
                                        "{prefix} · {}",
                                        crate::i18n::error_code_label(self.locale, err)
                                    ),
                                    true,
                                );
                            }
                        }
                        Err(err) => {
                            let prefix = self
                                .locale
                                .pick("GitHub 插件获取失败", "Failed to fetch GitHub plugin");
                            out.push_toast(format!("{prefix} · {err}"), true);
                        }
                    }
                }
                PluginUpdaterEvent::CheckBatchStarted { .. } => {
                    self.github.checking_updates = true;
                    out.status_changed = true;
                }
                PluginUpdaterEvent::PluginUpdateFetched {
                    plugin_id,
                    new_version,
                    download_url,
                    bytes,
                    source,
                    manual,
                } => {
                    if self.window.list().iter().all(|info| info.id != plugin_id) {
                        self.clear_plugin_github_state(&plugin_id);
                        continue;
                    }
                    if !manual
                        && (self.github.blocked_auto_updates.contains(&plugin_id)
                            || self.window.list().iter().any(|info| {
                                info.id == plugin_id
                                    && info
                                        .installed
                                        .as_ref()
                                        .and_then(|installed| installed.github.as_ref())
                                        .is_some_and(|gh| !gh.auto_update || gh.is_pinned())
                            }))
                    {
                        log::info!("Automatic update cancelled (policy changed): {plugin_id}");
                        continue;
                    }
                    // Every check goes through the same playback-idle gate.
                    // Keep the trigger for policy enforcement and permission review.
                    // A background batch may complete while a user-requested
                    // upgrade is waiting for playback. Preserve the user's choice.
                    if !manual
                        && self
                            .github
                            .deferred_idle
                            .get(&plugin_id)
                            .is_some_and(|u| u.manual)
                    {
                        continue;
                    }
                    let retry_card = if manual
                        && self
                            .github
                            .fetching_review
                            .get(&plugin_id)
                            .and_then(|entry| entry.meta.as_ref())
                            .is_some_and(|m| m.source == source)
                    {
                        self.github
                            .fetching_review
                            .remove(&plugin_id)
                            .map(|r| r.card)
                    } else {
                        None
                    };
                    self.github.deferred_idle.insert(
                        plugin_id,
                        StagedIdleUpdate {
                            manual,
                            retry_card,
                            version: new_version,
                            download_url,
                            bytes,
                            source,
                        },
                    );
                    out.status_changed = true;
                }
                PluginUpdaterEvent::ReviewFetchFailed { plugin_id, error } => {
                    if let Some(entry) = self.github.fetching_review.remove(&plugin_id) {
                        self.github.escalated.insert(plugin_id, entry);
                    }
                    out.status_changed = true;
                    let prefix = self.locale.pick(
                        "重新下载插件升级包失败",
                        "Failed to re-download plugin upgrade",
                    );
                    out.push_toast(format!("{prefix} · {error}"), true);
                }
                PluginUpdaterEvent::PluginCheckFailed {
                    plugin_name,
                    error,
                    manual,
                    ..
                } => {
                    if manual {
                        let msg = match self.locale {
                            iris_core::locale::UiLocale::ZhHans => {
                                format!("检查 {plugin_name} 更新失败 · {error}")
                            }
                            iris_core::locale::UiLocale::En => {
                                format!("Update check failed for {plugin_name} · {error}")
                            }
                        };
                        out.push_toast(msg, true);
                    }
                }
                PluginUpdaterEvent::CheckBatchFinished {
                    manual,
                    checked,
                    updates_found,
                    errors,
                } => {
                    self.github.checking_updates = false;
                    out.status_changed = true;
                    if manual && checked > 0 && updates_found == 0 && errors == 0 {
                        out.push_toast(
                            self.locale.pick(
                                "所有 GitHub 插件均已是最新版本",
                                "All GitHub plugins are up to date",
                            ),
                            false,
                        );
                    }
                }
                PluginUpdaterEvent::RegistryFetched { result } => {
                    self.directory.loading = false;
                    out.status_changed = true;
                    match result {
                        Ok(registry) => {
                            self.directory.registry = Some(registry);
                            self.directory.last_error = None;
                        }
                        Err(err) => {
                            log::warn!("fetching community plugin registry failed: {err}");
                            self.directory.last_error = Some(err.clone());
                            let prefix = self.locale.pick(
                                "刷新社区插件目录失败",
                                "Failed to refresh community plugin directory",
                            );
                            out.push_toast(format!("{prefix} · {err}"), true);
                        }
                    }
                }
            }
        }
        out.merge(self.flush_idle_github_updates_ref(ctx.player, active_plugins_elsewhere));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::vault::CredentialVault;
    use iris_plugin_host::PluginHost;

    #[test]
    fn github_policy_update_clears_deferred_update() {
        let root = std::env::temp_dir().join(format!(
            "iris-github-policy-notice-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        {
            let host =
                PluginHost::open_in(&root, CredentialVault::in_memory(), &[], false).unwrap();
            let (mut ctrl, _wake) =
                PluginController::open_window(host, &[], "graphite", Instant::now());
            let source = GithubSourceRecord {
                owner: "Owner".into(),
                repo: "Repo".into(),
                auto_update: true,
                pinned_tag: None,
                release_tag: Some("v2".into()),
                archive_sha256: None,
            };
            ctrl.github.deferred_idle.insert(
                "test.github".into(),
                StagedIdleUpdate {
                    manual: false,
                    retry_card: None,
                    version: "2".into(),
                    download_url:
                        "https://github.com/Owner/Repo/releases/download/v2/test.github.irisplugin"
                            .into(),
                    bytes: vec![],
                    source,
                },
            );
            ctrl.on_github_policy_updated("test.github", false);
            assert!(!ctrl.github.deferred_idle.contains_key("test.github"));
            assert!(ctrl.github_card_state("test.github").is_none());
            assert!(ctrl.github.blocked_auto_updates.contains("test.github"));
            ctrl.on_github_policy_updated("test.github", true);
            assert!(!ctrl.github.blocked_auto_updates.contains("test.github"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
