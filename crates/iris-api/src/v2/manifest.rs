use super::ViewerSpec;
pub use super::enhance::{SubtitleTransferMode, SubtitleTransferSpec};
use super::source::SourceDescriptor;
use crate::i18n::PluginLocalesSpec;
use crate::manifest::{
    has_disallowed_single_line_char, has_disallowed_text_char, is_safe_asset_path,
    validate_single_line, validate_text,
};
use crate::preset::validate_preset_spec;
use crate::workbench::validate_theme_spec;
use crate::workbench_view::WorkbenchSpec;
use crate::{CommandSpec, PresetSpec, SourceProviderSpec, UiThemeSpec};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewportGesture {
    SwipeUp,
    SwipeDown,
    SwipeLeft,
    SwipeRight,
    DoubleClick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ReadState,
    ControlPlayback,
    MediaSource,
    UrlResolver,
    MediaEnhance,
    Annotations,
    Secrets,
    Notifications,
    UiSidebar,
    UiDockPanel,
    UiTextChanges,
    InsertVideoFrame,
    ReadSubtitleCue,
    TranscribeAudio,
    /// Read bounded PCM segments of the current local file's selected audio track.
    ReadMediaAudio,
    ReadLocalFiles,
    /// Read only the selected resource through an isolated viewer invocation.
    ReadSelectedResource,
    UiStatus,
    UiOverlay,
    UiToolbar,
    UiModal,
    UiTheme,
    NetHttp,
    UploadSelection,
    NetWs,
    NetTcp,
    ReadChapters,
    SubtitleTranslate,
}

/// Declares a declarative UI component contribution targeting a workbench `ViewNode::Slot`
/// whose `accept` contract matches [`Self::slot_kind`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentSlotSpec {
    pub id: String,
    pub slot_kind: String,
    pub view: String,
    #[serde(default)]
    pub title: Option<String>,
}

/// Playback state keys that a plugin automation rule may target under host ownership arbitration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoRuleStateKey {
    PlaybackSpeed,
    AspectRatio,
    SubtitleSelection,
    Deinterlace,
    AudioEq,
}

/// Declares a playback automation rule for host consent disclosure and per-session ownership arbitration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoRuleSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub controls: Vec<AutoRuleStateKey>,
    #[serde(default)]
    pub default_enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkDeclaration {
    #[serde(default)]
    pub net_public: bool,
    #[serde(default)]
    pub net_hosts: Vec<HostRule>,
    #[serde(default)]
    pub public_ports: Vec<u16>,
    #[serde(default)]
    pub tcp_targets: Vec<HostRule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRule {
    pub host: String,
    pub schemes: Vec<String>,
    pub ports: Vec<u16>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub protocol: u32,
    pub abi: u32,
    #[serde(default)]
    pub api_version: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    pub entry: Option<String>,
    #[serde(default)]
    pub permissions: Vec<Capability>,
    #[serde(default)]
    pub network: NetworkDeclaration,
    /// Exact home-relative files (`~/.tool/auth.json`) readable with
    /// [`Capability::ReadLocalFiles`]; the host lists them before installation.
    #[serde(default)]
    pub local_files: Vec<String>,
    /// Experimental opt-in. A declaration never grants access to a file.
    #[serde(
        default,
        deserialize_with = "ViewerSpec::deserialize_declared",
        skip_serializing_if = "Option::is_none"
    )]
    pub viewer: Option<ViewerSpec>,
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
    /// Playback surface bindings to declared commands, scoped to the current source.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub viewport_gestures: std::collections::BTreeMap<ViewportGesture, String>,
    #[serde(default)]
    pub dock_panels: Vec<crate::DockPanelSpec>,
    #[serde(default)]
    pub sources: Vec<SourceDescriptor>,
    #[serde(default)]
    pub source_provider: Option<SourceProviderSpec>,
    #[serde(default)]
    pub theme: Option<UiThemeSpec>,
    #[serde(default)]
    pub url_patterns: Vec<String>,
    /// Plugin-specific secret/cookie/parameter names redacted by the host logger.
    #[serde(default)]
    pub sensitive_keys: Vec<String>,
    /// Opt-in event names for additive host events (`media_closed`, `media_ended`,
    /// `seeked`, `workspace_changed`, `queue_changed`). Existing v2 guests stay insulated.
    #[serde(default)]
    pub subscribe_events: Vec<String>,
    /// Optional declared command ID surfaced as a "Settings" button in Settings → Plugins.
    #[serde(default)]
    pub settings_command_id: Option<String>,
    /// Optional declarative workspace preset contributed by this plugin (at most one).
    #[serde(default)]
    pub preset: Option<PresetSpec>,
    /// Optional declarative custom workbench specification (`assets/*.json` views, icons, auxiliary windows).
    #[serde(default)]
    pub workbench: Option<WorkbenchSpec>,
    /// Optional packaged localization catalogs (`assets/*.json`) with BCP-47 fallback.
    #[serde(default)]
    pub locales: Option<PluginLocalesSpec>,
    /// Subtitle translation transfer boundary (required when requesting `Capability::SubtitleTranslate`).
    #[serde(default)]
    pub subtitle_transfer: Option<SubtitleTransferSpec>,
    /// Optional declarative component contributions mounted inside workbench `ViewNode::Slot` nodes.
    #[serde(default)]
    pub component_slots: Vec<ComponentSlotSpec>,
    /// Optional playback automation rules subject to host per-session ownership & manual takeover arbitration.
    #[serde(default)]
    pub auto_rules: Vec<AutoRuleSpec>,
    /// Optional functionality only. A declaration grants no permissions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<super::PluginDependency>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivery_contracts: Vec<super::DeliveryContract>,
}

