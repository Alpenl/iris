//! Headless orchestration for npm-style GitHub plugin installation, periodic
//! update checks, playback-idle deferred hot-reloads, and capability escalation reviews.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use iris_api::v2::{Capability, ErrorCode, Id, PluginDependency};
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{
    GithubCheckTarget, GithubDownload, GithubInstall, GithubPluginSpec, GithubSourceRecord,
    PluginRegistry, PluginUpdaterConfig, PluginUpdaterEvent, PluginUpdaterHandle,
    parse_github_plugin_spec,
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

struct ActiveGithubInstall {
    label: String,
    parsed: Option<GithubPluginSpec>,
}

impl ActiveGithubInstall {
    fn from_label(label: String) -> Self {
        let parsed = parse_github_plugin_spec(&label).ok();
        Self { label, parsed }
    }
}

enum GithubUpgradePhase {
    DeferredIdle(StagedIdleUpdate),
    Applying {
        meta: PendingGithubReviewMeta,
        retry_card: Option<PluginGithubCardState>,
    },
    Escalated(EscalatedGithubUpgrade),
    FetchingReview(EscalatedGithubUpgrade, GithubDownload),
}

// The dialog owns the receipt. Closing the window, Escape and Cancel all drop
// the same download, even when no further UI event reaches the controller.
#[derive(Clone, Debug)]
pub struct GithubDialogInstall(Arc<Mutex<DialogInstallState>>);

impl PartialEq for GithubDialogInstall {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for GithubDialogInstall {}

enum DialogInstallState {
    Downloading(GithubDownload),
    Reviewing,
    Finished(Result<Id, String>),
}

impl std::fmt::Debug for DialogInstallState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Downloading(_) => "Downloading",
            Self::Reviewing => "Reviewing",
            Self::Finished(_) => "Finished",
        })
    }
}

impl GithubDialogInstall {
    pub fn result(&self) -> Option<Result<Id, String>> {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            DialogInstallState::Finished(result) => Some(result.clone()),
            _ => None,
        }
    }

    pub fn reviewing(&self) -> bool {
        matches!(
            *self.0.lock().unwrap_or_else(PoisonError::into_inner),
            DialogInstallState::Reviewing
        )
    }
}

type DialogOwner = Weak<Mutex<DialogInstallState>>;

enum InstallRequest {
    Dialog(DialogOwner),
    Downloading {
        download: GithubDownload,
        dependency: Option<PluginDependency>,
    },
    AwaitingReview {
        id: Id,
        dependency: PluginDependency,
    },
}

/// Lightweight app-wide mirror of GitHub installer / community directory state synced
/// across open windows so Settings → Plugins reflects shared background progress.
#[derive(Clone, Debug, Default)]
pub struct PluginGithubMirror {
    pub installing_spec: Option<String>,
    pub checking_updates: bool,
    pub directory_registry: Option<Arc<PluginRegistry>>,
    pub directory_loading: bool,
    pub directory_last_error: Option<String>,
}

#[derive(Default)]
pub(super) struct GithubPluginOrchestrator {
    pub(super) dependencies: std::collections::VecDeque<iris_api::v2::PluginDependency>,
    install: Option<InstallRequest>,
    // A cancelled review may still be in the host inbox when a new one starts.
    dialog_reviews: BTreeMap<Id, DialogOwner>,
    pub handle: Option<Arc<PluginUpdaterHandle>>,
    active_install: Option<ActiveGithubInstall>,
    pub checking_updates: bool,
    pub last_auto_check: Option<Instant>,
    upgrades: BTreeMap<String, GithubUpgradePhase>,
    blocked_auto_updates: BTreeSet<String>,
}

impl GithubPluginOrchestrator {
    fn install_pending(&self) -> bool {
        self.active_install.is_some()
            || self.install.is_some()
            || self
                .dialog_reviews
                .values()
                .any(|owner| owner.strong_count() != 0)
    }

    pub(super) fn cancel_downloads(&self) {
        if let Some(InstallRequest::Dialog(owner)) = &self.install
            && let Some(request) = owner.upgrade()
            && let DialogInstallState::Downloading(download) =
                &*request.lock().unwrap_or_else(PoisonError::into_inner)
        {
            download.cancel();
        }
        for download in self.downloads() {
            download.cancel();
        }
    }

