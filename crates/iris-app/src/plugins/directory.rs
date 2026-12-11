//! Headless state for the read-only community plugin & theme directory (`registry.json`)
//! and grouped capability audit summary for installed plugins.

use std::collections::BTreeSet;

use iris_api::v2::{Capability, Manifest};
use iris_api::{ChromeStyle, DockMode, TitlebarMode, UiShellSpec, UiThemeSpec};
use iris_core::locale::UiLocale;
use iris_core::settings::{DockStyle, WindowFrame};
use iris_plugin_host::{PluginInfo, PluginRegistry, RegistryEntry, RegistryKind};

use super::PluginController;
use super::ports::PluginBatchOutcome;

/// Window layout a plugin theme recommends through its legacy `preferred_chrome_style` /
/// `shell` structure fields. Themes no longer apply these; the appearance page only offers
/// them as a one-click suggestion. `None` when the theme declares no structure.
pub fn theme_suggested_layout(
    preferred: Option<ChromeStyle>,
    shell: Option<&UiShellSpec>,
) -> Option<(WindowFrame, DockStyle)> {
    let mut layout = preferred.map(|style| match style {
        ChromeStyle::Standard => (WindowFrame::Standard, DockStyle::Standard),
        ChromeStyle::Floating => (WindowFrame::Frameless, DockStyle::Floating),
        ChromeStyle::DualRow => (WindowFrame::Standard, DockStyle::DualRow),
        ChromeStyle::Minimal => (WindowFrame::Frameless, DockStyle::Standard),
    });
    if let Some(shell) = shell {
        if let Some(titlebar) = shell.titlebar {
            let frame = match titlebar {
                TitlebarMode::Docked => WindowFrame::Standard,
                TitlebarMode::OverlayHover | TitlebarMode::Hidden => WindowFrame::Frameless,
            };
            layout.get_or_insert((frame, DockStyle::Standard)).0 = frame;
        }
        if shell.dock == Some(DockMode::FloatingAutoHide) {
            layout
                .get_or_insert((WindowFrame::Standard, DockStyle::Floating))
                .1 = DockStyle::Floating;
        }
    }
    layout
}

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
    pub registry: Option<PluginRegistry>,
    pub loading: bool,
    pub last_error: Option<String>,
    pub category_filter: Option<RegistryKind>,
}

struct SearchToken {
    lower: String,
    is_ascii: bool,
    may_fold_non_ascii: bool,
}

