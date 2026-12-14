pub use super::enhance::{SubtitleTransferMode, SubtitleTransferSpec};
use super::source::SourceDescriptor;
use crate::i18n::PluginLocalesSpec;
use crate::manifest::{
    has_disallowed_single_line_char, has_disallowed_text_char, is_safe_asset_path,
};
use crate::workbench_view::WorkbenchSpec;
use crate::{CommandSpec, PresetSpec, SourceProviderSpec, UiThemeSpec};
use serde::{Deserialize, Serialize};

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
    UiStatus,
    UiOverlay,
    UiToolbar,
    UiModal,
    UiTheme,
    NetHttp,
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
    #[serde(default)]
    pub commands: Vec<CommandSpec>,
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
}

impl Manifest {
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
            || self.version.is_empty()
            || self.version.len() > 64
        {
            return Err("invalid plugin identity");
        }
        if self
            .entry
            .as_deref()
            .is_some_and(|entry| entry != "plugin.wasm")
        {
            return Err("entry must be plugin.wasm");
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
        if let Some(workbench) = &self.workbench {
            workbench.validate()?;
        }
        if let Some(locales) = &self.locales {
            locales.validate()?;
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
}

#[cfg(test)]
mod tests {
    use super::Manifest;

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
}