    fn downloads(&self) -> impl Iterator<Item = &GithubDownload> {
        self.install
            .iter()
            .filter_map(|request| match request {
                InstallRequest::Downloading { download, .. } => Some(download),
                _ => None,
            })
            .chain(self.upgrades.values().filter_map(|phase| match phase {
                GithubUpgradePhase::FetchingReview(_, download) => Some(download),
                _ => None,
            }))
    }
}

impl PluginController {
    pub fn dependency_selected(&self, id: &str) -> bool {
        self.consent
            .review
            .as_ref()
            .is_some_and(|r| r.selected.contains(id))
    }

    pub fn select_dependency(&mut self, id: iris_api::v2::Id, dependency: &str, selected: bool) {
        if self.consent.is_busy(id) {
            return;
        }
        if let Some(review) = self
            .consent
            .review
            .as_mut()
            .filter(|r| r.summary.id == id && r.summary.previous.is_none())
            && review
                .summary
                .manifest
                .dependencies
                .iter()
                .any(|d| d.id == dependency)
        {
            if selected {
                review.selected.insert(dependency.to_owned());
            } else {
                review.selected.remove(dependency);
            }
        }
    }

    pub fn dependency_ready(&self) -> bool {
        if self.safe_mode || self.has_host_consent() || self.github.install_pending() {
            return false;
        }
        !self.github.dependencies.is_empty()
    }

    pub fn next_dependency(&mut self) -> Option<iris_api::v2::PluginDependency> {
        if !self.dependency_ready() {
            return None;
        }
        self.github.dependencies.pop_front()
    }

    pub fn download_dependency(
        &mut self,
        dep: iris_api::v2::PluginDependency,
    ) -> Result<PluginBatchOutcome, String> {
        let spec = dep.github_spec.clone().ok_or_else(|| {
            self.locale
                .pick("无安装来源", "No install source")
                .to_owned()
        })?;
        self.start_github_install(
            GithubInstall::Public(GithubPluginSpec::parse_for(&spec, self.locale)?),
            Some(dep),
        )
    }

    pub(super) fn take_review_dependency(&mut self, review_id: Id) -> Option<PluginDependency> {
        match self.github.install.take_if(|request| {
            matches!(request,
            InstallRequest::AwaitingReview { id, .. } if *id == review_id)
        }) {
            Some(InstallRequest::AwaitingReview { dependency, .. }) => Some(dependency),
            _ => None,
        }
    }

