//! Headless state for the read-only community plugin & theme directory (`registry.json`)
//! and grouped capability audit summary for installed plugins.

use std::collections::BTreeSet;
use std::sync::Arc;

use iris_api::UiThemeSpec;
use iris_api::v2::{Capability, Manifest};
use iris_core::locale::UiLocale;
use iris_core::text::CaseInsensitiveNeedle;
use iris_plugin_host::{PluginInfo, PluginRegistry, RegistryEntry, RegistryKind};

use super::PluginController;
use super::ports::PluginBatchOutcome;

/// Selectable plugin theme entry exposed to Settings -> Appearance and Command Palette.
///
/// Only emitted for enabled plugins that BOTH declare a theme AND hold [`Capability::UiTheme`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginThemeOption {
    pub plugin_id: String,
    pub theme_id: String,
    pub display_name: String,
}

/// Theme capability and permission status for an installed plugin card in Settings -> Plugins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginThemeStatus {
    /// Plugin does not declare a UI theme.
    None,
    /// Plugin declares a UI theme and holds an active [`Capability::UiTheme`] grant.
    Granted { enabled: bool, active: bool },
    /// Plugin declares a UI theme, but [`Capability::UiTheme`] has not been granted.
    PermissionDenied,
}

fn manifest_of(info: &PluginInfo) -> Option<&Manifest> {
    info.binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref())
}

/// A live snapshot for one declared feature. Reading it never wakes a plugin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DependencyStatus {
    Missing,
    DifferentSource,
    InvalidPackage,
    Outdated { pinned: bool },
    Disabled,
    Suspended,
    UnsupportedContract,
    Available,
}

pub(super) fn supports_dependency_contract(
    dep: &iris_api::v2::PluginDependency,
    manifest: &Manifest,
) -> bool {
    dep.contract.as_ref().is_none_or(|required| {
        manifest.delivery_contracts.contains(required)
            && manifest.entry.is_some()
            && manifest
                .api_version
                .as_deref()
                .and_then(iris_api::ApiVersion::parse)
                .is_some_and(|v| v.supports(iris_api::CATALOG_API))
    })
}

/// Host services use the plugin API version as their minimum version.
/// This reserved target never resolves to a package, even from a local installation.
pub(super) const NOTES: &str = "iris.notes";

pub fn dependency_status(
    dep: &iris_api::v2::PluginDependency,
    info: Option<&PluginInfo>,
) -> DependencyStatus {
    use DependencyStatus as Status;
    use iris_plugin_host::{PluginStatus, RuntimeState};
    if dep.id == NOTES {
        if dep.github_spec.is_some() {
            return Status::DifferentSource;
        }
        let Some(min) = iris_api::ApiVersion::parse(&dep.min_version) else {
            return Status::InvalidPackage;
        };
        if iris_api::ApiVersion::parse(iris_api::PLUGIN_API_VERSION)
            .is_none_or(|host| !host.supports(min))
        {
            return Status::Outdated { pinned: false };
        }
        return if dep
            .contract
            .as_ref()
            .is_some_and(|c| c.id == "notes.append" && c.version == 1)
        {
            Status::Available
        } else {
            Status::UnsupportedContract
        };
    }
    let Some(info) = info.filter(|i| i.id.eq_ignore_ascii_case(&dep.id)) else {
        return Status::Missing;
    };
    let source = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed))
        .and_then(|installed| installed.github.as_deref());
    if let Some(gh) = source
        && !dep
            .github_spec
            .as_deref()
            .and_then(|spec| spec.split_once('/'))
            .is_some_and(|(owner, repo)| {
                owner.eq_ignore_ascii_case(&gh.owner) && repo.eq_ignore_ascii_case(&gh.repo)
            })
    {
        return Status::DifferentSource;
    }
    let Some(manifest) = manifest_of(info) else {
        return Status::InvalidPackage;
    };
    if !manifest.id.eq_ignore_ascii_case(&dep.id)
        || !info.api_compatibility().is_compatible()
        || matches!(info.status, PluginStatus::Failed(_))
        || matches!(info.runtime_state, RuntimeState::SecurityBlocked { .. })
    {
        return Status::InvalidPackage;
    }
    let (Some(current), Some(min)) = (
        iris_api::ApiVersion::parse(&manifest.version),
        iris_api::ApiVersion::parse(&dep.min_version),
    ) else {
        return Status::InvalidPackage;
    };
    if current < min {
        return Status::Outdated {
            pinned: source.is_some_and(|gh| gh.is_pinned()),
        };
    }
    if !info.enabled
        || matches!(info.status, PluginStatus::Disabled | PluginStatus::Stopping)
        || matches!(info.runtime_state, RuntimeState::Disabled)
    {
        return Status::Disabled;
    }
    if info.runtime_auto_paused
        || matches!(info.status, PluginStatus::FaultSuspended)
        || matches!(info.runtime_state, RuntimeState::FaultSuspended { .. })
    {
        return Status::Suspended;
    }
    if !supports_dependency_contract(dep, manifest) {
        return Status::UnsupportedContract;
    }
    Status::Available
}