impl Manifest {
    pub fn component_role(&self) -> crate::WorkbenchRole {
        crate::WorkbenchRole::Component {
            commands: self.commands.iter().map(|c| c.id.clone()).collect(),
            can_run: self.entry.is_some()
                && self.subscribe_events.iter().any(|e| e == "component_use")
                && self.supports_components(),
            overlay: self.permissions.contains(&Capability::UiOverlay),
        }
    }
    /// Isolated bundled plugin fonts and RTL structural layout mirroring (API >= 0.1.5).
    pub fn supports_workbench_ext(&self) -> bool {
        self.api_version
            .as_deref()
            .and_then(crate::ApiVersion::parse)
            .is_some_and(|v| v.supports(crate::WORKBENCH_EXT_API))
    }
    /// Dock panels, documents and media notes.
    pub fn supports_documents(&self) -> bool {
        self.requires_api_at_least(4)
    }
    fn requires_api_at_least(&self, patch: u64) -> bool {
        self.api_version
            .as_deref()
            .and_then(crate::ApiVersion::parse)
            .is_some_and(|v| {
                v.supports(crate::ApiVersion {
                    major: 0,
                    minor: 1,
                    patch,
                })
            })
    }
    pub fn supports_content(&self) -> bool {
        self.has_content_api() && self.subscribe_events.iter().any(|event| event == "content")
    }
    /// Static eligibility only. The host checks the actual grant for each opening.
    pub fn supports_viewer(&self) -> bool {
        self.viewer.is_some() && self.validate_viewer().is_ok()
    }