    pub fn has_github_downloads(&self) -> bool {
        matches!(self.github.install, Some(InstallRequest::Dialog(_)))
            || self.github.downloads().next().is_some()
    }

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
            installing_spec: self.github.active_install.as_ref().map(|i| i.label.clone()),
            checking_updates: self.github.checking_updates,
            directory_registry: self.directory.registry.clone(),
            directory_loading: self.directory.loading,
            directory_last_error: self.directory.last_error.clone(),
        }
    }

    pub fn apply_github_mirror(&mut self, mirror: &PluginGithubMirror) -> bool {
        let mut changed = false;
        let current_label = self
            .github
            .active_install
            .as_ref()
            .map(|i| i.label.as_str());
        if current_label != mirror.installing_spec.as_deref() {
            self.github.active_install = mirror
                .installing_spec
                .clone()
                .map(ActiveGithubInstall::from_label);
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
        if let Some(registry) = &mirror.directory_registry {
            // The date is optional and the entry count can stay unchanged after edits.
            changed |= self.directory.registry.as_ref() != Some(registry);
            self.directory.registry = Some(Arc::clone(registry));
        }
        changed
    }

    /// Returns the plugin ID(s) currently actively playing or opening an admitted
    /// `ScopedPlayback` stream inside this window.
    pub fn active_playing_plugin_ids<P: SessionPort>(&self, player: &P) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        if player.state().ended {
            return ids;
        }
        let cur_uri = player.current_media_uri();
        let uri_pid = match cur_uri.as_ref() {
            Some(MediaUri::Plugin { plugin_id, .. }) => Some(plugin_id.as_str()),
            _ => None,
        };
        let opening_pid = self
            .stream
            .opening
            .as_ref()
            .map(|o| o.binding.installed.plugin_id.as_str());
        for pid in [uri_pid, self.stream.stream_plugin.as_deref(), opening_pid]
            .into_iter()
            .flatten()
            .chain(self.window.list().iter().map(|i| i.id.as_str()))
        {
            if !ids.contains(pid)
                && self.is_plugin_actively_playing_with_uri(player, pid, cur_uri.as_ref())
            {
                ids.insert(pid.to_owned());
            }
        }
        ids
    }

    /// Drains queued events from a shared app-level [`PluginUpdaterHandle`] on the
    /// deterministic target window chosen by `WindowManager`, deferring hot-reloads
    /// whenever the plugin is actively playing in *any* open window.
    pub fn drain_shared_github_updater_events<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        self.drain_github_updater_events_ref(ctx, Some(active_plugins_elsewhere))
    }

    pub fn is_github_installing(&self) -> Option<&str> {
        self.github
            .active_install
            .as_ref()
            .map(|install| install.label.as_str())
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
                    .active_install
                    .as_ref()
                    .and_then(|cur| cur.parsed.as_ref())
                    .is_some_and(|cur| cur.matches_same_package(&spec))
        })
    }

    pub fn is_checking_github_updates(&self) -> bool {
        self.github.checking_updates
    }

    pub fn github_card_state(&self, plugin_id: &str) -> Option<PluginGithubCardState> {
        match self.github.upgrades.get(plugin_id)? {
            GithubUpgradePhase::Escalated(esc) | GithubUpgradePhase::FetchingReview(esc, _) => {
                Some(esc.card.clone())
            }
            GithubUpgradePhase::DeferredIdle(st) => {
                Some(PluginGithubCardState::PendingPlaybackIdle {
                    version: st.version.clone(),
                })
            }
            GithubUpgradePhase::Applying { .. } => None,
        }
    }

    /// Validates an npm-style GitHub specifier synchronously, then starts an asynchronous
    /// download + SHA-256 verification job that opens the Host Permission Review modal on completion.
    pub fn install_plugin_from_github(
        &mut self,
        raw_spec: &str,
    ) -> Result<PluginBatchOutcome, String> {
        self.start_github_install(
            GithubInstall::Public(GithubPluginSpec::parse_for(raw_spec, self.locale)?),
            None,
        )
    }

    /// Starts the same verified fetch as the directory, with feedback owned by
    /// the calling dialog instead of a window-wide toast.
    pub fn install_github_dialog(&mut self, raw_spec: &str) -> Result<GithubDialogInstall, String> {
        let spec = GithubPluginSpec::parse_for(raw_spec, self.locale)?;
        let (download, _) = self.start_github_download(GithubInstall::Public(spec))?;
        let request = GithubDialogInstall(Arc::new(Mutex::new(DialogInstallState::Downloading(
            download,
        ))));
        self.github.install = Some(InstallRequest::Dialog(Arc::downgrade(&request.0)));
        Ok(request)
    }

    fn start_github_download(
        &mut self,
        install: GithubInstall,
    ) -> Result<(GithubDownload, String), String> {
        if matches!(&self.github.install, Some(InstallRequest::Dialog(owner)) if owner.strong_count() == 0)
        {
            self.github.install = None;
            self.github.active_install = self
                .github
                .handle
                .as_ref()
                .and_then(|h| h.installing_spec())
                .map(|spec| ActiveGithubInstall::from_label(spec.display_spec()));
        }
        if self.safe_mode {
            return Err(self
                .locale
                .pick(
                    "安全模式下无法安装或下载插件",
                    "Plugin installation is disabled in Safe Mode",
                )
                .to_owned());
        }
        if self.github.install_pending() {
            return Err(self
                .locale
                .pick(
                    "已有 GitHub 插件正在下载或等待审核，请稍候",
                    "Another GitHub plugin download or review is already in progress",
                )
                .to_owned());
        }
        let Some(handle) = self
            .github
            .handle
            .as_ref()
            .filter(|handle| handle.is_enabled())
        else {
            return Err(self
                .locale
                .pick("插件更新服务未启用", "Plugin updater service is disabled")
                .to_owned());
        };
        let spec = install.spec();
        let label = spec.display_spec();
        let download = handle.start_install(install).map_err(|error| {
            log::warn!("GitHub plugin download could not start: {error}");
            self.locale
                .pick(
                    "没能开始下载，请稍后重试",
                    "Couldn’t start the download. Try again shortly.",
                )
                .to_owned()
        })?;
        self.github.active_install = Some(ActiveGithubInstall {
            label: label.clone(),
            parsed: Some(spec),
        });
        Ok((download, label))
    }

    pub(crate) fn start_github_install(
        &mut self,
        install: GithubInstall,
        dependency: Option<PluginDependency>,
    ) -> Result<PluginBatchOutcome, String> {
        let (download, label) = self.start_github_download(install)?;
        self.github.install = Some(InstallRequest::Downloading {
            download,
            dependency,
        });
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
        if matches!(
            self.github.upgrades.get(plugin_id),
            Some(GithubUpgradePhase::FetchingReview(..))
        ) {
            out.push_toast(
                self.locale.pick(
                    "正在拉取插件升级审核包，请稍候",
                    "Fetching plugin upgrade package for review…",
                ),
                false,
            );
            return out;
        }
        let Some(GithubUpgradePhase::Escalated(entry)) = self.github.upgrades.get(plugin_id) else {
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
            Ok(download) => {
                self.github.upgrades.insert(
                    plugin_id.to_owned(),
                    GithubUpgradePhase::FetchingReview(entry.clone(), download),
                );
                out.status_changed = true;
            }
            Err(err) => {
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
        if matches!(
            self.github.upgrades.get(plugin_id),
            Some(GithubUpgradePhase::DeferredIdle(_))
        ) {
            self.github.upgrades.remove(plugin_id);
        }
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
        self.github.upgrades.remove(plugin_id);
    }

    pub(super) fn record_github_escalated(
        &mut self,
        plugin_id: String,
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
    ) {
        let meta = match self.github.upgrades.remove(&plugin_id) {
            Some(GithubUpgradePhase::Applying { meta, .. }) => Some(meta),
            Some(GithubUpgradePhase::Escalated(e) | GithubUpgradePhase::FetchingReview(e, _)) => {
                e.meta
            }
            Some(GithubUpgradePhase::DeferredIdle(_)) | None => None,
        };
        self.github.upgrades.insert(
            plugin_id,
            GithubUpgradePhase::Escalated(EscalatedGithubUpgrade {
                card: PluginGithubCardState::PendingPermissionReview {
                    version,
                    new_permissions,
                    network_changed,
                },
                meta,
            }),
        );
    }

    pub(super) fn is_plugin_actively_playing<P: SessionPort>(
        &self,
        player: &P,
        plugin_id: &str,
    ) -> bool {
        let cur_uri = player.current_media_uri();
        self.is_plugin_actively_playing_with_uri(player, plugin_id, cur_uri.as_ref())
    }

    fn is_plugin_actively_playing_with_uri<P: SessionPort>(
        &self,
        player: &P,
        plugin_id: &str,
        cur_uri: Option<&MediaUri>,
    ) -> bool {
        if player.state().ended {
            return false;
        }
        let owns_uri = matches!(
            cur_uri,
            Some(MediaUri::Plugin { plugin_id: p, .. }) if p == plugin_id
        );
        if player.is_loaded() && owns_uri {
            return true;
        }
        if self.stream.scoped_released {
            return false;
        }
        let has_window_stream = self.window.has_active_stream_for(Some(plugin_id));
        let stream_active =
            self.stream.opening.is_some() || player.has_scoped_stream() || has_window_stream;
        stream_active
            && (has_window_stream
                || self.stream.stream_plugin.as_deref() == Some(plugin_id)
                || self
                    .stream
                    .opening
                    .as_ref()
                    .is_some_and(|o| o.binding.installed.plugin_id == plugin_id)
                || owns_uri)
    }

    /// Poll only this window's downloads and flush its deferred updates through
    /// the same playback gate as global checks.
    pub fn poll_window_github_updates<P: SessionPort>(
        &mut self,
        player: &P,
        active_plugins_elsewhere: &BTreeSet<String>,
    ) -> PluginBatchOutcome {
        let mut out = self.drain_github_downloads();
        out.merge(self.flush_idle_github_updates_ref(player, Some(active_plugins_elsewhere)));
        out
    }

    pub(super) fn flush_idle_github_updates_ref<P: SessionPort>(
        &mut self,
        player: &P,
        active_plugins_elsewhere: Option<&BTreeSet<String>>,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let ready_ids: Vec<String> = self
            .github
            .upgrades
            .iter()
            .filter_map(|(pid, phase)| {
                matches!(phase, GithubUpgradePhase::DeferredIdle(_)).then_some(pid)
            })
            .filter(|pid| {
                !active_plugins_elsewhere.is_some_and(|active| active.contains(*pid))
                    && !self.is_plugin_actively_playing(player, pid)
            })
            .cloned()
            .collect();
        for pid in ready_ids {
            if let Some(GithubUpgradePhase::DeferredIdle(staged)) =
                self.github.upgrades.remove(&pid)
            {
                if self.window.list().iter().all(|info| info.id != pid) {
                    self.clear_plugin_github_state(&pid);
                    continue;
                }
                let meta = PendingGithubReviewMeta {
                    download_url: staged.download_url,
                    source: staged.source.clone(),
                };
                self.github.upgrades.insert(
                    pid.clone(),
                    GithubUpgradePhase::Applying {
                        meta,
                        retry_card: staged.retry_card,
                    },
                );
                if let Err(err) =
                    self.window
                        .apply_github_update(staged.bytes, staged.source, staged.manual)
                {
                    if let Some(GithubUpgradePhase::Applying { meta, retry_card }) =
                        self.github.upgrades.remove(&pid)
                        && let Some(card) = retry_card
                    {
                        self.github.upgrades.insert(
                            pid.clone(),
                            GithubUpgradePhase::Escalated(EscalatedGithubUpgrade {
                                card,
                                meta: Some(meta),
                            }),
                        );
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

    /// Consume a stale or failed dialog review here. A live success proceeds
    /// through the ordinary host consent path, just like a directory install.
    pub(super) fn finish_dialog_review(
        &mut self,
        id: Id,
        error: Option<ErrorCode>,
    ) -> Option<PluginBatchOutcome> {
        let owner = self.github.dialog_reviews.remove(&id)?;
        let request = owner.upgrade();
        if error.is_none() && (request.is_none() || self.has_host_consent()) {
            let _ = self.window.dismiss_review(id);
        }
        let Some(request) = request else {
            return Some(PluginBatchOutcome::default());
        };
        let result = match error {
            Some(code) => Err(self.dialog_review_error(code)),
            None if self.has_host_consent() => Err(self
                .locale
                .pick(
                    "请先处理当前授权，再重试",
                    "Finish the current permission review, then retry.",
                )
                .to_owned()),
            None => Ok(id),
        };
        let failed = result.is_err();
        *request.lock().unwrap_or_else(PoisonError::into_inner) =
            DialogInstallState::Finished(result);
        failed.then(|| PluginBatchOutcome {
            status_changed: true,
            ..Default::default()
        })
    }

    fn dialog_review_error(&self, code: ErrorCode) -> String {
        let title = self.locale.pick("插件审核失败", "Plugin review failed");
        format!(
            "{title} · {}",
            crate::i18n::error_code_label(self.locale, code)
        )
    }

    fn finish_install_download(
        &mut self,
        result: Result<(Vec<u8>, Option<GithubSourceRecord>), String>,
        out: &mut PluginBatchOutcome,
    ) {
        let Some(install) = self.github.install.take() else {
            return;
        };
        out.status_changed = true;
        let review = |(bytes, record)| self.window.review_github_package(bytes, record);
        match install {
            InstallRequest::Dialog(owner) => {
                let Some(request) = owner.upgrade() else {
                    return;
                };
                let state = match result.map(review) {
                    Ok(Ok(id)) => {
                        self.github.dialog_reviews.insert(id, owner);
                        DialogInstallState::Reviewing
                    }
                    Ok(Err(code)) => DialogInstallState::Finished(Err(self.dialog_review_error(code))),
                    Err(_) => DialogInstallState::Finished(Err(self.locale.pick(
                        "没下载下来，检查网络或仓库名后重试",
                        "Download failed. Check your connection or repository name and try again.",
                    ).to_owned())),
                };
                *request.lock().unwrap_or_else(PoisonError::into_inner) = state;
            }
            InstallRequest::Downloading { dependency, .. } => match result.map(review) {
                Ok(Ok(id)) => {
                    self.github.install = dependency
                        .map(|dependency| InstallRequest::AwaitingReview { id, dependency });
                }
                Ok(Err(err)) => self.push_rejected_toast(
                    out,
                    "提交 GitHub 插件审核失败",
                    "Failed to submit GitHub plugin review",
                    err,
                ),
                Err(err) => {
                    let prefix = self
                        .locale
                        .pick("GitHub 插件获取失败", "Failed to fetch GitHub plugin");
                    out.push_toast(format!("{prefix} · {err}"), true);
                }
            },
            InstallRequest::AwaitingReview { .. } => unreachable!("reviews have no download"),
        }
    }

    /// Consume only this window's downloads. The shared worker wake can
    /// also represent another window's operation or a directory refresh.
    pub(crate) fn drain_github_downloads(&mut self) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let active = self
            .github
            .handle
            .as_ref()
            .and_then(|handle| handle.installing_spec());
        let label = active.as_ref().map(GithubPluginSpec::display_spec);
        if label.as_deref() != self.is_github_installing() {
            self.github.active_install = label.map(ActiveGithubInstall::from_label);
            out.status_changed = true;
        }
        let result = match &self.github.install {
            Some(InstallRequest::Dialog(owner)) => {
                if let Some(request) = owner.upgrade() {
                    match &*request.lock().unwrap_or_else(PoisonError::into_inner) {
                        DialogInstallState::Downloading(download) => download.take_result(),
                        _ => None,
                    }
                } else {
                    self.github.install = None;
                    out.status_changed = true;
                    None
                }
            }
            Some(InstallRequest::Downloading { download, .. }) => download.take_result(),
            _ => None,
        };
        if let Some(result) = result {
            self.finish_install_download(result, &mut out);
        }

        for phase in self.github.upgrades.values_mut() {
            let GithubUpgradePhase::FetchingReview(entry, download) = phase else {
                continue;
            };
            let Some(result) = download.take_result() else {
                continue;
            };
            out.status_changed = true;
            match result {
                Ok((bytes, source)) => {
                    let (
                        Some(meta),
                        PluginGithubCardState::PendingPermissionReview { version, .. },
                        Some(source),
                    ) = (&entry.meta, &entry.card, source)
                    else {
                        unreachable!("review requires verified release metadata")
                    };
                    *phase = GithubUpgradePhase::DeferredIdle(StagedIdleUpdate {
                        manual: true,
                        retry_card: Some(entry.card.clone()),
                        version: version.clone(),
                        download_url: meta.download_url.clone(),
                        bytes,
                        source,
                    });
                }
                Err(error) => {
                    *phase = GithubUpgradePhase::Escalated(entry.clone());
                    let prefix = self.locale.pick(
                        "重新下载插件升级包失败",
                        "Failed to re-download plugin upgrade",
                    );
                    out.push_toast(format!("{prefix} · {error}"), true);
                }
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
        out.merge(self.drain_github_downloads());
        for ev in events {
            match ev {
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
                        && matches!(
                            self.github.upgrades.get(&plugin_id),
                            Some(GithubUpgradePhase::DeferredIdle(u)) if u.manual
                        )
                    {
                        continue;
                    }
                    // An explicit, bound review owns the pending upgrade until
                    // its reply is consumed or the plugin is removed.
                    if matches!(
                        self.github.upgrades.get(&plugin_id),
                        Some(GithubUpgradePhase::FetchingReview(..))
                    ) {
                        continue;
                    }
                    self.github.upgrades.insert(
                        plugin_id,
                        GithubUpgradePhase::DeferredIdle(StagedIdleUpdate {
                            manual,
                            retry_card: None,
                            version: new_version,
                            download_url,
                            bytes,
                            source,
                        }),
                    );
                    out.status_changed = true;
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
                            self.directory.registry = Some(Arc::new(registry));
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
    fn dialog_spec_keeps_pins_and_accepts_an_unpinned_retry() {
        use iris_core::locale::UiLocale;
        let parse = |spec| GithubPluginSpec::parse_for(spec, UiLocale::ZhHans).unwrap();
        let pinned = parse("author/repo@v0.0.2");
        assert_eq!(pinned, parse("github:author/repo#v0.0.2"));
        assert_eq!(
            pinned,
            parse("https://github.com/author/repo/releases/tag/v0.0.2")
        );
        assert!(!pinned.matches_same_package(&parse("author/repo")));
    }

    #[test]
    fn dialog_review_failure_cancel_and_retry_only_affect_the_owner() {
        use crate::plugins::ActiveSource;
        use crate::test_support::{
            FakePlayer, TempDir, build_routed_wat, command_reply, package_zip, wait_until,
        };
        use iris_core::{settings::Settings, store::Store};
        use iris_plugin_host::{Notice, PollReport};

        let root = TempDir::new("dialog-review");
        let host = PluginHost::open_in(&root.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ctrl, _wake) =
            PluginController::open_window(host, &[], "graphite", Instant::now());
        let mut ctx = PluginContext {
            player: &mut FakePlayer::default(),
            store: &mut Store::load_from_dir(&root.0),
            settings: &Settings::default(),
            active_source: &mut ActiveSource::Local,
            ownership: None,
        };
        // The isolated window has a disabled updater. A rejected start must not
        // claim the dialog or prevent another attempt.
        assert!(
            !ctrl
                .install_github_dialog("author/repo")
                .unwrap_err()
                .is_empty()
        );
        assert!(!ctrl.github.install_pending());

        // Supply the worker result locally. Use the real download result handler,
        // package verifier and notice routing without contacting GitHub.
        let receive = |ctrl: &mut PluginController, result| {
            let receipt = GithubDialogInstall(Arc::new(Mutex::new(DialogInstallState::Reviewing)));
            ctrl.github.install = Some(InstallRequest::Dialog(Arc::downgrade(&receipt.0)));
            let mut out = PluginBatchOutcome::default();
            ctrl.finish_install_download(result, &mut out);
            assert!(out.status_changed && out.effects.is_empty());
            receipt
        };
        let offline = receive(&mut ctrl, Err("offline".into()));
        assert!(
            matches!(offline.result(), Some(Err(msg)) if !msg.is_empty() && !msg.contains("offline"))
        );
        assert!(!ctrl.github.install_pending() && !ctrl.has_host_consent());
        let begin = |ctrl: &mut PluginController, bytes| {
            let receipt = receive(ctrl, Ok((bytes, None)));
            assert!(ctrl.github.install_pending() && receipt.reviewing());
            let id = *ctrl.github.dialog_reviews.keys().next().unwrap();
            (id, receipt)
        };
        let (failed_id, failed) = begin(&mut ctrl, vec![0]);
        let unrelated = PollReport {
            notices: vec![Notice::Error {
                plugin: Some("unrelated".into()),
                request: Some(failed_id),
                code: ErrorCode::InvalidArgument,
                message: None,
            }],
            ..Default::default()
        };
        ctrl.apply_poll_report(&mut ctx, unrelated, Instant::now());
        assert!(failed.reviewing() && failed.result().is_none());
        wait_until("invalid package reports back to dialog", || {
            let report = ctrl.window.poll();
            let out = ctrl.apply_poll_report(&mut ctx, report, Instant::now());
            if failed.result().is_some() {
                assert!(out.status_changed && out.effects.is_empty());
                return true;
            }
            false
        });
        assert!(matches!(failed.result(), Some(Err(_))));
        assert!(!ctrl.has_host_consent());

        let bytes = package_zip(
            "demo.dialog",
            &[Capability::UrlResolver],
            &[],
            &["https://video.example/*"],
            None,
            &build_routed_wat(&[], &command_reply(vec![])),
        );
        let (old_id, old) = begin(&mut ctrl, bytes.clone());
        drop(old);
        wait_until("cancelled review dismissed", || {
            let report = ctrl.window.poll();
            let out = ctrl.apply_poll_report(&mut ctx, report, Instant::now());
            assert!(!out.domain.consent_changed && !ctrl.has_host_consent());
            !ctrl.github.dialog_reviews.contains_key(&old_id)
        });
        let (retry_id, retry) = begin(&mut ctrl, bytes.clone());
        assert_ne!(failed, retry);
        assert!(
            ctrl.finish_dialog_review(old_id, Some(ErrorCode::Cancelled))
                .is_none()
        );
        assert!(retry.reviewing());
        wait_until("retry reaches permission review", || {
            let report = ctrl.window.poll();
            let out = ctrl.apply_poll_report(&mut ctx, report, Instant::now());
            if retry.result().is_some() {
                assert!(out.domain.close_overlays && out.domain.consent_changed);
                return true;
            }
            false
        });
        assert_eq!(retry.result(), Some(Ok(retry_id)));
        assert_eq!(ctrl.active_consent_id(), Some(retry_id));
        assert!(matches!(failed.result(), Some(Err(_))));

        // Another approval can arrive while a Settings download is in flight.
        let (_, late) = begin(&mut ctrl, bytes);
        wait_until("existing consent keeps its identity", || {
            let report = ctrl.window.poll();
            let out = ctrl.apply_poll_report(&mut ctx, report, Instant::now());
            assert!(!out.domain.close_overlays && !out.domain.consent_changed);
            assert_eq!(ctrl.active_consent_id(), Some(retry_id));
            late.result().is_some()
        });
        assert!(matches!(late.result(), Some(Err(_))));
        ctrl.shutdown();
    }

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
                published_after_archive: None,
                release_tag: Some("v2".into()),
                archive_sha256: None,
            };
            ctrl.github.upgrades.insert(
                "test.github".into(),
                GithubUpgradePhase::DeferredIdle(StagedIdleUpdate {
                    manual: false,
                    retry_card: None,
                    version: "2".into(),
                    download_url:
                        "https://github.com/Owner/Repo/releases/download/v2/test.github.irisplugin"
                            .into(),
                    bytes: vec![],
                    source,
                }),
            );
            ctrl.on_github_policy_updated("test.github", false);
            assert!(!ctrl.github.upgrades.contains_key("test.github"));
            assert!(ctrl.github_card_state("test.github").is_none());
            assert!(ctrl.github.blocked_auto_updates.contains("test.github"));
            ctrl.on_github_policy_updated("test.github", true);
            assert!(!ctrl.github.blocked_auto_updates.contains("test.github"));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn github_mirror_syncs_parsed_spec_and_fetching_review_preserves_card_state() {
        let root = std::env::temp_dir().join(format!(
            "iris-github-state-machine-{}-{}",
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

            // Sibling window receiving mirror must match `is_github_spec_installing` across
            // alternate specifier forms and ASCII casing for the same package target.
            let mirror = PluginGithubMirror {
                installing_spec: Some("github:owner/demo-plugin#v1.0.0".into()),
                ..Default::default()
            };
            assert!(ctrl.apply_github_mirror(&mirror));
            assert!(ctrl.is_github_spec_installing("OWNER/demo-plugin@v1.0.0"));
            assert!(ctrl.is_github_spec_installing("owner/demo-plugin#v1.0.0"));
            assert!(!ctrl.is_github_spec_installing("owner/demo-plugin#v2.0.0"));

            // FetchingReview retains card state and duplicate open click returns gentle progress toast.
            let card = PluginGithubCardState::PendingPermissionReview {
                version: "2.0.0".into(),
                new_permissions: vec![Capability::NetHttp],
                network_changed: false,
            };
            ctrl.enable_github_updater();
            ctrl.github.upgrades.insert(
                "demo.plug".into(),
                GithubUpgradePhase::Escalated(EscalatedGithubUpgrade {
                    card: card.clone(),
                    meta: Some(PendingGithubReviewMeta {
                        download_url: "invalid".into(),
                        source: GithubSourceRecord {
                            owner: "owner".into(),
                            repo: "repo".into(),
                            pinned_tag: None,
                            published_after_archive: None,
                            release_tag: Some("v2.0.0".into()),
                            archive_sha256: Some("a".repeat(64)),
                            auto_update: true,
                        },
                    }),
                }),
            );
            assert!(ctrl.open_plugin_github_review("demo.plug").status_changed);
            assert_eq!(ctrl.github_card_state("demo.plug"), Some(card));
            let dup = ctrl.open_plugin_github_review("demo.plug");
            assert!(dup.effects.iter().any(|e| matches!(
                e,
                crate::plugins::PluginSideEffect::ShowToast {
                    is_error: false,
                    ..
                }
            )));
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