/// Lists enabled plugins that BOTH declare a theme AND hold an active [`Capability::UiTheme`] grant.
pub fn plugin_theme_options(plugins: &[PluginInfo]) -> Vec<PluginThemeOption> {
    plugins
        .iter()
        .filter(|info| info.enabled && info.has_ui_theme_grant())
        .filter_map(|info| {
            let manifest = manifest_of(info)?;
            let theme = manifest.theme.as_ref()?;
            let display_name = theme
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let m = manifest.name.trim();
                    (!m.is_empty()).then_some(m)
                })
                .unwrap_or(info.id.as_str())
                .to_owned();
            Some(PluginThemeOption {
                plugin_id: info.id.clone(),
                theme_id: format!("plugin:{}", info.id),
                display_name,
            })
        })
        .collect()
}

/// Returns the explicit theme grant/activation status of `info` relative to `active_theme_id`.
pub fn plugin_theme_status_for(info: &PluginInfo, active_theme_id: &str) -> PluginThemeStatus {
    if manifest_of(info).is_none_or(|m| m.theme.is_none()) {
        return PluginThemeStatus::None;
    }
    if !info.has_ui_theme_grant() {
        return PluginThemeStatus::PermissionDenied;
    }
    let active = active_theme_id
        .strip_prefix("plugin:")
        .is_some_and(|pid| pid.eq_ignore_ascii_case(&info.id));
    PluginThemeStatus::Granted {
        enabled: info.enabled,
        active,
    }
}

/// Resolves the best display name for an active plugin theme (falling back through
/// runtime `UiThemeSpec::name`, manifest `theme.name`, manifest `name`, and `plugin_id`).
pub(crate) fn plugin_theme_display_name(
    plugins: &[PluginInfo],
    plugin_id: &str,
    active_spec: Option<&UiThemeSpec>,
) -> String {
    if let Some(name) = active_spec
        .and_then(|s| s.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_owned();
    }
    if let Some(manifest) = plugins
        .iter()
        .find(|p| p.id.eq_ignore_ascii_case(plugin_id))
        .and_then(manifest_of)
    {
        if let Some(name) = manifest
            .theme
            .as_ref()
            .and_then(|t| t.name.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return name.to_owned();
        }
        let m = manifest.name.trim();
        if !m.is_empty() {
            return m.to_owned();
        }
    }
    plugin_id.to_owned()
}

/// High-signal security capability buckets surfaced in the Plugin Capability Audit card.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AuditCapabilityGroup {
    Network,
    PlaybackControl,
    AnnotationsWrite,
    UiTheme,
    MediaSource,
}

impl AuditCapabilityGroup {
    pub const ALL: [Self; 5] = [
        Self::Network,
        Self::PlaybackControl,
        Self::AnnotationsWrite,
        Self::UiTheme,
        Self::MediaSource,
    ];
}

/// One installed plugin holding a capability within an [`AuditCapabilityGroup`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityAuditEntry {
    pub plugin_id: String,
    pub plugin_name: String,
    pub enabled: bool,
    pub official: bool,
}

/// Grouped capability audit bucket for Settings -> Plugins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilityAuditGroup {
    pub group: AuditCapabilityGroup,
    pub entries: Vec<CapabilityAuditEntry>,
}