    fn validate_viewer(&self) -> Result<(), &'static str> {
        let declared = self.permissions.contains(&Capability::ReadSelectedResource);
        if declared != self.viewer.is_some() {
            return Err("viewer and read_selected_resource must be declared together");
        }
        if let Some(spec) = &self.viewer {
            if !matches!(self.entry.as_deref(), Some("plugin.wasm" | "plugin.js"))
                || !self
                    .api_version
                    .as_deref()
                    .and_then(crate::ApiVersion::parse)
                    .is_some_and(|v| v.supports(crate::VIEWER_API))
            {
                return Err("viewer requires API 0.0.10 and plugin.wasm or plugin.js");
            }
            spec.validate()?;
        }
        Ok(())
    }

    pub fn has_content_api(&self) -> bool {
        self.requires_api_at_least(3)
    }
    pub fn supports_components(&self) -> bool {
        self.requires_api_at_least(2)
    }

    /// Checks whether this manifest's declared `api_version` is compatible with `host_api`.
    pub fn check_api_compatibility(&self, host_api: &str) -> crate::ApiCompatibility {
        crate::check_api_compatibility(self.api_version.as_deref(), host_api)
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        if self.protocol != crate::PROTOCOL_VERSION || self.abi != super::ABI_VERSION {
            return Err("unsupported protocol or ABI");
        }
        if let Some(api_version) = &self.api_version
            && (api_version.len() > 32 || crate::ApiVersion::parse(api_version).is_none())
        {
            return Err("invalid api_version");
        }
        if !crate::is_valid_id(&self.id)
            || self.name.trim().is_empty()
            || self.name.len() > 256
            || self.version.trim().is_empty()
            || self.version.len() > 64
        {
            return Err("invalid plugin identity");
        }
        super::PluginDependency::validate_all(
            &self.id,
            &self.dependencies,
            self.api_version.as_deref(),
        )?;
        super::DeliveryContract::validate_receivers(
            &self.delivery_contracts,
            self.api_version.as_deref(),
        )?;
        match self.entry.as_deref() {
            None | Some("plugin.wasm") => {}
            Some("plugin.js") => {
                if !self
                    .api_version
                    .as_deref()
                    .and_then(crate::ApiVersion::parse)
                    .is_some_and(|v| v.supports(crate::VIEWER_API))
                {
                    return Err("script entry plugin.js requires API 0.0.10");
                }
                if !matches!(
                    crate::ApiVersion::parse(&self.version),
                    Some(crate::ApiVersion {
                        major: 0,
                        minor: 0,
                        ..
                    })
                ) {
                    return Err("script plugin version must use 0.0.x");
                }
            }
            Some(_) => return Err("entry must be plugin.wasm or plugin.js"),
        }
        if self.entry.is_none()
            && self.theme.is_none()
            && self.preset.is_none()
            && self.workbench.is_none()
            && self.component_slots.is_empty()
        {
            return Err("missing module, declarative theme, preset, workbench, or component_slots");
        }
        let unique: std::collections::BTreeSet<_> = self.permissions.iter().collect();
        if unique.len() != self.permissions.len() {
            return Err("duplicate permission");
        }
        self.validate_viewer()?;
        if self.commands.len() > 256
            || self.url_patterns.len() > 64
            || self.sensitive_keys.len() > 64
            || self.subscribe_events.len() > 64
            || self.network.net_hosts.len() > 128
            || self.network.tcp_targets.len() > 32
            || self.network.public_ports.len() > 32
        {
            return Err("too many manifest contributions");
        }
        let mut subscribed = std::collections::BTreeSet::new();
        for ev in &self.subscribe_events {
            if !crate::is_valid_id(ev) || !subscribed.insert(ev.as_str()) {
                return Err("invalid subscribe event");
            }
        }
        let dock = self.permissions.contains(&Capability::UiDockPanel);
        let changes = self.permissions.contains(&Capability::UiTextChanges);
        let text = subscribed.contains("text_area");
        if dock != subscribed.contains("dock_panel")
            || dock == self.dock_panels.is_empty()
            || self.dock_panels.len() > 4
            || (changes && !text)
            || (text && !dock && !self.permissions.contains(&Capability::UiSidebar))
            || ((text || dock) && (!self.supports_documents() || self.entry.is_none()))
        {
            return Err("invalid panel permissions, subscriptions, entry or API version");
        }
        if !self.viewport_gestures.is_empty()
            && (!self.requires_api_at_least(6)
                || self.entry.is_none()
                || !self.permissions.contains(&Capability::MediaSource)
                || !self.permissions.contains(&Capability::ControlPlayback)
                || self
                    .viewport_gestures
                    .values()
                    .any(|id| !self.commands.iter().any(|c| &c.id == id)))
        {
            return Err(
                "viewport_gestures requires API 0.1.6, a Wasm media source, control_playback and declared commands",
            );
        }
        let speech = self.permissions.contains(&Capability::TranscribeAudio);
        let media_notes = speech
            || self.permissions.contains(&Capability::InsertVideoFrame)
            || self.permissions.contains(&Capability::ReadSubtitleCue);
        if speech != self.dock_panels.iter().any(|p| p.speech.is_some())
            || (media_notes
                && (!dock
                    || !text
                    || !self.permissions.contains(&Capability::ReadState)
                    || self.permissions.iter().any(|c| {
                        matches!(
                            c,
                            Capability::NetHttp | Capability::NetTcp | Capability::NetWs
                        )
                    })))
        {
            return Err("media notes require API 0.1.4, panel, read_state and no raw network");
        }
        if self.permissions.contains(&Capability::ReadMediaAudio)
            && (!self.requires_api_at_least(5)
                || self.entry.is_none()
                || !self.permissions.contains(&Capability::ReadState))
        {
            return Err("read_media_audio requires API 0.1.5, a Wasm entry and read_state");
        }
        let reads_files = self.permissions.contains(&Capability::ReadLocalFiles);
        if reads_files == self.local_files.is_empty()
            || (reads_files && (!self.requires_api_at_least(5) || self.entry.is_none()))
        {
            return Err("read_local_files requires API 0.1.5, a Wasm entry and local_files");
        }
        validate_local_files(&self.local_files)?;
        let mut panel_ids = std::collections::BTreeSet::new();
        for panel in &self.dock_panels {
            if let Some(service) = &panel.speech {
                service.validate()?;
            }
            if !crate::is_valid_id(&panel.id)
                || !panel_ids.insert(&panel.id)
                || panel.title.trim().is_empty()
                || panel.title.len() > 128
                || has_disallowed_single_line_char(&panel.title)
            {
                return Err("invalid dock panel");
            }
        }
        if subscribed.contains("content")
            && (!self.supports_content()
                || self.entry.is_none()
                || !(self.permissions.contains(&Capability::UiSidebar)
                    || self.permissions.contains(&Capability::UiModal)
                    || (dock && self.requires_api_at_least(5))))
        {
            return Err(
                "content requires Wasm, a sidebar or modal and API 0.1.3, or a dock panel and API 0.1.5",
            );
        }
        if subscribed.contains("component_use")
            && (!self.supports_components()
                || self.entry.is_none()
                || self.component_slots.is_empty())
        {
            return Err("component_use requires API 0.1.2, Wasm and a component slot");
        }
        let mut sensitive = std::collections::BTreeSet::new();
        for key in &self.sensitive_keys {
            let trimmed = key.trim_matches(['_', '-']);
            if trimmed.len() < 3
                || key.len() > 128
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                || !sensitive.insert(key.to_ascii_lowercase())
            {
                return Err("invalid sensitive key");
            }
        }
        SourceDescriptor::validate_all(&self.sources)?;
        let mut commands = std::collections::BTreeSet::new();
        for cmd in &self.commands {
            if !crate::is_valid_id(&cmd.id)
                || cmd.title.trim().is_empty()
                || cmd.title.len() > 256
                || cmd.subtitle.as_ref().is_some_and(|v| v.len() > 512)
                || cmd.shortcut_hint.as_ref().is_some_and(|v| v.len() > 64)
                || !commands.insert(&cmd.id)
            {
                return Err("invalid command");
            }
        }
        if self.commands.iter().filter(|v| v.context_menu).count() > 16 {
            return Err("too many context menu commands");
        }
        if let Some(cmd_id) = &self.settings_command_id
            && (!crate::is_valid_id(cmd_id) || !commands.contains(cmd_id))
        {
            return Err("invalid settings command");
        }
        if let Some(provider) = &self.source_provider
            && (provider.label.trim().is_empty()
                || provider.label.len() > 256
                || provider.label.chars().any(char::is_control)
                || provider.short_name.as_ref().is_some_and(|short| {
                    short.trim().is_empty()
                        || short.len() > 64
                        || short.chars().any(char::is_control)
                })
                || !crate::is_valid_id(&provider.add_command_id)
                || !commands.contains(&provider.add_command_id))
        {
            return Err("invalid source provider");
        }
        if let Some(preset) = &self.preset {
            preset.validate()?;
        }
        if let Some(theme) = &self.theme
            && (!theme.fonts.is_empty() || theme.direction.is_some())
            && !self.supports_workbench_ext()
        {
            return Err("theme fonts and layout direction require API 0.1.5");
        }
        if let Some(workbench) = &self.workbench {
            if (!workbench.fonts.is_empty() || workbench.direction.is_some())
                && !self.supports_workbench_ext()
            {
                return Err("workbench fonts and layout direction require API 0.1.5");
            }
            workbench.validate()?;
        }
        if let Some(locales) = &self.locales {
            locales.validate()?;
        }
        if unique.contains(&&Capability::UploadSelection)
            && (!self.supports_content() || !unique.contains(&&Capability::NetHttp))
        {
            return Err("upload_selection requires content and net_http");
        }
        let has_sub_translate = unique.contains(&&Capability::SubtitleTranslate);
        let has_raw_net = unique.contains(&&Capability::NetHttp)
            || unique.contains(&&Capability::NetWs)
            || unique.contains(&&Capability::NetTcp);
        match (&self.subtitle_transfer, has_sub_translate) {
            (Some(_), false) => {
                return Err("subtitle_transfer requires subtitle_translate capability");
            }
            (None, true) => {
                return Err("subtitle_translate capability requires subtitle_transfer spec");
            }
            (Some(transfer), true) => {
                transfer.validate()?;
                if has_raw_net {
                    return Err(
                        "subtitle_translate cannot be combined with raw network capabilities",
                    );
                }
            }
            (None, false) => {}
        }
        if self.component_slots.len() > 16 {
            return Err("too many component slots");
        }
        let mut slot_ids = std::collections::BTreeSet::new();
        for slot in &self.component_slots {
            if !crate::is_valid_id(&slot.id)
                || !slot_ids.insert(slot.id.as_str())
                || !crate::is_valid_id(&slot.slot_kind)
                || !is_safe_asset_path(&slot.view, ".json")
                || slot.title.as_ref().is_some_and(|t| {
                    t.trim().is_empty() || t.len() > 128 || has_disallowed_single_line_char(t)
                })
            {
                return Err("invalid component slot");
            }
        }
        if self.auto_rules.len() > 16 {
            return Err("too many auto rules");
        }
        if !self.auto_rules.is_empty() {
            if self.entry.is_none() {
                return Err("auto_rules requires a Wasm entry");
            }
            if !unique.contains(&&Capability::ControlPlayback) {
                return Err("auto_rules requires control_playback capability");
            }
        }
        let mut rule_ids = std::collections::BTreeSet::new();
        for rule in &self.auto_rules {
            if !crate::is_valid_id(&rule.id)
                || !rule_ids.insert(rule.id.as_str())
                || rule.title.trim().is_empty()
                || rule.title.len() > 128
                || has_disallowed_single_line_char(&rule.title)
                || rule
                    .description
                    .as_ref()
                    .is_some_and(|d| d.len() > 256 || has_disallowed_text_char(d))
                || rule.controls.is_empty()
            {
                return Err("invalid auto rule");
            }
            let unique_controls: std::collections::BTreeSet<_> = rule.controls.iter().collect();
            if unique_controls.len() != rule.controls.len() {
                return Err("duplicate control key in auto rule");
            }
        }
        Ok(())
    }

    /// Full canonical manifest validation matching both [`Self::validate`] and the host
    /// loader's semantic checks (single-line/text control & bidi guards, author/description
    /// bounds, `theme`, `preset`, `network`, and `url_patterns`).
    pub fn validate_extended(&self) -> Result<(), &'static str> {
        self.validate()?;
        validate_single_line(&self.name, 256).map_err(|_| "invalid plugin name")?;
        validate_single_line(&self.version, 64).map_err(|_| "invalid plugin version")?;
        validate_text(&self.author, 256).map_err(|_| "invalid plugin author")?;
        validate_text(&self.description, 2048).map_err(|_| "invalid plugin description")?;
        for cmd in &self.commands {
            validate_single_line(&cmd.title, 256).map_err(|_| "invalid command title")?;
            if let Some(sub) = &cmd.subtitle {
                validate_single_line(sub, 512).map_err(|_| "invalid command subtitle")?;
            }
            if let Some(hint) = &cmd.shortcut_hint {
                validate_single_line(hint, 64).map_err(|_| "invalid command shortcut_hint")?;
            }
        }
        if let Some(provider) = &self.source_provider {
            validate_single_line(&provider.label, 256)
                .map_err(|_| "invalid source provider label")?;
            if let Some(short_name) = &provider.short_name {
                validate_single_line(short_name, 64)
                    .map_err(|_| "invalid source provider short_name")?;
                if short_name.trim().is_empty() {
                    return Err("invalid source provider short_name");
                }
            }
        }
        if let Some(theme) = &self.theme {
            validate_theme_spec(theme)?;
        }
        if let Some(preset) = &self.preset {
            validate_preset_spec(preset)?;
        }
        validate_network_declaration(&self.network)?;
        for pattern in &self.url_patterns {
            validate_url_pattern(pattern)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostKind {
    Ip,
    Domain,
}

fn is_whatwg_numeric_label(label: &str) -> bool {
    if label.is_empty() {
        return false;
    }
    if label.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if label.len() >= 2 && (label.starts_with("0x") || label.starts_with("0X")) {
        return label[2..].bytes().all(|b| b.is_ascii_hexdigit());
    }
    false
}

pub(crate) fn is_valid_dns_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    let mut last_label = "";
    for label in domain.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return false;
        }
        last_label = label;
    }
    !is_whatwg_numeric_label(last_label)
}