fn contains_ascii_ignore_case_raw(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let last = haystack.len() - nlen;
    let mut i = 0;
    while i <= last {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i..i + nlen].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Case-insensitive substring check that avoids UTF-8 decoding and heap allocations for ASCII
/// needles (even across CJK/mixed UTF-8 haystacks) while preserving exact Unicode parity with
/// `haystack.to_lowercase().contains(needle_lower)`.
fn contains_ignore_case(haystack: &str, token: &SearchToken, scratch: &mut String) -> bool {
    let needle_lower = token.lower.as_str();
    if needle_lower.is_empty() {
        return true;
    }
    if token.is_ascii {
        if contains_ascii_ignore_case_raw(haystack.as_bytes(), needle_lower.as_bytes()) {
            return true;
        }
        // Only U+0130 ('İ' -> "i\u{0307}") and U+212A ('K' -> "k") lowercase from non-ASCII to ASCII.
        if haystack.is_ascii()
            || !token.may_fold_non_ascii
            || (!haystack.contains('\u{0130}') && !haystack.contains('\u{212A}'))
        {
            return false;
        }
    } else if haystack.is_ascii() {
        return false;
    }
    if haystack.contains('\u{03A3}') {
        return haystack.to_lowercase().contains(needle_lower);
    }
    scratch.clear();
    for ch in haystack.chars() {
        for lc in ch.to_lowercase() {
            scratch.push(lc);
        }
    }
    scratch.contains(needle_lower)
}

fn entry_matches_token(entry: &RegistryEntry, token: &SearchToken, scratch: &mut String) -> bool {
    contains_ignore_case(&entry.id, token, scratch)
        || contains_ignore_case(&entry.name, token, scratch)
        || entry
            .name_en
            .as_deref()
            .is_some_and(|s| contains_ignore_case(s, token, scratch))
        || entry
            .tags
            .iter()
            .any(|tag| contains_ignore_case(tag, token, scratch))
        || entry
            .author
            .as_deref()
            .is_some_and(|s| contains_ignore_case(s, token, scratch))
        || contains_ignore_case(&entry.summary, token, scratch)
        || entry
            .summary_en
            .as_deref()
            .is_some_and(|s| contains_ignore_case(s, token, scratch))
}

/// Filters `registry.entries` by optional category and case-insensitive whitespace tokens
/// across `id`, `name`, `name_en`, `summary`, `summary_en`, `tags`, and `author`.
pub fn filtered_registry_entries<'a>(
    registry: &'a PluginRegistry,
    category: Option<RegistryKind>,
    query: &str,
) -> Vec<&'a RegistryEntry> {
    let tokens: Vec<SearchToken> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .map(|lower| {
            let is_ascii = lower.is_ascii();
            let may_fold_non_ascii =
                is_ascii && lower.as_bytes().iter().any(|&b| b == b'i' || b == b'k');
            SearchToken {
                lower,
                is_ascii,
                may_fold_non_ascii,
            }
        })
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
        Capability::NetHttp | Capability::NetTcp | Capability::NetWs => {
            Some(AuditCapabilityGroup::Network)
        }
        Capability::ControlPlayback => Some(AuditCapabilityGroup::PlaybackControl),
        Capability::Annotations => Some(AuditCapabilityGroup::AnnotationsWrite),
        Capability::UiTheme => Some(AuditCapabilityGroup::UiTheme),
        Capability::MediaSource => Some(AuditCapabilityGroup::MediaSource),
        _ => None,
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
        if !self.github.handle.is_enabled() {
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
        let started = self.github.handle.start_registry_fetch();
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
        let entry = self
            .directory
            .registry
            .as_ref()
            .and_then(|reg| reg.entries.iter().find(|e| e.id == entry_id))
            .cloned()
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
    };

    use super::{
        AuditCapabilityGroup, PluginThemeStatus, capability_audit_groups,
        filtered_registry_entries, plugin_theme_options, plugin_theme_status_for,
    };

    fn sample_registry() -> PluginRegistry {
        PluginRegistry {
            schema_version: 1,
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
                    api_version: Some("0.0.1".into()),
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
        assert!(reg.entries[1].api_compatibility().is_compatible());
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
            super::PluginController::open_window(host, &[], "graphite", Vec::new(), Instant::now());
        ctrl.set_locale(super::UiLocale::En);
        ctrl.directory.registry = Some(PluginRegistry {
            schema_version: 1,
            updated_at: None,
            entries: vec![RegistryEntry {
                id: "example.future".into(),
                name: "Future".into(),
                name_en: None,
                summary: "Needs newer host".into(),
                summary_en: None,
                kind: RegistryKind::Tool,
                github_spec: "iris-plugins/iris-plugin-future".into(),
                author: None,
                tags: Vec::new(),
                homepage: None,
                min_iris_version: None,
                api_version: Some("9.0.0".into()),
                permissions_hint: Vec::new(),
            }],
        });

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
                id: id.into(),
                enabled: true,
                status: PluginStatus::Ready,
                installed: Some(installed),
                manifest: Some(Arc::new(manifest)),
                binding: None,
                sources: None,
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
                    "name": format!("Theme {id}"),
                    "preferred_chrome_style": "floating"
                });
            }
            let manifest: Manifest = serde_json::from_value(m_val).expect("valid Manifest");
            PluginInfo {
                id: id.into(),
                enabled,
                status: PluginStatus::Ready,
                installed: Some(installed),
                manifest: Some(Arc::new(manifest)),
                binding: None,
                sources: None,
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
            permissions_hint: Vec::new(),
        };
        let registry = PluginRegistry {
            schema_version: 1,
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

    #[test]
    fn theme_layout_hints_become_suggestions_not_structure() {
        use iris_api::{ChromeStyle, DockMode, TitlebarMode, UiShellSpec};
        use iris_core::settings::{DockStyle, WindowFrame};

        assert_eq!(super::theme_suggested_layout(None, None), None);
        assert_eq!(
            super::theme_suggested_layout(Some(ChromeStyle::Minimal), None),
            Some((WindowFrame::Frameless, DockStyle::Standard))
        );
        let shell = UiShellSpec {
            titlebar: Some(TitlebarMode::OverlayHover),
            dock: Some(DockMode::FloatingAutoHide),
            ..UiShellSpec::default()
        };
        assert_eq!(
            super::theme_suggested_layout(None, Some(&shell)),
            Some((WindowFrame::Frameless, DockStyle::Floating))
        );
        let visual_only = UiShellSpec {
            hide_dividers: Some(true),
            ..UiShellSpec::default()
        };
        assert_eq!(
            super::theme_suggested_layout(None, Some(&visual_only)),
            None
        );
    }
}