/// Read-only community directory browse/filter state owned by [`PluginController`].
#[derive(Clone, Debug, Default)]
pub struct PluginDirectoryState {
    pub registry: Option<Arc<PluginRegistry>>,
    pub loading: bool,
    pub last_error: Option<String>,
    pub category_filter: Option<RegistryKind>,
}

fn entry_matches_token(
    entry: &RegistryEntry,
    token: &CaseInsensitiveNeedle,
    scratch: &mut String,
) -> bool {
    token.matches_with_scratch(&entry.id, scratch)
        || token.matches_with_scratch(&entry.name, scratch)
        || entry
            .name_en
            .as_deref()
            .is_some_and(|s| token.matches_with_scratch(s, scratch))
        || entry
            .tags
            .iter()
            .any(|tag| token.matches_with_scratch(tag, scratch))
        || entry
            .author
            .as_deref()
            .is_some_and(|s| token.matches_with_scratch(s, scratch))
        || token.matches_with_scratch(&entry.summary, scratch)
        || entry
            .summary_en
            .as_deref()
            .is_some_and(|s| token.matches_with_scratch(s, scratch))
}

/// Filters `registry.entries` by optional category and case-insensitive whitespace tokens
/// across `id`, `name`, `name_en`, `summary`, `summary_en`, `tags`, and `author`.
pub fn filtered_registry_entries<'a>(
    registry: &'a PluginRegistry,
    category: Option<RegistryKind>,
    query: &str,
) -> Vec<&'a RegistryEntry> {
    let tokens: Vec<CaseInsensitiveNeedle> = query
        .split_whitespace()
        .map(CaseInsensitiveNeedle::new)
        .filter(|t| !t.is_empty())
        .collect();
    let mut scratch = String::new();
    registry
        .entries
        .iter()
        .filter(|entry| {
            if let Some(kind) = category
                && entry.kind != kind
            {
                return false;
            }
            if tokens.is_empty() {
                return true;
            }
            tokens
                .iter()
                .all(|tok| entry_matches_token(entry, tok, &mut scratch))
        })
        .collect()
}

fn granted_capabilities_of(info: &PluginInfo) -> BTreeSet<Capability> {
    if let Some(ins) = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed))
    {
        return ins.grants.clone();
    }
    if let Some(manifest) = info
        .binding
        .as_ref()
        .map(|b| b.manifest.as_ref())
        .or(info.manifest.as_deref())
    {
        return manifest.permissions.iter().copied().collect();
    }
    BTreeSet::new()
}

fn audit_groups_for_capability(cap: Capability) -> Option<AuditCapabilityGroup> {
    match cap {
        Capability::UploadSelection
        | Capability::NetHttp
        | Capability::NetTcp
        | Capability::NetWs => Some(AuditCapabilityGroup::Network),
        Capability::ControlPlayback => Some(AuditCapabilityGroup::PlaybackControl),
        Capability::Annotations => Some(AuditCapabilityGroup::AnnotationsWrite),
        Capability::UiTheme => Some(AuditCapabilityGroup::UiTheme),
        Capability::MediaSource => Some(AuditCapabilityGroup::MediaSource),
        Capability::ReadState
        | Capability::UrlResolver
        | Capability::MediaEnhance
        | Capability::Secrets
        | Capability::Notifications
        | Capability::UiDockPanel
        | Capability::InsertVideoFrame
        | Capability::ReadSubtitleCue
        | Capability::TranscribeAudio
        | Capability::ReadMediaAudio
        | Capability::ReadLocalFiles
        | Capability::UiTextChanges
        | Capability::UiSidebar
        | Capability::UiStatus
        | Capability::UiOverlay
        | Capability::UiToolbar
        | Capability::UiModal
        | Capability::ReadChapters
        | Capability::SubtitleTranslate => None,
    }
}

fn has_public_network(info: &PluginInfo) -> bool {
    if let Some(ins) = info
        .installed
        .as_ref()
        .or_else(|| info.binding.as_ref().map(|b| &b.installed))
    {
        return ins.network.net_public;
    }
    info.binding
        .as_ref()
        .map(|b| b.manifest.network.net_public)
        .or_else(|| info.manifest.as_deref().map(|m| m.network.net_public))
        .unwrap_or(false)
}