fn validate_network_host(raw: &str) -> Result<HostKind, &'static str> {
    let trimmed = raw.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err("invalid network host");
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return Ok(HostKind::Ip);
    }
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if inner.parse::<Ipv6Addr>().is_ok() {
            return Ok(HostKind::Ip);
        }
        return Err("invalid network IPv6 host");
    }
    if !is_valid_dns_domain(trimmed) {
        return Err("invalid network host");
    }
    Ok(HostKind::Domain)
}

fn validate_host_rule(rule: &HostRule, tcp: bool) -> Result<(), &'static str> {
    let wildcard = rule.host.starts_with("*.");
    let base = rule.host.strip_prefix("*.").unwrap_or(&rule.host);
    let kind = validate_network_host(base)?;
    if wildcard && (tcp || kind == HostKind::Ip) {
        return Err("invalid network wildcard host");
    }
    if rule.ports.is_empty() || rule.ports.len() > 32 || rule.ports.contains(&0) {
        return Err("invalid network rule ports");
    }
    if rule.schemes.is_empty()
        || rule.schemes.len() > 4
        || rule.schemes.iter().any(|s| {
            if tcp {
                !matches!(s.as_str(), "tcp" | "tls")
            } else {
                !matches!(s.as_str(), "http" | "https" | "ws" | "wss")
            }
        })
    {
        return Err("invalid network rule schemes");
    }
    Ok(())
}

/// Each entry names one file below the user's home directory; no directories, patterns
/// or parent segments, and nothing that Windows would read as another path.
fn validate_local_files(files: &[String]) -> Result<(), &'static str> {
    let unique: std::collections::BTreeSet<_> = files.iter().collect();
    let valid = |path: &String| {
        path.len() <= 256
            && path.strip_prefix("~/").is_some_and(|rest| {
                rest.split('/').all(|part| {
                    !part.is_empty()
                        && !part.ends_with(['.', ' '])
                        && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|', '~'])
                        && !has_disallowed_single_line_char(part)
                })
            })
    };
    if files.len() > 8 || unique.len() != files.len() || !files.iter().all(valid) {
        return Err("invalid local_files");
    }
    Ok(())
}

/// Validates a [`NetworkDeclaration`] matching host `url_resolver::validate_declaration`.
pub fn validate_network_declaration(value: &NetworkDeclaration) -> Result<(), &'static str> {
    if value.net_hosts.len() > 128
        || value.tcp_targets.len() > 32
        || value.public_ports.len() > 32
        || value.public_ports.contains(&0)
    {
        return Err("invalid network declaration");
    }
    for rule in &value.net_hosts {
        validate_host_rule(rule, false)?;
    }
    for rule in &value.tcp_targets {
        validate_host_rule(rule, true)?;
    }
    Ok(())
}

fn validate_optional_url_port(port_str: &str) -> Result<(), &'static str> {
    if port_str.is_empty() {
        return Ok(());
    }
    if !port_str.bytes().all(|b| b.is_ascii_digit()) || port_str.parse::<u16>().is_err() {
        return Err("invalid url_pattern port");
    }
    Ok(())
}