/// Groups installed plugins into the 5 high-signal capability buckets for security audit display.
pub fn capability_audit_groups(plugins: &[PluginInfo]) -> Vec<CapabilityAuditGroup> {
    let mut buckets: Vec<CapabilityAuditGroup> = AuditCapabilityGroup::ALL
        .into_iter()
        .map(|group| CapabilityAuditGroup {
            group,
            entries: Vec::new(),
        })
        .collect();

    for info in plugins {
        let grants = granted_capabilities_of(info);
        if grants.is_empty() {
            continue;
        }
        let mut matched = BTreeSet::new();
        for cap in grants {
            if let Some(group) = audit_groups_for_capability(cap) {
                matched.insert(group);
            }
        }
        if has_public_network(info) {
            matched.insert(AuditCapabilityGroup::Network);
        }
        if matched.is_empty() {
            continue;
        }
        let plugin_name = info
            .binding
            .as_ref()
            .map(|b| b.manifest.name.clone())
            .or_else(|| info.manifest.as_deref().map(|m| m.name.clone()))
            .unwrap_or_else(|| info.id.clone());
        let official = info.id.to_ascii_lowercase().starts_with("iris.");
        for group in matched {
            if let Some(bucket) = buckets.iter_mut().find(|b| b.group == group) {
                bucket.entries.push(CapabilityAuditEntry {
                    plugin_id: info.id.clone(),
                    plugin_name: plugin_name.clone(),
                    enabled: info.enabled,
                    official,
                });
            }
        }
    }

    buckets
}

impl PluginController {
    pub fn plugin_directory(&self) -> &PluginDirectoryState {
        &self.directory
    }

    pub fn set_plugin_directory_category(&mut self, category: Option<RegistryKind>) {
        self.directory.category_filter = category;
    }

    /// Triggers an asynchronous HTTPS fetch of the read-only community plugin & theme directory
    /// on the existing `PluginUpdaterHandle` worker thread (zero new OS threads).
    pub fn refresh_plugin_directory(&mut self) -> bool {
        if self.safe_mode
            || !self
                .github
                .handle
                .as_ref()
                .is_some_and(|handle| handle.is_enabled())
        {
            self.directory.loading = false;
            self.directory.last_error = Some(
                self.locale
                    .pick(
                        "插件目录网络服务未启用",
                        "Plugin directory service is disabled",
                    )
                    .to_owned(),
            );
            return false;
        }
        let started = self
            .github
            .handle
            .as_ref()
            .is_some_and(|handle| handle.start_registry_fetch());
        if started {
            self.directory.loading = true;
            self.directory.last_error = None;
        }
        started
    }

    pub fn filtered_directory_entries(&self, query: &str) -> Vec<&RegistryEntry> {
        let Some(ref reg) = self.directory.registry else {
            return Vec::new();
        };
        filtered_registry_entries(reg, self.directory.category_filter, query)
    }

    pub fn capability_audit_summary(&self) -> Vec<CapabilityAuditGroup> {
        capability_audit_groups(self.window.list())
    }