/// Validates a single manifest `url_patterns` entry matching host `url_resolver::valid_pattern`.
pub fn validate_url_pattern(pattern: &str) -> Result<(), &'static str> {
    if pattern.len() > 2048 {
        return Err("url_pattern exceeds 2048 bytes");
    }
    let Some((scheme, rest)) = pattern.split_once("://") else {
        return Err("invalid url_pattern scheme");
    };
    if !matches!(scheme, "http" | "https" | "*") {
        return Err("invalid url_pattern scheme");
    }
    let Some((authority, raw_path)) = rest.split_once('/') else {
        return Err("url_pattern must include a path starting with `/`");
    };
    let (suffix, authority) = authority
        .strip_prefix("*.")
        .map_or((false, authority), |a| (true, a));
    let wildcard = authority == "*";
    if (suffix && wildcard) || raw_path.contains(['?', '#']) {
        return Err("invalid url_pattern wildcard or query/fragment");
    }
    let has_unsafe_url_char = |s: &str| {
        s.chars().any(|c| {
            c.is_control()
                || crate::manifest::is_bidi_control(c)
                || matches!(c, '\u{2028}' | '\u{2029}')
                || c.is_whitespace()
        })
    };
    let bare_path = raw_path.strip_suffix('*').unwrap_or(raw_path);
    if bare_path.contains('*')
        || has_unsafe_url_char(raw_path)
        || authority.contains(['@', '\\', '?', '#'])
        || has_unsafe_url_char(authority)
    {
        return Err("invalid url_pattern authority or path wildcard");
    }
    if wildcard {
        return Ok(());
    }
    if authority.is_empty() {
        return Err("url_pattern missing host");
    }
    if let Some(after_open) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = after_open.split_once(']') else {
            return Err("invalid url_pattern IPv6 host");
        };
        if ipv6.parse::<Ipv6Addr>().is_err() {
            return Err("invalid url_pattern IPv6 host");
        }
        if !tail.is_empty() {
            let Some(port_str) = tail.strip_prefix(':') else {
                return Err("invalid url_pattern port");
            };
            validate_optional_url_port(port_str)?;
        }
        if suffix {
            return Err("url_pattern suffix wildcard cannot target an IP address");
        }
        return Ok(());
    }
    if authority.contains(['[', ']']) {
        return Err("invalid url_pattern host");
    }
    let host_part = match authority.rsplit_once(':') {
        Some((h, port_str)) => {
            if h.contains(':') {
                return Err("invalid url_pattern IPv6 host");
            }
            validate_optional_url_port(port_str)?;
            h
        }
        None => authority,
    };
    let trimmed = host_part.trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err("invalid url_pattern host");
    }
    if trimmed.parse::<Ipv4Addr>().is_ok() {
        if suffix {
            return Err("url_pattern suffix wildcard cannot target an IP address");
        }
        return Ok(());
    }
    let mut last_label = "";
    for label in trimmed.split('.') {
        if label.is_empty()
            || label.len() > 63
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err("invalid url_pattern host");
        }
        last_label = label;
    }
    if is_whatwg_numeric_label(last_label) {
        return Err("invalid url_pattern host");
    }
    if suffix && !trimmed.contains('.') {
        return Err("url_pattern suffix wildcard requires a multi-label domain");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Manifest;

    #[test]
    fn optional_dependencies_and_receivers_require_their_api() {
        let mut m = sample_manifest();
        m.dependencies = serde_json::from_str(
            r#"[{"id":"iris.guides","min_version":"0.1.0","feature":"Help"}]"#,
        )
        .unwrap();
        m.api_version = Some("0.1.5".into());
        assert!(m.validate().is_err());
        m.api_version = Some("0.1.7".into());
        assert!(m.validate().is_ok());
        m.dependencies.clear();
        m.delivery_contracts.push(super::super::DeliveryContract {
            id: "notes.append".into(),
            version: 1,
        });
        assert!(m.validate().is_ok());
        m.api_version = None;
        assert!(m.validate().is_err());
        m.api_version = Some("0.1.7".into());
        m.delivery_contracts.push(m.delivery_contracts[0].clone());
        assert!(m.validate().is_err());
    }

    fn sample_manifest() -> Manifest {
        serde_json::from_str(
            r#"{
                "id": "community.demo",
                "name": "Demo",
                "version": "0.0.2",
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm"
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn content_requires_a_new_enough_wasm_owner_and_explicit_grants() {
        let mut m = sample_manifest();
        m.subscribe_events.push("content".into());
        m.api_version = Some("0.1.2".into());
        m.permissions = vec![super::Capability::UiSidebar];
        assert!(m.validate().is_err());
        m.api_version = Some("0.1.3".into());
        assert!(m.validate().is_ok());
        m.permissions.clear();
        assert!(m.validate().is_err());
        m.permissions = vec![
            super::Capability::UiModal,
            super::Capability::UploadSelection,
        ];
        assert!(m.validate().is_err());
        m.permissions.push(super::Capability::NetHttp);
        assert!(m.validate().is_ok());
        // A dock panel alone carries content from 0.1.5 on.
        let mut dock = m.clone();
        dock.permissions = vec![super::Capability::UiDockPanel];
        dock.subscribe_events.push("dock_panel".into());
        dock.dock_panels = serde_json::from_str(r#"[{"id": "list", "title": "List"}]"#).unwrap();
        for (version, ok) in [("0.1.4", false), ("0.1.5", true)] {
            dock.api_version = Some(version.into());
            assert_eq!(dock.validate().is_ok(), ok, "{version}");
        }
        m.subscribe_events.clear();
        assert!(m.validate().is_err());
    }

    #[test]
    fn manifest_validates_sensitive_keys_format_and_duplicates() {
        let mut m = sample_manifest();
        assert!(m.validate().is_ok());

        m.sensitive_keys = vec!["sessdata".into(), "bili_jct".into(), "x-custom-auth".into()];
        assert!(m.validate().is_ok());

        // Case-insensitive duplicates rejected.
        m.sensitive_keys = vec!["sessdata".into(), "SESSDATA".into()];
        assert!(m.validate().is_err());

        // Overly short keys (< 3 chars after trimming) or non-key characters rejected.
        for bad in ["a", "id", "__a__", "bad key", "bad=key"] {
            m.sensitive_keys = vec![bad.into()];
            assert!(m.validate().is_err(), "{bad}");
        }
    }

    #[test]
    fn declarative_manifest_requires_theme_and_rejects_removed_fields() {
        let valid: Manifest = serde_json::from_str(
            r#"{
                "id": "community.theme",
                "name": "Theme",
                "version": "0.1.0",
                "protocol": 2,
                "abi": 2,
                "entry": null,
                "permissions": ["ui_theme"],
                "theme": { "name": "Theme", "mode": "dark" }
            }"#,
        )
        .unwrap();
        assert!(valid.validate().is_ok());

        assert!(
            serde_json::from_str::<Manifest>(
                r#"{
                    "id": "community.theme",
                    "name": "Theme",
                    "version": "0.1.0",
                    "protocol": 2,
                    "abi": 2,
                    "entry": null,
                    "permissions": ["ui_theme"],
                    "theme": { "name": "Theme", "preferred_chrome_style": "floating" }
                }"#
            )
            .is_err()
        );

        let missing: Manifest = serde_json::from_str(
            r#"{
                "id": "community.empty",
                "name": "Empty",
                "version": "0.1.0",
                "protocol": 2,
                "abi": 2,
                "entry": null
            }"#,
        )
        .unwrap();
        assert!(missing.validate().is_err());

        assert!(
            serde_json::from_str::<Manifest>(
                r#"{
                    "id": "community.legacy",
                    "name": "Legacy",
                    "version": "0.1.0",
                    "protocol": 2,
                    "abi": 2,
                    "entry": null,
                    "chrome": { "floating_dock": true }
                }"#
            )
            .is_err()
        );
    }

    #[test]
    fn manifest_validates_source_provider_short_name() {
        let mut m = sample_manifest();
        m.commands.push(crate::CommandSpec {
            id: "add_server".into(),
            title: "Add Server".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        });
        m.source_provider = Some(crate::SourceProviderSpec {
            label: "WebDAV 远程存储".into(),
            short_name: Some("WebDAV".into()),
            add_command_id: "add_server".into(),
        });
        assert!(m.validate().is_ok());
        assert_eq!(
            m.source_provider.as_ref().unwrap().display_short_name(),
            "WebDAV"
        );

        m.source_provider.as_mut().unwrap().short_name = None;
        assert!(m.validate().is_ok());
        assert_eq!(
            m.source_provider.as_ref().unwrap().display_short_name(),
            "WebDAV 远程存储"
        );

        m.source_provider.as_mut().unwrap().short_name = Some("   ".into());
        assert!(m.validate().is_err());
        m.source_provider.as_mut().unwrap().short_name = Some("a".repeat(65));
        assert!(m.validate().is_err());
        m.source_provider.as_mut().unwrap().short_name = Some("bad\nname".into());
        assert!(m.validate().is_err());
    }

    #[test]
    fn viewport_gestures_require_a_declared_command_and_source_permissions() {
        use super::{Capability, ViewportGesture};
        let mut m = sample_manifest();
        m.api_version = Some("0.1.6".into());
        m.permissions = vec![Capability::ControlPlayback, Capability::MediaSource];
        m.viewport_gestures
            .insert(ViewportGesture::SwipeUp, "next".into());
        assert!(m.validate().is_err());
        m.commands.push(crate::CommandSpec {
            id: "next".into(),
            title: "Next".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        });
        m.validate().unwrap();
        m.api_version = Some("0.1.5".into());
        assert!(m.validate().is_err());
        m.api_version = Some("0.1.6".into());
        m.permissions.clear();
        assert!(m.validate().is_err());
    }

    #[test]
    fn manifest_validates_subscribe_events_and_settings_command_id() {
        let mut m = sample_manifest();
        m.subscribe_events = vec!["workspace_changed".into(), "queue_changed".into()];
        m.commands.push(crate::CommandSpec {
            id: "open_settings".into(),
            title: "Settings".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        });
        m.settings_command_id = Some("open_settings".into());
        assert!(m.validate().is_ok());

        // Undeclared settings_command_id rejected.
        m.settings_command_id = Some("missing_cmd".into());
        assert!(m.validate().is_err());

        // Duplicate or invalid subscribe_events rejected.
        m.settings_command_id = Some("open_settings".into());
        m.subscribe_events = vec!["seeked".into(), "seeked".into()];
        assert!(m.validate().is_err());
        m.subscribe_events = vec!["bad event".into()];
        assert!(m.validate().is_err());
    }

    #[test]
    fn manifest_api_version_validation_and_compatibility() {
        let mut m = sample_manifest();
        assert_eq!(m.api_version, None);
        assert!(m.validate().is_ok());
        assert_eq!(
            m.check_api_compatibility(crate::PLUGIN_API_VERSION),
            crate::ApiCompatibility::MissingApiVersion
        );

        m.api_version = Some("0.0.2".into());
        assert!(m.validate().is_ok());
        assert!(m.check_api_compatibility("0.0.2").is_compatible());
        assert!(matches!(
            m.check_api_compatibility("0.0.1"),
            crate::ApiCompatibility::HostTooOld { .. }
        ));

        m.api_version = Some("0.0.1".into());
        assert!(matches!(
            m.check_api_compatibility("0.0.2"),
            crate::ApiCompatibility::PluginTooOld { .. }
        ));

        m.api_version = Some("invalid".into());
        assert!(m.validate().is_err());
    }

    #[test]
    fn manifest_validates_workbench_locales_subtitle_transfer_slots_and_auto_rules() {
        // Pure declarative workbench with entry: null is valid.
        let wb_manifest: Manifest = serde_json::from_str(
            r#"{
                "id": "community.turntable",
                "name": "Turntable",
                "version": "0.1.0",
                "protocol": 2,
                "abi": 2,
                "api_version": "0.0.3",
                "entry": null,
                "workbench": {
                    "view": "assets/dial.json",
                    "window": { "frame": "frameless", "initial_size": [240, 240] },
                    "icons": { "play": "assets/play.svg" },
                    "auxiliary": [
                        { "id": "lyrics", "view": "assets/lyrics.json", "initial_size": [320, 480] }
                    ]
                },
                "locales": {
                    "default_locale": "en",
                    "files": {
                        "en": "assets/locales/en.json",
                        "zh-Hans": "assets/locales/zh-Hans.json"
                    }
                },
                "component_slots": [
                    {
                        "id": "lyrics_card",
                        "slot_kind": "lyrics",
                        "view": "assets/slot.json",
                        "title": "Lyrics"
                    }
                ],
                "auto_rules": []
            }"#,
        )
        .unwrap();
        assert!(wb_manifest.validate().is_ok());
        // Verify decode_exact parity: all new defaulted fields serialize even when empty/null.
        let serialized = serde_json::to_value(&wb_manifest).unwrap();
        assert!(serialized.get("workbench").is_some());
        assert!(serialized.get("locales").is_some());
        assert_eq!(
            serialized.get("subtitle_transfer"),
            Some(&serde_json::Value::Null)
        );
        assert!(serialized.get("component_slots").is_some());
        assert_eq!(serialized.get("auto_rules"), Some(&serde_json::json!([])));

        // HostMediated subtitle_translate manifest validates and rejects raw network capabilities.
        let mut sub_manifest: Manifest = serde_json::from_str(
            r#"{
                "id": "community.subtrans",
                "name": "Subtitle Translator",
                "version": "0.1.0",
                "protocol": 2,
                "abi": 2,
                "api_version": "0.0.3",
                "entry": "plugin.wasm",
                "permissions": ["subtitle_translate", "read_chapters"],
                "subtitle_transfer": {
                    "mode": "host_mediated",
                    "endpoints": ["https://translate.example.com/v1/subtitles"],
                    "max_payload_bytes": 262144,
                    "disclosure": "Sends selected subtitle track text to translate.example.com"
                }
            }"#,
        )
        .unwrap();
        assert!(sub_manifest.validate().is_ok());

        // Combining subtitle_translate with NetHttp is strictly forbidden (exfiltration firewall).
        sub_manifest.permissions.push(super::Capability::NetHttp);
        assert!(sub_manifest.validate().is_err());
        sub_manifest.permissions.pop();

        // Missing subtitle_transfer when SubtitleTranslate is requested is rejected.
        let saved_transfer = sub_manifest.subtitle_transfer.take();
        assert!(sub_manifest.validate().is_err());
        sub_manifest.subtitle_transfer = saved_transfer;

        // LocalOnly with non-empty endpoints is rejected; LocalOnly with empty endpoints passes.
        sub_manifest.subtitle_transfer = Some(super::SubtitleTransferSpec {
            mode: super::SubtitleTransferMode::LocalOnly,
            endpoints: vec!["https://translate.example.com".into()],
            max_payload_bytes: None,
            disclosure: None,
        });
        assert!(sub_manifest.validate().is_err());
        sub_manifest
            .subtitle_transfer
            .as_mut()
            .unwrap()
            .endpoints
            .clear();
        assert!(sub_manifest.validate().is_ok());

        // Non-HTTPS host_mediated endpoint rejected.
        sub_manifest.subtitle_transfer = Some(super::SubtitleTransferSpec {
            mode: super::SubtitleTransferMode::HostMediated,
            endpoints: vec!["http://insecure.example.com/api".into()],
            max_payload_bytes: None,
            disclosure: None,
        });
        assert!(sub_manifest.validate().is_err());

        // AutoRuleSpec requires ControlPlayback + Wasm entry + unique controls.
        let mut rule_manifest = sample_manifest();
        rule_manifest.permissions = vec![super::Capability::ControlPlayback];
        rule_manifest.auto_rules = vec![super::AutoRuleSpec {
            id: "anime_speed".into(),
            title: "Anime 1.25x".into(),
            description: Some("Sets 1.25x playback speed for anime folders".into()),
            controls: vec![super::AutoRuleStateKey::PlaybackSpeed],
            default_enabled: false,
        }];
        assert!(rule_manifest.validate().is_ok());

        // Duplicate control key in auto rule rejected.
        rule_manifest.auto_rules[0]
            .controls
            .push(super::AutoRuleStateKey::PlaybackSpeed);
        assert!(rule_manifest.validate().is_err());

        // Missing ControlPlayback capability rejected.
        rule_manifest.auto_rules[0].controls.pop();
        rule_manifest.permissions.clear();
        assert!(rule_manifest.validate().is_err());
    }

    #[test]
    fn extended_validation_matches_host_theme_preset_network_url_pattern_and_text_rules() {
        use super::{
            HostRule, NetworkDeclaration, validate_network_declaration, validate_url_pattern,
        };
        use crate::{
            PresetLayoutSpec, PresetPlaybackSpec, PresetSpec, PresetThemeSpec, UiShellSpec,
            UiThemeSpec, validate_preset_spec, validate_theme_spec,
        };

        let mut m = sample_manifest();
        assert!(m.validate_extended().is_ok());

        // Bidi / control characters and length limits in author / description / name / version.
        m.author = "Evil\u{202E}Author".into();
        assert!(m.validate_extended().is_err());
        m.author = "a".repeat(257);
        assert!(m.validate_extended().is_err());
        m.author = "Good Author".into();

        m.description = "d".repeat(2049);
        assert!(m.validate_extended().is_err());
        m.description = "Line 1\nLine 2\tOK".into();
        assert!(m.validate_extended().is_ok());
        m.description = "Line 1\r\nLine 2".into();
        assert!(m.validate_extended().is_ok());
        m.description = "VT\x0BDisallowed".into();
        assert!(m.validate_extended().is_err());
        m.description = "Nul\0Disallowed".into();
        assert!(m.validate_extended().is_err());
        m.description = "Clean description".into();

        m.name = "Bad\u{007F}Name".into();
        assert!(m.validate_extended().is_err());
        m.name = "Line\u{2028}Sep".into();
        assert!(m.validate_extended().is_err());
        m.name = "Demo".into();

        // Theme validation: bad hex color, out-of-range metric, unsafe inline SVG, >128 icons.
        let mut theme = UiThemeSpec {
            accent: Some("#112233".into()),
            corner_radius: Some(10.0),
            shell: Some(UiShellSpec {
                hide_dividers: Some(true),
                floating_dock_max_width: Some(800.0),
                dock_margin: Some(12.0),
            }),
            ..Default::default()
        };
        assert!(validate_theme_spec(&theme).is_ok());
        theme.accent = Some("not-a-color".into());
        assert!(validate_theme_spec(&theme).is_err());
        theme.accent = Some("#112233".into());
        theme.corner_radius = Some(600.0);
        assert!(validate_theme_spec(&theme).is_err());
        theme.corner_radius = Some(10.0);
        theme.icons.insert(
            "bad".into(),
            r#"<svg width="2048" height="2048"><path d="M0 0"/></svg>"#.into(),
        );
        assert!(validate_theme_spec(&theme).is_err());
        theme.icons.clear();
        for i in 0..129 {
            theme.icons.insert(
                format!("icon_{i}"),
                r#"<svg viewBox="0 0 24 24"><path d="M0 0"/></svg>"#.into(),
            );
        }
        assert!(validate_theme_spec(&theme).is_err());

        // Preset validation: speed, sub_pos, directory_width, window_size, builtin theme.
        let mut preset = PresetSpec {
            name: "Cinema".into(),
            description: Some("Dark layout".into()),
            icon: None,
            layout: Some(PresetLayoutSpec {
                theme: Some(PresetThemeSpec::Builtin("oled".into())),
                directory_width: Some(280.0),
                window_size: Some([1280.0, 720.0]),
                ..Default::default()
            }),
            playback: Some(PresetPlaybackSpec {
                speed: Some(1.25),
                sub_pos: Some(90),
                sub_back_opacity: Some(50),
                ..Default::default()
            }),
            open_source_id: None,
        };
        assert!(validate_preset_spec(&preset).is_ok());
        preset.playback.as_mut().unwrap().speed = Some(100.0);
        assert!(validate_preset_spec(&preset).is_err());
        preset.playback.as_mut().unwrap().speed = Some(1.0);
        preset.playback.as_mut().unwrap().sub_pos = Some(200);
        assert!(validate_preset_spec(&preset).is_err());
        preset.playback.as_mut().unwrap().sub_pos = Some(140);
        assert!(validate_preset_spec(&preset).is_ok());
        preset.playback.as_mut().unwrap().sub_pos = Some(100);
        preset.layout.as_mut().unwrap().theme = Some(PresetThemeSpec::Builtin("unknown".into()));
        assert!(validate_preset_spec(&preset).is_err());

        // Network declaration: port 0, invalid scheme, TCP wildcard, wildcard IP.
        let valid_net = NetworkDeclaration {
            net_public: false,
            net_hosts: vec![HostRule {
                host: "*.example.com".into(),
                schemes: vec!["https".into()],
                ports: vec![443],
            }],
            public_ports: vec![443],
            tcp_targets: vec![HostRule {
                host: "db.example.com".into(),
                schemes: vec!["tls".into()],
                ports: vec![5432],
            }],
        };
        assert!(validate_network_declaration(&valid_net).is_ok());
        for bad_net in [
            NetworkDeclaration {
                public_ports: vec![0],
                ..Default::default()
            },
            NetworkDeclaration {
                net_hosts: vec![HostRule {
                    host: "example.com".into(),
                    schemes: vec!["https".into()],
                    ports: vec![0],
                }],
                ..Default::default()
            },
            NetworkDeclaration {
                net_hosts: vec![HostRule {
                    host: "example.com".into(),
                    schemes: vec!["ftp".into()],
                    ports: vec![21],
                }],
                ..Default::default()
            },
            NetworkDeclaration {
                net_hosts: vec![HostRule {
                    host: "*.127.0.0.1".into(),
                    schemes: vec!["https".into()],
                    ports: vec![443],
                }],
                ..Default::default()
            },
            NetworkDeclaration {
                tcp_targets: vec![HostRule {
                    host: "*.example.com".into(),
                    schemes: vec!["tls".into()],
                    ports: vec![443],
                }],
                ..Default::default()
            },
            NetworkDeclaration {
                tcp_targets: vec![HostRule {
                    host: "example.com".into(),
                    schemes: vec!["https".into()],
                    ports: vec![443],
                }],
                ..Default::default()
            },
        ] {
            assert!(
                validate_network_declaration(&bad_net).is_err(),
                "expected rejection for {bad_net:?}"
            );
        }

        // URL patterns matching host `url_resolver::valid_pattern`.
        for ok in [
            "https://*.example.com/watch*",
            "*://example.com:8443/*",
            "https://*/*",
            "https://[::1]:8443/stream/*",
            "http://127.0.0.1:8080/",
        ] {
            assert!(validate_url_pattern(ok).is_ok(), "expected ok: {ok}");
        }
        for bad in [
            "ftp://example.com/*",
            "https://example.com",
            "https://*.com/*",
            "https://*.127.0.0.1/*",
            "https://*.[::1]/*",
            "https://*.*/*",
            "https://example.com/*?token=*",
            "https://example.com/a#frag",
            "https://example.com/a*b",
            "https://user:pass@example.com/*",
            "https://example.com:99999/*",
            "https://example.com:+80/*",
            "https://bad host/*",
            "https:///path",
        ] {
            assert!(validate_url_pattern(bad).is_err(), "expected err: {bad}");
        }
    }

    #[test]
    fn validate_url_pattern_rejects_bidi_controls_line_separators_and_whitespace() {
        use super::validate_url_pattern;

        // Normal controls: ASCII and non-ASCII Unicode path segments remain valid.
        for ok in [
            "https://example.com/视频/*",
            "https://*.example.com/watch*",
            "https://*/media/*",
            "http://127.0.0.1:8080/stream",
        ] {
            assert!(validate_url_pattern(ok).is_ok(), "expected ok: {ok}");
        }

        // All 13 Bidi control codepoints + U+2028/U+2029 + spaces/NBSP must be rejected
        // in both path and authority (including wildcard authority).
        let unsafe_chars = [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{FEFF}', '\u{2028}',
            '\u{2029}', ' ', '\u{00A0}',
        ];
        for ch in unsafe_chars {
            for pattern in [
                format!("https://evil.example/{ch}safe"),
                format!("https://*/{ch}safe"),
                format!("https://evil{ch}.example/*"),
            ] {
                assert!(
                    validate_url_pattern(&pattern).is_err(),
                    "expected url_pattern rejection for U+{:04X} in {pattern:?}",
                    ch as u32
                );
            }
        }
    }

    #[test]
    fn script_entry_contract_requires_api_0_0_10_and_0_0_x_version() {
        let mut script = sample_manifest();
        script.entry = Some("plugin.js".into());
        script.api_version = Some("0.0.10".into());
        script.version = "0.0.1".into();
        assert!(script.validate().is_ok());
        assert!(script.validate_extended().is_ok());

        // Script viewer with read_selected_resource + API 0.0.10 + 0.0.x is valid.
        let mut viewer = script.clone();
        viewer.permissions = vec![crate::v2::Capability::ReadSelectedResource];
        viewer.viewer = Some(crate::v2::ViewerSpec {
            experiment: 1,
            extensions: vec!["srt".into()],
            magic_hex: None,
        });
        assert!(viewer.validate().is_ok());
        assert!(viewer.supports_viewer());

        // Older API versions and non-0.0.x script versions must be rejected.
        for bad_api in [None, Some("0.0.9"), Some("0.1.8")] {
            let mut bad = script.clone();
            bad.api_version = bad_api.map(str::to_owned);
            assert!(
                bad.validate().is_err(),
                "expected script API rejection for {bad_api:?}"
            );
        }
        for bad_ver in ["0.1.0", "1.0.0", "00.0.1", "0.0.1-alpha"] {
            let mut bad = script.clone();
            bad.version = bad_ver.into();
            assert!(
                bad.validate().is_err(),
                "expected script version rejection for {bad_ver:?}"
            );
        }

        // Unknown entry names remain rejected.
        let mut unknown = script;
        unknown.entry = Some("plugin.py".into());
        assert!(unknown.validate().is_err());
    }
}