    /// Validates host version compatibility for a community directory entry and delegates
    /// installation 100% into [`Self::install_plugin_from_github`] (preserving full SHA-256
    /// verification and the native Host Permission Review modal).
    pub fn install_registry_entry(
        &mut self,
        entry_id: &str,
        host_version: &str,
    ) -> Result<PluginBatchOutcome, String> {
        let registry = self.directory.registry.clone();
        let entry = registry
            .as_ref()
            .and_then(|reg| reg.entries.iter().find(|e| e.id == entry_id))
            .ok_or_else(|| {
                self.locale
                    .pick("未在目录中找到该插件条目", "Directory entry not found")
                    .to_owned()
            })?;

        if !entry.is_compatible_with_host(host_version) {
            let min = entry.min_iris_version.as_deref().unwrap_or("?");
            return Err(match self.locale {
                UiLocale::ZhHans => {
                    format!("此插件需要 Iris v{min} 及以上版本（当前 v{host_version}）")
                }
                UiLocale::En => {
                    format!("Requires Iris v{min} or newer (current v{host_version})")
                }
            });
        }

        let api_compat = entry.api_compatibility();
        if let Some(msg) = iris_plugin_host::format_api_incompatibility(&api_compat, self.locale) {
            return Err(msg);
        }

        self.install_plugin_from_github(&entry.github_spec)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use iris_api::v2::{Capability, Manifest};
    use iris_plugin_host::{
        Installed, PluginInfo, PluginRegistry, PluginStatus, RegistryEntry, RegistryKind,
        RuntimeState,
    };

    use super::{
        AuditCapabilityGroup, PluginThemeStatus, capability_audit_groups,
        filtered_registry_entries, plugin_theme_options, plugin_theme_status_for,
    };

    #[test]
    fn optional_feature_status_follows_live_installation_in_priority_order() {
        use super::{DependencyStatus as State, dependency_status};
        use serde_json::json;
        let dep = serde_json::from_value(json!({
            "id":"vendor.notes","github_spec":"Author/Notes","min_version":"1.2.0",
            "feature":"Notes","contract":{"id":"append","version":1}
        }))
        .unwrap();
        let state = |i: &PluginInfo| dependency_status(&dep, Some(i));
        let mut plugin = PluginInfo {
            activation: Default::default(),
            id:"vendor.notes".into(),enabled:false,status:PluginStatus::Disabled,
            runtime_state:RuntimeState::Disabled,runtime_auto_paused:false,
            installed:Some(serde_json::from_value(json!({
                "plugin_id":"vendor.notes","installation_id":"inst-notes","digest":vec![1u8;32],
                "object":"","grants":[],"network":{},"github":{"owner":"wrong","repo":"notes","pinned_tag":"v1.1.0","auto_update":false}
            })).unwrap()),
            manifest:None, binding:None, workbench:None, sources:None, source_summaries:Default::default()
        };
        assert_eq!(dependency_status(&dep, None), State::Missing);
        assert_eq!(state(&plugin), State::DifferentSource);
        plugin
            .installed
            .as_mut()
            .unwrap()
            .github
            .as_mut()
            .unwrap()
            .owner = "author".into();
        assert_eq!(state(&plugin), State::InvalidPackage);
        let mut manifest: Manifest = serde_json::from_value(json!({
            "id":"vendor.notes","name":"Notes","version":"1.1.0","protocol":2,"abi":2,
            "entry":"plugin.wasm","api_version":"9.0.0"
        }))
        .unwrap();
        plugin.manifest = Some(Arc::new(manifest.clone()));
        assert_eq!(state(&plugin), State::InvalidPackage);
        manifest.api_version = Some("0.1.7".into());
        plugin.manifest = Some(Arc::new(manifest.clone()));
        assert_eq!(state(&plugin), State::Outdated { pinned: true });
        plugin
            .installed
            .as_mut()
            .unwrap()
            .github
            .as_mut()
            .unwrap()
            .pinned_tag = None;
        assert_eq!(state(&plugin), State::Outdated { pinned: false });
        manifest.version = "1.10.0".into();
        plugin.manifest = Some(Arc::new(manifest.clone()));
        assert_eq!(state(&plugin), State::Disabled);
        plugin.enabled = true;
        plugin.status = PluginStatus::FaultSuspended;
        plugin.runtime_state = RuntimeState::Dormant;
        assert_eq!(state(&plugin), State::Suspended);
        plugin.status = PluginStatus::Dormant;
        assert_eq!(state(&plugin), State::UnsupportedContract);
        manifest
            .delivery_contracts
            .push(iris_api::v2::DeliveryContract {
                id: "append".into(),
                version: 2,
            });
        plugin.manifest = Some(Arc::new(manifest.clone()));
        assert_eq!(state(&plugin), State::UnsupportedContract);
        manifest.delivery_contracts[0].version = 1;
        plugin.manifest = Some(Arc::new(manifest.clone()));
        assert_eq!(state(&plugin), State::UnsupportedContract);
        manifest.api_version = Some("0.1.8".into());
        plugin.manifest = Some(Arc::new(manifest));
        for status in [
            PluginStatus::Dormant,
            PluginStatus::Loading,
            PluginStatus::Ready,
        ] {
            plugin.status = status;
            assert_eq!(state(&plugin), State::Available);
        }
        plugin.installed.as_mut().unwrap().github = None;
        plugin.runtime_state = RuntimeState::Standby { since_ms: 1 };
        assert_eq!(state(&plugin), State::Available);
        plugin.runtime_auto_paused = true;
        assert_eq!(state(&plugin), State::Suspended);
        plugin.runtime_auto_paused = false;
        Arc::make_mut(plugin.manifest.as_mut().unwrap()).version = "1.0.0".into();
        assert_eq!(state(&plugin), State::Outdated { pinned: false });
    }

    fn sample_registry() -> PluginRegistry {
        PluginRegistry {
            schema_version: 2,
            updated_at: Some("2026-12-04".into()),
            entries: vec![
                RegistryEntry {
                    id: "example.daylight-studio".into(),
                    name: "晴日工作室".into(),
                    name_en: Some("Daylight Studio".into()),
                    summary: "浅色主题".into(),
                    summary_en: Some("Light theme".into()),
                    kind: RegistryKind::Theme,
                    github_spec: "iris-plugins/iris".into(),
                    author: Some("Iris Examples".into()),
                    tags: vec!["light".into(), "svg".into()],
                    homepage: None,
                    min_iris_version: Some("0.0.10".into()),
                    api_version: Some(iris_api::PLUGIN_API_VERSION.into()),
                    dependencies: vec![],
                    permissions_hint: vec![Capability::UiTheme],
                },
                RegistryEntry {
                    id: "example.watch-stats".into(),
                    name: "观影计时".into(),
                    name_en: Some("Watch Stats".into()),
                    summary: "统计插件".into(),
                    summary_en: Some("Stats tool".into()),
                    kind: RegistryKind::Tool,
                    github_spec: "iris-plugins/iris".into(),
                    author: Some("Community".into()),
                    tags: vec!["stats".into()],
                    homepage: None,
                    min_iris_version: Some("0.0.7".into()),
                    api_version: None,
                    dependencies: vec![],
                    permissions_hint: vec![Capability::ReadState, Capability::ControlPlayback],
                },
            ],
        }
    }

    #[test]
    fn filtered_registry_entries_matches_category_and_bilingual_tokens() {
        let reg = sample_registry();
        assert_eq!(filtered_registry_entries(&reg, None, "").len(), 2);
        assert_eq!(
            filtered_registry_entries(&reg, Some(RegistryKind::Theme), "").len(),
            1
        );
        assert_eq!(
            filtered_registry_entries(&reg, None, "daylight svg").len(),
            1
        );
        assert_eq!(filtered_registry_entries(&reg, None, "计时").len(), 1);
        assert!(filtered_registry_entries(&reg, Some(RegistryKind::Source), "").is_empty());

        assert!(reg.entries[0].is_compatible_with_host("0.0.11"));
        assert!(!reg.entries[0].is_compatible_with_host("0.0.9"));
        assert!(reg.entries[0].api_compatibility().is_compatible());
        assert_eq!(
            reg.entries[1].api_compatibility(),
            iris_api::ApiCompatibility::MissingApiVersion
        );
        assert_eq!(
            reg.entries[0].github_owner().as_deref(),
            Some("iris-plugins")
        );
    }

    #[test]
    fn install_registry_entry_rejects_incompatible_api_version() {
        use std::time::Instant;

        use iris_core::vault::CredentialVault;
        use iris_plugin_host::PluginHost;

        let dir = std::env::temp_dir().join(format!(
            "iris-dir-api-compat-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let host = PluginHost::open_in(&dir, CredentialVault::in_memory(), &[], false)
            .expect("open plugin host");
        let (mut ctrl, _wake) =
            super::PluginController::open_window(host, &[], "graphite", Instant::now());
        ctrl.set_locale(super::UiLocale::En);
        let mut registry = sample_registry();
        registry.updated_at = None;
        registry.entries.truncate(1);
        let entry = &mut registry.entries[0];
        entry.id = "example.future".into();
        entry.kind = RegistryKind::Tool;
        ctrl.directory.registry = Some(Arc::new(registry));
        ctrl.set_plugin_directory_category(Some(RegistryKind::Tool));
        let mut mirror = ctrl.export_github_mirror();
        let revised = mirror.directory_registry.as_mut().unwrap();
        Arc::make_mut(revised).entries[0].api_version = Some("9.0.0".into());
        assert!(ctrl.apply_github_mirror(&mirror));
        assert!(!ctrl.apply_github_mirror(&mirror));
        assert_eq!(ctrl.filtered_directory_entries("").len(), 1);
        assert_eq!(
            ctrl.plugin_directory().category_filter,
            Some(RegistryKind::Tool)
        );

        let err = ctrl
            .install_registry_entry("example.future", "0.0.25")
            .unwrap_err();
        assert!(
            err.contains("9.0.0") && err.contains(iris_api::PLUGIN_API_VERSION),
            "unexpected error: {err}"
        );
        ctrl.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capability_audit_groups_buckets_installed_grants_cleanly() {
        let mk_info = |id: &str, name: &str, grants: &[Capability], net_public: bool| {
            let installed: Installed = serde_json::from_value(serde_json::json!({
                "plugin_id": id,
                "installation_id": "inst-1",
                "digest": vec![0u8; 32],
                "object": "",
                "grants": grants,
                "network": { "net_public": net_public }
            }))
            .expect("valid Installed fixture");
            let manifest: Manifest = serde_json::from_value(serde_json::json!({
                "id": id,
                "name": name,
                "version": "0.0.7",
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
                "permissions": grants
            }))
            .expect("valid Manifest fixture");
            PluginInfo {
                activation: Default::default(),
                id: id.into(),
                enabled: true,
                status: PluginStatus::Ready,
                runtime_state: RuntimeState::Running {
                    reasons: Vec::new(),
                },
                runtime_auto_paused: false,
                installed: Some(installed),
                manifest: Some(Arc::new(manifest)),
                workbench: None,
                binding: None,
                sources: None,
                source_summaries: Default::default(),
            }
        };

        let plugins = vec![
            mk_info(
                "iris.webdav",
                "WebDAV",
                &[Capability::NetHttp, Capability::MediaSource],
                true,
            ),
            mk_info(
                "example.watch-stats",
                "Watch Stats",
                &[Capability::ControlPlayback, Capability::Annotations],
                false,
            ),
            mk_info(
                "example.daylight",
                "Daylight",
                &[Capability::UiTheme],
                false,
            ),
        ];

        let groups = capability_audit_groups(&plugins);
        let count_for = |g: AuditCapabilityGroup| {
            groups
                .iter()
                .find(|b| b.group == g)
                .map(|b| b.entries.len())
                .unwrap_or(0)
        };
        // NetHttp + NetPublic collapse into a single Network entry for iris.webdav.
        assert_eq!(count_for(AuditCapabilityGroup::Network), 1);
        assert_eq!(count_for(AuditCapabilityGroup::MediaSource), 1);
        assert_eq!(count_for(AuditCapabilityGroup::PlaybackControl), 1);
        assert_eq!(count_for(AuditCapabilityGroup::AnnotationsWrite), 1);
        assert_eq!(count_for(AuditCapabilityGroup::UiTheme), 1);
    }

    #[test]
    fn plugin_theme_options_requires_both_declared_theme_and_ui_theme_grant() {
        let mk_theme_plugin = |id: &str, enabled: bool, has_theme: bool, granted_ui_theme: bool| {
            let grants: Vec<Capability> = if granted_ui_theme {
                vec![Capability::UiTheme]
            } else {
                Vec::new()
            };
            let installed: Installed = serde_json::from_value(serde_json::json!({
                "plugin_id": id,
                "installation_id": format!("inst-{id}"),
                "digest": vec![0u8; 32],
                "object": "",
                "grants": grants,
                "network": {}
            }))
            .expect("valid Installed");
            let mut m_val = serde_json::json!({
                "id": id,
                "name": format!("Name {id}"),
                "version": "0.1.0",
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
                "permissions": grants
            });
            if has_theme {
                m_val["theme"] = serde_json::json!({
                    "name": format!("Theme {id}")
                });
            }
            let manifest: Manifest = serde_json::from_value(m_val).expect("valid Manifest");
            PluginInfo {
                activation: Default::default(),
                id: id.into(),
                enabled,
                status: PluginStatus::Ready,
                runtime_state: if enabled {
                    RuntimeState::Running {
                        reasons: Vec::new(),
                    }
                } else {
                    RuntimeState::Disabled
                },
                runtime_auto_paused: false,
                installed: Some(installed),
                manifest: Some(Arc::new(manifest)),
                workbench: None,
                binding: None,
                sources: None,
                source_summaries: Default::default(),
            }
        };

        let plugins = vec![
            mk_theme_plugin("good.theme", true, true, true),
            mk_theme_plugin("denied.theme", true, true, false),
            mk_theme_plugin("disabled.theme", false, true, true),
            mk_theme_plugin("no-theme.granted", true, false, true),
        ];

        let options = plugin_theme_options(&plugins);
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].plugin_id, "good.theme");
        assert_eq!(options[0].theme_id, "plugin:good.theme");
        assert_eq!(options[0].display_name, "Theme good.theme");

        assert_eq!(
            plugin_theme_status_for(&plugins[0], "plugin:good.theme"),
            PluginThemeStatus::Granted {
                enabled: true,
                active: true,
            }
        );
        assert_eq!(
            plugin_theme_status_for(&plugins[1], "graphite"),
            PluginThemeStatus::PermissionDenied
        );
        assert_eq!(
            plugin_theme_status_for(&plugins[2], "graphite"),
            PluginThemeStatus::Granted {
                enabled: false,
                active: false,
            }
        );
        assert_eq!(
            plugin_theme_status_for(&plugins[3], "graphite"),
            PluginThemeStatus::None
        );
    }

    #[test]
    fn filtered_registry_entries_unicode_and_mixed_cjk_ascii_parity() {
        let mk = |id: &str, name: &str, summary: &str, tags: &[&str]| RegistryEntry {
            id: id.into(),
            name: name.into(),
            name_en: None,
            summary: summary.into(),
            summary_en: None,
            kind: RegistryKind::Tool,
            github_spec: "owner/repo".into(),
            author: Some("Author".into()),
            tags: tags.iter().map(|s| (*s).into()).collect(),
            homepage: None,
            min_iris_version: None,
            api_version: None,
            dependencies: vec![],
            permissions_hint: Vec::new(),
        };
        let registry = PluginRegistry {
            schema_version: 2,
            updated_at: None,
            entries: vec![
                mk("p.turkish", "İstanbul", "中文插件", &["theme"]),
                mk("p.kelvin", "Kelvin Tool", "温度", &["meter"]),
                mk("p.greek", "Σίγμα", "Alpha Beta", &["math"]),
                mk(
                    "p.mixed",
                    "Bilibili 弹幕源",
                    "支持 4K HDR",
                    &["video", "danmaku"],
                ),
            ],
        };
        for query in [
            "i",
            "k",
            "σ",
            "bilibili 4k",
            "弹幕 danmaku",
            "THEME 中文",
            "beta math",
        ] {
            let actual: Vec<&str> = filtered_registry_entries(&registry, None, query)
                .into_iter()
                .map(|e| e.id.as_str())
                .collect();
            let tokens: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
            let expected: Vec<&str> = registry
                .entries
                .iter()
                .filter(|e| {
                    let hay = format!(
                        "{} {} {} {} {} {} {}",
                        e.id.to_lowercase(),
                        e.name.to_lowercase(),
                        e.name_en.as_deref().unwrap_or("").to_lowercase(),
                        e.summary.to_lowercase(),
                        e.summary_en.as_deref().unwrap_or("").to_lowercase(),
                        e.author.as_deref().unwrap_or("").to_lowercase(),
                        e.tags.join(" ").to_lowercase(),
                    );
                    tokens.iter().all(|t| hay.contains(t))
                })
                .map(|e| e.id.as_str())
                .collect();
            assert_eq!(actual, expected, "mismatch for query `{query}`");
        }
    }
}
